use singboard_core::binary;

#[tauri::command]
pub async fn get_file_hash(path: String) -> Result<String, String> {
    binary::get_file_hash(path).await
}

#[tauri::command]
pub async fn get_singbox_version(singbox_path: String) -> Result<String, String> {
    binary::get_singbox_version(singbox_path).await
}
