use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{ProgressEvent, ProgressSink};

/// Windows core download/extract/swap. Android's counterpart stays in the Tauri crate.
#[cfg(windows)]
#[path = "update/windows.rs"]
pub mod platform;

#[cfg(windows)]
pub use platform::{perform_core_update, probe_asset_core_hash};

/// 防止并发执行更新
pub static UPDATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Core update progress channel (`core-update-progress`).
pub const CORE_PROGRESS_EVENT: ProgressEvent = ProgressEvent::Core;

/// 一致性校验阶段解压结果的清单，供随后的安装复用（同一资产不下载两次）
pub const STAGED_MANIFEST: &str = "staged.json";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CoreAssetFormat {
    #[default]
    Zip,
    Exe,
    #[serde(rename = "tar.gz")]
    TarGz,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CoreUpdateInfo {
    version: String,
    prerelease: bool,
    published_at: String,
    asset_name: String,
    asset_url: String,
    asset_size: u64,
    /// GitHub 资产的 SHA-256（形如 "sha256:..."），个别源可能缺失则为空串
    asset_digest: String,
    asset_format: CoreAssetFormat,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreUpdateResult {
    pub version: String,
    pub restarted: bool,
}

pub fn validate_panel_asset_url(
    asset_url: &str,
    panel_repo: &str,
    asset_name: &str,
) -> Result<(), String> {
    let url = reqwest::Url::parse(asset_url).map_err(|_| "面板下载地址无效".to_string())?;
    let (owner, repo) = panel_repo
        .split_once('/')
        .ok_or_else(|| "面板更新仓库配置无效".to_string())?;
    let segments: Vec<_> = url
        .path_segments()
        .ok_or_else(|| "面板下载地址无效".to_string())?
        .collect();
    let trusted = url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("github.com"))
        && url.query().is_none()
        && url.fragment().is_none()
        && segments.len() == 6
        && segments[0].eq_ignore_ascii_case(owner)
        && segments[1].eq_ignore_ascii_case(repo)
        && segments[2] == "releases"
        && segments[3] == "download"
        && !segments[4].is_empty()
        && segments[5].eq_ignore_ascii_case(asset_name);

    if trusted {
        Ok(())
    } else {
        Err("面板下载地址不属于受信任的发布源".into())
    }
}

pub fn validate_panel_update_asset(
    repo: &str,
    trusted_asset: &GhAsset,
    asset_url: &str,
    asset_api_url: Option<&str>,
    asset_size: u64,
    asset_digest: &str,
) -> Result<(), String> {
    validate_panel_asset_url(asset_url, repo, &trusted_asset.name)?;
    core_asset_hash(asset_digest)
        .map_err(|_| "该版本缺少有效的 SHA-256 校验信息，已中止面板更新".to_string())?;
    if trusted_asset.browser_download_url != asset_url
        || trusted_asset.size != asset_size
        || trusted_asset.digest.as_deref().unwrap_or_default() != asset_digest
        || asset_api_url.is_some_and(|url| url != trusted_asset.url)
    {
        return Err("最新发布已发生变化，请重新检查更新".into());
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagedCore {
    pub asset_url: String,
    pub asset_size: u64,
    pub asset_digest: String,
    #[serde(default)]
    pub asset_format: CoreAssetFormat,
}

#[derive(Deserialize)]
pub struct GhAsset {
    pub name: String,
    #[serde(default)]
    pub url: String,
    pub browser_download_url: String,
    pub size: u64,
    #[serde(default)]
    pub digest: Option<String>,
}

#[derive(Deserialize)]
pub struct GhRelease {
    pub tag_name: String,
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    pub assets: Vec<GhAsset>,
}

fn validate_repo(repo: &str) -> Result<(), String> {
    let parts: Vec<&str> = repo.split('/').collect();
    let valid = parts.len() == 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        });
    if valid {
        Ok(())
    } else {
        Err("仓库格式应为 owner/repo".into())
    }
}

pub fn core_asset_hash(asset_digest: &str) -> Result<&str, String> {
    asset_digest
        .trim()
        .strip_prefix("sha256:")
        .map(str::trim)
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "上游未提供有效的 SHA-256 校验信息，已中止核心更新".to_string())
}

