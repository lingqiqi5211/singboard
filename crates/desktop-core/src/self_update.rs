#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::time::Duration;

use serde::Serialize;

#[cfg(windows)]
use crate::update::platform::retry_io;
#[cfg(windows)]
use crate::update::digest_hash;
use crate::update::{
    GhAsset, GhRelease, UPDATE_LOCK, core_asset_hash, download_asset_from, emit_progress,
    github_get_with_token, is_newer, panel_download_urls, verify_digest,
};
use crate::{CoreContext, ProgressEvent};

const DEFAULT_PANEL_REPO: &str = "lingqiqi5211/singboard";
/// Windows panel release asset name.
#[cfg(windows)]
pub const PANEL_ASSET: &str = "singboard.exe";
#[cfg(target_os = "macos")]
pub const PANEL_ASSET: &str = "singboard-macos-arm64.dmg";
const PROGRESS_EVENT: ProgressEvent = ProgressEvent::Panel;
pub const APPLY_UPDATE_FLAG: &str = "--apply-update";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// `owner/repo` hosting panel releases. `SINGBOARD_PANEL_UPDATE_REPO` is read
/// when this crate compiles (CI exports it for the whole cargo build).
pub fn default_panel_repo() -> &'static str {
    option_env!("SINGBOARD_PANEL_UPDATE_REPO").unwrap_or(DEFAULT_PANEL_REPO)
}

fn valid_remote_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '?' | '#' | ' '))
}

fn name_tokens(stem: &str) -> Vec<&str> {
    stem.split(['-', '_', '.'])
        .filter(|s| !s.is_empty())
        .collect()
}

/// Ranks a release asset as this platform's panel exe (lower is preferred).
/// Exact names come first: our `singboard.exe`, then upstream-style
/// `singboard-windows-x64.exe`; other `singboard*.exe` names are matched by
/// their architecture tokens. Service / updater / installer exes never match.
#[cfg(target_os = "macos")]
fn panel_asset_rank(name: &str, arch: &str) -> Option<u8> {
    if !valid_remote_name(name) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let exact: &[&str] = match arch {
        "aarch64" => &[
            "singboard-macos-arm64.dmg",
            "singboard-macos-arm64.zip",
            "singboard-darwin-arm64.dmg",
            "singboard-darwin-arm64.zip",
        ],
        "x86_64" => &[
            "singboard-macos-x64.dmg",
            "singboard-macos-amd64.dmg",
            "singboard-macos-x64.zip",
            "singboard-darwin-amd64.dmg",
        ],
        _ => return None,
    };
    if let Some(rank) = exact.iter().position(|n| lower == *n) {
        return Some(rank as u8);
    }
    let (stem, ext_rank) = if let Some(s) = lower.strip_suffix(".dmg") {
        (s, 0u8)
    } else if let Some(s) = lower.strip_suffix(".zip") {
        (s, 1u8)
    } else {
        return None;
    };
    if !stem.starts_with("singboard") {
        return None;
    }
    let tokens = name_tokens(stem);
    if tokens
        .iter()
        .any(|t| matches!(*t, "service" | "updater" | "setup" | "installer"))
    {
        return None;
    }
    let has = |names: &[&str]| tokens.iter().any(|t| names.contains(t));
    if !has(&["macos", "darwin", "osx"]) {
        return None;
    }
    match arch {
        "aarch64" if has(&["arm64", "aarch64"]) => Some(10 + ext_rank),
        "x86_64" if stem.contains("x86_64") || has(&["x64", "amd64"]) => Some(10 + ext_rank),
        _ if has(&["universal"]) => Some(15 + ext_rank),
        _ => None,
    }
}

