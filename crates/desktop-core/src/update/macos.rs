use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::CoreContext;

use super::{
    CORE_PROGRESS_EVENT, CoreAssetFormat, CoreUpdateResult, STAGED_MANIFEST, StagedCore,
    UPDATE_LOCK, apply_mirror, core_asset_hash, download_asset, emit_progress, sha256_file,
    staged_matches, verify_archive,
};

const CORE_BIN_NAME: &str = "sing-box";
const MAX_CORE_EXTRACT_BYTES: u64 = 256 * 1024 * 1024;

fn is_candidate_core_bin(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if !(lower.starts_with("sing-box") || lower.starts_with("singbox")) {
        return false;
    }
    !lower
        .split(['-', '_', '.'])
        .any(|token| matches!(token, "updater" | "installer" | "setup" | "service" | "dmg" | "zip"))
}

fn downloaded_asset_path(staging: &Path, asset_format: CoreAssetFormat) -> PathBuf {
    staging.join(match asset_format {
        CoreAssetFormat::Zip => "core.zip",
        CoreAssetFormat::Exe => "core.bin",
        CoreAssetFormat::TarGz => "core.tar.gz",
    })
}

fn staging_dir() -> PathBuf {
    std::env::temp_dir().join("singboard")
}

fn take_staged(
    staging: &Path,
    asset_url: &str,
    asset_size: u64,
    asset_digest: &str,
    asset_format: CoreAssetFormat,
) -> Option<()> {
    if !staged_matches(staging, asset_url, asset_size, asset_digest, asset_format) {
        return None;
    }
    prepare_core_file(
        &downloaded_asset_path(staging, asset_format),
        &staging.join("files"),
        asset_digest,
        asset_format,
    )
    .ok()
}

fn extract_from_tar_gz(
    archive_path: &Path,
    files_dir: &Path,
    asset_digest: &str,
) -> Result<(), String> {
    use std::io::Read;

    let bytes = verify_archive(archive_path, asset_digest)?;
    let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes));
    let mut archive = tar::Archive::new(gz);

    let mut exact_bytes: Option<Vec<u8>> = None;
    let mut candidate_bytes: Vec<Vec<u8>> = Vec::new();
    for entry in archive
        .entries()
        .map_err(|e| format!("读取压缩包失败: {}", e))?
    {
        let entry = entry.map_err(|e| format!("读取压缩包失败: {}", e))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let Ok(path) = entry.path() else {
            continue;
        };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_exact = name.eq_ignore_ascii_case(CORE_BIN_NAME);
        let is_cand = !is_exact && is_candidate_core_bin(name);
        if !is_exact && !is_cand {
            continue;
        }
        let mut buf = Vec::new();
        let mut limited = entry.take(MAX_CORE_EXTRACT_BYTES + 1);
        limited
            .read_to_end(&mut buf)
            .map_err(|e| format!("解压失败: {}", e))?;
        if buf.len() as u64 > MAX_CORE_EXTRACT_BYTES {
            return Err("解压后的核心文件超过大小上限".into());
        }
        if is_exact {
            exact_bytes = Some(buf);
            break;
        } else if candidate_bytes.len() < 2 {
            candidate_bytes.push(buf);
        }
    }

    let bin_bytes = exact_bytes
        .or_else(|| (candidate_bytes.len() == 1).then(|| candidate_bytes.pop().unwrap()))
        .ok_or_else(|| format!("压缩包内未找到 {CORE_BIN_NAME}"))?;

    if files_dir.exists() {
        std::fs::remove_dir_all(files_dir).map_err(|e| format!("清理临时目录失败: {}", e))?;
    }
    std::fs::create_dir_all(files_dir).map_err(|e| format!("创建临时目录失败: {}", e))?;
    let dest = files_dir.join(CORE_BIN_NAME);
    std::fs::write(&dest, bin_bytes).map_err(|e| format!("写入临时文件失败: {}", e))?;
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("设置执行权限失败: {}", e))?;
    Ok(())
}

