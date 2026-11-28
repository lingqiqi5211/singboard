use singboard_core::config::{self, DetectedRuntimeFiles, RunningConfigCopy};

use crate::core_ctx::core_ctx;

#[tauri::command]
pub async fn detect_runtime_files(
    base_dir: Option<String>,
) -> Result<DetectedRuntimeFiles, String> {
    config::detect_runtime_files(base_dir).await
}

#[tauri::command]
pub async fn read_config(path: String) -> Result<String, String> {
    config::read_config(path).await
}

#[tauri::command]
pub async fn write_config(path: String, content: String) -> Result<(), String> {
    config::write_config(path, content).await
}

#[tauri::command]
pub async fn replace_config(path: String, content: String) -> Result<bool, String> {
    config::replace_config(path, content).await
}

#[tauri::command]
pub async fn restore_config_backup(path: String) -> Result<(), String> {
    config::restore_config_backup(path).await
}

#[tauri::command]
pub async fn has_config_backup(path: String) -> bool {
    config::has_config_backup(path).await
}

#[tauri::command]
pub async fn delete_file(path: String) -> Result<(), String> {
    config::delete_file(path).await
}

#[tauri::command]
pub async fn validate_config(
    singbox_path: String,
    config_path: String,
    working_dir: Option<String>,
) -> Result<String, String> {
    config::validate_config(singbox_path, config_path, working_dir).await
}

#[tauri::command]
pub async fn validate_config_content(
    singbox_path: String,
    config_path: String,
    content: String,
    working_dir: Option<String>,
) -> Result<String, String> {
    config::validate_config_content(singbox_path, config_path, content, working_dir).await
}

#[tauri::command]
pub async fn get_remote_config_dir(app: tauri::AppHandle) -> Result<String, String> {
    config::get_remote_config_dir(&core_ctx(&app)?.data_dir).await
}

#[tauri::command]
pub async fn get_remote_config_path(
    app: tauri::AppHandle,
    profile_id: String,
) -> Result<String, String> {
    config::get_remote_config_path(&core_ctx(&app)?.data_dir, profile_id).await
}

#[tauri::command]
pub async fn get_running_config_path(app: tauri::AppHandle) -> Result<String, String> {
    config::get_running_config_path(&core_ctx(&app)?.data_dir).await
}

#[tauri::command]
pub async fn copy_to_running_config(
    app: tauri::AppHandle,
    source_path: String,
) -> Result<RunningConfigCopy, String> {
    config::copy_to_running_config(&core_ctx(&app)?.data_dir, source_path).await
}