#[cfg(windows)]
fn panel_asset_rank(name: &str, arch: &str) -> Option<u8> {
    if !valid_remote_name(name) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let exact: &[&str] = match arch {
        "x86_64" => &[
            PANEL_ASSET,
            "singboard-windows-x64.exe",
            "singboard-windows-amd64.exe",
            "singboard-native-windows-x64.exe",
        ],
        "aarch64" => &[
            "singboard-windows-arm64.exe",
            "singboard-native-windows-arm64.exe",
        ],
        _ => return None,
    };
    if let Some(rank) = exact.iter().position(|n| lower == *n) {
        return Some(rank as u8);
    }
    let stem = lower.strip_suffix(".exe")?;
    if !stem.starts_with("singboard") {
        return None;
    }
    let tokens = name_tokens(stem);
    if tokens
        .iter()
        .any(|t| matches!(*t, "service" | "updater" | "setup" | "installer"))
    {
        return None;
    }
    let has = |names: &[&str]| tokens.iter().any(|t| names.contains(t));
    match arch {
        "x86_64" => {
            if stem.contains("x86_64") || has(&["x64", "amd64"]) {
                Some(10)
            } else if !has(&[
                "arm64", "aarch64", "arm", "armv7", "386", "x86", "i686", "ia32",
            ]) {
                Some(11)
            } else {
                None
            }
        }
        // Before arm64 builds existed the plain exe was the only Windows asset.
        _ if has(&["arm64", "aarch64"]) => Some(10),
        _ if lower == PANEL_ASSET => Some(11),
        _ => None,
    }
}

fn pick_panel_asset<'a>(assets: &'a [GhAsset], arch: &str) -> Option<&'a GhAsset> {
    assets
        .iter()
        .filter_map(|asset| panel_asset_rank(&asset.name, arch).map(|rank| (rank, asset)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, asset)| asset)
}

fn validate_panel_asset_url(panel_repo: &str, asset_url: &str) -> Result<(), String> {
    let name = asset_url.rsplit('/').next().unwrap_or_default();
    if panel_asset_rank(name, std::env::consts::ARCH).is_none() {
        return Err("面板下载地址不属于受信任的发布源".into());
    }
    crate::update::validate_panel_asset_url(asset_url, panel_repo, name)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    /// Same version, but the local exe does not match the release asset hash.
    pub out_of_sync: bool,
    pub published_at: String,
    pub asset_url: String,
    pub asset_api_url: String,
    pub asset_size: u64,
    pub asset_digest: String,
}

fn staging_dir() -> PathBuf {
    std::env::temp_dir().join("singboard-panel")
}

#[cfg(windows)]
fn local_out_of_sync(asset_digest: &str) -> bool {
    let Some(expected) = digest_hash(asset_digest) else {
        return false;
    };
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    match crate::service::helper::sha256_file(&exe) {
        Ok(actual) => !actual.eq_ignore_ascii_case(expected),
        Err(_) => false,
    }
}

#[cfg(target_os = "macos")]
fn local_out_of_sync(_asset_digest: &str) -> bool {
    false
}

async fn latest_panel_release(
    panel_repo: &str,
    github_token: Option<&str>,
) -> Result<GhRelease, String> {
    let url = format!("https://api.github.com/repos/{}/releases/latest", panel_repo);
    github_get_with_token(&url, github_token)
        .await?
        .json()
        .await
        .map_err(|e| format!("解析 GitHub API 响应失败: {}", e))
}

fn panel_asset(release: &GhRelease) -> Result<&GhAsset, String> {
    pick_panel_asset(&release.assets, std::env::consts::ARCH)
        .ok_or_else(|| format!("{} 尚未发布适用于当前系统的面板安装包", release.tag_name))
}

/// Compares the latest `panel_repo` release with `current_version`; when they
/// match, also checks the running exe against the release asset hash.
pub async fn check_panel_update(
    panel_repo: &str,
    current_version: &str,
    github_token: Option<&str>,
) -> Result<PanelUpdateInfo, String> {
    let release = latest_panel_release(panel_repo, github_token).await?;
    let asset = panel_asset(&release)?;

    let current_version = current_version.to_string();
    let latest_version = release.tag_name.trim_start_matches(['v', 'V']).to_string();
    let asset_digest = asset.digest.clone().unwrap_or_default();
    let has_update = is_newer(&latest_version, &current_version);

    let out_of_sync = if has_update {
        false
    } else {
        let digest = asset_digest.clone();
        tokio::task::spawn_blocking(move || local_out_of_sync(&digest))
            .await
            .unwrap_or(false)
    };

    Ok(PanelUpdateInfo {
        has_update,
        out_of_sync,
        current_version,
        latest_version,
        published_at: release.published_at.clone().unwrap_or_default(),
        asset_url: asset.browser_download_url.clone(),
        asset_api_url: asset.url.clone(),
        asset_size: asset.size,
        asset_digest,
    })
}

