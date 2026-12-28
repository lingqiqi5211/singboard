use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::CoreContext;

use super::{
    CORE_PROGRESS_EVENT, CoreAssetFormat, CoreUpdateResult, STAGED_MANIFEST, StagedCore,
    UPDATE_LOCK, apply_mirror, core_asset_hash, download_asset, emit_progress, staged_matches,
    verify_archive,
};

const CORE_EXE_NAME: &str = "sing-box.exe";
/// 解压 / 写入核心文件的总大小上限
const MAX_CORE_EXTRACT_BYTES: u64 = 256 * 1024 * 1024;

/// 压缩包里改过名的核心（如 sing-box-1.14.4.exe），排除安装器 / 更新器之类
fn is_candidate_core_exe(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".exe") else {
        return false;
    };
    if !(stem.starts_with("sing-box") || stem.starts_with("singbox")) {
        return false;
    }
    !stem
        .split(['-', '_', '.'])
        .any(|token| matches!(token, "updater" | "installer" | "setup" | "service"))
}

fn downloaded_asset_path(staging: &Path, asset_format: CoreAssetFormat) -> PathBuf {
    staging.join(match asset_format {
        CoreAssetFormat::Zip => "core.zip",
        CoreAssetFormat::Exe => "core.exe",
        CoreAssetFormat::TarGz => "core.tar.gz",
    })
}

/// 下载与解压产物放在 %TEMP%\singboard（整个目录由核心更新独占，会被清空重建）。
/// 校验与安装共用它，安装才能复用校验解压出来的文件
fn staging_dir() -> PathBuf {
    std::env::temp_dir().join("singboard")
}

fn take_staged(
    staging: &Path,
    asset_url: &str,
    asset_size: u64,
    asset_digest: &str,
    asset_format: CoreAssetFormat,
) -> Option<Vec<String>> {
    if !staged_matches(staging, asset_url, asset_size, asset_digest, asset_format) {
        return None;
    }
    prepare_core_files(
        &downloaded_asset_path(staging, asset_format),
        &staging.join("files"),
        asset_digest,
        asset_format,
    )
    .ok()
}

/// 从 zip 中解出 sing-box.exe（必需）与随附的 dll 依赖（如 naive 需要的
/// libcronet.dll）。按文件名匹配、平铺写入 staging，不依赖目录结构；
/// 没有 sing-box.exe 时接受唯一一个改过名的核心 exe。返回解出的 dll 文件名列表。
fn extract_core_files(
    zip_path: &Path,
    staging: &Path,
    asset_digest: &str,
) -> Result<Vec<String>, String> {
    use std::io::Read;

    let bytes = verify_archive(zip_path, asset_digest)?;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("读取压缩包失败: {}", e))?;

    let mut exact_exe_index: Option<usize> = None;
    let mut candidate_exe_indices: Vec<usize> = Vec::new();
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
        if name.eq_ignore_ascii_case(CORE_EXE_NAME) {
            exact_exe_index.get_or_insert(i);
        } else if is_candidate_core_exe(name) {
            candidate_exe_indices.push(i);
        }
    }
    let exe_index = exact_exe_index
        .or_else(|| (candidate_exe_indices.len() == 1).then(|| candidate_exe_indices[0]))
        .ok_or_else(|| format!("压缩包内未找到 {}", CORE_EXE_NAME))?;

    if staging.exists() {
        std::fs::remove_dir_all(staging).map_err(|e| format!("清理临时目录失败: {}", e))?;
    }
    std::fs::create_dir_all(staging).map_err(|e| format!("创建临时目录失败: {}", e))?;

    let mut dlls: Vec<String> = Vec::new();
    let mut total_extracted: u64 = 0;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("读取压缩包失败: {}", e))?;
        if entry.is_dir() {
            continue;
        }
        // 只取文件名部分，天然免疫 zip 路径穿越
        let Some(name) = entry.name().rsplit(['/', '\\']).next().map(str::to_string) else {
            continue;
        };
        let dest = if i == exe_index {
            staging.join(CORE_EXE_NAME)
        } else if name.to_ascii_lowercase().ends_with(".dll") {
            if !dlls.iter().any(|existing| existing.eq_ignore_ascii_case(&name)) {
                dlls.push(name.clone());
            }
            staging.join(&name)
        } else {
            continue;
        };
        let remaining = MAX_CORE_EXTRACT_BYTES.saturating_sub(total_extracted);
        let mut out =
            std::fs::File::create(&dest).map_err(|e| format!("写入临时文件失败: {}", e))?;
        let mut limited = entry.take(remaining + 1);
        let written =
            std::io::copy(&mut limited, &mut out).map_err(|e| format!("解压失败: {}", e))?;
        total_extracted = total_extracted.saturating_add(written);
        if total_extracted > MAX_CORE_EXTRACT_BYTES {
            return Err("解压后的核心文件超过大小上限".into());
        }
    }

    Ok(dlls)
}

