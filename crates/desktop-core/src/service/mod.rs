pub mod component;
pub mod elevation;
pub mod helper;
pub mod protected;
pub mod runtime;
pub mod scm;
pub mod source_files;

pub use scm::ServiceStatus;
pub use singboard_service::SERVICE_NAME;

use std::path::PathBuf;

use crate::CoreContext;
use elevation::Operation;

/// Service registered for this panel (the current name, or a legacy one that
/// has not been migrated yet).
pub fn service_name(ctx: &CoreContext) -> Result<String, String> {
    component::current_service_name(&ctx.data_dir)
}

/// SCM state plus uptime from the service host while it is running.
pub async fn status(ctx: &CoreContext) -> Result<ServiceStatus, String> {
    let service_name = service_name(ctx)?;
    let name = service_name.clone();
    let mut status = tokio::task::spawn_blocking(move || scm::query_service_status(&name))
        .await
        .map_err(|e| e.to_string())??;
    if status.state == "running" {
        if let Some(pid) = status.pid {
            status.uptime_seconds = singboard_service::telemetry::query(&service_name, pid).await;
            // Do not attach the previous instance's time across a concurrent restart.
            let latest =
                tokio::task::spawn_blocking(move || scm::query_service_status(&service_name))
                    .await
                    .map_err(|e| e.to_string())??;
            if latest.pid != status.pid || latest.state != status.state {
                return Ok(latest);
            }
        }
    }
    Ok(status)
}

pub async fn start(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::Start { service })
        .await
        .map(|_| ())
}

pub async fn stop(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::Stop { service })
        .await
        .map(|_| ())
}

pub async fn restart(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::Restart { service })
        .await
        .map(|_| ())
}

/// Installs (or reconfigures) the service and its logon startup task.
/// An empty `working_dir` means the config file's directory.
pub async fn install(
    ctx: &CoreContext,
    singbox_path: &str,
    config_path: &str,
    working_dir: &str,
    startup_delay_seconds: u32,
) -> Result<(), String> {
    let core = std::fs::canonicalize(singbox_path).map_err(|e| format!("核心路径无效: {e}"))?;
    let config = PathBuf::from(config_path);
    let working_dir = if working_dir.trim().is_empty() {
        config.parent().ok_or("配置路径无效")?.to_path_buf()
    } else {
        std::fs::canonicalize(working_dir).map_err(|e| format!("工作目录无效: {e}"))?
    };
    elevation::request(
        ctx,
        Operation::Install {
            service: SERVICE_NAME.into(),
            core,
            config,
            working_dir,
            delay: startup_delay_seconds,
        },
    )
    .await
    .map(|_| ())
}

pub async fn uninstall(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::Uninstall { service })
        .await
        .map(|_| ())
}

/// One-time per process: migrates a legacy service or redeploys an outdated
/// helper. Returns `ok`, `updated` or `migrated`.
pub async fn component_sync(ctx: &CoreContext) -> Result<String, String> {
    component::sync(ctx).await
}

pub async fn startup_task_exists(ctx: &CoreContext) -> bool {
    let Ok(service) = service_name(ctx) else {
        return false;
    };
    tokio::task::spawn_blocking(move || scm::startup_task_exists(&service))
        .await
        .unwrap_or(false)
}

pub async fn create_startup_task(
    ctx: &CoreContext,
    startup_delay_seconds: u32,
) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(
        ctx,
        Operation::CreateTask {
            service,
            delay: startup_delay_seconds,
        },
    )
    .await
    .map(|_| ())
}

pub async fn delete_startup_task(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::DeleteTask { service })
        .await
        .map(|_| ())
}

pub async fn error_log(ctx: &CoreContext) -> Result<String, String> {
    let service = service_name(ctx)?;
    tokio::task::spawn_blocking(move || scm::read_service_error_log(&service))
        .await
        .map_err(|e| e.to_string())?
}