/// Downloads and verifies the release, then starts a detached copy of the
/// running exe with `--apply-update`. On `Ok` the caller must exit at once so
/// the coordinator can replace the exe.
pub async fn perform_panel_update(
    ctx: &CoreContext,
    asset_url: String,
    asset_api_url: Option<String>,
    asset_size: u64,
    asset_digest: String,
    mirror: Option<String>,
    github_token: Option<String>,
) -> Result<(), String> {
    let panel_repo = ctx.panel_repo.as_str();
    validate_panel_asset_url(panel_repo, &asset_url)?;
    core_asset_hash(&asset_digest)?;
    let _guard = UPDATE_LOCK
        .try_lock()
        .map_err(|_| "更新正在进行中".to_string())?;

    let release = latest_panel_release(panel_repo, github_token.as_deref()).await?;
    let trusted_asset = panel_asset(&release)?;
    crate::update::validate_panel_update_asset(
        panel_repo,
        trusted_asset,
        &asset_url,
        asset_api_url.as_deref(),
        asset_size,
        &asset_digest,
    )?;

    #[cfg(target_os = "macos")]
    {
        return perform_macos_panel_update(
            ctx,
            panel_repo,
            trusted_asset,
            &asset_url,
            &asset_digest,
            mirror,
            github_token,
        )
        .await;
    }

    #[cfg(windows)]
    {
        let target = std::env::current_exe().map_err(|e| format!("获取面板路径失败: {}", e))?;

    let staging = staging_dir();
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("创建临时目录失败: {}", e))?;
    let cleanup = |msg: String| {
        let _ = std::fs::remove_dir_all(&staging);
        msg
    };

    let staged_exe = staging.join(PANEL_ASSET);
    let token = github_token.as_deref();
    let urls = panel_download_urls(
        &mirror,
        panel_repo,
        &asset_url,
        Some(&trusted_asset.url),
        crate::update::github_token(token).is_some(),
    );
    download_asset_from(&*ctx.progress, PROGRESS_EVENT, &urls, token, asset_size, &staged_exe)
        .await
        .map_err(cleanup)?;

    emit_progress(&*ctx.progress, PROGRESS_EVENT, "verify", 0, 0);
    {
        let staged_exe = staged_exe.clone();
        tokio::task::spawn_blocking(move || verify_digest(&staged_exe, &asset_digest, &mirror))
            .await
            .map_err(|e| format!("任务执行失败: {}", e))
            .and_then(|r| r)
            .map_err(cleanup)?;
    }

    emit_progress(&*ctx.progress, PROGRESS_EVENT, "replace", 0, 0);
    // Run our known coordinator, not code from the downloaded release. It stays
    // at the caller's privilege level and relaunches the GUI after any elevated copy.
    let coordinator = staging.join("singboard-updater.exe");
    std::fs::copy(&target, &coordinator).map_err(|e| cleanup(e.to_string()))?;
    // GNU builds use a dynamic WebView2 loader; official MSVC builds embed it.
    if let Some(parent) = target.parent() {
        let loader = parent.join("WebView2Loader.dll");
        if loader.is_file() {
            std::fs::copy(loader, staging.join("WebView2Loader.dll"))
                .map_err(|e| cleanup(e.to_string()))?;
        }
    }
    let data_dir = &ctx.data_dir;
    std::process::Command::new(&coordinator)
        .arg(APPLY_UPDATE_FLAG)
        .arg(&target)
        .arg(std::process::id().to_string())
        .arg(&staged_exe)
        .arg(data_dir)
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()
        .map_err(|e| cleanup(format!("启动更新程序失败: {}", e)))?;

        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
async fn perform_macos_panel_update(
    ctx: &CoreContext,
    panel_repo: &str,
    trusted_asset: &GhAsset,
    asset_url: &str,
    asset_digest: &str,
    mirror: Option<String>,
    github_token: Option<String>,
) -> Result<(), String> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "获取用户主目录失败".to_string())?;
    let downloads = PathBuf::from(home).join("Downloads");
    std::fs::create_dir_all(&downloads).map_err(|e| format!("创建下载目录失败: {e}"))?;
    let file_name = if valid_remote_name(&trusted_asset.name) {
        trusted_asset.name.as_str()
    } else {
        PANEL_ASSET
    };
    let staged = staging_dir();
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir_all(&staged).map_err(|e| format!("创建临时目录失败: {e}"))?;
    let cleanup = |msg: String| {
        let _ = std::fs::remove_dir_all(&staged);
        msg
    };

    let staged_pkg = staged.join(file_name);
    let token = github_token.as_deref();
    let urls = panel_download_urls(
        &mirror,
        panel_repo,
        asset_url,
        Some(&trusted_asset.url),
        crate::update::github_token(token).is_some(),
    );
    download_asset_from(
        &*ctx.progress,
        PROGRESS_EVENT,
        &urls,
        token,
        trusted_asset.size,
        &staged_pkg,
    )
    .await
    .map_err(cleanup)?;

    emit_progress(&*ctx.progress, PROGRESS_EVENT, "verify", 0, 0);
    {
        let staged_pkg = staged_pkg.clone();
        let digest = asset_digest.to_string();
        tokio::task::spawn_blocking(move || verify_digest(&staged_pkg, &digest, &mirror))
            .await
            .map_err(|e| format!("任务执行失败: {}", e))
            .and_then(|r| r)
            .map_err(cleanup)?;
    }

    let dest = downloads.join(file_name);
    if std::fs::rename(&staged_pkg, &dest).is_err() {
        std::fs::copy(&staged_pkg, &dest)
            .map_err(|e| cleanup(format!("保存安装包失败: {e}")))?;
        let _ = std::fs::remove_file(&staged_pkg);
    }
    let _ = std::fs::remove_dir_all(&staged);

    std::process::Command::new("open")
        .arg(&dest)
        .spawn()
        .map_err(|e| format!("安装包已保存至 {}，但打开失败: {e}", dest.display()))?;
    Ok(())
}

