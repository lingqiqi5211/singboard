use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

pub(super) struct Job {
    pub pid: Option<u32>,
    pub exit_code: u32,
}

fn label() -> String {
    format!("io.github.yuu518.singboard.core.{}", unsafe {
        libc::getuid()
    })
}

fn target() -> String {
    format!("system/{}", label())
}

fn runtime_dir() -> PathBuf {
    Path::new("/private/var/run").join(label())
}

pub(super) fn stdout_path() -> PathBuf {
    runtime_dir().join("sing-box.log")
}

pub(super) fn stderr_path() -> PathBuf {
    runtime_dir().join("sing-box-error.log")
}

pub(super) fn status() -> Result<Option<Job>, String> {
    let output = Command::new("/bin/launchctl")
        .args(["print", &target()])
        .output()
        .map_err(|e| format!("读取 sing-box 服务状态失败: {e}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        if output.status.code() == Some(113) || detail.contains("Could not find service") {
            return Ok(None);
        }
        return Err(format!("读取 sing-box 服务状态失败: {}", detail.trim()));
    }
    Ok(Some(parse_status(&String::from_utf8_lossy(&output.stdout))))
}

fn parse_status(text: &str) -> Job {
    let mut pid = None;
    let mut exit_code = 0;
    for line in text.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("pid = ") {
            pid = value.parse().ok();
        } else if let Some(value) = line.strip_prefix("last exit code = ") {
            exit_code = value.parse().unwrap_or(0);
        } else if line.starts_with("last terminating signal = ") {
            exit_code = 1;
        }
    }
    Job { pid, exit_code }
}

fn quote_shell(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

fn administer(script: &str) -> Result<(), String> {
    let output = Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv\n do shell script (item 1 of argv) with administrator privileges\nend run",
            "--",
            script,
        ])
        .output()
        .map_err(|e| format!("请求 macOS 管理员授权失败: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    if detail.contains("(-128)") {
        return Err("已取消 macOS 管理员授权".into());
    }
    Err(format!("管理 sing-box 服务失败: {}", detail.trim()))
}

pub(super) fn start(core: &Path, config: &Path, cwd: &Path) -> Result<(), String> {
    let path = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("路径含有无效的 UTF-8 字符: {}", path.display()))
    };
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    let core = path(core)?;
    let config = path(config)?;
    let cwd = path(cwd)?;
    let plist = json!({
        "Label": label(),
        "ProgramArguments": [core.as_str(), "run", "-c", config.as_str(), "-D", cwd.as_str()],
        "WorkingDirectory": cwd,
        "RunAtLoad": true,
        // sing-box uses these values to give generated cache files back to the user.
        "EnvironmentVariables": { "SUDO_UID": uid.to_string(), "SUDO_GID": gid.to_string() },
        "StandardOutPath": stdout_path(),
        "StandardErrorPath": stderr_path(),
    });
    // The system job and log paths live under a root-owned directory. The panel
    // can access its own log files, but cannot replace the directory entries.
    administer(&format!(
        r#"set -eu
job_dir={dir}
target={target}
/usr/bin/install -d -o root -g wheel -m 0711 "$job_dir"
temp=$(/usr/bin/mktemp -d "$job_dir/load.XXXXXXXX")
job="$temp/core.plist"
trap '/bin/rm -f "$job"; /bin/rmdir "$temp"' EXIT
/usr/bin/printf '%s' {plist} | /usr/bin/plutil -convert xml1 -o "$job" -- -
if /bin/launchctl print "$target" >/dev/null 2>&1; then
    /bin/launchctl bootout "$target"
fi
/usr/bin/install -o {uid} -m 0600 /dev/null {stdout}
/usr/bin/install -o {uid} -m 0600 /dev/null {stderr}
/bin/launchctl bootstrap system "$job""#,
        dir = quote_shell(&path(&runtime_dir())?),
        target = quote_shell(&target()),
        stdout = quote_shell(&path(&stdout_path())?),
        stderr = quote_shell(&path(&stderr_path())?),
        plist = quote_shell(&plist.to_string()),
    ))
}

pub(super) fn stop() -> Result<(), String> {
    if status()?.is_none() {
        return Ok(());
    }
    administer(&format!(
        "/bin/launchctl bootout {}",
        quote_shell(&target())
    ))
}
