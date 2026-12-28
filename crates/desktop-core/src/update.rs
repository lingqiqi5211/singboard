use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{ProgressEvent, ProgressSink};

/// Platform core download/extract/swap. Android's counterpart stays in the Tauri crate.
#[cfg(windows)]
#[path = "update/windows.rs"]
pub mod platform;
#[cfg(target_os = "macos")]
#[path = "update/macos.rs"]
pub mod platform;

#[cfg(any(windows, target_os = "macos"))]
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
    pub warnings: Vec<String>,
    pub executable_hash: String,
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

fn describe_github_error(err: reqwest::Error) -> String {
    use std::error::Error as _;
    let mut detail = String::new();
    let mut current = err.source();
    while let Some(cause) = current {
        detail = cause.to_string();
        current = cause.source();
    }
    let prefix = if err.is_timeout() {
        "请求超时"
    } else if err.is_connect() {
        "连接失败"
    } else if err.is_builder() {
        "请求构造失败"
    } else {
        "网络请求失败"
    };
    if detail.is_empty() {
        format!("请求 GitHub API 失败: {prefix} ({})", err.without_url())
    } else {
        format!("请求 GitHub API 失败: {prefix} ({detail})")
    }
}

pub async fn github_get_with_token(
    url: &str,
    token: Option<&str>,
) -> Result<reqwest::Response, String> {
    let token = github_token(token);
    if let Some(tok) = token
        && (!tok.is_ascii() || tok.chars().any(char::is_control))
    {
        return Err("GitHub Token 包含无效字符，请重新填写".into());
    }
    let client = crate::network::build_client(Some(Duration::from_secs(30)))
        .map_err(|e| format!("创建 HTTP 客户端失败: {}", e))?;
    // 连接类瞬时错误重试一次
    let mut attempt = 0u8;
    let resp = loop {
        let mut request = client
            .get(url)
            .header("User-Agent", "singboard")
            .header("Accept", "application/vnd.github+json");
        if let Some(token) = token.filter(|_| url.starts_with(GITHUB_API)) {
            request = request.bearer_auth(token);
        }
        match request.send().await {
            Ok(resp) => break resp,
            Err(e)
                if attempt == 0
                    && !e.is_builder()
                    && (e.is_connect() || e.is_timeout() || e.is_request()) =>
            {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) => return Err(describe_github_error(e)),
        }
    };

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum TargetOs {
    Windows,
    Darwin,
    Android,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum TargetArch {
    Amd64,
    Arm64,
    Arm,
    X86,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetTarget {
    pub os: TargetOs,
    pub arch: TargetArch,
}

impl AssetTarget {
    fn label(self) -> &'static str {
        match (self.os, self.arch) {
            (TargetOs::Windows, TargetArch::Amd64) => "windows-amd64",
            (TargetOs::Windows, TargetArch::Arm64) => "windows-arm64",
            (TargetOs::Windows, TargetArch::Arm) => "windows-arm",
            (TargetOs::Windows, TargetArch::X86) => "windows-386",
            (TargetOs::Darwin, TargetArch::Amd64) => "darwin-amd64",
            (TargetOs::Darwin, TargetArch::Arm64) => "darwin-arm64",
            (TargetOs::Darwin, TargetArch::Arm) => "darwin-arm",
            (TargetOs::Darwin, TargetArch::X86) => "darwin-386",
            (TargetOs::Android, TargetArch::Arm64) => "android-arm64",
            (TargetOs::Android, TargetArch::Arm) => "android-arm",
            (TargetOs::Android, TargetArch::Amd64) => "android-amd64",
            (TargetOs::Android, TargetArch::X86) => "android-386",
        }
    }
}

const BLOCKED_EXTENSIONS: &[&str] = &[
    ".sha256",
    ".sha256sum",
    ".sha512",
    ".sha512sum",
    ".md5",
    ".sig",
    ".asc",
    ".txt",
    ".json",
    ".yaml",
    ".yml",
    ".sbom",
    ".spdx",
    ".pem",
    ".crt",
    ".deb",
    ".rpm",
    ".pkg",
    ".dmg",
    ".appimage",
    ".apk",
    ".aab",
    ".ipa",
    ".msi",
    ".msix",
    ".pdb",
    ".dsym",
    ".db",
    ".srs",
    ".mmdb",
    ".dat",
    ".tar.xz",
    ".tar.zst",
    ".tar.bz2",
    ".7z",
    ".rar",
    ".xz",
    ".zst",
    ".bz2",
];

fn valid_asset_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '?' | '#'))
}

