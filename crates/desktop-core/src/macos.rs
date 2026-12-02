//! macOS process lifecycle and Clash API probe for `sing-box`.

mod launchd;

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::CoreContext;

pub const API_READY_ATTEMPTS: u32 = 3;
pub const API_NOT_READY: &str = "核心启动操作已完成，当前 API 暂未就绪。请检查端点和密钥。";
pub const API_URL_INVALID: &str = "核心已启动，API 地址无效";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatus {
    pub installed: bool,
    pub state: String,
    pub pid: Option<u32>,
    pub uptime_seconds: Option<u64>,
    pub exit_code: u32,
    pub singbox_path: String,
    pub config_path: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedRuntime {
    pid: u32,
    started_at_unix: u64,
    singbox_path: String,
    config_path: String,
}

struct ManagedChild {
    pid: u32,
    started_at_unix: u64,
    singbox_path: String,
    config_path: String,
    child: Option<Child>,
}

static LIFECYCLE: Mutex<()> = Mutex::new(());
static STATE: Mutex<Option<ManagedChild>> = Mutex::new(None);
static LAST_EXIT_CODE: Mutex<Option<u32>> = Mutex::new(None);

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn runtime_file(data_dir: &Path) -> PathBuf {
    data_dir.join("core-runtime.json")
}

fn launchd_runtime_file(data_dir: &Path) -> PathBuf {
    data_dir.join("launchd-runtime.json")
}

fn logs_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

fn stdout_log_path(data_dir: &Path) -> PathBuf {
    logs_dir(data_dir).join("sing-box.log")
}

fn stderr_log_path(data_dir: &Path) -> PathBuf {
    logs_dir(data_dir).join("sing-box-error.log")
}

fn log_paths(data_dir: &Path) -> [PathBuf; 2] {
    if launchd_runtime_file(data_dir).is_file() && launchd::stderr_path().is_file() {
        [launchd::stdout_path(), launchd::stderr_path()]
    } else {
        [stdout_log_path(data_dir), stderr_log_path(data_dir)]
    }
}

fn save_runtime(path: &Path, entry: &PersistedRuntime) {
    if let Ok(json) = serde_json::to_string_pretty(entry) {
        let _ = std::fs::write(path, json);
    }
}

fn clear_runtime(data_dir: &Path) {
    let _ = std::fs::remove_file(runtime_file(data_dir));
}

fn load_runtime(path: &Path) -> Option<PersistedRuntime> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn is_pid_singbox(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let alive = unsafe { libc::kill(pid as i32, 0) == 0 };
    if !alive {
        // EPERM means process exists under another user; treat as alive only if ps confirms sing-box
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
            return false;
        }
    }
    let Ok(output) = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let comm = String::from_utf8_lossy(&output.stdout);
    let name = Path::new(comm.trim())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name == "sing-box" || name == "singbox"
}

fn read_tail(path: &Path, max_bytes: usize) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let slice = if bytes.len() > max_bytes {
        &bytes[bytes.len() - max_bytes..]
    } else {
        &bytes
    };
    String::from_utf8_lossy(slice).into_owned()
}

pub fn failed_exit_code(status: &ServiceStatus) -> Option<u32> {
    (status.state == "stopped" && status.exit_code != 0).then_some(status.exit_code)
}

pub async fn failure_detail(ctx: &CoreContext, exit_code: u32) -> String {
    let log = error_log(ctx).await.ok();
    log.as_deref()
        .and_then(|text| text.lines().rfind(|line| !line.trim().is_empty()))
        .map(|line| line.trim().to_owned())
        .unwrap_or_else(|| format!("核心退出码 {exit_code}"))
}

