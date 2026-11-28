use singboard_core::srs::{self, RuleEntry};

#[tauri::command]
pub fn srs_match(path: String, query: String) -> Result<bool, String> {
    srs::srs_match(path, query)
}

#[tauri::command(async)]
pub fn srs_list_provider(
    working_dir: String,
    config_path: String,
    singbox_path: String,
    tag: String,
) -> Result<Vec<RuleEntry>, String> {
    srs::srs_list_provider(working_dir, config_path, singbox_path, tag)
}

#[tauri::command(async)]
pub fn srs_match_provider(
    working_dir: String,
    config_path: String,
    singbox_path: String,
    tag: String,
    query: String,
) -> Result<bool, String> {
    srs::srs_match_provider(working_dir, config_path, singbox_path, tag, query)
}
