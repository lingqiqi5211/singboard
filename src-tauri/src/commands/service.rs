use singboard_core::service::{self, ServiceStatus};

use crate::core_ctx::core_ctx;

#[tauri::command]
pub async fn service_status(app: tauri::AppHandle) -> Result<ServiceStatus, String> {
    service::status(&*core_ctx(&app)?).await
}

#[tauri::command]
pub async fn service_start(app: tauri::AppHandle) -> Result<(), String> {
    service::start(&*core_ctx(&app)?).await
}

#[tauri::command]
pub async fn service_stop(app: tauri::AppHandle) -> Result<(), String> {
    service::stop(&*core_ctx(&app)?).await
}

#[tauri::command]
pub async fn service_restart(app: tauri::AppHandle) -> Result<(), String> {
    service::restart(&*core_ctx(&app)?).await
}

#[tauri::command]
pub async fn service_install(
    app: tauri::AppHandle,
    singbox_path: String,
    config_path: String,
    working_dir: String,
    startup_delay_seconds: u32,
) -> Result<(), String> {
    service::install(
        &*core_ctx(&app)?,
        &singbox_path,
        &config_path,
        &working_dir,
        startup_delay_seconds,
    )
    .await
}

#[tauri::command]
pub async fn service_uninstall(app: tauri::AppHandle) -> Result<(), String> {
    service::uninstall(&*core_ctx(&app)?).await
}

#[tauri::command]
pub async fn service_component_sync(app: tauri::AppHandle) -> Result<String, String> {
    service::component_sync(&*core_ctx(&app)?).await
}

#[tauri::command]
pub async fn service_startup_task_exists(app: tauri::AppHandle) -> bool {
    let Ok(ctx) = core_ctx(&app) else {
        return false;
    };
    service::startup_task_exists(&ctx).await
}

#[tauri::command]
pub async fn service_create_startup_task(
    app: tauri::AppHandle,
    startup_delay_seconds: u32,
) -> Result<(), String> {
    service::create_startup_task(&*core_ctx(&app)?, startup_delay_seconds).await
}

#[tauri::command]
pub async fn service_delete_startup_task(app: tauri::AppHandle) -> Result<(), String> {
    service::delete_startup_task(&*core_ctx(&app)?).await
}

#[tauri::command]
pub async fn service_error_log(app: tauri::AppHandle) -> Result<String, String> {
    service::error_log(&*core_ctx(&app)?).await
}
