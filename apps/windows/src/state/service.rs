//! Windows service state (port of `stores/service.ts` + `coreControl.ts`).
//! Polls `service_status` every second and exposes start/stop/restart.

use std::time::Duration;

use gpui::{App, AppContext, Context, Entity, Global, SharedString, Task};

use crate::backend;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreState {
    Running,
    Stopped,
    Starting,
    Stopping,
    NotInstalled,
    Unknown,
}

impl CoreState {
    pub fn text(self) -> &'static str {
        match self {
            CoreState::Running => "运行中",
            CoreState::Stopped => "已停止",
            CoreState::Starting => "启动中",
            CoreState::Stopping => "停止中",
            CoreState::NotInstalled => "未安装",
            CoreState::Unknown => "未知",
        }
    }
    pub fn is_down(self) -> bool {
        matches!(self, CoreState::Stopped | CoreState::Stopping | CoreState::Starting)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServiceStatus {
    pub state: CoreState,
    pub pid: Option<u32>,
    pub uptime_seconds: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
}

impl Default for ServiceStatus {
    fn default() -> Self {
        Self { state: CoreState::Unknown, pid: None, uptime_seconds: None, cpu_percent: None, memory_bytes: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    Starting,
    Stopping,
    Restarting,
}

pub struct Service {
    pub status: ServiceStatus,
    /// `state` with the 5s grace for `Unknown` (useSettledServiceState).
    pub settled: CoreState,
    unknown_since: Option<std::time::Instant>,
    pub cpu_history: Vec<f64>,
    pub ready: bool,
    /// UI action in flight (from this window).
    pub busy: Option<Busy>,
    polling: bool,
    generation: u64,
    _loop: Option<Task<()>>,
}

impl Service {
    pub fn running(&self) -> bool {
        self.status.state == CoreState::Running
    }

    /// `now - uptime` in ms when running.
    pub fn core_start_ms(&self) -> Option<i64> {
        if self.status.state == CoreState::Running {
            self.status.uptime_seconds.map(|u| super::appcfg::now_ms() - u as i64 * 1000)
        } else {
            None
        }
    }

    fn apply(&mut self, s: ServiceStatus) {
        if let Some(c) = s.cpu_percent {
            self.cpu_history.push(c);
            if self.cpu_history.len() > 60 {
                let n = self.cpu_history.len() - 60;
                self.cpu_history.drain(..n);
            }
        }
        if s.state == CoreState::Unknown {
            let since = *self.unknown_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= Duration::from_secs(5) {
                self.settled = CoreState::Unknown;
            }
        } else {
            self.unknown_since = None;
            self.settled = s.state;
        }
        self.status = s;
        self.ready = true;
    }

    pub fn poll(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let r = backend::service_status().await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    return;
                }
                s.polling = false;
                s.apply(r.unwrap_or_default());
                cx.notify();
            });
        })
        .detach();
    }

    /// Force an immediate fresh poll.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.polling = false;
        self.poll(cx);
    }
}

pub struct ServiceStore(pub Entity<Service>);
impl Global for ServiceStore {}

