//! Startup synchronization, installation, migration, and daemon control helpers
//! for the app-owned Windows service.
use std::path::Path;
use std::time::{Duration, Instant};

use singboard_service::control::{self, ClientError, CoreLifecycleState, DaemonStatus};
use singboard_service::params::{self, AutostartConfig, DEFAULT_AUTOSTART_DELAY_SECONDS};

use super::{SERVICE_NAME, elevation, helper, runtime, scm};
use crate::CoreContext;

/// 只缓存成功结果：取消或失败后允许稍后重试，互斥锁保证同一时刻只有一次提权请求
static STARTUP_SYNC: tokio::sync::Mutex<Option<String>> = tokio::sync::Mutex::const_new(None);

fn block_on_control<F, T>(future: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, ClientError>>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("初始化控制通道失败: {e}"))?;
    runtime.block_on(future).map_err(|e| e.to_string())
}

pub(super) fn daemon_status(service: &str) -> Option<DaemonStatus> {
    let status = scm::query_service_status(service).ok()?;
    if status.state != "running" {
        return None;
    }
    let pid = status.pid?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(control::get_status(service, pid)).ok()
}

pub(super) fn wait_daemon_ready(service: &str) -> Result<u32, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("初始化控制通道失败: {e}"))?;
    loop {
        let status = scm::query_service_status(service)?;
        if status.state == "running" {
            if let Some(pid) = status.pid {
                if runtime.block_on(control::get_status(service, pid)).is_ok() {
                    return Ok(pid);
                }
            }
        } else if status.state == "stopped" {
            let detail = scm::read_service_error_log(service).unwrap_or_default();
            return Err(if detail.is_empty() {
                "守护服务启动后立即退出".into()
            } else {
                format!("守护服务启动失败:\n{detail}")
            });
        }
        if Instant::now() >= deadline {
            return Err("等待守护服务控制通道就绪超时".into());
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

pub(super) fn start_core_via_daemon(service: &str) -> Result<(), String> {
    let status = scm::query_service_status(service)?;
    if status.state != "running" {
        params::write_skip_initial_autostart(service, true)?;
        scm::start_service(service)?;
    }
    let pid = wait_daemon_ready(service)?;
    block_on_control(control::start_core(service, pid)).map(|_| ())
}

pub(super) fn stop_core_via_daemon(service: &str) -> Result<bool, String> {
    let status = scm::query_service_status(service)?;
    if status.state != "running" {
        return Ok(true);
    }
    let Some(pid) = status.pid else {
        return Ok(false);
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("初始化控制通道失败: {e}"))?;
    match runtime.block_on(control::stop_core(service, pid)) {
        Ok(_) => Ok(true),
        Err(ClientError::Unavailable(_)) => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

pub(super) fn restart_core_via_daemon(service: &str) -> Result<(), String> {
    let status = scm::query_service_status(service)?;
    if status.state != "running" {
        params::write_skip_initial_autostart(service, true)?;
        scm::start_service(service)?;
    }
    let pid = wait_daemon_ready(service)?;
    block_on_control(control::restart_core(service, pid)).map(|_| ())
}

pub(super) fn set_autostart_via_daemon(
    service: &str,
    enabled: bool,
    delay: u32,
) -> Result<bool, String> {
    let status = scm::query_service_status(service)?;
    if status.state != "running" {
        return Ok(false);
    }
    let Some(pid) = status.pid else {
        return Ok(false);
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("初始化控制通道失败: {e}"))?;
    match runtime.block_on(control::set_autostart(service, pid, enabled, delay)) {
        Ok(_) => Ok(true),
        Err(ClientError::Unavailable(_)) => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

pub fn legacy_service_name(data_dir: &Path) -> Result<Option<String>, String> {
    use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};
    let services = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Services")
        .map_err(|e| e.to_string())?;
    let panel = std::env::current_exe().map_err(|e| e.to_string())?;
    let candidates = [
        data_dir.join("singboard-service.exe"),
        helper::deployed_helper_path(data_dir),
        panel,
    ];
    let mut found = None;
    for name in services.enum_keys() {
        let name = name.map_err(|e| e.to_string())?;
        if name.eq_ignore_ascii_case(SERVICE_NAME) {
            continue;
        }
        let Some(image) = helper::service_image_path(&name) else {
            continue;
        };
        if candidates
            .iter()
            .any(|path| helper::image_points_to(&image, path))
            && scm::read_service_params(&name).is_ok()
        {
            if found.is_some() {
                return Err("发现多个旧版 singboard 服务，无法唯一确定迁移对象".into());
            }
            found = Some(name);
        }
    }
    Ok(found)
}

// Keep a cancelled migration's existing service readable and controllable.
// Callers cannot supply a custom service name through the panel API.
pub fn current_service_name(data_dir: &Path) -> Result<String, String> {
    if scm::query_service_status(SERVICE_NAME)?.state != "not_installed" {
        Ok(SERVICE_NAME.into())
    } else {
        Ok(legacy_service_name(data_dir)?.unwrap_or_else(|| SERVICE_NAME.into()))
    }
}

pub async fn sync(ctx: &CoreContext) -> Result<String, String> {
    let mut guard = STARTUP_SYNC.lock().await;
    if let Some(cached) = guard.as_ref() {
        return Ok(cached.clone());
    }
    let data_dir = ctx.data_dir.clone();
    let operation = tokio::task::spawn_blocking(move || {
        if scm::query_service_status(SERVICE_NAME)?.state == "not_installed" {
            return Ok::<_, String>(
                legacy_service_name(&data_dir)?
                    .map(|service| elevation::Operation::Migrate { service }),
            );
        }
        Ok(match helper::sync_needed(SERVICE_NAME)? {
            helper::SyncNeed::UpToDate => None,
            _ => Some(elevation::Operation::Sync {
                service: SERVICE_NAME.into(),
            }),
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    let outcome = if let Some(operation) = operation {
        let result = elevation::request(ctx, operation).await?;
        result.as_str().unwrap_or("updated").to_string()
    } else {
        "ok".into()
    };
    *guard = Some(outcome.clone());
    Ok(outcome)
}

pub fn migrate(
    data_dir: &Path,
    old_name: &str,
    user_sid: &str,
    helper_exe: &[u8],
) -> Result<(), String> {
    if legacy_service_name(data_dir)?.as_deref() != Some(old_name)
        || scm::query_service_status(SERVICE_NAME)?.state != "not_installed"
    {
        return Err("服务安装状态已变化，请重新打开面板后重试迁移".into());
    }
    let previous = runtime::Snapshot::read(old_name)?;
    let plan = previous.plan_refresh_config()?;
    let old_status = scm::query_service_status(old_name)?;
    let was_daemon_running = matches!(old_status.state.as_str(), "running" | "starting");
    let was_core_running = if old_status.state == "running" {
        match daemon_status(old_name) {
            Some(live) => matches!(
                live.core_state,
                CoreLifecycleState::Running | CoreLifecycleState::Starting
            ),
            None => true,
        }
    } else {
        old_status.state == "starting"
    };
    let autostart = params::read_autostart_config(old_name).unwrap_or_else(|| AutostartConfig {
        enabled: scm::startup_task_exists(old_name),
        delay_seconds: DEFAULT_AUTOSTART_DELAY_SECONDS,
    });
    scm::stop_service(old_name)?;
    let mut created = false;
    let mut applied = None;
    let install = (|| {
        let tx = plan.apply(None)?;
        let snapshot = tx.snapshot().clone();
        applied = Some(tx);
        let deployed = helper::deploy_helper(helper_exe)?;
        let bin = elevation::quote_arg(&deployed.to_string_lossy());
        scm::install_service(SERVICE_NAME, &bin, SERVICE_NAME)?;
        created = true;
        snapshot.publish(SERVICE_NAME)?;
        params::write_panel_sid(SERVICE_NAME, user_sid)?;
        params::write_autostart_config(SERVICE_NAME, autostart.enabled, autostart.delay_seconds)?;
        params::write_skip_initial_autostart(SERVICE_NAME, true)?;
        scm::start_service(SERVICE_NAME)?;
        let _ = wait_daemon_ready(SERVICE_NAME)?;
        if was_core_running {
            start_core_via_daemon(SERVICE_NAME)?;
        }
        Ok::<_, String>(())
    })();
    if let Err(error) = install {
        let mut errors = vec![error];
        let mut safe_to_restore = true;
        if created {
            if let Err(e) = scm::uninstall_service(SERVICE_NAME) {
                safe_to_restore = false;
                errors.push(format!("撤销新服务失败: {e}"));
            }
        }
        if let Some(tx) = applied.take() {
            if let Err(e) = tx.rollback() {
                errors.push(format!("恢复服务运行文件失败: {e}"));
            }
        }
        if was_daemon_running && safe_to_restore {
            if let Err(e) = scm::start_service(old_name) {
                errors.push(format!("恢复旧服务失败: {e}"));
            }
        }
        return Err(errors.join("; "));
    }
    if let Some(tx) = applied {
        tx.commit();
    }
    // The old host and task stay available until the replacement has started.
    // A cleanup failure must not stop the successfully migrated service.
    scm::uninstall_service(old_name).map_err(|e| format!("新服务已就绪，清理旧服务失败: {e}"))?;
    scm::delete_startup_task(old_name)
        .map_err(|e| format!("服务已迁移，清理旧自启任务失败: {e}"))?;
    cleanup_legacy_files(data_dir)?;
    Ok(())
}

pub fn configure(
    service: &str,
    plan: &runtime::SnapshotPlan,
    user_sid: &str,
    start_core: bool,
    autostart_override: Option<AutostartConfig>,
    helper_exe: &[u8],
) -> Result<(), String> {
    let status = scm::query_service_status(service)?;
    let installed = status.state != "not_installed";
    let previous = installed
        .then(|| runtime::Snapshot::read(service).ok())
        .flatten();
    let previous_image = helper::service_image_path(service);
    let was_daemon_running = matches!(status.state.as_str(), "running" | "starting");
    let was_core_running = if status.state == "running" {
        match daemon_status(service) {
            Some(live) => matches!(
                live.core_state,
                CoreLifecycleState::Running | CoreLifecycleState::Starting
            ),
            None => true,
        }
    } else {
        status.state == "starting"
    };
    let autostart = autostart_override.unwrap_or_else(|| {
        params::read_autostart_config(service).unwrap_or_else(|| AutostartConfig {
            enabled: if installed {
                scm::startup_task_exists(service)
            } else {
                true
            },
            delay_seconds: DEFAULT_AUTOSTART_DELAY_SECONDS,
        })
    });
    if was_daemon_running || status.state == "stopping" {
        scm::stop_service(service)?;
    }
    let mut created = false;
    let mut applied = None;
    let result = (|| {
        let tx = plan.apply(previous.as_ref())?;
        let snapshot = tx.snapshot().clone();
        applied = Some(tx);
        let deployed = helper::deploy_helper(helper_exe)?;
        let image = elevation::quote_arg(&deployed.to_string_lossy());
        if installed {
            scm::update_service_bin_path(service, &image)?;
        } else {
            scm::install_service(service, &image, service)?;
            created = true;
        }
        snapshot.publish(service)?;
        params::write_panel_sid(service, user_sid)?;
        params::write_autostart_config(service, autostart.enabled, autostart.delay_seconds)?;
        params::write_skip_initial_autostart(service, true)?;
        scm::delete_startup_task(service)?;
        scm::start_service(service)?;
        let daemon_pid = wait_daemon_ready(service)?;
        if start_core || was_core_running {
            block_on_control(control::start_core(service, daemon_pid))?;
        }
        Ok::<_, String>(())
    })();
    if let Err(error) = result {
        let mut errors = vec![error];
        if let Some(previous) = &previous {
            let rollback = (|| {
                scm::stop_service(service)?;
                if let Some(tx) = applied.take() {
                    tx.rollback()?;
                }
                previous.publish(service)?;
                if let Some(image) = &previous_image {
                    scm::update_service_bin_path(service, image)?;
                }
                if was_daemon_running {
                    scm::start_service(service)?;
                }
                Ok::<_, String>(())
            })();
            if let Err(error) = rollback {
                errors.push(format!("恢复旧服务失败: {error}"));
            }
        } else {
            if created {
                if let Err(error) = scm::uninstall_service(service) {
                    errors.push(format!("撤销服务安装失败: {error}"));
                }
            }
            if let Some(tx) = applied.take() {
                if let Err(error) = tx.rollback() {
                    errors.push(format!("恢复服务运行文件失败: {error}"));
                }
            }
        }
        return Err(errors.join("; "));
    }
    if let Some(tx) = applied {
        tx.commit();
    }
    Ok(())
}

pub fn start_with_snapshot(
    data_dir: &Path,
    service: &str,
    user_sid: &str,
    restart: bool,
    helper_exe: &[u8],
) -> Result<(), String> {
    let service = if service != SERVICE_NAME {
        migrate(data_dir, service, user_sid, helper_exe)?;
        SERVICE_NAME
    } else {
        service
    };
    if helper::sync_needed(service)? == helper::SyncNeed::UpToDate {
        if let Some(live) = daemon_status(service) {
            if !restart && live.core_state == CoreLifecycleState::Running {
                return Ok(());
            }
            return if restart {
                restart_core_via_daemon(service)
            } else {
                start_core_via_daemon(service)
            };
        }
    }
    let current = runtime::Snapshot::read(service)?;
    let plan = current.plan_refresh_config()?;
    configure(service, &plan, user_sid, true, None, helper_exe)
}

pub fn cleanup_legacy_files(data_dir: &Path) -> Result<(), String> {
    if legacy_service_name(data_dir)?.is_some() {
        return Ok(());
    }
    for name in [
        "singboard-service.exe",
        "singboard-service.version",
        "singboard.service",
        "singboard.service.version",
    ] {
        match std::fs::remove_file(data_dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("清理旧服务组件失败: {e}")),
        }
    }
    Ok(())
}