#[cfg(windows)]
fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    const SYNCHRONIZE: u32 = 0x0010_0000;

    unsafe {
        let handle = OpenProcess(SYNCHRONIZE | PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return;
        }
        if WaitForSingleObject(handle, timeout.as_millis() as u32) == WAIT_TIMEOUT {
            TerminateProcess(handle, 0);
            WaitForSingleObject(handle, 5_000);
        }
        CloseHandle(handle);
    }
}

#[cfg(windows)]
pub fn run_apply_update(
    target: &Path,
    pid: u32,
    source: &Path,
    data_dir: &Path,
) -> Result<(), String> {
    wait_for_pid_exit(pid, Duration::from_secs(10));
    let result = overwrite_with_backup(source, target);
    match result {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {}
        Err(e) => {
            let message = format!("覆盖面板失败: {e}");
            let _ = std::fs::create_dir_all(data_dir);
            let _ = std::fs::write(data_dir.join("panel-update-error.txt"), &message);
            return Err(message);
        }
    }
    // Retry protected-directory replacement with a single elevated child. The
    // coordinator remains unelevated, including when the user cancels UAC.
    let hash = crate::service::helper::sha256_file(source)?;
    let sid = singboard_service::ipc::current_user_sid().map_err(|e| e.to_string())?;
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(crate::service::elevation::request_with_context(
            crate::service::elevation::Operation::ReplacePanel {
                source: source.to_path_buf(),
                target: target.to_path_buf(),
                hash,
                expected: crate::service::helper::sha256_file(target)?,
            },
            data_dir.to_path_buf(),
            sid,
            None,
        ))
        .map(|_| ());
    if let Err(error) = &result {
        let _ = std::fs::create_dir_all(data_dir);
        let _ = std::fs::write(data_dir.join("panel-update-error.txt"), error);
    }
    result
}

#[cfg(windows)]
fn overwrite_with_backup(source: &Path, target: &Path) -> std::io::Result<()> {
    let bytes = std::fs::read(source)?;
    overwrite_bytes_with_backup(&bytes, target)
}

#[cfg(windows)]
pub fn overwrite_bytes_with_backup(bytes: &[u8], target: &Path) -> std::io::Result<()> {
    let bak_path = target.with_extension("exe.bak");
    let had_backup = target.is_file();
    if had_backup {
        std::fs::copy(target, &bak_path)?;
    }

    match retry_io(5, || std::fs::write(target, bytes)) {
        Ok(()) => {
            if had_backup {
                let _ = std::fs::remove_file(&bak_path);
            }
            Ok(())
        }
        Err(e) => {
            if had_backup {
                if let Err(rollback) = retry_io(5, || std::fs::copy(&bak_path, target).map(|_| ()))
                {
                    return Err(std::io::Error::new(
                        e.kind(),
                        format!(
                            "覆盖失败: {e}; 恢复失败: {rollback}; 备份保留在 {}",
                            bak_path.display()
                        ),
                    ));
                }
                let _ = std::fs::remove_file(&bak_path);
            }
            Err(e)
        }
    }
}

