//! Windows service state (port of `stores/service.ts` + `coreControl.ts`).
//! Polls `service_status` every second (every few seconds while the window is
//! hidden or minimized) and exposes start/stop/restart.

use std::time::Duration;

use gpui::{App, AppContext, Context, Entity, Global, SharedString, Task};

use crate::backend;

const POLL: Duration = Duration::from_secs(1);
/// Nothing on screen needs per-second state while the window is hidden; the
/// tray and lifecycle events can wait a little. Showing the window polls at once.
const HIDDEN_POLL: Duration = Duration::from_secs(5);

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
    /// Set while the service is stopped after the core exited abnormally.
    pub exit_code: Option<u32>,
    /// Failure detail reported directly by the resident service daemon.
    pub last_error: Option<String>,
    pub startup_progress: Option<String>,
}

impl Default for ServiceStatus {
    fn default() -> Self {
        Self {
            state: CoreState::Unknown,
            pid: None,
            uptime_seconds: None,
            cpu_percent: None,
            memory_bytes: None,
            exit_code: None,
            last_error: None,
            startup_progress: None,
        }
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
    /// Exit code and diagnosis of the last abnormal core exit, while it is shown.
    pub failure: Option<(u32, String)>,
    polling: bool,
    generation: u64,
    action_id: u64,
    _loop: Option<Task<()>>,
}

impl Service {
    pub fn can_cancel_start(&self) -> bool {
        cfg!(windows) && self.status.state == CoreState::Starting && self.busy != Some(Busy::Stopping)
    }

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

