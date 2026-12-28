//! Bridge to `singboard-core`. All core calls run on the IO runtime
//! ([`crate::runtime`]); the futures returned here can be awaited from gpui
//! tasks without blocking the UI thread.
//!
//! Pages may call any `desktop_core` function directly through
//! [`call`] / [`call_blocking`]; the wrappers below exist for calls shared by
//! several stores.

use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

pub use desktop_core as core;
use desktop_core::{CoreContext, ProgressEvent, ProgressSink};
use tokio::sync::watch;

use crate::{
    runtime,
    state::service::{CoreState, ServiceStatus},
};

/// Release `singboard-service.exe`, copied into OUT_DIR by `build.rs`.
#[cfg(windows)]
pub const EMBEDDED_HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/singboard.service"));
#[cfg(not(windows))]
pub const EMBEDDED_HELPER: &[u8] = &[];

/// Latest download / install progress per channel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Progress {
    pub phase: &'static str,
    pub downloaded: u64,
    pub total: u64,
}

impl Progress {
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.downloaded as f64 / self.total as f64).clamp(0., 1.) as f32)
    }
}

struct Channels {
    core: watch::Sender<Option<Progress>>,
    panel: watch::Sender<Option<Progress>>,
}

static CHANNELS: OnceLock<Channels> = OnceLock::new();

fn channels() -> &'static Channels {
    CHANNELS.get_or_init(|| Channels { core: watch::channel(None).0, panel: watch::channel(None).0 })
}

struct WatchProgress;

impl ProgressSink for WatchProgress {
    fn emit(&self, event: ProgressEvent, phase: &'static str, downloaded: u64, total: u64) {
        let tx = match event {
            ProgressEvent::Core => &channels().core,
            ProgressEvent::Panel => &channels().panel,
        };
        tx.send_replace(Some(Progress { phase, downloaded, total }));
    }
}

/// Subscribe to core-update (`ProgressEvent::Core`) or panel-update progress.
pub fn progress(event: ProgressEvent) -> watch::Receiver<Option<Progress>> {
    match event {
        ProgressEvent::Core => channels().core.subscribe(),
        ProgressEvent::Panel => channels().panel.subscribe(),
    }
}

/// Clear the progress of a channel (before starting a new download).
pub fn reset_progress(event: ProgressEvent) {
    match event {
        ProgressEvent::Core => channels().core.send_replace(None),
        ProgressEvent::Panel => channels().panel.send_replace(None),
    };
}

static CTX: OnceLock<Arc<CoreContext>> = OnceLock::new();

/// Shared core context (`%APPDATA%\singboard`, panel version, helper bytes).
pub fn ctx() -> Arc<CoreContext> {
    CTX.get_or_init(|| {
        let data_dir = CoreContext::default_data_dir().unwrap_or_else(|e| {
            log::error!("{e}");
            crate::prefs::data_dir()
        });
        Arc::new(CoreContext {
            data_dir,
            panel_version: env!("CARGO_PKG_VERSION").to_string(),
            panel_repo: core::self_update::default_panel_repo().to_string(),
            helper_exe: EMBEDDED_HELPER,
            progress: Arc::new(WatchProgress),
        })
    })
    .clone()
}

pub fn data_dir() -> PathBuf {
    ctx().data_dir.clone()
}

/// Run an async core call on the IO runtime with the shared context.
pub fn call<F, Fut, T>(f: F) -> impl Future<Output = T> + Send + 'static
where
    F: FnOnce(Arc<CoreContext>) -> Fut + Send + 'static,
    Fut: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let c = ctx();
    runtime::io(async move { f(c).await })
}

/// Run a blocking core call (registry, file parsing) off the UI thread.
pub fn call_blocking<F, T>(f: F) -> impl Future<Output = T> + Send + 'static
where
    F: FnOnce(Arc<CoreContext>) -> T + Send + 'static,
    T: Send + 'static,
{
    let c = ctx();
    runtime::blocking(move || f(c))
}

// ---- service ----

fn map_state(s: &str) -> CoreState {
    match s {
        "running" => CoreState::Running,
        "stopped" => CoreState::Stopped,
        "starting" => CoreState::Starting,
        "stopping" => CoreState::Stopping,
        "not_installed" => CoreState::NotInstalled,
        _ => CoreState::Unknown,
    }
}

#[cfg(windows)]
pub async fn service_status() -> Result<ServiceStatus, String> {
    let s = call(|c| async move { core::service::status(&c).await }).await?;
    let exit_code = core::service::failed_exit_code(&s);
    Ok(ServiceStatus {
        state: map_state(&s.state),
        pid: s.pid,
        uptime_seconds: s.uptime_seconds,
        cpu_percent: None,
        memory_bytes: None,
        exit_code,
        last_error: s.last_error,
        startup_progress: s.startup_progress,
    })
}

#[cfg(target_os = "macos")]
pub async fn service_status() -> Result<ServiceStatus, String> {
    let s = call(|c| async move { core::macos::status(&c).await }).await?;
    Ok(ServiceStatus {
        state: map_state(&s.state),
        pid: s.pid,
        uptime_seconds: s.uptime_seconds,
        cpu_percent: None,
        memory_bytes: None,
        exit_code: core::macos::failed_exit_code(&s),
        last_error: None,
        startup_progress: None,
    })
}

