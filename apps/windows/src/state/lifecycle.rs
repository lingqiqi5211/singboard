//! App lifecycle (port of the App.vue watchers): turns service-state / endpoint /
//! visibility changes into [`CoreEvent`]s that stores subscribe to, and drives
//! the shared traffic + mode stores.
//!
//! Subscribe from another store with
//! `cx.subscribe(&lifecycle::entity(cx), |this, _, ev: &CoreEvent, cx| ...)`.

use gpui::{App, AppContext, Context, Entity, EventEmitter, Global};

use super::{appcfg, configops, mode, service::CoreState, traffic};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreEvent {
    /// Core became running. `restarted_before` = it had been running earlier in this session.
    Up { restarted_before: bool },
    /// Core left the running state (stopped / stopping / starting / not installed).
    Down { had_started: bool },
    /// Same running state but uptime dropped: restarted behind our back.
    Restarted,
    /// Active Clash API endpoint changed (id, url or secret). `id_changed` distinguishes switching profiles.
    EndpointChanged { id_changed: bool },
    /// Main window shown / hidden.
    Visibility(bool),
}

pub struct Lifecycle {
    last_state: Option<CoreState>,
    last_uptime: Option<u64>,
    last_pid: Option<u32>,
    started_once: bool,
    endpoint: (String, String),
    pub visible: bool,
}

impl EventEmitter<CoreEvent> for Lifecycle {}

pub struct LifecycleStore(pub Entity<Lifecycle>);
impl Global for LifecycleStore {}

pub fn entity(cx: &App) -> Entity<Lifecycle> {
    cx.global::<LifecycleStore>().0.clone()
}

pub fn visible(cx: &App) -> bool {
    cx.global::<LifecycleStore>().0.read(cx).visible
}

pub fn core_running(cx: &App) -> bool {
    super::service::entity(cx).read(cx).running()
}

pub fn set_visible(cx: &mut App, v: bool) {
    entity(cx).update(cx, |l, cx| {
        if l.visible != v {
            l.visible = v;
            cx.emit(CoreEvent::Visibility(v));
            cx.notify();
        }
    });
}

pub fn init(cx: &mut App) {
    let endpoint = appcfg::with(cx, |c| (c.active_clash_api_id.clone(), c.endpoint_key()));
    let e = cx.new(|cx: &mut Context<Lifecycle>| {
        cx.observe(&super::service::entity(cx), |l, svc, cx| {
            let st = svc.read(cx).status.clone();
            l.on_status(st.state, st.uptime_seconds, st.pid, cx);
        })
        .detach();
        cx.observe(&appcfg::entity(cx), |l, c, cx| {
            let (id, key) = {
                let c = c.read(cx);
                (c.active_clash_api_id.clone(), c.endpoint_key())
            };
            if (id.clone(), key.clone()) != l.endpoint {
                let id_changed = id != l.endpoint.0;
                l.endpoint = (id, key);
                l.on_endpoint_changed(id_changed, cx);
            }
        })
        .detach();
        // Self-subscription drives the shared stores.
        cx.subscribe_self(|l: &mut Lifecycle, ev: &CoreEvent, cx| handle(l.visible, ev, cx)).detach();
        Lifecycle {
            last_state: None,
            last_uptime: None,
            last_pid: None,
            started_once: false,
            endpoint,
            visible: true,
        }
    });
    cx.set_global(LifecycleStore(e));
}

impl Lifecycle {
    fn on_status(&mut self, state: CoreState, uptime: Option<u64>, pid: Option<u32>, cx: &mut Context<Self>) {
        if state == CoreState::Unknown {
            return;
        }
        let prev = self.last_state;
        self.last_state = Some(state);
        if state == CoreState::Running {
            if prev != Some(CoreState::Running) {
                let had = self.started_once;
                self.started_once = true;
                self.last_uptime = uptime;
                self.last_pid = pid;
                cx.emit(CoreEvent::Up { restarted_before: had });
                configops_up(cx, false);
                return;
            }
            let pid_changed = matches!((pid, self.last_pid), (Some(p), Some(prev_p)) if p != prev_p);
            let uptime_dropped =
                matches!((uptime, self.last_uptime), (Some(u), Some(prev_u)) if u + 2 < prev_u);
            if uptime_dropped || pid_changed {
                cx.emit(CoreEvent::Restarted);
            }
            self.last_uptime = uptime;
            if pid_changed {
                configops_up(cx, true);
            }
            self.last_pid = pid;
        } else if prev == Some(CoreState::Running) || prev.is_none() || prev != Some(state) {
            self.last_uptime = None;
            self.last_pid = None;
            if prev != Some(state) {
                cx.emit(CoreEvent::Down { had_started: self.started_once });
            }
        }
    }

    fn on_endpoint_changed(&mut self, id_changed: bool, cx: &mut Context<Self>) {
        cx.emit(CoreEvent::EndpointChanged { id_changed });
    }
}

fn configops_up(cx: &mut Context<Lifecycle>, pid_changed: bool) {
    cx.defer(move |cx| configops::on_core_up(cx, pid_changed));
}

// `visible` is passed in: the entity is being updated while its own events are handled.
fn handle(visible: bool, ev: &CoreEvent, cx: &mut Context<Lifecycle>) {
    let t = traffic::entity(cx);
    let m = mode::entity(cx);
    match ev {
        CoreEvent::Up { restarted_before } => {
            let reset = *restarted_before;
            t.update(cx, |t, cx| {
                if reset {
                    t.reset(cx);
                }
                t.suspended = false;
                if visible {
                    t.start(cx);
                }
            });
            m.update(cx, |m, cx| m.load(cx));
        }
        CoreEvent::Down { had_started } => {
            let reset = *had_started;
            t.update(cx, |t, cx| {
                t.suspend(cx);
                if reset {
                    t.reset(cx);
                }
            });
            m.update(cx, |m, cx| m.stop(cx));
            cx.defer(configops::on_core_down);
        }
        CoreEvent::Restarted => {
            t.update(cx, |t, cx| {
                t.suspend(cx);
                t.reset(cx);
                t.suspended = false;
                if visible {
                    t.start(cx);
                }
            });
            m.update(cx, |m, cx| m.load(cx));
        }
        CoreEvent::EndpointChanged { .. } => {
            let running = core_running(cx);
            t.update(cx, |t, cx| {
                let was = t.running();
                t.stop(cx);
                t.reset(cx);
                if visible && (was || running) {
                    t.start(cx);
                }
            });
            if running {
                m.update(cx, |m, cx| m.load(cx));
            }
        }
        CoreEvent::Visibility(v) => {
            if *v {
                // The status poll slows down while hidden; catch up on show.
                super::service::entity(cx).update(cx, |s, cx| s.refresh(cx));
            }
            let running = core_running(cx);
            t.update(cx, |t, cx| {
                if *v {
                    if running && !t.suspended {
                        t.start(cx);
                    }
                } else {
                    t.stop(cx);
                    t.reset(cx);
                }
            });
        }
    }
}