pub fn verify_archive(archive: &Path, asset_digest: &str) -> Result<Vec<u8>, String> {
    let expected = core_asset_hash(asset_digest)?;
    let bytes = std::fs::read(archive).map_err(|e| format!("打开压缩包失败: {}", e))?;
    if !format!("{:x}", Sha256::digest(&bytes)).eq_ignore_ascii_case(expected) {
        return Err("核心文件 SHA-256 校验失败，已中止更新".into());
    }
    Ok(bytes)
}

pub fn staged_matches(
    staging: &Path,
    asset_url: &str,
    asset_size: u64,
    asset_digest: &str,
    asset_format: CoreAssetFormat,
) -> bool {
    let Ok(text) = std::fs::read_to_string(staging.join(STAGED_MANIFEST)) else {
        return false;
    };
    let Ok(staged) = serde_json::from_str::<StagedCore>(&text) else {
        return false;
    };
    let same_digest = match (
        core_asset_hash(&staged.asset_digest),
        core_asset_hash(asset_digest),
    ) {
        (Ok(a), Ok(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    staged.asset_url == asset_url
        && staged.asset_size == asset_size
        && same_digest
        && staged.asset_format == asset_format
}

pub fn emit_progress(
    progress: &dyn ProgressSink,
    event: ProgressEvent,
    phase: &'static str,
    downloaded: u64,
    total: u64,
) {
    progress.emit(event, phase, downloaded, total);
}

/// ghproxy 风格镜像：前缀 + 完整原始 URL
pub fn apply_mirror(mirror: &Option<String>, url: &str) -> String {
    match mirror.as_deref().map(str::trim) {
        Some(m) if !m.is_empty() => format!("{}/{}", m.trim_end_matches('/'), url),
        _ => url.to_string(),
    }
}

const GITHUB_API: &str = "https://api.github.com/";
const INVALID_TOKEN: &str = "GitHub Token 无效或已过期 (401)";

pub fn github_token(token: Option<&str>) -> Option<&str> {
    token.map(str::trim).filter(|token| !token.is_empty())
}

pub async fn github_get_with_token(
    url: &str,
    token: Option<&str>,
) -> Result<reqwest::Response, String> {
    let client = crate::network::build_client(Some(Duration::from_secs(30)))
        .map_err(|e| format!("创建 HTTP 客户端失败: {}", e))?;
    let mut request = client
        .get(url)
        .header("User-Agent", "singboard")
        .header("Accept", "application/vnd.github+json");
    if let Some(token) = github_token(token).filter(|_| url.starts_with(GITHUB_API)) {
        request = request.bearer_auth(token);
    }
    let resp = request
        .send()
        .await
        .map_err(|e| format!("请求 GitHub API 失败: {}", e))?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(INVALID_TOKEN.into());
    }
    if status == reqwest::StatusCode::FORBIDDEN {
        let body = resp.text().await.unwrap_or_default();
        if body.contains("rate limit") {
            return Err("GitHub API 限流，请稍后再试".into());
        }
        return Err("GitHub API 拒绝访问 (403)".into());
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("仓库不存在或没有发布版本".into());
    }
    if !status.is_success() {
        return Err(format!("GitHub API 返回错误: {}", status));
    }
    Ok(resp)
}

fn asset_label(suffix: &str) -> &str {
    let suffix = suffix.trim_start_matches('-');
    suffix
        .strip_suffix(".tar.gz")
        .or_else(|| suffix.strip_suffix(".zip"))
        .unwrap_or(suffix)
}

fn pick_asset(release: &GhRelease, suffixes: &[String]) -> Result<CoreUpdateInfo, String> {
    let asset = suffixes
        .iter()
        .find_map(|suffix| {
            release.assets.iter().find(|a| {
                if suffix.ends_with(".exe") {
                    a.name == *suffix
                } else {
                    a.name.ends_with(suffix.as_str())
                }
            })
        })
        .ok_or_else(|| {
            let labels: Vec<&str> = suffixes.iter().map(|s| asset_label(s)).collect();
            format!(
                "{} 未提供适用于 {} 的资产",
                release.tag_name,
                labels.join(" / ")
            )
        })?;
    Ok(CoreUpdateInfo {
        version: release.tag_name.clone(),
        prerelease: release.prerelease,
        published_at: release.published_at.clone().unwrap_or_default(),
        asset_name: asset.name.clone(),
        asset_url: asset.browser_download_url.clone(),
        asset_size: asset.size,
        asset_digest: asset.digest.clone().unwrap_or_default(),
        asset_format: if asset.name.ends_with(".exe") {
            CoreAssetFormat::Exe
        } else if asset.name.ends_with(".tar.gz") {
            CoreAssetFormat::TarGz
        } else {
            CoreAssetFormat::Zip
        },
    })
}

fn newest_release(releases: Vec<GhRelease>) -> Option<GhRelease> {
    releases
        .into_iter()
        .filter(|r| !r.draft)
        .rev()
        .max_by_key(|r| {
            (
                parse_version(&r.tag_name),
                !r.prerelease,
                r.published_at.clone().unwrap_or_default(),
            )
        })
}

/// Picks this platform's core asset from the newest `repo` release on `channel`.
pub async fn check_core_update(
    repo: String,
    channel: String,
    github_token: Option<String>,
    asset_format: Option<CoreAssetFormat>,
) -> Result<CoreUpdateInfo, String> {
    let repo = repo.trim().to_string();
    validate_repo(&repo)?;
    let suffixes = asset_suffixes(asset_format)?;
    let token = github_token.as_deref();

    let release = if channel == "testing" || channel == "latest" {
        let per_page = if channel == "latest" { 100 } else { 10 };
        let url = format!(
            "https://api.github.com/repos/{}/releases?per_page={}",
            repo, per_page
        );
        let releases: Vec<GhRelease> = github_get_with_token(&url, token)
            .await?
            .json()
            .await
            .map_err(|e| format!("解析 GitHub API 响应失败: {}", e))?;
        newest_release(releases).ok_or("该仓库暂无发布版本")?
    } else {
        let url = format!("https://api.github.com/repos/{}/releases/latest", repo);
        github_get_with_token(&url, token)
            .await?
            .json()
            .await
            .map_err(|e| format!("解析 GitHub API 响应失败: {}", e))?
    };

    pick_asset(&release, &suffixes)
}

pub fn panel_download_urls(
    mirror: &Option<String>,
    repo: &str,
    asset_url: &str,
    api_url: Option<&str>,
    prefer_api: bool,
) -> Vec<String> {
    let direct = apply_mirror(mirror, asset_url);
    let prefix = format!("{}repos/{}/releases/assets/", GITHUB_API, repo);
    let api = api_url.map(str::trim).filter(|url| {
        url.strip_prefix(&prefix)
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    });
    match api {
        Some(api) if prefer_api => vec![api.to_string(), direct],
        Some(api) => vec![direct, api.to_string()],
        None => vec![direct],
    }
}

pub async fn download_asset(
    progress: &dyn ProgressSink,
    event: ProgressEvent,
    url: &str,
    expected_size: u64,
    dest: &Path,
) -> Result<(), String> {
    download_asset_from(progress, event, &[url.to_string()], None, expected_size, dest).await
}

pub async fn download_asset_from(
    progress: &dyn ProgressSink,
    event: ProgressEvent,
    urls: &[String],
    token: Option<&str>,
    expected_size: u64,
    dest: &Path,
) -> Result<(), String> {
    // 下载不设总超时（大文件慢速网络下会中途截断），连接问题由系统层面报错
    let client =
        crate::network::build_client(None).map_err(|e| format!("创建 HTTP 客户端失败: {}", e))?;
    let mut first_error = None;
    for url in urls {
        match fetch_to_file(progress, event, &client, url, token, expected_size, dest).await {
            Ok(()) => return Ok(()),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| "没有可用的下载地址".to_string()))
}

async fn fetch_to_file(
    progress: &dyn ProgressSink,
    event: ProgressEvent,
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    expected_size: u64,
    dest: &Path,
) -> Result<(), String> {
    let api = url.starts_with(GITHUB_API);
    let mut request = client.get(url).header("User-Agent", "singboard");
    if api {
        request = request.header("Accept", "application/octet-stream");
        if let Some(token) = github_token(token) {
            request = request.bearer_auth(token);
        }
    }
    let mut resp = request
        .send()
        .await
        .map_err(|e| format!("下载失败: {}", e))?;
    if api && resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(INVALID_TOKEN.into());
    }
    if !resp.status().is_success() {
        return Err(format!("下载失败: HTTP {}", resp.status()));
    }

    let total = resp.content_length().unwrap_or(expected_size);
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("创建临时文件失败: {}", e))?;

    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();
    emit_progress(progress, event, "download", 0, total);
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载中断: {}", e))? {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入临时文件失败: {}", e))?;
        downloaded += chunk.len() as u64;
        if last_emit.elapsed() >= Duration::from_millis(200) {
            emit_progress(progress, event, "download", downloaded, total);
            last_emit = Instant::now();
        }
    }
    file.flush()
        .await
        .map_err(|e| format!("写入临时文件失败: {}", e))?;
    emit_progress(progress, event, "download", downloaded, total);

    if expected_size > 0 && downloaded != expected_size {
        return Err(format!(
            "下载文件不完整（{} / {} 字节）",
            downloaded, expected_size
        ));
    }
    Ok(())
}

pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let text = text.trim().trim_start_matches(['v', 'V']);
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch_raw = parts.next().unwrap_or("0");
    let digits: String = patch_raw.chars().take_while(char::is_ascii_digit).collect();
    let patch = digits.parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => latest.trim().trim_start_matches(['v', 'V']) != current.trim(),
    }
}

pub fn digest_hash(asset_digest: &str) -> Option<&str> {
    asset_digest
        .trim()
        .strip_prefix("sha256:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let content = std::fs::read(path).map_err(|e| format!("读取文件失败: {}", e))?;
    Ok(format!("{:x}", Sha256::digest(&content)))
}

pub fn verify_digest(
    file: &Path,
    asset_digest: &str,
    mirror: &Option<String>,
) -> Result<(), String> {
    let Some(expected) = digest_hash(asset_digest) else {
        let mirrored = mirror
            .as_deref()
            .map(str::trim)
            .is_some_and(|m| !m.is_empty());
        if mirrored {
            return Err("该版本缺少校验信息，已中止更新".into());
        }
        return Ok(());
    };

    let actual = sha256_file(file)?;
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err("文件校验失败，已中止更新".into())
    }
}

fn is_release_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

pub fn is_release_page_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://github.com/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [owner, repo, "releases"] => is_release_segment(owner) && is_release_segment(repo),
        [owner, repo, "releases", "tag", tag] => {
            is_release_segment(owner) && is_release_segment(repo) && is_release_segment(tag)
        }
        _ => false,
    }
}