/// Error left by a failed `--apply-update` coordinator, removed once read.
pub fn take_panel_update_error(data_dir: &Path) -> Option<String> {
    let path = data_dir.join("panel-update-error.txt");
    let error = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(path);
    Some(error)
}

#[cfg(windows)]
pub fn launch_panel(target: &Path) -> Result<(), String> {
    if singboard_service::ipc::is_elevated().map_err(|e| e.to_string())? {
        return launch_panel_from_desktop(target);
    }
    let mut cmd = std::process::Command::new(target);
    if let Some(dir) = target.parent() {
        cmd.current_dir(dir);
    }
    cmd.creation_flags(DETACHED_PROCESS)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("启动面板失败: {}", e))
}

// Also handles an upgrade launched by an older, always-elevated panel.
#[cfg(windows)]
fn launch_panel_from_desktop(target: &Path) -> Result<(), String> {
    use singboard_service::ipc::wide;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::Threading::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
    unsafe {
        let shell = GetShellWindow();
        let mut shell_pid = 0;
        GetWindowThreadProcessId(shell, &mut shell_pid);
        if shell_pid == 0 {
            return Err("未找到普通权限桌面进程".into());
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, shell_pid);
        if process.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let process = OwnedHandle::from_raw_handle(process);
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(
            process.as_raw_handle(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut token,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut primary = std::ptr::null_mut();
        if DuplicateTokenEx(
            token.as_raw_handle(),
            TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let primary = OwnedHandle::from_raw_handle(primary);
        let application = wide(&target.to_string_lossy());
        let mut command = wide(&crate::service::elevation::quote_arg(
            &target.to_string_lossy(),
        ));
        let mut startup: STARTUPINFOW = std::mem::zeroed();
        startup.cb = std::mem::size_of_val(&startup) as u32;
        let mut result: PROCESS_INFORMATION = std::mem::zeroed();
        let mut environment = std::ptr::null_mut();
        if CreateEnvironmentBlock(&mut environment, primary.as_raw_handle(), 0) == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let launched = CreateProcessWithTokenW(
            primary.as_raw_handle(),
            0,
            application.as_ptr(),
            command.as_mut_ptr(),
            DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT,
            environment,
            std::ptr::null(),
            &startup,
            &mut result,
        );
        let error = std::io::Error::last_os_error();
        DestroyEnvironmentBlock(environment);
        if launched == 0 {
            return Err(format!("以桌面用户身份启动面板失败: {error}"));
        }
        drop(OwnedHandle::from_raw_handle(result.hThread));
        drop(OwnedHandle::from_raw_handle(result.hProcess));
        Ok(())
    }
}

pub fn cleanup_staging() {
    let staging = staging_dir();
    if staging.is_dir() {
        #[cfg(windows)]
        let _ = retry_io(3, || std::fs::remove_dir_all(&staging));
        #[cfg(not(windows))]
        let _ = std::fs::remove_dir_all(&staging);
    }
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let bak = exe.with_extension("exe.bak");
        if bak.is_file() {
            let _ = std::fs::remove_file(&bak);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_repo_has_owner_and_name() {
        let mut parts = default_panel_repo().split('/');
        assert!(parts.next().is_some_and(|part| !part.is_empty()));
        assert!(parts.next().is_some_and(|part| !part.is_empty()));
        assert!(parts.next().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn accepts_asset_from_configured_repo() {
        let url = format!(
            "https://github.com/{}/releases/download/v3.3.1/{}",
            default_panel_repo(),
            PANEL_ASSET
        );
        assert!(validate_panel_asset_url(default_panel_repo(), &url).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn accepts_upstream_style_panel_asset_name() {
        let url = format!(
            "https://github.com/{}/releases/download/v5.1.6/singboard-windows-x64.exe",
            default_panel_repo(),
        );
        if std::env::consts::ARCH == "x86_64" {
            assert!(validate_panel_asset_url(default_panel_repo(), &url).is_ok());
        }
        let service = url.replace("singboard-windows-x64.exe", "singboard-service.exe");
        assert!(validate_panel_asset_url(default_panel_repo(), &service).is_err());
    }

    fn assets(names: &[&str]) -> Vec<GhAsset> {
        names
            .iter()
            .map(|name| GhAsset {
                name: name.to_string(),
                url: String::new(),
                browser_download_url: String::new(),
                size: 1,
                digest: None,
            })
            .collect()
    }

    fn picked(names: &[&str], arch: &str) -> Option<String> {
        pick_panel_asset(&assets(names), arch).map(|asset| asset.name.clone())
    }

    #[cfg(windows)]
    #[test]
    fn panel_asset_matches_our_and_upstream_names() {
        let x64 = "x86_64";
        assert_eq!(picked(&["singboard.exe"], x64).as_deref(), Some("singboard.exe"));
        assert_eq!(
            picked(&["singboard-service.exe", "singboard-windows-x64.exe"], x64).as_deref(),
            Some("singboard-windows-x64.exe")
        );
        assert_eq!(
            picked(&["singboard-windows-x64.exe", "singboard.exe"], x64).as_deref(),
            Some("singboard.exe")
        );
        assert_eq!(
            picked(&["singboard-service.exe", "singboard-5.1.0-win-amd64.exe"], x64).as_deref(),
            Some("singboard-5.1.0-win-amd64.exe")
        );
        assert_eq!(
            picked(&["singboard-service.exe", "singboard-windows-arm64.exe"], x64),
            None
        );
        assert_eq!(picked(&["singboard setup.exe", "other.exe"], x64), None);

        let arm = "aarch64";
        assert_eq!(
            picked(&["singboard.exe", "singboard-windows-arm64.exe"], arm).as_deref(),
            Some("singboard-windows-arm64.exe")
        );
        assert_eq!(picked(&["singboard.exe"], arm).as_deref(), Some("singboard.exe"));
        assert_eq!(picked(&["singboard-windows-x64.exe"], arm), None);
    }

    #[test]
    fn rejects_asset_outside_configured_repo() {
        assert!(
            validate_panel_asset_url(
                default_panel_repo(),
                "https://github.com/untrusted/project/releases/download/v3.3.1/singboard.exe"
            )
            .is_err()
        );
        assert!(
            validate_panel_asset_url(
                default_panel_repo(),
                "http://github.com/lingqiqi5211/singboard/releases/download/v3.3.1/singboard.exe"
            )
            .is_err()
        );
    }

    fn temp_case(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("singboard-test-{}", name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn panel_asset_matches_macos_names() {
        let arm = "aarch64";
        assert_eq!(
            picked(&["singboard-macos-arm64.zip", "singboard-macos-arm64.dmg"], arm).as_deref(),
            Some("singboard-macos-arm64.dmg")
        );
        assert_eq!(
            picked(&["singboard-darwin-arm64.zip", "singboard-windows-arm64.exe"], arm).as_deref(),
            Some("singboard-darwin-arm64.zip")
        );
        assert_eq!(picked(&["singboard-macos-x64.dmg"], arm), None);
    }

    #[cfg(windows)]
    #[test]
    fn overwrite_replaces_target_and_leaves_no_backup() {
        let dir = temp_case("overwrite-ok");
        let source = dir.join("new.exe");
        let target = dir.join("panel.exe");
        std::fs::write(&source, b"new").unwrap();
        std::fs::write(&target, b"old").unwrap();

        overwrite_with_backup(&source, &target).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(!target.with_extension("exe.bak").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn overwrite_creates_target_when_missing() {
        let dir = temp_case("overwrite-fresh");
        let source = dir.join("new.exe");
        let target = dir.join("panel.exe");
        std::fs::write(&source, b"new").unwrap();

        overwrite_with_backup(&source, &target).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn failed_overwrite_restores_original() {
        let dir = temp_case("overwrite-fail");
        let source = dir.join("missing.exe");
        let target = dir.join("panel.exe");
        std::fs::write(&target, b"old").unwrap();

        assert!(overwrite_with_backup(&source, &target).is_err());

        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert!(!target.with_extension("exe.bak").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