/// Last line of the service error log for a crashed core, or the exit code.
pub async fn service_failure_detail(exit_code: u32) -> String {
    #[cfg(windows)]
    return call(move |c| async move { core::service::failure_detail(&c, exit_code).await }).await;
    #[cfg(target_os = "macos")]
    return call(move |c| async move { core::macos::failure_detail(&c, exit_code).await }).await;
}

/// Confirms the Clash API answers after a start; `Ok` carries the core version.
pub async fn service_wait_api_ready(url: String, secret: String) -> Result<String, String> {
    #[cfg(windows)]
    return call(move |_| async move { core::service::wait_api_ready(&url, &secret).await }).await;
    #[cfg(target_os = "macos")]
    return call(move |_| async move { core::macos::wait_api_ready(&url, &secret).await }).await;
}

pub async fn service_component_sync() -> Result<String, String> {
    #[cfg(windows)]
    return call(|c| async move { core::service::component_sync(&c).await }).await;
    #[cfg(target_os = "macos")]
    return Ok(String::new());
}

pub async fn service_start(singbox_path: String, working_dir: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        let _ = (singbox_path, working_dir);
        call(|c| async move { core::service::start(&c).await }).await
    }
    #[cfg(target_os = "macos")]
    call(move |c| async move {
        let config_path = core::config::get_running_config_path(&c.data_dir).await?;
        core::macos::start(&c, &singbox_path, &config_path, &working_dir).await
    })
    .await
}

pub async fn service_stop() -> Result<(), String> {
    #[cfg(windows)]
    return call(|c| async move { core::service::stop(&c).await }).await;
    #[cfg(target_os = "macos")]
    return call(|c| async move { core::macos::stop(&c).await }).await;
}

pub async fn service_restart(singbox_path: String, working_dir: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        let _ = (singbox_path, working_dir);
        call(|c| async move { core::service::restart(&c).await }).await
    }
    #[cfg(target_os = "macos")]
    call(move |c| async move {
        let config_path = core::config::get_running_config_path(&c.data_dir).await?;
        core::macos::restart(&c, &singbox_path, &config_path, &working_dir).await
    })
    .await
}

pub async fn service_install(
    singbox_path: String,
    config_path: String,
    working_dir: String,
    startup_delay_seconds: u32,
) -> Result<(), String> {
    #[cfg(windows)]
    return call(move |c| async move {
        core::service::install(&c, &singbox_path, &config_path, &working_dir, startup_delay_seconds).await
    })
    .await;
    #[cfg(target_os = "macos")]
    {
        let _ = (singbox_path, config_path, working_dir, startup_delay_seconds);
        Err("macOS 使用子进程模式，无需安装系统服务".into())
    }
}

pub async fn service_uninstall() -> Result<(), String> {
    #[cfg(windows)]
    return call(|c| async move { core::service::uninstall(&c).await }).await;
    #[cfg(target_os = "macos")]
    return Err("macOS 使用子进程模式，无需卸载系统服务".into());
}

pub async fn service_autostart_enabled() -> bool {
    #[cfg(windows)]
    return call(|c| async move { core::service::autostart_enabled(&c).await }).await;
    #[cfg(target_os = "macos")]
    return false;
}

pub async fn service_set_autostart(enabled: bool, delay_seconds: u32) -> Result<(), String> {
    #[cfg(windows)]
    return call(move |c| async move {
        core::service::set_autostart(&c, enabled, delay_seconds).await
    })
    .await;
    #[cfg(target_os = "macos")]
    {
        let _ = (enabled, delay_seconds);
        Ok(())
    }
}

pub async fn service_error_log() -> Result<String, String> {
    #[cfg(windows)]
    return call(|c| async move { core::service::error_log(&c).await }).await;
    #[cfg(target_os = "macos")]
    return call(|c| async move { core::macos::error_log(&c).await }).await;
}

// ---- config files ----

pub async fn remote_config_path(profile_id: String) -> Result<String, String> {
    call(move |c| async move { core::config::get_remote_config_path(&c.data_dir, profile_id).await }).await
}

pub async fn remote_config_dir() -> Result<String, String> {
    call(|c| async move { core::config::get_remote_config_dir(&c.data_dir).await }).await
}

/// `sing-box check`; an empty `working_dir` means the config's directory.
pub async fn validate_config(singbox: String, config: String, working_dir: String) -> Result<(), String> {
    let wd = (!working_dir.trim().is_empty()).then_some(working_dir);
    runtime::io(core::config::validate_config(singbox, config, wd)).await.map(|_| ())
}

/// Returns whether the running config changed.
pub async fn copy_to_running_config(source: String) -> Result<bool, String> {
    call(move |c| async move { core::config::copy_to_running_config(&c.data_dir, source).await })
        .await
        .map(|r| r.changed)
}

pub async fn running_config_path() -> Result<String, String> {
    call(|c| async move { core::config::get_running_config_path(&c.data_dir).await }).await
}

pub async fn file_hash(path: String) -> Result<String, String> {
    runtime::io(core::binary::get_file_hash(path)).await
}

pub async fn read_config(path: String) -> Result<String, String> {
    runtime::io(core::config::read_config(path)).await
}

pub async fn write_config(path: String, content: String) -> Result<(), String> {
    runtime::io(core::config::write_config(path, content)).await
}

pub async fn fetch_url(url: String, user_agent: Option<String>) -> Result<String, String> {
    runtime::io(core::network::fetch_url(url, user_agent)).await
}

pub async fn singbox_version(singbox_path: String) -> Result<String, String> {
    runtime::io(core::binary::get_singbox_version(singbox_path)).await
}