/// Rejects anything but a GitHub release page before a platform opens it.
pub fn check_release_page_url(url: &str) -> Result<(), String> {
    if is_release_page_url(url) {
        Ok(())
    } else {
        Err("只能打开 GitHub 发布页".into())
    }
}

/// Opens a GitHub release page in the default browser.
#[cfg(windows)]
pub fn open_release_page(url: &str) -> Result<(), String> {
    check_release_page_url(url)?;
    std::process::Command::new("explorer")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("无法打开浏览器: {e}"))
}

/// Release asset names accepted for this platform, in preference order.
pub fn asset_suffixes(asset_format: Option<CoreAssetFormat>) -> Result<Vec<String>, String> {
    #[cfg(windows)]
    return platform::asset_suffixes(asset_format);
    #[cfg(target_os = "android")]
    return android_asset_suffixes(asset_format);
    #[cfg(not(any(windows, target_os = "android")))]
    {
        let _ = asset_format;
        Err("当前平台不支持核心更新".into())
    }
}

#[cfg(target_os = "android")]
fn android_arch_names() -> Result<&'static [&'static str], String> {
    match std::env::consts::ARCH {
        "aarch64" => Ok(&["arm64", "arm64-v8a"]),
        "arm" => Ok(&["arm", "armv7", "armeabi-v7a"]),
        "x86_64" => Ok(&["amd64", "x86_64"]),
        "x86" => Ok(&["386", "x86"]),
        other => Err(format!("不支持的 CPU 架构: {}", other)),
    }
}