fn extract_from_zip(
    zip_path: &Path,
    files_dir: &Path,
    asset_digest: &str,
) -> Result<(), String> {
    use std::io::Read;

    let bytes = verify_archive(zip_path, asset_digest)?;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("读取压缩包失败: {}", e))?;

    let mut exact_index: Option<usize> = None;
    let mut candidate_indices: Vec<usize> = Vec::new();
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("读取压缩包失败: {}", e))?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = entry.name().rsplit(['/', '\\']).next() else {
            continue;
        };
        if name.eq_ignore_ascii_case(CORE_BIN_NAME) {
            exact_index.get_or_insert(i);
        } else if is_candidate_core_bin(name) {
            candidate_indices.push(i);
        }
    }
    let idx = exact_index
        .or_else(|| (candidate_indices.len() == 1).then(|| candidate_indices[0]))
        .ok_or_else(|| format!("压缩包内未找到 {CORE_BIN_NAME}"))?;

    if files_dir.exists() {
        std::fs::remove_dir_all(files_dir).map_err(|e| format!("清理临时目录失败: {}", e))?;
    }
    std::fs::create_dir_all(files_dir).map_err(|e| format!("创建临时目录失败: {}", e))?;

    let entry = archive
        .by_index(idx)
        .map_err(|e| format!("读取压缩包失败: {}", e))?;
    let dest = files_dir.join(CORE_BIN_NAME);
    let mut out = std::fs::File::create(&dest).map_err(|e| format!("写入临时文件失败: {}", e))?;
    let mut limited = entry.take(MAX_CORE_EXTRACT_BYTES + 1);
    let written = std::io::copy(&mut limited, &mut out).map_err(|e| format!("解压失败: {}", e))?;
    if written > MAX_CORE_EXTRACT_BYTES {
        return Err("解压后的核心文件超过大小上限".into());
    }
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("设置执行权限失败: {}", e))?;
    Ok(())
}

fn is_macho_binary(bytes: &[u8]) -> bool {
    let Some(magic) = bytes.get(..4) else {
        return false;
    };
    matches!(
        magic,
        [0xCF, 0xFA, 0xED, 0xFE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCE, 0xFA, 0xED, 0xFE]
            | [0xFE, 0xED, 0xFA, 0xCE]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA]
            | [0xCA, 0xFE, 0xBA, 0xBF]
            | [0xBF, 0xBA, 0xFE, 0xCA]
    )
}

fn prepare_raw_binary(
    asset_path: &Path,
    files_dir: &Path,
    asset_digest: &str,
) -> Result<(), String> {
    let bytes = verify_archive(asset_path, asset_digest)?;
    if bytes.len() as u64 > MAX_CORE_EXTRACT_BYTES {
        return Err("核心文件超过大小上限".into());
    }
    if !is_macho_binary(&bytes) {
        return Err("下载的文件不是有效的 macOS 可执行文件".into());
    }
    if files_dir.exists() {
        std::fs::remove_dir_all(files_dir).map_err(|e| format!("清理临时目录失败: {}", e))?;
    }
    std::fs::create_dir_all(files_dir).map_err(|e| format!("创建临时目录失败: {}", e))?;
    let dest = files_dir.join(CORE_BIN_NAME);
    std::fs::write(&dest, bytes).map_err(|e| format!("写入临时文件失败: {}", e))?;
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("设置执行权限失败: {}", e))?;
    Ok(())
}

fn prepare_core_file(
    asset_path: &Path,
    files_dir: &Path,
    asset_digest: &str,
    asset_format: CoreAssetFormat,
) -> Result<(), String> {
    match asset_format {
        CoreAssetFormat::TarGz => extract_from_tar_gz(asset_path, files_dir, asset_digest),
        CoreAssetFormat::Zip => extract_from_zip(asset_path, files_dir, asset_digest),
        CoreAssetFormat::Exe => prepare_raw_binary(asset_path, files_dir, asset_digest),
    }
}

async fn probe_core_version(exe: &Path) -> Result<String, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new(exe)
            .args(["version"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "核心版本检测超时".to_string())?
    .map_err(|e| format!("下载的核心无法运行: {}", e))?;
    if !output.status.success() {
        return Err("下载的核心无法运行（version 命令执行失败）".into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.lines().next().unwrap_or("unknown").to_string())
}

pub async fn probe_asset_core_hash(
    ctx: &CoreContext,
    asset_url: String,
    asset_size: u64,
    asset_digest: String,
    asset_format: Option<CoreAssetFormat>,
    mirror: Option<String>,
) -> Result<String, String> {
    let asset_format = asset_format.unwrap_or(CoreAssetFormat::TarGz);
    let digest_hash = core_asset_hash(&asset_digest)?;
    if asset_format == CoreAssetFormat::Exe {
        return Ok(digest_hash.to_ascii_lowercase());
    }
    let _guard = UPDATE_LOCK
        .try_lock()
        .map_err(|_| "更新正在进行中".to_string())?;

    let staging = staging_dir();
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("创建临时目录失败: {}", e))?;
    let cleanup = |msg: String| {
        let _ = std::fs::remove_dir_all(&staging);
        msg
    };

    let download_url = apply_mirror(&mirror, &asset_url);
    let archive_path = downloaded_asset_path(&staging, asset_format);
    download_asset(
        &*ctx.progress,
        CORE_PROGRESS_EVENT,
        &download_url,
        asset_size,
        &archive_path,
    )
    .await
    .map_err(cleanup)?;

    emit_progress(&*ctx.progress, CORE_PROGRESS_EVENT, "extract", 0, 0);
    let hash = {
        let staging = staging.clone();
        let asset_url = asset_url.clone();
        tokio::task::spawn_blocking(move || {
            let files_dir = staging.join("files");
            prepare_core_file(&archive_path, &files_dir, &asset_digest, asset_format)?;
            let bin_hash = sha256_file(&files_dir.join(CORE_BIN_NAME))?;
            let manifest = serde_json::to_string(&StagedCore {
                asset_url,
                asset_size,
                asset_digest,
                asset_format,
            })
            .map_err(|e| format!("写入清单失败: {}", e))?;
            std::fs::write(staging.join(STAGED_MANIFEST), manifest)
                .map_err(|e| format!("写入清单失败: {}", e))?;
            Ok::<String, String>(bin_hash)
        })
        .await
        .map_err(|e| format!("任务执行失败: {}", e))
        .and_then(|r| r)
        .map_err(cleanup)?
    };

    Ok(hash)
}