    fn apply(&mut self, s: ServiceStatus, cx: &mut Context<Self>) {
        if let Some(err) = s.last_error.clone() {
            self.failure = Some((s.exit_code.unwrap_or(1), err));
        } else {
            match s.exit_code {
                Some(code) if self.failure.as_ref().is_none_or(|(c, _)| *c != code) => {
                    self.failure = Some((code, format!("服务退出码 {code}")));
                    cx.spawn(async move |this, cx| {
                        let detail = backend::service_failure_detail(code).await;
                        let _ = this.update(cx, |s, cx| {
                            if let Some((_, text)) = s.failure.as_mut().filter(|(c, _)| *c == code)
                            {
                                *text = detail;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                Some(_) => {}
                None if matches!(
                    s.state,
                    CoreState::Running | CoreState::Starting | CoreState::NotInstalled
                ) =>
                {
                    self.failure = None;
                }
                None => {}
            }
        }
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
                s.apply(r.unwrap_or_default(), cx);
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
        // A legacy service can defer its component upgrade until boot finishes.
        // Keep status and stop controls available throughout that wait.
        if !cfg!(debug_assertions) || std::env::var_os("SINGBOARD_DEV_COMPONENT_SYNC").is_some() {
            cx.spawn(async move |_, _| {
                if let Err(e) = backend::service_component_sync().await
                    && !super::clash::is_elevation_cancelled(&e)
                {
                    log::warn!("service component sync failed: {e}");
                }
            }).detach();
        }
        let lp = cx.spawn(async move |this, cx| {
            loop {
                let Ok(hidden) = this.update(cx, |s, cx| {
                    s.poll(cx);
                    window_hidden(cx)
                }) else {
                    break;
                };
                cx.background_executor().timer(if hidden { HIDDEN_POLL } else { POLL }).await;
            }
        });
        Service {
            status: ServiceStatus::default(),
            settled: CoreState::Unknown,
            unknown_since: None,
            cpu_history: vec![0.; 60],
            ready: false,
            busy: None,
            failure: None,
            polling: false,
            generation: 0,
            action_id: 0,
            _loop: Some(lp),
        }
    });
    cx.set_global(ServiceStore(e));
}

pub fn entity(cx: &App) -> Entity<Service> {
    cx.global::<ServiceStore>().0.clone()
}

fn window_hidden(cx: &App) -> bool {
    cx.try_global::<super::lifecycle::LifecycleStore>()
        .is_some_and(|store| !store.0.read(cx).visible)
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
pub(crate) async fn prepare_core_start(cfg: &super::appcfg::AppConfig) -> Result<(), String> {
    if cfg.singbox_path.trim().is_empty() {
        return Err("请先在「设置 → 内核与服务」选择 sing-box 程序和工作目录。".into());
    }
    let active = match cfg.active_profile() {
        Some(profile) => Some(resolve_active_config_path(Some(profile.clone())).await
            .ok_or("找不到当前配置，请在「配置」页重新下载或选择其他配置。")?),
        None => None,
    };
    let r: Result<(), String> = async {
        match active {
            Some(path) => {
                backend::validate_config(cfg.singbox_path.clone(), path.clone(), cfg.working_dir.clone()).await?;
                backend::copy_to_running_config(path).await?;
            }
            None => {
                let run = backend::running_config_path().await?;
                let path = std::path::PathBuf::from(&run);
                if !backend::call_blocking(move |_| path.is_file()).await {
                    return Err("尚无运行配置，请在「配置」页导入本地文件或订阅并设为当前配置。".into());
                }
                backend::validate_config(cfg.singbox_path.clone(), run, cfg.working_dir.clone()).await?;
            }
        }
        Ok(())
    }
    .await;
    r.map_err(|e| format!("配置文件校验或同步失败：\n{e}"))
}

pub const START_CANCELLED: &str = "已取消启动";

fn begin(cx: &mut App, busy: Busy) -> Option<u64> {
    entity(cx).update(cx, |s, cx| {
        let cancelling = busy == Busy::Stopping && s.can_cancel_start();
        if !cancelling && (s.busy.is_some() || matches!(s.status.state, CoreState::Starting | CoreState::Stopping)) {
            return None;
        }
        s.action_id += 1;
        s.busy = Some(busy);
        s.failure = None;
        cx.notify();
        Some(s.action_id)
    })
}

fn record_action_error(error: &str, cx: &mut gpui::AsyncApp) {
    if super::clash::is_elevation_cancelled(error) {
        return;
    }
    let display = error
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find(|line| line.contains("panic:") || line.contains("FATAL"))
        .or_else(|| error.lines().map(str::trim).rfind(|line| !line.is_empty()))
        .unwrap_or(error)
        .to_owned();
    let _ = cx.update(|cx| {
        entity(cx).update(cx, |s, cx| {
            s.failure = Some((1, display));
            cx.notify();
        });
    });
}

fn finish(cx: &mut gpui::AsyncApp) {
    let _ = cx.update(|cx| {
        entity(cx).update(cx, |s, cx| {
            s.busy = None;
            s.refresh(cx);
        })
    });
}

pub fn start_core(cx: &mut App) -> Task<Result<(), String>> {
    launch(cx, Busy::Starting)
}

pub fn restart_core(cx: &mut App) -> Task<Result<(), String>> {
    launch(cx, Busy::Restarting)
}

fn launch(cx: &mut App, action: Busy) -> Task<Result<(), String>> {
    let cfg = super::appcfg::get(cx);
    let state = status(cx).state;
    if cfg.singbox_path.trim().is_empty() || state == CoreState::NotInstalled {
        // Applying a profile may call us inside ConfigPage::update. Navigation
        // checks for unsaved changes by reading that same entity.
        cx.defer(|cx| super::nav::go_anchor(cx, super::nav::Page::Settings, Some("core")));
        let message = if cfg.singbox_path.trim().is_empty() {
            "请先设置 sing-box 程序和工作目录。"
        } else {
            "请先安装 Windows 服务，安装后再启动核心。"
        };
        return Task::ready(Err(message.into()));
    }
    let Some(id) = begin(cx, action) else {
        return Task::ready(Err("核心正在执行其他操作，请稍候。".into()));
    };
    let endpoint = super::clash::Endpoint::current(cx);
    cx.spawn(async move |cx| {
        let result = async {
            prepare_core_start(&cfg).await?;
            if cx.update(|cx| entity(cx).read(cx).action_id != id) {
                return Err(START_CANCELLED.into());
            }
            if action == Busy::Restarting {
                backend::service_restart(cfg.singbox_path, cfg.working_dir).await
            } else {
                backend::service_start(cfg.singbox_path, cfg.working_dir).await
            }
        }.await;
        // A stop can complete before the pending start reply arrives.
        if cx.update(|cx| entity(cx).read(cx).action_id != id) {
            return Err(START_CANCELLED.into());
        }
        finish(cx);
        match &result {
            Ok(()) => {
                let _ = cx.update(|cx| {
                    super::configops::record_loaded_config(cx);
                    cx.spawn(async move |cx| {
                        let result = backend::service_wait_api_ready(endpoint.url.clone(), endpoint.secret.clone()).await;
                        let _ = cx.update(|cx| {
                            let svc = entity(cx).read(cx);
                            if svc.action_id != id || !svc.running() || super::clash::Endpoint::current(cx) != endpoint {
                                return;
                            }
                            match result {
                                Ok(version) => {
                                    crate::shell::set_core_version(version.clone(), cx);
                                    super::toast::info(cx, format!("核心已启动，API 已连接 · {version}"));
                                }
                                Err(e) => super::toast::error_for(cx, e, 6000),
                            }
                        });
                    }).detach();
                });
            }
            Err(error) if error != START_CANCELLED => record_action_error(error, cx),
            Err(_) => {}
        }
        result
    })
}

pub fn stop_core(cx: &mut App) -> Task<Result<(), String>> {
    if begin(cx, Busy::Stopping).is_none() {
        return Task::ready(Err("核心正在执行其他操作，请稍候。".into()));
    }
    cx.spawn(async move |cx| {
        let result = backend::service_stop().await;
        finish(cx);
        result
    })
}

/// Ignore a late click if the core has already finished starting.
pub fn cancel_start(cx: &mut App) {
    if entity(cx).read(cx).can_cancel_start() {
        let task = stop_core(cx);
        cx.spawn(async move |cx| {
            match task.await {
                Ok(()) => cx.update(|cx| super::toast::info(cx, START_CANCELLED)),
                Err(e) if !super::clash::is_elevation_cancelled(&e) => {
                    cx.update(|cx| super::toast::error_for(cx, format!("取消启动失败：{e}"), 6000));
                }
                Err(_) => {}
            }
        }).detach();
    }
}

/// Toggle used by the titlebar / tray: running → stop, stopped → start.
/// Shows a toast on failure (unless the UAC prompt was cancelled).
pub fn toggle_with_toast(cx: &mut App) {
    if entity(cx).read(cx).can_cancel_start() {
        return cancel_start(cx);
    }
    let task = if entity(cx).read(cx).running() {
        stop_core(cx)
    } else {
        start_core(cx)
    };
    cx.spawn(async move |cx| {
        if let Err(e) = task.await {
            if e != START_CANCELLED && !super::clash::is_elevation_cancelled(&e) {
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
            if e != START_CANCELLED && !super::clash::is_elevation_cancelled(&e) {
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
            if e != START_CANCELLED && !super::clash::is_elevation_cancelled(&e) {
                let _ = cx.update(|cx| super::toast::error_for(cx, format!("重启服务失败: {e}"), 6000));
            }
        }
    })
    .detach();
}

pub fn label(s: CoreState) -> SharedString {
    s.text().into()
}