/// 资产的安装格式；本 crate 不处理 Android 裸二进制，返回 None 的资产不参与挑选
pub fn asset_format_of(name: &str) -> Option<CoreAssetFormat> {
    let lower = name.trim().to_ascii_lowercase();
    if lower.ends_with(".zip") {
        Some(CoreAssetFormat::Zip)
    } else if lower.ends_with(".exe") {
        Some(CoreAssetFormat::Exe)
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(CoreAssetFormat::TarGz)
    } else {
        None
    }
}

/// 识别无压缩包扩展名的裸可执行文件名（如 `sing-box_darwin_arm64`），
/// 同时拒绝带未知字母后缀的文件（如 `.tar`、`.dylib`、`.exe` 等）。
fn is_raw_unix_binary_name(lower: &str) -> bool {
    if BLOCKED_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
        || lower.ends_with(".zip")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".exe")
    {
        return false;
    }
    let tail = lower.rsplit(['-', '_']).next().unwrap_or(lower);
    !tail
        .rsplit_once('.')
        .is_some_and(|(_, ext)| !ext.is_empty() && ext.bytes().any(|b| b.is_ascii_alphabetic()))
}

/// 返回去掉扩展名的主干、资产格式与格式优先级（压缩包优先于裸可执行文件）
fn parse_asset_format(lower: &str, os: TargetOs) -> Option<(&str, CoreAssetFormat, u8)> {
    if BLOCKED_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
        return None;
    }
    match os {
        TargetOs::Windows => {
            if let Some(stem) = lower.strip_suffix(".zip") {
                Some((stem, CoreAssetFormat::Zip, 0))
            } else {
                lower
                    .strip_suffix(".exe")
                    .map(|stem| (stem, CoreAssetFormat::Exe, 1))
            }
        }
        TargetOs::Darwin => {
            if let Some(stem) = lower
                .strip_suffix(".tar.gz")
                .or_else(|| lower.strip_suffix(".tgz"))
            {
                Some((stem, CoreAssetFormat::TarGz, 0))
            } else if let Some(stem) = lower.strip_suffix(".zip") {
                Some((stem, CoreAssetFormat::Zip, 1))
            } else if is_raw_unix_binary_name(lower) {
                Some((lower, CoreAssetFormat::Exe, 2))
            } else {
                None
            }
        }
        TargetOs::Android => lower
            .strip_suffix(".tar.gz")
            .or_else(|| lower.strip_suffix(".tgz"))
            .map(|stem| (stem, CoreAssetFormat::TarGz, 0)),
    }
}

fn is_microarch_suffix(tokens: &[&str], index: usize) -> bool {
    let Some(token) = tokens.get(index) else {
        return false;
    };
    if !matches!(*token, "v2" | "v3" | "v4") {
        return false;
    }
    !tokens
        .get(index + 1)
        .is_some_and(|next| !next.is_empty() && next.bytes().all(|b| b.is_ascii_digit()))
}