pub async fn perform_core_update(
    ctx: &CoreContext,
    asset_url: String,
    asset_size: u64,
    asset_digest: String,
    asset_format: Option<CoreAssetFormat>,
    mirror: Option<String>,
    singbox_path: String,
) -> Result<CoreUpdateResult, String> {
    let asset_format = asset_format.unwrap_or(CoreAssetFormat::TarGz);
    core_asset_hash(&asset_digest)?;
    let _guard = UPDATE_LOCK
        .try_lock()
        .map_err(|_| "更新正在进行中".to_string())?;

    let target = PathBuf::from(singbox_path.trim());
    if singbox_path.trim().is_empty() {
        return Err("请先在设置中设置 sing-box 路径".into());
    }
    let target_dir = target
        .parent()
        .filter(|p| p.is_dir())
        .ok_or_else(|| "sing-box 路径所在目录不存在".to_string())?
        .to_path_buf();

    let staging = staging_dir();
    let cleanup = |msg: String| {
        let _ = std::fs::remove_dir_all(&staging);
        msg
    };

    let files_dir = staging.join("files");
    let staged_bin = files_dir.join(CORE_BIN_NAME);
    let reusable = {
        let staging = staging.clone();
        let asset_url = asset_url.clone();
        let asset_digest = asset_digest.clone();
        tokio::task::spawn_blocking(move || {
            take_staged(
                &staging,
                &asset_url,
                asset_size,
                &asset_digest,
                asset_format,
            )
            .is_some()
        })
        .await
        .map_err(|e| format!("任务执行失败: {}", e))?
    };

    if !reusable {
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).map_err(|e| format!("创建临时目录失败: {}", e))?;

        let download_url = apply_mirror(&mirror, &asset_url);
        let archive_path = downloaded_asset_path(&staging, asset_format);
        download_asset(
            &*ctx.progress,
            CORE_PROGRESS_EVENT,
            &download_url,
            asset_size,
            &archive_path,
        )
        .await
        .map_err(cleanup)?;

        emit_progress(&*ctx.progress, CORE_PROGRESS_EVENT, "extract", 0, 0);
        let files_dir = files_dir.clone();
        tokio::task::spawn_blocking(move || {
            prepare_core_file(&archive_path, &files_dir, &asset_digest, asset_format)
        })
        .await
        .map_err(|e| format!("任务执行失败: {}", e))
        .and_then(|r| r)
        .map_err(cleanup)?;
    }

    let version = probe_core_version(&staged_bin).await.map_err(cleanup)?;
    let executable_hash = sha256_file(&staged_bin).map_err(cleanup)?;

    let prev_status = crate::macos::status(ctx).await.ok();
    let restart_config = prev_status
        .filter(|s| s.state == "running" && s.pid.is_some() && !s.config_path.is_empty())
        .map(|s| s.config_path);

    if restart_config.is_some() {
        crate::macos::stop(ctx).await.map_err(cleanup)?;
    }

    emit_progress(&*ctx.progress, CORE_PROGRESS_EVENT, "replace", 0, 0);
    {
        let staged_bin = staged_bin.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            let tmp_dest = target_dir.join(format!(".sing-box-new-{}", std::process::id()));
            std::fs::copy(&staged_bin, &tmp_dest)
                .map_err(|e| format!("复制核心文件失败: {}", e))?;
            std::fs::set_permissions(&tmp_dest, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("设置核心权限失败: {}", e))?;
            if let Err(err) = std::fs::rename(&tmp_dest, &target) {
                let _ = std::fs::remove_file(&tmp_dest);
                return Err(format!("替换核心文件失败: {}", err));
            }
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| format!("任务执行失败: {}", e))
        .and_then(|r| r)
        .map_err(cleanup)?;
    }

    let mut restarted = false;
    if let Some(config_path) = restart_config {
        crate::macos::start(ctx, singbox_path.trim(), &config_path, "")
            .await
            .map_err(cleanup)?;
        restarted = true;
    }

    let _ = std::fs::remove_dir_all(&staging);
    Ok(CoreUpdateResult { version, restarted, warnings: Vec::new(), executable_hash })
}
