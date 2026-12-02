//! Tauri-free singboard business logic.
//!
//! Shared by the Tauri panel (`singboard`, Windows + Android) and the gpui
//! Windows panel (`singboard-desktop`). Everything that used to take a Tauri
//! `AppHandle` now takes a [`CoreContext`] instead.
//!
//! Compile-time configuration: `SINGBOARD_PANEL_UPDATE_REPO` (see
//! [`self_update::default_panel_repo`]) is read with `option_env!` while this
//! crate compiles; CI exports it for the whole cargo build.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;

pub mod binary;
pub mod config;
pub mod network;
pub mod root;
pub mod ruleset;
pub mod srs;
pub mod update;

#[cfg(any(windows, target_os = "macos"))]
pub mod autolaunch;
#[cfg(windows)]
pub mod launch;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(any(windows, target_os = "macos"))]
pub mod self_update;
#[cfg(windows)]
pub mod service;
#[cfg(windows)]
pub mod system;

/// Progress channels shown by the panels. The names are the event names the
/// Vue frontend listens on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressEvent {
    Core,
    Panel,
}

impl ProgressEvent {
    pub const fn name(self) -> &'static str {
        match self {
            ProgressEvent::Core => "core-update-progress",
            ProgressEvent::Panel => "panel-update-progress",
        }
    }
}

/// Event payload (`{phase, downloaded, total}`) used by the Tauri panel.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub phase: &'static str,
    pub downloaded: u64,
    pub total: u64,
}

/// Receives download / install progress. Phases: `download`, `extract`,
/// `verify`, `replace`, `restart`.
pub trait ProgressSink: Send + Sync {
    fn emit(&self, event: ProgressEvent, phase: &'static str, downloaded: u64, total: u64);
}

/// Discards all progress.
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn emit(&self, _: ProgressEvent, _: &'static str, _: u64, _: u64) {}
}

/// Everything core needs from the hosting app.
pub struct CoreContext {
    /// Per-user data directory; must equal Tauri's `app_data_dir`
    /// (`%APPDATA%\singboard` on Windows), see [`CoreContext::default_data_dir`].
    pub data_dir: PathBuf,
    /// Version of the running panel, compared with the latest release.
    pub panel_version: String,
    /// `owner/repo` hosting panel releases, see [`self_update::default_panel_repo`].
    pub panel_repo: String,
    /// The release `singboard-service` helper embedded by the app crate. The
    /// elevated child receives it through [`launch::dispatch`]; it is kept
    /// here so an app builds its context and CLI dispatch from one value.
    pub helper_exe: &'static [u8],
    pub progress: Arc<dyn ProgressSink>,
}

impl CoreContext {
    /// `%APPDATA%\singboard` (Roaming AppData + the Tauri identifier), the
    /// same directory Tauri resolves as `app_data_dir`.
    #[cfg(windows)]
    pub fn default_data_dir() -> Result<PathBuf, String> {
        use windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData;
        service::protected::known_folder(&FOLDERID_RoamingAppData)
            .map(|dir| dir.join(APP_IDENTIFIER))
            .map_err(|result| format!("Failed to get app data dir: {result}"))
    }

    #[cfg(target_os = "macos")]
    pub fn default_data_dir() -> Result<PathBuf, String> {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .ok_or_else(|| "Failed to get HOME directory".to_string())?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join(APP_IDENTIFIER))
    }
}

/// Tauri `identifier`, also the per-user data directory name.
pub const APP_IDENTIFIER: &str = "singboard";