/// 按文件名为资产打分（越小越优先），不适用于目标平台时返回 None
fn score_asset(name: &str, target: AssetTarget) -> Option<((u8, u8, u8, u8, usize), CoreAssetFormat)> {
    let trimmed = name.trim();
    if !valid_asset_name(trimmed) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (stem, format, format_rank) = parse_asset_format(&lower, target.os)?;
    let tokens: Vec<&str> = stem
        .split(['-', '_', '.'])
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    if tokens.iter().any(|t| {
        matches!(
            *t,
            "source"
                | "src"
                | "debug"
                | "symbols"
                | "sym"
                | "updater"
                | "installer"
                | "setup"
                | "gui"
                | "desktop"
                | "service"
                | "checksum"
                | "checksums"
                | "sha256sums"
                | "geoip"
                | "geosite"
                | "ruleset"
        )
    }) {
        return None;
    }

    match target.os {
        TargetOs::Windows => {
            if tokens.iter().any(|t| {
                matches!(
                    *t,
                    "linux"
                        | "darwin"
                        | "macos"
                        | "osx"
                        | "android"
                        | "androideabi"
                        | "freebsd"
                        | "openbsd"
                        | "netbsd"
                        | "ios"
                        | "illumos"
                        | "solaris"
                        | "openwrt"
                )
            }) {
                return None;
            }
            let has_win = tokens
                .iter()
                .any(|t| matches!(*t, "windows" | "win" | "win64" | "win32"));
            if !has_win {
                return None;
            }
            if tokens.contains(&"win64") && target.arch != TargetArch::Amd64 {
                return None;
            }
            if tokens.contains(&"win32") && target.arch != TargetArch::X86 {
                return None;
            }
        }
        TargetOs::Darwin => {
            if tokens.iter().any(|t| {
                matches!(
                    *t,
                    "windows"
                        | "win"
                        | "win32"
                        | "win64"
                        | "linux"
                        | "android"
                        | "androideabi"
                        | "freebsd"
                        | "openbsd"
                        | "netbsd"
                        | "ios"
                        | "illumos"
                        | "solaris"
                        | "openwrt"
                )
            }) {
                return None;
            }
            if !tokens
                .iter()
                .any(|t| matches!(*t, "darwin" | "macos" | "osx"))
            {
                return None;
            }
        }
        TargetOs::Android => {
            if tokens.iter().any(|t| {
                matches!(
                    *t,
                    "windows"
                        | "win"
                        | "win32"
                        | "win64"
                        | "darwin"
                        | "macos"
                        | "osx"
                        | "freebsd"
                        | "openbsd"
                        | "netbsd"
                        | "ios"
                        | "illumos"
                        | "solaris"
                        | "openwrt"
                )
            }) {
                return None;
            }
            if !tokens.iter().any(|t| matches!(*t, "android" | "androideabi")) {
                return None;
            }
        }
    }

    let mut matched_arch_rank: Option<u8> = None;
    let mut has_other_arch = false;
    let mut has_microarch_variant = false;

    let mut i = 0;
    while i < tokens.len() {
        let mut detected: Option<(TargetArch, u8)> = None;
        match tokens[i] {
            "x86" if tokens.get(i + 1) == Some(&"64") => {
                if is_microarch_suffix(&tokens, i + 2) {
                    has_microarch_variant = true;
                    i += 3;
                } else {
                    detected = Some((TargetArch::Amd64, 1));
                    i += 2;
                }
            }
            "arm64" => {
                if tokens.get(i + 1) == Some(&"v8a") {
                    detected = Some((TargetArch::Arm64, 1));
                    i += 2;
                } else {
                    detected = Some((TargetArch::Arm64, 0));
                    i += 1;
                }
            }
            "armeabi" => {
                detected = Some((TargetArch::Arm, 2));
                i += if tokens.get(i + 1) == Some(&"v7a") {
                    2
                } else {
                    1
                };
            }
            "amd64" => {
                if is_microarch_suffix(&tokens, i + 1) {
                    has_microarch_variant = true;
                    i += 2;
                } else {
                    detected = Some((TargetArch::Amd64, 0));
                    i += 1;
                }
            }
            "x64" => {
                if is_microarch_suffix(&tokens, i + 1) {
                    has_microarch_variant = true;
                    i += 2;
                } else {
                    detected = Some((TargetArch::Amd64, 2));
                    i += 1;
                }
            }
            "amd64v2" | "amd64v3" | "amd64v4" | "x64v2" | "x64v3" | "x64v4" | "x86_64v2"
            | "x86_64v3" | "x86_64v4" => {
                has_microarch_variant = true;
                i += 1;
            }
            "aarch64" => {
                detected = Some((TargetArch::Arm64, 2));
                i += 1;
            }
            "arm" => {
                detected = Some((TargetArch::Arm, 0));
                i += 1;
            }
            "armv7" | "armv7a" | "armv7l" => {
                detected = Some((TargetArch::Arm, 1));
                i += 1;
            }
            "386" => {
                detected = Some((TargetArch::X86, 0));
                i += 1;
            }
            "i386" | "i686" | "ia32" | "x86" => {
                detected = Some((TargetArch::X86, 1));
                i += 1;
            }
            "armv5" | "armv6" | "armel" | "armhf" | "mips" | "mips64" | "mipsle" | "mips64le"
            | "riscv64" | "s390x" | "ppc64" | "ppc64le" | "loong64" => {
                has_other_arch = true;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
        if let Some((arch, rank)) = detected {
            if arch == target.arch {
                matched_arch_rank = Some(matched_arch_rank.map_or(rank, |cur| cur.min(rank)));
            } else {
                has_other_arch = true;
            }
        }
    }

    if matched_arch_rank.is_none()
        && !has_other_arch
        && !has_microarch_variant
        && target.os == TargetOs::Windows
    {
        if target.arch == TargetArch::Amd64 && tokens.contains(&"win64") {
            matched_arch_rank = Some(3);
        } else if target.arch == TargetArch::X86 && tokens.contains(&"win32") {
            matched_arch_rank = Some(3);
        }
    }

    if has_other_arch || has_microarch_variant {
        return None;
    }
    let arch_rank = matched_arch_rank?;
    let variant_rank = u8::from(tokens.iter().any(|t| {
        matches!(
            *t,
            "legacy" | "fips" | "musl" | "lite" | "mini" | "win7" | "compat"
        )
    }));
    let core_name_rank = u8::from(!(lower.contains("sing-box") || lower.contains("singbox")));
    Some(((variant_rank, format_rank, arch_rank, core_name_rank, lower.len()), format))
}

/// 按文件名打分挑选核心资产；`asset_format` 指定时只在该格式中挑选
fn pick_asset(
    release: &GhRelease,
    target: AssetTarget,
    asset_format: Option<CoreAssetFormat>,
) -> Result<CoreUpdateInfo, String> {
    let (asset, format) = release
        .assets
        .iter()
        .filter_map(|asset| {
            let (score, format) = score_asset(&asset.name, target)?;
            if asset_format.is_some_and(|wanted| wanted != format) {
                return None;
            }
            Some((score, asset, format))
        })
        .min_by_key(|(score, _, _)| *score)
        .map(|(_, asset, format)| (asset, format))
        .ok_or_else(|| {
            format!(
                "{} 未提供适用于 {} 的资产",
                release.tag_name,
                target.label()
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
        asset_format: format,
    })
}

fn newest_release(releases: Vec<GhRelease>) -> Option<GhRelease> {
    releases
        .into_iter()
        .filter(|r| !r.draft)
        .rev()
        .max_by_key(|r| {
            let parsed = parse_core_version(&r.tag_name);
            (
                parsed.as_ref().map(|v| (v.base, v.stage)),
                !r.prerelease,
                r.published_at.clone().unwrap_or_default(),
            )
        })
}

/// Picks this platform's core asset from the newest `repo` release on `channel`.
/// Assets are scored by name; `asset_format` restricts the pick to one format
/// (e.g. the raw `.exe` of `lingqiqi5211/sing-box-p`), `None` prefers a ZIP.
pub async fn check_core_update(
    repo: String,
    channel: String,
    github_token: Option<String>,
    asset_format: Option<CoreAssetFormat>,
) -> Result<CoreUpdateInfo, String> {
    let repo = repo.trim().to_string();
    validate_repo(&repo)?;
    let target = asset_target()?;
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

    pick_asset(&release, target, asset_format)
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

    let max_size = if expected_size > 0 {
        expected_size
    } else {
        256 * 1024 * 1024
    };
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();
    emit_progress(progress, event, "download", 0, total);
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载中断: {}", e))? {
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > max_size {
            return Err(format!("下载内容超过预期大小上限（{} 字节）", max_size));
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入临时文件失败: {}", e))?;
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

#[cfg(target_os = "macos")]
pub fn open_release_page(url: &str) -> Result<(), String> {
    check_release_page_url(url)?;
    std::process::Command::new("open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("无法打开浏览器: {e}"))
}

/// 当前平台的核心资产目标（系统 + CPU 架构）
pub fn asset_target() -> Result<AssetTarget, String> {
    let os = if cfg!(windows) {
        TargetOs::Windows
    } else if cfg!(target_os = "macos") {
        TargetOs::Darwin
    } else if cfg!(target_os = "android") {
        TargetOs::Android
    } else {
        return Err("当前平台不支持核心更新".into());
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => TargetArch::Amd64,
        "aarch64" => TargetArch::Arm64,
        "arm" if os == TargetOs::Android => TargetArch::Arm,
        "x86" if os == TargetOs::Android => TargetArch::X86,
        other => return Err(format!("不支持的 CPU 架构: {}", other)),
    };
    Ok(AssetTarget { os, arch })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CoreVersion {
    base: (u64, u64, u64),
    stage: (u8, u64),
    fork: String,
}

/// 去掉 `sing-box version ` 前缀与 `v`，只看第一行
pub fn normalize_core_version(text: &str) -> &str {
    let line = text.lines().next().unwrap_or("").trim();
    let stripped = line
        .strip_prefix("sing-box version ")
        .or_else(|| line.strip_prefix("Sing-Box version "))
        .unwrap_or(line)
        .trim();
    stripped.trim_start_matches(['v', 'V'])
}

fn parse_core_version(text: &str) -> Option<CoreVersion> {
    let norm = normalize_core_version(text);
    let (base_part, suffix) = match norm.split_once('-') {
        Some((b, s)) => (b, Some(s)),
        None => (norm, None),
    };
    let mut parts = base_part.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = match parts.next() {
        Some(p) => p.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    let Some(suffix) = suffix else {
        return Some(CoreVersion {
            base: (major, minor, patch),
            stage: (4, 0),
            fork: String::new(),
        });
    };
    let lower = suffix.to_ascii_lowercase();
    let parse_stage = |prefix: &str, rank: u8| -> Option<((u8, u64), String)> {
        let rest = lower.strip_prefix(prefix)?;
        let rest = rest.strip_prefix('.').unwrap_or(rest);
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len == 0 && !rest.is_empty() && !rest.starts_with('-') {
            return None;
        }
        let num = if digits_len > 0 {
            rest[..digits_len].parse().ok()?
        } else {
            0
        };
        let tail = rest[digits_len..].trim_start_matches(['-', '.']);
        Some(((rank, num), tail.to_string()))
    };
    let (stage, fork) = parse_stage("alpha", 1)
        .or_else(|| parse_stage("beta", 2))
        .or_else(|| parse_stage("rc", 3))
        .unwrap_or(((4, 0), lower));
    Some(CoreVersion {
        base: (major, minor, patch),
        stage,
        fork,
    })
}

/// 比较本地核心版本（`sing-box version` 输出或版本号）与发布标签。
/// `Greater` 表示本地更高；分支后缀不同或无法解析时返回 None
pub fn compare_installed_core(installed: &str, latest: &str) -> Option<std::cmp::Ordering> {
    let latest_norm = normalize_core_version(latest);
    let installed_norm = normalize_core_version(installed);
    if latest_norm.is_empty() || installed_norm.is_empty() {
        return None;
    }
    if latest_norm.eq_ignore_ascii_case(installed_norm) {
        return Some(std::cmp::Ordering::Equal);
    }
    match (
        parse_core_version(latest_norm),
        parse_core_version(installed_norm),
    ) {
        (Some(l), Some(i)) if l.fork == i.fork => Some((i.base, i.stage).cmp(&(l.base, l.stage))),
        _ => None,
    }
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

    const WIN_AMD64: AssetTarget = AssetTarget {
        os: TargetOs::Windows,
        arch: TargetArch::Amd64,
    };
    const WIN_ARM64: AssetTarget = AssetTarget {
        os: TargetOs::Windows,
        arch: TargetArch::Arm64,
    };
    const WIN_X86: AssetTarget = AssetTarget {
        os: TargetOs::Windows,
        arch: TargetArch::X86,
    };

    #[test]
    fn picks_windows_assets_across_naming_variants_and_formats() {
        let official = release_with(&[
            "sing-box-1.0.0-windows-amd64v3.zip",
            "sing-box-1.0.0-windows-amd64-legacy.zip",
            "sing-box-1.0.0-windows-amd64.zip",
            "sing-box-1.0.0-windows-arm64.zip",
        ]);
        let picked = pick_asset(&official, WIN_AMD64, None).unwrap();
        assert_eq!(picked.asset_name, "sing-box-1.0.0-windows-amd64.zip");
        assert_eq!(picked.asset_format, CoreAssetFormat::Zip);
        assert_eq!(
            pick_asset(&official, WIN_ARM64, None).unwrap().asset_name,
            "sing-box-1.0.0-windows-arm64.zip"
        );
        assert_eq!(
            pick_asset(&official, WIN_X86, None).err().unwrap(),
            "v1.0.0 未提供适用于 windows-386 的资产"
        );

        let raw_exe_underscore = release_with(&[
            "sing-box_v1.15.0-alpha.13-xireiki.1_windows_amd64.exe",
            "sing-box_v1.15.0-alpha.13-xireiki.1_windows_amd64.exe.sha256",
        ]);
        assert_eq!(
            pick_asset(&raw_exe_underscore, WIN_AMD64, None)
                .unwrap()
                .asset_name,
            "sing-box_v1.15.0-alpha.13-xireiki.1_windows_amd64.exe"
        );

        let zip_over_raw = release_with(&[
            "sing-box_v1.15.0_windows_amd64.exe",
            "sing-box_v1.15.0_windows_amd64.zip",
        ]);
        assert_eq!(
            pick_asset(&zip_over_raw, WIN_AMD64, None).unwrap().asset_name,
            "sing-box_v1.15.0_windows_amd64.zip"
        );
        // 源指定格式时只在该格式中挑选
        let exe = pick_asset(&zip_over_raw, WIN_AMD64, Some(CoreAssetFormat::Exe)).unwrap();
        assert_eq!(exe.asset_name, "sing-box_v1.15.0_windows_amd64.exe");
        assert_eq!(exe.asset_format, CoreAssetFormat::Exe);

        let alias_and_case = release_with(&[
            "Sing-Box_1.15.0_Windows_x86_64.zip",
            "Sing-Box_1.15.0_Windows_aarch64.exe",
        ]);
        assert_eq!(
            pick_asset(&alias_and_case, WIN_AMD64, None)
                .unwrap()
                .asset_name,
            "Sing-Box_1.15.0_Windows_x86_64.zip"
        );
        assert_eq!(
            pick_asset(&alias_and_case, WIN_ARM64, None)
                .unwrap()
                .asset_name,
            "Sing-Box_1.15.0_Windows_aarch64.exe"
        );

        let version_v3_not_microarch = release_with(&["sing-box-windows-amd64-v3.0.0.zip"]);
        assert_eq!(
            pick_asset(&version_v3_not_microarch, WIN_AMD64, None)
                .unwrap()
                .asset_name,
            "sing-box-windows-amd64-v3.0.0.zip"
        );

        let rejected = release_with(&[
            "sing-box-1.0.0-windows-amd64-v3.zip",
            "sing-box-1.0.0-windows-amd64.zip.sha256",
            "sing-box-1.0.0-windows-amd64.msi",
            "sing-box-1.0.0-windows-amd64.tar.gz",
            "sing-box-1.0.0-linux-amd64.zip",
            "geoip-windows-amd64.zip",
        ]);
        assert_eq!(
            pick_asset(&rejected, WIN_AMD64, None).err().unwrap(),
            "v1.0.0 未提供适用于 windows-amd64 的资产"
        );
    }

    /// lingqiqi5211/sing-box-p 的真实资产列表：裸 EXE，无压缩包
    #[test]
    fn picks_sing_box_p_raw_exe_from_its_real_asset_list() {
        let release = release_with(&[
            "sing-box_android_arm64",
            "sing-box_linux_amd64",
            "sing-box_windows_amd64.exe",
            "sing-box_windows_arm64.exe",
            "SFA-1.14.4-universal-signed.apk",
        ]);
        for format in [Some(CoreAssetFormat::Exe), None] {
            let info = pick_asset(&release, WIN_AMD64, format).unwrap();
            assert_eq!(info.asset_name, "sing-box_windows_amd64.exe");
            assert_eq!(info.asset_format, CoreAssetFormat::Exe);
            let info = pick_asset(&release, WIN_ARM64, format).unwrap();
            assert_eq!(info.asset_name, "sing-box_windows_arm64.exe");
            assert_eq!(info.asset_format, CoreAssetFormat::Exe);
        }
        assert_eq!(
            pick_asset(&release, WIN_AMD64, Some(CoreAssetFormat::Zip))
                .err()
                .unwrap(),
            "v1.0.0 未提供适用于 windows-amd64 的资产"
        );
        let android = AssetTarget {
            os: TargetOs::Android,
            arch: TargetArch::Arm64,
        };
        assert!(pick_asset(&release, android, None).is_err());
    }

    #[test]
    fn picks_sing_box_p_raw_darwin_binary_and_prefers_archives() {
        let darwin_arm64 = AssetTarget {
            os: TargetOs::Darwin,
            arch: TargetArch::Arm64,
        };
        let sing_box_p = release_with(&[
            "sing-box_android_arm64",
            "sing-box_darwin_arm64",
            "sing-box_linux_amd64",
            "sing-box_windows_amd64.exe",
            "sing-box_windows_arm64.exe",
            "SFA-1.14.7-universal-signed.apk",
        ]);
        let picked = pick_asset(&sing_box_p, darwin_arm64, None).unwrap();
        assert_eq!(picked.asset_name, "sing-box_darwin_arm64");
        assert_eq!(picked.asset_format, CoreAssetFormat::Exe);

        let mixed = release_with(&[
            "sing-box_darwin_arm64",
            "sing-box-1.15.0-darwin-arm64.zip",
            "sing-box-1.15.0-darwin-arm64.tar.gz",
        ]);
        let picked = pick_asset(&mixed, darwin_arm64, None).unwrap();
        assert_eq!(picked.asset_name, "sing-box-1.15.0-darwin-arm64.tar.gz");
        assert_eq!(picked.asset_format, CoreAssetFormat::TarGz);

        let rejected = release_with(&[
            "sing-box-darwin-arm64.dmg",
            "sing-box-darwin-arm64.pkg",
            "sing-box-darwin-arm64.exe",
            "sing-box_darwin_arm64.sha256",
            "sing-box_darwin_arm64.tar",
        ]);
        assert!(pick_asset(&rejected, darwin_arm64, None).is_err());
    }

    #[test]
    fn picks_android_tarballs_by_go_or_abi_arch_name() {
        let arm64 = AssetTarget {
            os: TargetOs::Android,
            arch: TargetArch::Arm64,
        };
        let arm = AssetTarget {
            os: TargetOs::Android,
            arch: TargetArch::Arm,
        };
        let amd64 = AssetTarget {
            os: TargetOs::Android,
            arch: TargetArch::Amd64,
        };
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
        let pick = |release: &GhRelease, target: AssetTarget| {
            pick_asset(release, target, None).map(|info| info.asset_name)
        };
        assert_eq!(
            pick(&go_style, arm64).unwrap(),
            "sing-box-1.0.0-android-arm64.tar.gz"
        );
        assert_eq!(
            pick(&go_style, arm).unwrap(),
            "sing-box-1.0.0-android-arm.tar.gz"
        );
        assert_eq!(
            pick(&go_style, amd64).unwrap(),
            "sing-box-1.0.0-android-amd64.tar.gz"
        );
        assert_eq!(
            pick(&abi_style, arm64).unwrap(),
            "sing-box-1.0.0-Yuu-android-arm64-v8a.tar.gz"
        );
        assert_eq!(
            pick(&abi_style, arm).unwrap(),
            "sing-box-1.0.0-Yuu-android-armeabi-v7a.tar.gz"
        );
        assert_eq!(
            pick(&abi_style, amd64).unwrap_err(),
            "v1.0.0 未提供适用于 android-amd64 的资产"
        );
    }

    #[test]
    fn core_version_comparison_handles_prereleases_and_forks() {
        use std::cmp::Ordering;
        let latest = "v1.15.0-alpha.13-Yuu";
        for (installed, expected) in [
            (
                "sing-box version 1.15.0-alpha.13-Yuu",
                Some(Ordering::Equal),
            ),
            ("1.15.0-alpha.13-Yuu", Some(Ordering::Equal)),
            ("1.15.0-alpha.9-Yuu", Some(Ordering::Less)),
            ("1.15.0-beta.1-Yuu", Some(Ordering::Greater)),
            ("1.15.0-alpha.13", None),
            ("", None),
        ] {
            assert_eq!(compare_installed_core(installed, latest), expected);
        }
        assert_eq!(
            compare_installed_core("1.15.0-rc.2-Yuu", "v1.15.0-Yuu"),
            Some(Ordering::Less)
        );
        assert_eq!(compare_installed_core(latest, "1.15.0-alpha.13"), None);
    }

    #[test]
    fn testing_channel_orders_numeric_prerelease_versions_over_publish_time() {
        let releases = vec![
            release("v1.15.0-alpha.9-Yuu", true, false, "2026-10-25T00:00:00Z"),
            release("v1.15.0-alpha.13-Yuu", true, false, "2026-10-24T00:00:00Z"),
        ];
        assert_eq!(
            newest_release(releases).unwrap().tag_name,
            "v1.15.0-alpha.13-Yuu"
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
