#[cfg(not(target_os = "android"))]
pub fn sha256_file(path: &std::path::Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("打开文件 {} 失败: {}", path.display(), e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取文件 {} 失败: {}", path.display(), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub async fn get_file_hash(path: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        let path = std::path::Path::new(&path);
        #[cfg(not(target_os = "android"))]
        return sha256_file(path);
        #[cfg(target_os = "android")]
        return crate::root::fs::sha256(path);
    })
    .await
    .map_err(|e| format!("任务执行失败: {}", e))?
}

#[cfg(not(target_os = "android"))]
pub async fn get_singbox_version(singbox_path: String) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(&singbox_path);
    cmd.args(["version"]);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW (Windows-only function)
    let output = cmd
        .output()
        .await
        .map_err(|e| format!("Failed to run sing-box version: {}", e))?;

    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout.lines().next().unwrap_or("unknown").to_string())
    } else {
        Err("Failed to get version".into())
    }
}

#[cfg(target_os = "android")]
pub async fn get_singbox_version(singbox_path: String) -> Result<String, String> {
    use crate::root::{self, quote};

    let output = root::run_async(format!("{} version", quote(&singbox_path)))
        .await
        .map_err(|e| format!("Failed to run sing-box version: {}", e))?;
    Ok(output.lines().next().unwrap_or("unknown").to_string())
}