pub async fn error_log(ctx: &CoreContext) -> Result<String, String> {
    let [_, path] = log_paths(&ctx.data_dir);
    tokio::task::spawn_blocking(move || Ok(read_tail(&path, 64 * 1024)))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn runtime_log(ctx: &CoreContext) -> Result<String, String> {
    let [path, _] = log_paths(&ctx.data_dir);
    tokio::task::spawn_blocking(move || Ok(read_tail(&path, 64 * 1024)))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn clear_logs(ctx: &CoreContext) -> Result<(), String> {
    let paths = log_paths(&ctx.data_dir);
    tokio::task::spawn_blocking(move || {
        for path in paths {
            if path.exists() {
                std::fs::write(&path, b"").map_err(|e| format!("清空日志失败: {e}"))?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

pub async fn status(ctx: &CoreContext) -> Result<ServiceStatus, String> {
    let data_dir = ctx.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        if let Some(job) = launchd::status()? {
            let entry = load_runtime(&launchd_runtime_file(&data_dir));
            return Ok(ServiceStatus {
                installed: true,
                state: if job.pid.is_some() {
                    "running"
                } else {
                    "stopped"
                }
                .into(),
                pid: job.pid,
                uptime_seconds: job.pid.and_then(|_| {
                    entry
                        .as_ref()
                        .map(|entry| now_unix().saturating_sub(entry.started_at_unix))
                }),
                exit_code: if job.pid.is_some() { 0 } else { job.exit_code },
                singbox_path: entry
                    .as_ref()
                    .map(|entry| entry.singbox_path.clone())
                    .unwrap_or_default(),
                config_path: entry.map(|entry| entry.config_path).unwrap_or_default(),
            });
        }
        Ok(query_status_blocking(&data_dir))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn query_status_blocking(data_dir: &Path) -> ServiceStatus {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut exit_code = *LAST_EXIT_CODE.lock().unwrap_or_else(|e| e.into_inner());

    if let Some(entry) = guard.as_mut() {
        let alive = match entry.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => {
                    let code = status.code().unwrap_or(1) as u32;
                    if code != 0 {
                        *LAST_EXIT_CODE.lock().unwrap_or_else(|e| e.into_inner()) = Some(code);
                        exit_code = Some(code);
                    }
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            },
            None => is_pid_singbox(entry.pid),
        };
        if alive {
            return ServiceStatus {
                installed: true,
                state: "running".into(),
                pid: Some(entry.pid),
                uptime_seconds: Some(now_unix().saturating_sub(entry.started_at_unix)),
                exit_code: 0,
                singbox_path: entry.singbox_path.clone(),
                config_path: entry.config_path.clone(),
            };
        }
        *guard = None;
        clear_runtime(data_dir);
    } else if let Some(persisted) = load_runtime(&runtime_file(data_dir)) {
        if is_pid_singbox(persisted.pid) {
            let pid = persisted.pid;
            let started = persisted.started_at_unix;
            let singbox_path = persisted.singbox_path.clone();
            let config_path = persisted.config_path.clone();
            *guard = Some(ManagedChild {
                pid,
                started_at_unix: started,
                singbox_path: singbox_path.clone(),
                config_path: config_path.clone(),
                child: None,
            });
            return ServiceStatus {
                installed: true,
                state: "running".into(),
                pid: Some(pid),
                uptime_seconds: Some(now_unix().saturating_sub(started)),
                exit_code: 0,
                singbox_path,
                config_path,
            };
        }
        clear_runtime(data_dir);
    }

    ServiceStatus {
        installed: true,
        state: "stopped".into(),
        pid: None,
        uptime_seconds: None,
        exit_code: exit_code.unwrap_or(0),
        singbox_path: String::new(),
        config_path: String::new(),
    }
}

fn resolve_working_dir(
    working_dir: &str,
    config_path: &Path,
    fallback: &Path,
) -> Result<PathBuf, String> {
    let trimmed = working_dir.trim();
    if !trimmed.is_empty() {
        let dir = PathBuf::from(trimmed);
        if !dir.is_dir() {
            return Err(format!("工作目录不存在: {}", dir.display()));
        }
        return Ok(dir);
    }
    Ok(config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(fallback)
        .to_path_buf())
}

pub async fn start(
    ctx: &CoreContext,
    singbox_path: &str,
    config_path: &str,
    working_dir: &str,
) -> Result<(), String> {
    let data_dir = ctx.data_dir.clone();
    let singbox_path = singbox_path.trim().to_string();
    let config_path = config_path.trim().to_string();
    let working_dir = working_dir.trim().to_string();
    tokio::task::spawn_blocking(move || {
        let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        start_blocking(&data_dir, &singbox_path, &config_path, &working_dir)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub async fn stop(ctx: &CoreContext) -> Result<(), String> {
    let data_dir = ctx.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
        launchd::stop()?;
        stop_child(&data_dir)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub async fn restart(
    ctx: &CoreContext,
    singbox_path: &str,
    config_path: &str,
    working_dir: &str,
) -> Result<(), String> {
    start(ctx, singbox_path, config_path, working_dir).await
}

fn start_blocking(
    data_dir: &Path,
    singbox_path: &str,
    config_path: &str,
    working_dir: &str,
) -> Result<(), String> {
    if singbox_path.is_empty() {
        return Err("请先在设置中配置 sing-box 可执行文件路径".into());
    }
    if config_path.is_empty() {
        return Err("未找到有效配置文件".into());
    }
    let core = std::fs::canonicalize(singbox_path)
        .map_err(|e| format!("sing-box 路径无效 ({singbox_path}): {e}"))?;
    if !core.is_file() {
        return Err(format!("sing-box 不是文件: {}", core.display()));
    }
    let config = std::fs::canonicalize(config_path)
        .map_err(|e| format!("配置文件无效 ({config_path}): {e}"))?;
    if !config.is_file() {
        return Err(format!("配置文件不是文件: {}", config.display()));
    }
    let cwd = resolve_working_dir(working_dir, &config, data_dir)?;
    let text = std::fs::read_to_string(&config).map_err(|e| format!("读取配置失败: {e}"))?;
    let options = crate::ruleset::parse_jsonc(&text)?;
    let has_tun = options["inbounds"].as_array().is_some_and(|inbounds| {
        inbounds
            .iter()
            .any(|inbound| inbound["type"].as_str() == Some("tun"))
    });
    if has_tun && unsafe { libc::geteuid() } != 0 {
        let cwd = std::fs::canonicalize(&cwd).map_err(|e| format!("工作目录无效: {e}"))?;
        stop_child(data_dir)?;
        return start_launchd(data_dir, &core, &config, &cwd);
    }

    launchd::stop()?;
    stop_child(data_dir)?;
    match std::fs::remove_file(launchd_runtime_file(data_dir)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("清理核心运行记录失败: {e}")),
    }

    let logs = logs_dir(data_dir);
    std::fs::create_dir_all(&logs).map_err(|e| format!("创建日志目录失败: {e}"))?;
    let stdout = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(stdout_log_path(data_dir))
        .map_err(|e| format!("打开运行日志失败: {e}"))?;
    let stderr = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(stderr_log_path(data_dir))
        .map_err(|e| format!("打开错误日志失败: {e}"))?;

    *LAST_EXIT_CODE.lock().unwrap_or_else(|e| e.into_inner()) = None;

    let mut child = Command::new(&core)
        .args(["run", "-c"])
        .arg(&config)
        .arg("-D")
        .arg(&cwd)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map_err(|e| format!("启动 sing-box 失败: {e}"))?;

    // Give immediate startup errors (bad flag/config/port conflict) a brief chance to surface.
    std::thread::sleep(Duration::from_millis(200));
    if let Ok(Some(status)) = child.try_wait() {
        let code = status.code().unwrap_or(1) as u32;
        *LAST_EXIT_CODE.lock().unwrap_or_else(|e| e.into_inner()) = Some(code.max(1));
        let err_tail = read_tail(&stderr_log_path(data_dir), 8192);
        let detail = err_tail
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .map(str::trim)
            .unwrap_or("sing-box 启动后立即退出");
        return Err(detail.to_string());
    }

    let pid = child.id();
    let started_at_unix = now_unix();
    let core_str = core.to_string_lossy().into_owned();
    let cfg_str = config.to_string_lossy().into_owned();
    save_runtime(
        &runtime_file(data_dir),
        &PersistedRuntime {
            pid,
            started_at_unix,
            singbox_path: core_str.clone(),
            config_path: cfg_str.clone(),
        },
    );
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(ManagedChild {
        pid,
        started_at_unix,
        singbox_path: core_str,
        config_path: cfg_str,
        child: Some(child),
    });
    Ok(())
}

fn start_launchd(data_dir: &Path, core: &Path, config: &Path, cwd: &Path) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| format!("创建面板数据目录失败: {e}"))?;
    launchd::start(core, config, cwd)?;
    save_runtime(
        &launchd_runtime_file(data_dir),
        &PersistedRuntime {
            pid: 0,
            started_at_unix: now_unix(),
            singbox_path: core.to_string_lossy().into_owned(),
            config_path: config.to_string_lossy().into_owned(),
        },
    );

    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(job) = launchd::status()? {
            if job.pid.is_some() {
                return Ok(());
            }
            if job.exit_code != 0 {
                break;
            }
        }
    }
    let log = read_tail(&launchd::stderr_path(), 8192);
    let detail = log
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .map(str::trim);
    Err(detail
        .unwrap_or("macOS 未能启动 sing-box，请检查运行日志")
        .to_owned())
}

fn stop_child(data_dir: &Path) -> Result<(), String> {
    let mut existing = STATE.lock().unwrap_or_else(|e| e.into_inner()).take();
    if existing.is_none() {
        if let Some(persisted) = load_runtime(&runtime_file(data_dir)) {
            if is_pid_singbox(persisted.pid) {
                existing = Some(ManagedChild {
                    pid: persisted.pid,
                    started_at_unix: persisted.started_at_unix,
                    singbox_path: persisted.singbox_path,
                    config_path: persisted.config_path,
                    child: None,
                });
            }
        }
    }
    clear_runtime(data_dir);
    *LAST_EXIT_CODE.lock().unwrap_or_else(|e| e.into_inner()) = None;

    let Some(mut managed) = existing else {
        return Ok(());
    };
    let pid = managed.pid;
    if let Some(mut child) = managed.child.take() {
        if child.try_wait().ok().flatten().is_none() {
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
            for _ in 0..50 {
                if child.try_wait().ok().flatten().is_some() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    } else if is_pid_singbox(pid) {
        let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EPERM) {
                return Err("停止 sing-box 需要更高权限（当前进程可能由 sudo 启动）".into());
            }
        }
        for _ in 0..50 {
            if !is_pid_singbox(pid) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }
    Ok(())
}

pub async fn wait_api_ready(api_url: &str, secret: &str) -> Result<String, String> {
    probe_api_version(
        api_url,
        secret,
        API_READY_ATTEMPTS,
        Duration::from_millis(700),
        Duration::from_secs(2),
    )
    .await
}

pub async fn is_api_reachable(api_url: &str, secret: &str) -> bool {
    probe_api_version(
        api_url,
        secret,
        1,
        Duration::ZERO,
        Duration::from_millis(500),
    )
    .await
    .is_ok()
}

async fn probe_api_version(
    api_url: &str,
    secret: &str,
    attempts: u32,
    interval: Duration,
    timeout: Duration,
) -> Result<String, String> {
    let base = api_url.trim().trim_end_matches('/');
    reqwest::Url::parse(base)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
        .ok_or_else(|| API_URL_INVALID.to_string())?;
    let url =
        reqwest::Url::parse(&format!("{base}/version")).map_err(|_| API_URL_INVALID.to_string())?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|_| API_NOT_READY.to_string())?;
    #[derive(Deserialize)]
    struct VersionResp {
        version: String,
    }
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(interval).await;
        }
        let mut request = client.get(url.clone());
        if !secret.is_empty() {
            request = request.bearer_auth(secret);
        }
        let Ok(response) = request.send().await else {
            continue;
        };
        if !response.status().is_success() {
            continue;
        }
        if let Ok(body) = response.json::<VersionResp>().await {
            return Ok(body.version);
        }
    }
    Err(API_NOT_READY.into())
}
