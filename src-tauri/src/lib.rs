pub mod commands;
#[cfg(windows)]
pub mod desktop;
#[cfg(target_os = "android")]
pub mod native;
pub use singboard_core::root;

/// Bridges `singboard-core` to Tauri: one shared [`CoreContext`] per app and
/// progress forwarded as the events the frontend already listens on.
pub mod core_ctx {
    #[cfg(windows)]
    use std::sync::{Arc, OnceLock};

    #[cfg(windows)]
    use singboard_core::CoreContext;
    use singboard_core::{ProgressEvent, ProgressSink, UpdateProgress};
    use tauri::Emitter;
    #[cfg(windows)]
    use tauri::Manager;

    /// Emits `core-update-progress` / `panel-update-progress` with the
    /// `{phase, downloaded, total}` payload.
    pub struct TauriProgress(pub tauri::AppHandle);

    impl ProgressSink for TauriProgress {
        fn emit(&self, event: ProgressEvent, phase: &'static str, downloaded: u64, total: u64) {
            let _ = self.0.emit(
                event.name(),
                UpdateProgress {
                    phase,
                    downloaded,
                    total,
                },
            );
        }
    }

    // The release helper is built before the panel by the Tauri build hooks.
    // Development embeds the same payload so opening a dev panel cannot replace
    // an installed release service with a debug build.
    #[cfg(windows)]
    pub const EMBEDDED_HELPER: &[u8] =
        include_bytes!(concat!(env!("OUT_DIR"), "/singboard.service"));

    #[cfg(windows)]
    static CTX: OnceLock<Arc<CoreContext>> = OnceLock::new();

    /// The app-wide context; `data_dir` is Tauri's `app_data_dir`.
    #[cfg(windows)]
    pub fn core_ctx(app: &tauri::AppHandle) -> Result<Arc<CoreContext>, String> {
        if let Some(ctx) = CTX.get() {
            return Ok(ctx.clone());
        }
        let data_dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("Failed to get app data dir: {}", e))?;
        let ctx = Arc::new(CoreContext {
            data_dir,
            panel_version: env!("CARGO_PKG_VERSION").to_string(),
            panel_repo: singboard_core::self_update::default_panel_repo().to_string(),
            helper_exe: EMBEDDED_HELPER,
            progress: Arc::new(TauriProgress(app.clone())),
        });
        Ok(CTX.get_or_init(|| ctx).clone())
    }
}

#[cfg(target_os = "android")]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    use commands::{app, binary, config, network, self_update, service, srs, update};

    tauri::Builder::default()
        .plugin(native::init())
        .invoke_handler(tauri::generate_handler![
            app::root_check,
            app::set_root_enabled,
            app::set_system_bars,
            app::system_insets,
            service::service_status,
            service::service_start,
            service::service_stop,
            service::service_restart,
            service::service_install,
            service::service_component_sync,
            service::service_error_log,
            service::service_boot_hook_exists,
            service::service_create_boot_hook,
            service::service_delete_boot_hook,
            config::validate_config,
            config::detect_runtime_files,
            binary::get_singbox_version,
            binary::get_file_hash,
            srs::srs_match_provider,
            srs::srs_list_provider,
            network::fetch_url,
            network::http_ping,
            network::dns_query,
            update::check_core_update,
            update::platform::probe_asset_core_hash,
            update::platform::perform_core_update,
            update::open_release_page,
            self_update::check_panel_update,
            self_update::perform_panel_update,
            self_update::cleanup_panel_update,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
