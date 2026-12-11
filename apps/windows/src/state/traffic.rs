//! Live traffic / memory (port of `stores/overview.ts`): `/traffic` and `/memory`
//! sockets plus 60-point histories. Started/stopped by the app lifecycle in
//! `state::lifecycle`.

use std::sync::OnceLock;
use std::time::Instant;

use futures::StreamExt;
use gpui::{App, AppContext, Context, Entity, Global, Task};

use super::{
    appcfg::now_ms,
    clash::{self, Endpoint, MemoryMsg, TrafficMsg, WsEvent, WsGuard},
};

/// 60s visible window + ~1.4s display lag + left overscan for spline tangents.
pub const MAX_POINTS: usize = 66;

/// Sub-millisecond monotonic clock anchored to Unix epoch milliseconds once per process.
/// Keeps sample timestamps and high-refresh chart frames on the exact same monotonic clock.
pub fn now_mono_ms() -> f64 {
    static ANCHOR: OnceLock<(Instant, f64)> = OnceLock::new();
    let (origin, base_ms) = ANCHOR.get_or_init(|| (Instant::now(), now_ms() as f64));
    base_ms + origin.elapsed().as_secs_f64() * 1000.
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketState {
    Idle,
    Connecting,
    Open,
    Reconnecting,
    Failed,
}

/// `(timestamp ms, value)`; placeholder points have `ts < 1e12` and `None`.
pub type Point = (i64, Option<f64>);

fn empty_history() -> Vec<Point> {
    (0..MAX_POINTS as i64).map(|i| (i, None)).collect()
}

fn push(h: &mut Vec<Point>, v: f64) {
    h.push((now_mono_ms().round() as i64, Some(v)));
    if h.len() > MAX_POINTS {
        let n = h.len() - MAX_POINTS;
        h.drain(..n);
    }
}

pub struct Traffic {
    pub up: Option<f64>,
    pub down: Option<f64>,
    pub mem_inuse: Option<f64>,
    pub mem_limit: Option<f64>,
    pub up_hist: Vec<Point>,
    pub down_hist: Vec<Point>,
    pub mem_hist: Vec<Point>,
    pub conn_hist: Vec<Point>,
    pub state: SocketState,
    pub failures: u32,
    pub suspended: bool,
    sockets: Option<(WsGuard, WsGuard, Task<()>, Task<()>)>,
}

impl Traffic {
    fn new() -> Self {
        Self {
            up: None,
            down: None,
            mem_inuse: None,
            mem_limit: None,
            up_hist: empty_history(),
            down_hist: empty_history(),
            mem_hist: empty_history(),
            conn_hist: empty_history(),
            state: SocketState::Idle,
            failures: 0,
            suspended: false,
            sockets: None,
        }
    }

    pub fn running(&self) -> bool {
        self.sockets.is_some()
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.sockets.is_some() || self.suspended {
            return;
        }
        let ep = Endpoint::current(cx);
        self.state = SocketState::Connecting;
        self.failures = 0;
        let (mut trx, tg) = clash::subscribe(&ep, "/traffic", &[], true);
        let (mut mrx, mg) = clash::subscribe(&ep, "/memory", &[], true);
        let t1 = cx.spawn(async move |this, cx| {
            while let Some(ev) = trx.next().await {
                let ok = this.update(cx, |t, cx| {
                    match ev {
                        WsEvent::Open => {
                            t.state = SocketState::Open;
                            t.failures = 0;
                        }
                        WsEvent::Message(v) => {
                            t.state = SocketState::Open;
                            t.failures = 0;
                            let m: TrafficMsg = serde_json::from_value(v).unwrap_or_default();
                            t.up = Some(m.up);
                            t.down = Some(m.down);
                            push(&mut t.up_hist, m.up);
                            push(&mut t.down_hist, m.down);
                        }
                        WsEvent::Closed => {
                            t.failures += 1;
                            t.state = SocketState::Reconnecting;
                            t.up = None;
                            t.down = None;
                            t.mem_inuse = None;
                            t.mem_limit = None;
                        }
                    }
                    cx.notify();
                });
                if ok.is_err() {
                    break;
                }
            }
        });
        let t2 = cx.spawn(async move |this, cx| {
            let mut skip_zero = true;
            while let Some(ev) = mrx.next().await {
                let ok = this.update(cx, |t, cx| {
                    match ev {
                        WsEvent::Open => skip_zero = true,
                        WsEvent::Message(v) => {
                            let m: MemoryMsg = serde_json::from_value(v).unwrap_or_default();
                            if skip_zero && m.inuse == 0. {
                                skip_zero = false;
                                return;
                            }
                            skip_zero = false;
                            t.mem_inuse = Some(m.inuse);
                            t.mem_limit = Some(m.oslimit);
                            push(&mut t.mem_hist, m.inuse);
                        }
                        WsEvent::Closed => {
                            t.mem_inuse = None;
                            t.mem_limit = None;
                        }
                    }
                    cx.notify();
                });
                if ok.is_err() {
                    break;
                }
            }
        });
        self.sockets = Some((tg, mg, t1, t2));
        cx.notify();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.sockets = None;
        self.state = SocketState::Idle;
        self.failures = 0;
        self.up = None;
        self.down = None;
        self.mem_inuse = None;
        self.mem_limit = None;
        cx.notify();
    }

    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.up_hist = empty_history();
        self.down_hist = empty_history();
        self.mem_hist = empty_history();
        self.conn_hist = empty_history();
        self.up = None;
        self.down = None;
        self.mem_inuse = None;
        self.mem_limit = None;
        cx.notify();
    }

    pub fn suspend(&mut self, cx: &mut Context<Self>) {
        self.suspended = true;
        self.stop(cx);
    }

    pub fn resume(&mut self, cx: &mut Context<Self>) {
        self.suspended = false;
        self.start(cx);
    }

    pub fn push_connection_count(&mut self, n: usize, cx: &mut Context<Self>) {
        push(&mut self.conn_hist, n as f64);
        cx.notify();
    }
}

pub struct TrafficStore(pub Entity<Traffic>);
impl Global for TrafficStore {}

pub fn init(cx: &mut App) {
    let e = cx.new(|_| Traffic::new());
    cx.set_global(TrafficStore(e));
}

pub fn entity(cx: &App) -> Entity<Traffic> {
    cx.global::<TrafficStore>().0.clone()
}

/// Real samples only (placeholders skipped).
pub fn samples(h: &[Point]) -> Vec<f64> {
    h.iter().filter(|(ts, v)| *ts > 1_000_000_000_000 && v.is_some()).filter_map(|(_, v)| *v).collect()
}

/// `最近 N 秒峰值 X，平均 Y` / `还没有历史数据`.
pub fn history_summary(h: &[Point], fmt: impl Fn(f64) -> String) -> String {
    let s = samples(h);
    if s.is_empty() {
        return "还没有历史数据".into();
    }
    let max = s.iter().cloned().fold(f64::MIN, f64::max);
    let avg = s.iter().sum::<f64>() / s.len() as f64;
    format!("最近 {} 秒峰值 {}，平均 {}", s.len(), fmt(max), fmt(avg))
}