#[cfg(target_os = "android")]
fn android_asset_suffixes(asset_format: Option<CoreAssetFormat>) -> Result<Vec<String>, String> {
    if asset_format.is_some_and(|format| format != CoreAssetFormat::TarGz) {
        return Err("Android 核心更新仅支持 Android tar.gz 资产".into());
    }
    Ok(android_arch_names()?
        .iter()
        .map(|arch| format!("-android-{arch}.tar.gz"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_page_urls_are_limited_to_github_releases() {
        assert!(is_release_page_url(
            "https://github.com/SagerNet/sing-box/releases/tag/v1.13.0-beta.2"
        ));
        assert!(is_release_page_url(
            "https://github.com/Yuu518/singboard/releases"
        ));
        assert!(!is_release_page_url(
            "http://github.com/SagerNet/sing-box/releases"
        ));
        assert!(!is_release_page_url(
            "https://github.com.evil.test/a/b/releases"
        ));
        assert!(!is_release_page_url(
            "https://github.com/a/b/releases/tag/v1&calc"
        ));
        assert!(!is_release_page_url(
            "https://github.com/a/b/releases/tag/.."
        ));
        assert!(!is_release_page_url("https://github.com/a/b/issues"));
        assert!(!is_release_page_url(
            "https://github.com/a/b/releases/tag/v1/extra"
        ));
        assert!(!is_release_page_url(
            "https://github.com/a/b/releases/tag/v 1"
        ));
    }

    const ASSET: &str =
        "https://github.com/Yuu518/singboard/releases/download/v1.0.0/singboard.exe";
    const API: &str = "https://api.github.com/repos/Yuu518/singboard/releases/assets/726398165";
    const REPO: &str = "Yuu518/singboard";

    #[test]
    fn panel_downloads_try_the_release_link_before_the_api() {
        assert_eq!(
            panel_download_urls(&None, REPO, ASSET, Some(API), false),
            vec![ASSET, API]
        );
        assert_eq!(
            panel_download_urls(&Some("  ".into()), REPO, ASSET, Some(API), false),
            vec![ASSET, API]
        );
    }

    #[test]
    fn a_github_token_moves_the_api_first() {
        assert_eq!(
            panel_download_urls(&None, REPO, ASSET, Some(API), true),
            vec![API, ASSET]
        );
    }

    #[test]
    fn only_the_release_link_goes_through_the_mirror() {
        let mirror = Some("https://mirror.example.com/".to_string());
        let mirrored = format!("https://mirror.example.com/{ASSET}");
        assert_eq!(
            panel_download_urls(&mirror, REPO, ASSET, Some(API), false),
            vec![mirrored.clone(), API.to_string()]
        );
        assert_eq!(
            panel_download_urls(&mirror, REPO, ASSET, Some(API), true),
            vec![API.to_string(), mirrored]
        );
    }

    #[test]
    fn the_api_fallback_only_accepts_this_repos_asset_endpoint() {
        for bad in [
            "",
            "https://api.github.com/repos/Yuu518/singboard/releases/assets/",
            "https://api.github.com/repos/Yuu518/singboard/releases/assets/1/../x",
            "http://api.github.com/repos/Yuu518/singboard/releases/assets/1",
            "https://api.github.com.evil.test/repos/Yuu518/singboard/releases/assets/1",
            "https://api.github.com/repos/other/repo/releases/assets/1",
        ] {
            assert_eq!(
                panel_download_urls(&None, REPO, ASSET, Some(bad), true),
                vec![ASSET],
                "{bad}"
            );
        }
        assert_eq!(
            panel_download_urls(&None, REPO, ASSET, None, true),
            vec![ASSET]
        );
    }

    #[test]
    fn panel_updates_bind_windows_and_android_packages_to_the_latest_asset() {
        for name in [
            "singboard.exe",
            "singboard-arm64-v8a.apk",
            "singboard-universal.apk",
        ] {
            let asset = GhAsset {
                name: name.into(),
                url: API.into(),
                browser_download_url: format!(
                    "https://github.com/{REPO}/releases/download/v1.0.0/{name}"
                ),
                size: 1024,
                digest: Some(format!("sha256:{}", "a".repeat(64))),
            };
            let digest = asset.digest.as_deref().unwrap();
            let validate = |url: &str, api: Option<&str>, size: u64, hash: &str| {
                validate_panel_update_asset(REPO, &asset, url, api, size, hash)
            };
            assert!(validate(&asset.browser_download_url, Some(API), 1024, digest).is_ok());
            assert!(validate(&asset.browser_download_url, None, 1024, digest).is_ok());
            assert!(validate(&asset.browser_download_url, None, 1024, "").is_err());
            assert!(validate(&asset.browser_download_url, None, 1024, "sha256:abc").is_err());
            assert!(validate(&asset.browser_download_url, None, 0, digest).is_err());
            assert!(
                validate(
                    &asset.browser_download_url,
                    Some("https://api.github.com/repos/other/repo/releases/assets/1"),
                    1024,
                    digest
                )
                .is_err()
            );
            let stale = asset.browser_download_url.replace("v1.0.0", "v0.9.0");
            assert!(validate(&stale, None, 1024, digest).is_err());
            let changed_digest = format!("sha256:{}", "b".repeat(64));
            assert!(validate(&asset.browser_download_url, None, 1024, &changed_digest).is_err());
        }
    }

    #[test]
    fn panel_package_urls_require_the_configured_repo_and_filename() {
        let name = "singboard-arm64-v8a.apk";
        let good = format!("https://github.com/{REPO}/releases/download/v1.0.0/{name}");
        assert!(validate_panel_asset_url(&good, REPO, name).is_ok());
        for bad in [
            good.replace("https:", "http:"),
            good.replace("github.com", "github.com.evil.test"),
            good.replace(REPO, "other/repo"),
            good.replace(name, "singboard.exe"),
            format!("{good}?download=1"),
            format!("{good}#asset"),
        ] {
            assert!(validate_panel_asset_url(&bad, REPO, name).is_err(), "{bad}");
        }
    }

    #[test]
    fn blank_github_tokens_are_ignored() {
        assert_eq!(github_token(None), None);
        assert_eq!(github_token(Some("   ")), None);
        assert_eq!(github_token(Some(" ghp_abc ")), Some("ghp_abc"));
    }

    fn release(tag: &str, prerelease: bool, draft: bool, published_at: &str) -> GhRelease {
        GhRelease {
            tag_name: tag.to_string(),
            prerelease,
            draft,
            published_at: Some(published_at.to_string()),
            assets: Vec::new(),
        }
    }

    fn release_with(names: &[&str]) -> GhRelease {
        GhRelease {
            tag_name: "v1.0.0".into(),
            prerelease: false,
            draft: false,
            published_at: None,
            assets: names
                .iter()
                .map(|name| GhAsset {
                    name: name.to_string(),
                    url: String::new(),
                    browser_download_url: format!("https://example.com/{name}"),
                    size: 1,
                    digest: None,
                })
                .collect(),
        }
    }

    fn suffixes(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn testing_channel_prefers_the_highest_version_over_the_latest_published() {
        let releases = vec![
            release("v1.14.3-reF1nd", false, false, "2026-10-10T00:49:24Z"),
            release(
                "v1.15.0-alpha.11-reF1nd",
                true,
                false,
                "2026-10-09T15:01:33Z",
            ),
            release(
                "v1.15.0-alpha.10-reF1nd",
                true,
                false,
                "2026-10-06T00:31:30Z",
            ),
            release("v1.14.2-reF1nd", false, false, "2026-09-25T19:29:39Z"),
        ];
        assert_eq!(
            newest_release(releases).unwrap().tag_name,
            "v1.15.0-alpha.11-reF1nd"
        );
    }

    #[test]
    fn testing_channel_prefers_stable_over_prereleases_of_the_same_version() {
        let releases = vec![
            release("v1.15.0-rc.1", true, false, "2026-11-02T00:00:00Z"),
            release("v1.15.0", false, false, "2026-11-01T00:00:00Z"),
            release("v1.16.0-alpha.1", true, true, "2026-11-03T00:00:00Z"),
        ];
        assert_eq!(newest_release(releases).unwrap().tag_name, "v1.15.0");
    }

    #[test]
    fn unparsable_tags_fall_back_to_the_most_recent_release() {
        let releases = vec![
            release("nightly-b", true, false, "2026-10-02T00:00:00Z"),
            release("nightly-a", true, false, "2026-10-01T00:00:00Z"),
        ];
        assert_eq!(newest_release(releases).unwrap().tag_name, "nightly-b");
    }

    #[test]
    fn core_digest_requires_a_complete_sha256_hash() {
        for digest in ["", "sha256:", "sha256:1234", "sha512:abcd"] {
            assert!(core_asset_hash(digest).is_err(), "{digest}");
        }
        assert!(core_asset_hash(&format!("sha256:{}", "g".repeat(64))).is_err());
        let hash = "AB".repeat(32);
        assert_eq!(core_asset_hash(&format!(" sha256:{hash} ")).unwrap(), hash);
    }

    #[test]
    fn picks_windows_asset_by_exact_suffix() {
        let release = release_with(&[
            "sing-box-1.0.0-windows-amd64v3.zip",
            "sing-box-1.0.0-windows-amd64.zip",
            "sing-box-1.0.0-windows-arm64.zip",
        ]);
        let picked = pick_asset(&release, &suffixes(&["windows-amd64.zip"])).unwrap();
        assert_eq!(picked.asset_name, "sing-box-1.0.0-windows-amd64.zip");
        let error = pick_asset(&release, &suffixes(&["windows-386.zip"]))
            .err()
            .unwrap();
        assert_eq!(error, "v1.0.0 未提供适用于 windows-386 的资产");
    }

    #[test]
    fn picks_personal_exe_by_exact_name_and_reports_its_format() {
        let release = release_with(&[
            "prefix-sing-box_windows_amd64.exe",
            "sing-box_windows_amd64.exe",
            "sing-box_windows_arm64.exe",
        ]);
        let info = pick_asset(&release, &suffixes(&["sing-box_windows_amd64.exe"])).unwrap();
        assert_eq!(info.asset_name, "sing-box_windows_amd64.exe");
        assert_eq!(info.asset_format, CoreAssetFormat::Exe);
        let wrong = release_with(&["prefix-sing-box_windows_amd64.exe"]);
        assert!(pick_asset(&wrong, &suffixes(&["sing-box_windows_amd64.exe"])).is_err());
    }

    #[test]
    fn picks_android_asset_by_go_or_abi_arch_name() {
        let go_style = release_with(&[
            "sing-box-1.0.0-android-arm.tar.gz",
            "sing-box-1.0.0-android-arm64.tar.gz",
            "sing-box-1.0.0-android-amd64v3.tar.gz",
            "sing-box-1.0.0-android-amd64.tar.gz",
        ]);
        let abi_style = release_with(&[
            "sing-box-1.0.0-Yuu-android-armeabi-v7a.tar.gz",
            "sing-box-1.0.0-Yuu-android-arm64-v8a.tar.gz",
        ]);
        let arm64 = suffixes(&["-android-arm64.tar.gz", "-android-arm64-v8a.tar.gz"]);
        let arm = suffixes(&[
            "-android-arm.tar.gz",
            "-android-armv7.tar.gz",
            "-android-armeabi-v7a.tar.gz",
        ]);
        let amd64 = suffixes(&["-android-amd64.tar.gz", "-android-x86_64.tar.gz"]);

        let pick = |release: &GhRelease, suffixes: &[String]| {
            pick_asset(release, suffixes).map(|info| info.asset_name)
        };
        assert_eq!(
            pick(&go_style, &arm64).unwrap(),
            "sing-box-1.0.0-android-arm64.tar.gz"
        );
        assert_eq!(
            pick(&go_style, &arm).unwrap(),
            "sing-box-1.0.0-android-arm.tar.gz"
        );
        assert_eq!(
            pick(&go_style, &amd64).unwrap(),
            "sing-box-1.0.0-android-amd64.tar.gz"
        );
        assert_eq!(
            pick(&abi_style, &arm64).unwrap(),
            "sing-box-1.0.0-Yuu-android-arm64-v8a.tar.gz"
        );
        assert_eq!(
            pick(&abi_style, &arm).unwrap(),
            "sing-box-1.0.0-Yuu-android-armeabi-v7a.tar.gz"
        );
        assert_eq!(
            pick(&abi_style, &amd64).unwrap_err(),
            "v1.0.0 未提供适用于 android-amd64 / android-x86_64 的资产"
        );
    }

    #[test]
    fn parses_plain_and_prefixed_versions() {
        assert_eq!(parse_version("3.2.4"), Some((3, 2, 4)));
        assert_eq!(parse_version("v3.2.4"), Some((3, 2, 4)));
        assert_eq!(parse_version(" 3.2.4 "), Some((3, 2, 4)));
        assert_eq!(parse_version("3.2"), Some((3, 2, 0)));
        assert_eq!(parse_version("3.2.4-beta1"), Some((3, 2, 4)));
    }

    #[test]
    fn rejects_unparsable_versions() {
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("nightly"), None);
        assert_eq!(parse_version("3"), None);
    }

    #[test]
    fn compares_numerically_not_lexically() {
        assert!(is_newer("3.10.0", "3.2.4"));
        assert!(is_newer("v3.2.5", "3.2.4"));
        assert!(is_newer("4.0.0", "3.99.99"));
        assert!(is_newer("1.10.0", "1.9.9"));
    }

    #[test]
    fn same_or_older_is_not_newer() {
        assert!(!is_newer("3.2.4", "3.2.4"));
        assert!(!is_newer("v3.2.4", "3.2.4"));
        assert!(!is_newer("3.2.3", "3.2.4"));
        assert!(!is_newer("2.9.9", "3.0.0"));
        assert!(!is_newer("1.0.0-beta", "1.0.0"));
    }

    #[test]
    fn unparsable_falls_back_to_string_inequality() {
        assert!(is_newer("nightly", "3.2.4"));
        assert!(!is_newer("nightly", "nightly"));
        assert!(!is_newer("vnightly", "nightly"));
    }
}