/// ZIP 和独立 EXE 都先校验发布资产，再重新生成隔离的安装文件目录。
fn prepare_core_files(
    asset_path: &Path,
    files_dir: &Path,
    asset_digest: &str,
    asset_format: CoreAssetFormat,
) -> Result<Vec<String>, String> {
    if asset_format == CoreAssetFormat::Zip {
        return extract_core_files(asset_path, files_dir, asset_digest);
    }
    if asset_format != CoreAssetFormat::Exe {
        return Err("Windows 核心更新仅支持 ZIP 或 EXE 资产".into());
    }
    let expected = core_asset_hash(asset_digest)?;
    let bytes = std::fs::read(asset_path).map_err(|e| format!("读取核心失败: {}", e))?;
    if !format!("{:x}", Sha256::digest(&bytes)).eq_ignore_ascii_case(expected) {
        return Err("核心文件 SHA-256 校验失败，已中止更新".into());
    }
    if bytes.len() as u64 > MAX_CORE_EXTRACT_BYTES {
        return Err("核心文件超过大小上限".into());
    }
    if !bytes.starts_with(b"MZ") {
        return Err("下载的文件不是有效的 Windows 可执行文件".into());
    }
    if files_dir.exists() {
        std::fs::remove_dir_all(files_dir).map_err(|e| format!("清理临时目录失败: {}", e))?;
    }
    std::fs::create_dir_all(files_dir).map_err(|e| format!("创建临时目录失败: {}", e))?;
    std::fs::write(files_dir.join(CORE_EXE_NAME), bytes)
        .map_err(|e| format!("写入临时文件失败: {}", e))?;
    Ok(Vec::new())
}

