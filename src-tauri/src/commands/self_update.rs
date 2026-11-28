use singboard_core::self_update::{self, PanelUpdateInfo};

use crate::core_ctx::core_ctx;

#[tauri::command]
pub async fn check_panel_update(github_token: Option<String>) -> Result<PanelUpdateInfo, String> {
    self_update::check_panel_update(
        self_update::default_panel_repo(),
        env!("CARGO_PKG_VERSION"),
        github_token.as_deref(),
    )
    .await
}

#[tauri::command]
pub async fn perform_panel_update(
    app: tauri::AppHandle,
    asset_url: String,
    asset_api_url: Option<String>,
    asset_size: u64,
    asset_digest: String,
    mirror: Option<String>,
    github_token: Option<String>,
) -> Result<(), String> {
    self_update::perform_panel_update(
        &*core_ctx(&app)?,
        asset_url,
        asset_api_url,
        asset_size,
        asset_digest,
        mirror,
        github_token,
    )
    .await?;
    // The detached coordinator waits for this process before replacing the exe.
    app.exit(0);
    Ok(())
}

#[tauri::command]
pub fn take_panel_update_error(app: tauri::AppHandle) -> Option<String> {
    self_update::take_panel_update_error(&core_ctx(&app).ok()?.data_dir)
}