pub fn init(cx: &mut App) {
    let e = cx.new(|cx: &mut Context<Service>| {
        let lp = cx.spawn(async move |this, cx| {
            // Component sync first (may raise UAC), then poll every second.
            match backend::service_component_sync().await {
                Ok(_) => {}
                Err(e) if super::clash::is_elevation_cancelled(&e) => {}
                Err(e) => log::warn!("service component sync failed: {e}"),
            }
            loop {
                if this.update(cx, |s, cx| s.poll(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(1000)).await;
            }
        });
        Service {
            status: ServiceStatus::default(),
            settled: CoreState::Unknown,
            unknown_since: None,
            cpu_history: vec![0.; 60],
            ready: false,
            busy: None,
            polling: false,
            generation: 0,
            _loop: Some(lp),
        }
    });
    cx.set_global(ServiceStore(e));
}

pub fn entity(cx: &App) -> Entity<Service> {
    cx.global::<ServiceStore>().0.clone()
}

pub fn status(cx: &App) -> ServiceStatus {
    cx.global::<ServiceStore>().0.read(cx).status.clone()
}

/// Path of the active profile's config file (`resolveActiveConfigPath`).
pub async fn resolve_active_config_path(profile: Option<super::appcfg::ConfigProfile>) -> Option<String> {
    let p = profile?;
    match p.kind {
        super::appcfg::ProfileType::Local => Some(p.source),
        super::appcfg::ProfileType::Remote => backend::remote_config_path(p.id).await.ok(),
    }
}

/// `prepareCoreStart`: validate + copy the active config to the running config.
async fn prepare_core_start(cfg: super::appcfg::AppConfig) -> Result<(), String> {
    if cfg.singbox_path.trim().is_empty() {
        return Err("请先配置 sing-box 路径".into());
    }
    let active = resolve_active_config_path(cfg.active_profile().cloned()).await;
    let r: Result<(), String> = async {
        match active {
            Some(path) => {
                backend::validate_config(cfg.singbox_path.clone(), path.clone(), cfg.working_dir.clone()).await?;
                backend::copy_to_running_config(path).await?;
            }
            None => {
                let run = backend::running_config_path().await?;
                backend::validate_config(cfg.singbox_path.clone(), run, cfg.working_dir.clone()).await?;
            }
        }
        Ok(())
    }
    .await;
    r.map_err(|e| format!("配置文件校验或同步失败：\n{e}"))
}

fn begin(cx: &mut App, busy: Busy) -> bool {
    entity(cx).update(cx, |s, cx| {
        if s.busy.is_some() {
            return false;
        }
        s.busy = Some(busy);
        cx.notify();
        true
    })
}

fn finish(cx: &mut gpui::AsyncApp) {
    let _ = cx.update(|cx| {
        entity(cx).update(cx, |s, cx| {
            s.busy = None;
            s.refresh(cx);
        })
    });
}

/// Start the core (validate + sync + service_start). Errors are returned for the caller to toast.
pub fn start_core(cx: &mut App) -> Task<Result<(), String>> {
    if !begin(cx, Busy::Starting) {
        return Task::ready(Ok(()));
    }
    let cfg = super::appcfg::get(cx);
    cx.spawn(async move |cx| {
        let r = async {
            prepare_core_start(cfg).await?;
            backend::service_start().await?;
            Ok::<(), String>(())
        }
        .await;
        if r.is_ok() {
            let _ = cx.update(|cx| super::configops::record_loaded_config(cx));
        }
        finish(cx);
        r
    })
}

pub fn restart_core(cx: &mut App) -> Task<Result<(), String>> {
    if !begin(cx, Busy::Restarting) {
        return Task::ready(Ok(()));
    }
    let cfg = super::appcfg::get(cx);
    cx.spawn(async move |cx| {
        let r = async {
            prepare_core_start(cfg).await?;
            backend::service_restart().await?;
            Ok::<(), String>(())
        }
        .await;
        if r.is_ok() {
            let _ = cx.update(|cx| super::configops::record_loaded_config(cx));
        }
        finish(cx);
        r
    })
}

pub fn stop_core(cx: &mut App) -> Task<Result<(), String>> {
    if !begin(cx, Busy::Stopping) {
        return Task::ready(Ok(()));
    }
    cx.spawn(async move |cx| {
        let r = backend::service_stop().await;
        finish(cx);
        r
    })
}

/// Toggle used by the titlebar / tray: running → stop, stopped → start.
/// Shows a toast on failure (unless the UAC prompt was cancelled).
pub fn toggle_with_toast(cx: &mut App) {
    let running = entity(cx).read(cx).running();
    let task = if running { stop_core(cx) } else { start_core(cx) };
    cx.spawn(async move |cx| {
        if let Err(e) = task.await {
            if !super::clash::is_elevation_cancelled(&e) {
                let _ = cx.update(|cx| super::toast::error_for(cx, format!("服务操作失败: {e}"), 6000));
            }
        }
    })
    .detach();
}

pub fn start_with_toast(cx: &mut App) {
    let task = start_core(cx);
    cx.spawn(async move |cx| {
        if let Err(e) = task.await {
            if !super::clash::is_elevation_cancelled(&e) {
                let _ = cx.update(|cx| super::toast::error_for(cx, format!("启动服务失败: {e}"), 6000));
            }
        }
    })
    .detach();
}

pub fn restart_with_toast(cx: &mut App) {
    let task = restart_core(cx);
    cx.spawn(async move |cx| {
        if let Err(e) = task.await {
            if !super::clash::is_elevation_cancelled(&e) {
                let _ = cx.update(|cx| super::toast::error_for(cx, format!("重启服务失败: {e}"), 6000));
            }
        }
    })
    .detach();
}

pub fn label(s: CoreState) -> SharedString {
    s.text().into()
}