async fn probe_core_version(exe: &Path) -> Result<String, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new(exe)
            .args(["version"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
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

/// 服务刚停止时文件锁释放有延迟，重试几次（同 helper::deploy_helper）
pub fn retry_io<F: FnMut() -> std::io::Result<()>>(
    attempts: u32,
    mut f: F,
) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..attempts.max(1) {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        match f() {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap())
}

/// 返回资产中 sing-box.exe 的 SHA-256。裸 EXE 资产的 digest 就是核心哈希，
/// 无需下载；ZIP 资产需下载并解压。
/// 用于版本号相同时比对本地核心与上游资产是否一致（缓存未命中时调用）
pub async fn probe_asset_core_hash(
    ctx: &CoreContext,
    asset_url: String,
    asset_size: u64,
    asset_digest: String,
    asset_format: Option<CoreAssetFormat>,
    mirror: Option<String>,
) -> Result<String, String> {
    let asset_format = asset_format.unwrap_or_default();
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
    let zip_path = downloaded_asset_path(&staging, asset_format);
    download_asset(
        &*ctx.progress,
        CORE_PROGRESS_EVENT,
        &download_url,
        asset_size,
        &zip_path,
    )
    .await
    .map_err(cleanup)?;

    emit_progress(&*ctx.progress, CORE_PROGRESS_EVENT, "extract", 0, 0);
    // 解压结果与清单留在 staging：用户确认重新安装时直接取用，不再下载一遍
    let hash = {
        let staging = staging.clone();
        let asset_url = asset_url.clone();
        tokio::task::spawn_blocking(move || {
            let files_dir = staging.join("files");
            prepare_core_files(&zip_path, &files_dir, &asset_digest, asset_format)?;
            let exe_hash = crate::service::helper::sha256_file(&files_dir.join(CORE_EXE_NAME))?;
            let manifest = serde_json::to_string(&StagedCore {
                asset_url,
                asset_size,
                asset_digest,
                asset_format,
            })
            .map_err(|e| format!("写入清单失败: {}", e))?;
            std::fs::write(staging.join(STAGED_MANIFEST), manifest)
                .map_err(|e| format!("写入清单失败: {}", e))?;
            Ok::<String, String>(exe_hash)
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
    let asset_format = asset_format.unwrap_or_default();
    core_asset_hash(&asset_digest)?;
    let service_name = crate::service::component::current_service_name(&ctx.data_dir)?;
    let _guard = UPDATE_LOCK
        .try_lock()
        .map_err(|_| "更新正在进行中".to_string())?;

    // 步骤 0：校验目标路径
    let target = PathBuf::from(singbox_path.trim());
    if singbox_path.trim().is_empty() {
        return Err("请先在服务配置中设置 sing-box 路径".into());
    }
    if !target.parent().is_some_and(|p| p.is_dir()) {
        return Err("sing-box 路径所在目录不存在".into());
    }

    // 临时目录
    let staging = staging_dir();
    let cleanup = |msg: String| {
        let _ = std::fs::remove_dir_all(&staging);
        msg
    };

    let files_dir = staging.join("files");
    let staged_exe = files_dir.join(CORE_EXE_NAME);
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
        })
        .await
        .map_err(|e| format!("任务执行失败: {}", e))?
    };
    let dlls = match reusable {
        Some(dlls) => dlls,
        None => {
            let _ = std::fs::remove_dir_all(&staging);
            std::fs::create_dir_all(&staging).map_err(|e| format!("创建临时目录失败: {}", e))?;

            let download_url = apply_mirror(&mirror, &asset_url);
            let zip_path = downloaded_asset_path(&staging, asset_format);
            download_asset(
                &*ctx.progress,
                CORE_PROGRESS_EVENT,
                &download_url,
                asset_size,
                &zip_path,
            )
            .await
            .map_err(cleanup)?;

            emit_progress(&*ctx.progress, CORE_PROGRESS_EVENT, "extract", 0, 0);
            let files_dir = files_dir.clone();
            tokio::task::spawn_blocking(move || {
                prepare_core_files(&zip_path, &files_dir, &asset_digest, asset_format)
            })
            .await
            .map_err(|e| format!("任务执行失败: {}", e))
            .and_then(|r| r)
            .map_err(cleanup)?
        }
    };

    // 步骤 3：健全性检查（staging 里 dll 就在 exe 旁边，加载依赖不受影响）
    let version = probe_core_version(&staged_exe).await.map_err(cleanup)?;

    // One consent covers replacement, restart and any rollback.
    let mut files = Vec::new();
    for name in std::iter::once("sing-box.exe".to_string()).chain(dlls) {
        let hash = crate::service::helper::sha256_file(&files_dir.join(&name)).map_err(cleanup)?;
        files.push((name, hash));
    }
    emit_progress(&*ctx.progress, CORE_PROGRESS_EVENT, "replace", 0, 0);
    // Cache the verified executable even if the service cannot update the source copy.
    let executable_hash = files[0].1.clone();
    let response = crate::service::elevation::request(
        ctx,
        crate::service::elevation::Operation::UpdateCore {
            service: service_name,
            staging: files_dir,
            target,
            files,
            stop_core: false,
        },
    )
    .await
    .map_err(cleanup)?;
    // 步骤 10：清理
    let _ = std::fs::remove_dir_all(&staging);

    let report: crate::service::runtime::UpdateReport = serde_json::from_value(response)
        .map_err(|e| format!("更新进程返回了无效结果: {e}"))?;
    if let Some(reason) = report.blocked {
        return Err(format!("新核心未通过配置校验，已保留原核心。{reason}"));
    }
    Ok(CoreUpdateResult { version, restarted: report.restarted, warnings: report.warnings, executable_hash })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_CASE: AtomicUsize = AtomicUsize::new(0);
    const ASSET_URL: &str = "https://example.invalid/sing-box.zip";

    struct TestStaging(PathBuf);

    impl TestStaging {
        fn new() -> Self {
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "singboard-core-update-test-{}-{}-{}",
                std::process::id(),
                timestamp,
                NEXT_CASE.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write_archive(&self, exe: &[u8], dll: &[u8]) -> (u64, String) {
            let path = self.0.join("core.zip");
            let file = std::fs::File::create(&path).unwrap();
            let mut archive = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            archive.start_file("release/sing-box.exe", options).unwrap();
            archive.write_all(exe).unwrap();
            archive
                .start_file("release/libcronet.dll", options)
                .unwrap();
            archive.write_all(dll).unwrap();
            archive.finish().unwrap();
            (
                std::fs::metadata(&path).unwrap().len(),
                format!(
                    "sha256:{}",
                    crate::service::helper::sha256_file(&path).unwrap()
                ),
            )
        }

        fn write_manifest(&self, asset_size: u64, asset_digest: &str) {
            let manifest = StagedCore {
                asset_url: ASSET_URL.to_string(),
                asset_size,
                asset_digest: asset_digest.to_string(),
                asset_format: CoreAssetFormat::Zip,
            };
            std::fs::write(
                self.0.join(STAGED_MANIFEST),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
        }
    }

    impl Drop for TestStaging {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn mismatched_archive_is_rejected_before_extracting_any_files() {
        let staging = TestStaging::new();
        let (size, digest) = staging.write_archive(b"trusted exe", b"trusted dll");
        let (altered_size, _) = staging.write_archive(b"changed exe", b"changed dll");
        assert_eq!(size, altered_size);
        let files = staging.0.join("files");

        let error = extract_core_files(&staging.0.join("core.zip"), &files, &digest).unwrap_err();

        assert!(error.contains("SHA-256"));
        assert!(!files.exists());
    }

    #[test]
    fn cached_executable_and_dlls_are_restored_from_the_verified_archive() {
        let staging = TestStaging::new();
        let (size, digest) = staging.write_archive(b"trusted exe", b"trusted dll");
        staging.write_manifest(size, &digest);
        let files = staging.0.join("files");
        std::fs::create_dir(&files).unwrap();
        std::fs::write(files.join(CORE_EXE_NAME), b"changed exe").unwrap();
        std::fs::write(files.join("libcronet.dll"), b"changed dll").unwrap();
        std::fs::write(files.join("untrusted.dll"), b"extra dll").unwrap();

        let dlls = take_staged(&staging.0, ASSET_URL, size, &digest, CoreAssetFormat::Zip).unwrap();

        assert_eq!(dlls, vec!["libcronet.dll"]);
        assert_eq!(
            std::fs::read(files.join(CORE_EXE_NAME)).unwrap(),
            b"trusted exe"
        );
        assert_eq!(
            std::fs::read(files.join("libcronet.dll")).unwrap(),
            b"trusted dll"
        );
        assert!(!files.join("untrusted.dll").exists());
    }

    #[test]
    fn a_manifest_cannot_authorize_an_altered_cached_archive() {
        let staging = TestStaging::new();
        let (size, digest) = staging.write_archive(b"trusted exe", b"trusted dll");
        staging.write_archive(b"changed exe", b"changed dll");
        staging.write_manifest(size, &digest);

        assert!(take_staged(&staging.0, ASSET_URL, size, &digest, CoreAssetFormat::Zip).is_none());
        assert!(!staging.0.join("files").exists());
    }

    #[test]
    fn cached_archive_must_match_the_requested_asset_and_digest() {
        let staging = TestStaging::new();
        let (size, digest) = staging.write_archive(b"trusted exe", b"trusted dll");
        staging.write_manifest(size, &digest);

        assert!(
            take_staged(
                &staging.0,
                "https://example.invalid/other.zip",
                size,
                &digest,
                CoreAssetFormat::Zip,
            )
            .is_none()
        );
        assert!(
            take_staged(
                &staging.0,
                ASSET_URL,
                size + 1,
                &digest,
                CoreAssetFormat::Zip
            )
            .is_none()
        );
        assert!(
            take_staged(
                &staging.0,
                ASSET_URL,
                size,
                &format!("sha256:{}", "0".repeat(64)),
                CoreAssetFormat::Zip,
            )
            .is_none()
        );
        assert!(!staging.0.join("files").exists());
    }

    #[test]
    fn cached_exe_is_verified_and_restores_only_trusted_files() {
        let staging = TestStaging::new();
        let path = downloaded_asset_path(&staging.0, CoreAssetFormat::Exe);
        std::fs::write(&path, b"MZtrusted exe").unwrap();
        let digest = format!(
            "sha256:{}",
            crate::service::helper::sha256_file(&path).unwrap()
        );
        let manifest = StagedCore {
            asset_url: ASSET_URL.into(),
            asset_size: 11,
            asset_digest: digest.clone(),
            asset_format: CoreAssetFormat::Exe,
        };
        std::fs::write(
            staging.0.join(STAGED_MANIFEST),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let files = staging.0.join("files");
        std::fs::create_dir(&files).unwrap();
        std::fs::write(files.join(CORE_EXE_NAME), b"changed exe").unwrap();
        std::fs::write(files.join("untrusted.dll"), b"extra dll").unwrap();
        assert!(take_staged(&staging.0, ASSET_URL, 11, &digest, CoreAssetFormat::Zip).is_none());
        assert_eq!(
            take_staged(&staging.0, ASSET_URL, 11, &digest, CoreAssetFormat::Exe).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            std::fs::read(files.join(CORE_EXE_NAME)).unwrap(),
            b"MZtrusted exe"
        );
        assert!(!files.join("untrusted.dll").exists());
        std::fs::remove_dir_all(&files).unwrap();
        std::fs::write(&path, b"MZchanged exe").unwrap();
        assert!(take_staged(&staging.0, ASSET_URL, 11, &digest, CoreAssetFormat::Exe).is_none());
        assert!(!files.exists());
        assert!(prepare_core_files(&path, &files, "", CoreAssetFormat::Exe).is_err());
    }

    #[test]
    fn legacy_unverified_cache_is_not_reused() {
        let staging = TestStaging::new();
        let (size, digest) = staging.write_archive(b"trusted exe", b"trusted dll");
        let legacy_manifest = serde_json::json!({
            "assetUrl": ASSET_URL,
            "assetSize": size,
            "exeHash": "unverified",
            "dlls": ["libcronet.dll"],
        });
        std::fs::write(
            staging.0.join(STAGED_MANIFEST),
            serde_json::to_vec(&legacy_manifest).unwrap(),
        )
        .unwrap();

        assert!(take_staged(&staging.0, ASSET_URL, size, &digest, CoreAssetFormat::Zip).is_none());
        assert!(!staging.0.join("files").exists());
    }

    #[test]
    fn renamed_zip_exe_is_staged_as_sing_box_exe() {
        let staging = TestStaging::new();
        let write = |entries: &[&str]| {
            let path = staging.0.join("core.zip");
            let mut archive = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for name in entries {
                archive.start_file(*name, options).unwrap();
                archive.write_all(name.as_bytes()).unwrap();
            }
            archive.finish().unwrap();
            format!(
                "sha256:{}",
                crate::service::helper::sha256_file(&path).unwrap()
            )
        };
        let files = staging.0.join("files");
        let zip = staging.0.join("core.zip");

        let digest = write(&["dist/sing-box-1.14.4.exe", "dist/sing-box-updater.exe"]);
        extract_core_files(&zip, &files, &digest).unwrap();
        assert_eq!(
            std::fs::read(files.join(CORE_EXE_NAME)).unwrap(),
            b"dist/sing-box-1.14.4.exe"
        );

        let digest = write(&["sing-box-a.exe", "sing-box-b.exe"]);
        assert!(extract_core_files(&zip, &files, &digest).is_err());
    }
}
