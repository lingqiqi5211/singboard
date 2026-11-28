use singboard_core::update::{self, CoreAssetFormat, CoreUpdateInfo};

/// Android core download/extract/install (root shell), kept next to the
/// Android-only native bridge.
#[cfg(target_os = "android")]
#[path = "update/android.rs"]
pub mod platform;

#[cfg(windows)]
pub mod platform {
    use singboard_core::update::{self, CoreAssetFormat, CoreUpdateResult};

    use crate::core_ctx::core_ctx;

    /// 下载资产并解压，返回其中 sing-box.exe 的 SHA-256。
    /// 用于版本号相同时比对本地核心与上游资产是否一致（缓存未命中时调用）
    #[tauri::command]
    pub async fn probe_asset_core_hash(
        app: tauri::AppHandle,
        asset_url: String,
        asset_size: u64,
        asset_digest: String,
        asset_format: Option<CoreAssetFormat>,
        mirror: Option<String>,
    ) -> Result<String, String> {
        update::probe_asset_core_hash(
            &*core_ctx(&app)?,
            asset_url,
            asset_size,
            asset_digest,
            asset_format,
            mirror,
        )
        .await
    }

    #[tauri::command]
    pub async fn perform_core_update(
        app: tauri::AppHandle,
        asset_url: String,
        asset_size: u64,
        asset_digest: String,
        asset_format: Option<CoreAssetFormat>,
        mirror: Option<String>,
        singbox_path: String,
    ) -> Result<CoreUpdateResult, String> {
        update::perform_core_update(
            &*core_ctx(&app)?,
            asset_url,
            asset_size,
            asset_digest,
            asset_format,
            mirror,
            singbox_path,
        )
        .await
    }
}

#[tauri::command]
pub async fn check_core_update(
    repo: String,
    channel: String,
    github_token: Option<String>,
    asset_format: Option<CoreAssetFormat>,
) -> Result<CoreUpdateInfo, String> {
    update::check_core_update(repo, channel, github_token, asset_format).await
}

#[tauri::command]
pub fn open_release_page(app: tauri::AppHandle, url: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        update::check_release_page_url(&url)?;
        crate::native::open_url(&app, url)
    }
    #[cfg(windows)]
    {
        let _ = app;
        update::open_release_page(&url)
    }
}
