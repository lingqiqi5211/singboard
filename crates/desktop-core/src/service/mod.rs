pub mod component;
pub mod elevation;
pub mod helper;
mod install;
mod managed;
pub mod protected;
pub mod runtime;
pub mod scm;
pub mod snapshot;
pub mod source_files;

pub use scm::ServiceStatus;
pub use singboard_service::SERVICE_NAME;
pub use singboard_service::params::{AutostartConfig, DEFAULT_AUTOSTART_DELAY_SECONDS};

use std::path::{Path, PathBuf};

use singboard_service::control::{self, ClientError, CoreLifecycleState};
use singboard_service::params;

use crate::CoreContext;
use elevation::Operation;

/// Service registered for this panel (the current name, or a legacy one that
/// has not been migrated yet).
pub fn service_name(ctx: &CoreContext) -> Result<String, String> {
    component::current_service_name(&ctx.data_dir)
}

async fn query_running_daemon(ctx: &CoreContext) -> Result<(String, Option<u32>, String), String> {
    let data_dir = ctx.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let name = component::current_service_name(&data_dir)?;
        let status = scm::query_service_status(&name)?;
        let pid = if status.state == "running" {
            status.pid
        } else {
            None
        };
        Ok::<_, String>((name, pid, status.state))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Core lifecycle state queried from the resident service daemon when available,
/// falling back to legacy SCM + telemetry polling for pre-v2.0 service hosts.
pub async fn status(ctx: &CoreContext) -> Result<ServiceStatus, String> {
    let service_name = service_name(ctx)?;
    let name = service_name.clone();
    let mut status = tokio::task::spawn_blocking(move || scm::query_service_status(&name))
        .await
        .map_err(|e| e.to_string())??;
    if status.state == "running" {
        if let Some(pid) = status.pid {
            match control::get_status(&service_name, pid).await {
                Ok(live) => {
                    return Ok(match live.core_state {
                        CoreLifecycleState::Stopped => ServiceStatus {
                            state: "stopped".into(),
                            pid: None,
                            uptime_seconds: None,
                            exit_code: 0,
                            last_error: None,
                            startup_progress: None,
                        },
                        CoreLifecycleState::Starting => ServiceStatus {
                            state: "starting".into(),
                            pid: live.core_pid,
                            uptime_seconds: None,
                            exit_code: 0,
                            last_error: None,
                            startup_progress: live.last_startup_warning,
                        },
                        CoreLifecycleState::Running => ServiceStatus {
                            state: "running".into(),
                            pid: live.core_pid.or(Some(pid)),
                            uptime_seconds: live.uptime_seconds,
                            exit_code: 0,
                            last_error: None,
                            startup_progress: None,
                        },
                        CoreLifecycleState::Stopping => ServiceStatus {
                            state: "stopping".into(),
                            pid: live.core_pid,
                            uptime_seconds: live.uptime_seconds,
                            exit_code: 0,
                            last_error: None,
                            startup_progress: None,
                        },
                        CoreLifecycleState::Failed => {
                            let err = live
                                .last_error
                                .as_deref()
                                .and_then(summarize_error_detail)
                                .unwrap_or_else(|| "核心运行异常退出".into());
                            ServiceStatus {
                                state: "stopped".into(),
                                pid: None,
                                uptime_seconds: None,
                                exit_code: 1,
                                last_error: Some(err),
                                startup_progress: None,
                            }
                        }
                    });
                }
                Err(ClientError::Unavailable(_)) => {
                    status.uptime_seconds =
                        singboard_service::telemetry::query(&service_name, pid).await;
                    // Do not attach the previous instance's time across a concurrent restart.
                    let latest =
                        tokio::task::spawn_blocking(move || scm::query_service_status(&service_name))
                            .await
                            .map_err(|e| e.to_string())??;
                    if latest.pid != status.pid || latest.state != status.state {
                        return Ok(latest);
                    }
                }
                Err(_) => {}
            }
        }
    }
    Ok(status)
}

/// 服务已停止且退出码非 0 时视为异常退出（服务宿主在核心崩溃时以非 0 退出码停止）。
/// 返回退出码，供 UI 显示 Failed 状态。
pub fn failed_exit_code(status: &ServiceStatus) -> Option<u32> {
    (status.state == "stopped" && status.exit_code != 0).then_some(status.exit_code)
}

/// 从崩溃 stderr/日志中提炼最有诊断价值的摘要：优先取 Go `panic:` 或 `FATAL` 行，
/// 否则回退到最后一行非空输出。
pub(crate) fn summarize_error_detail(text: &str) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    if let Some(pos) = lines.iter().position(|line| line.contains("panic:")) {
        return Some(lines[pos].to_owned());
    }
    if let Some(line) = lines.iter().rev().find(|line| line.contains("FATAL")) {
        return Some((*line).to_owned());
    }
    lines.last().map(|line| (*line).to_owned())
}

/// 异常退出时的诊断：提炼服务错误日志的关键错误行，缺失时回退为退出码说明。
pub async fn failure_detail(ctx: &CoreContext, exit_code: u32) -> String {
    let log = error_log(ctx).await.ok();
    log.as_deref()
        .and_then(summarize_error_detail)
        .unwrap_or_else(|| format!("服务退出码 {exit_code}"))
}

pub const API_READY_ATTEMPTS: u32 = 3;
pub const API_NOT_READY: &str = "核心启动操作已完成，当前 API 暂未就绪。请检查端点和密钥。";
pub const API_URL_INVALID: &str = "核心已启动，API 地址无效";

/// 启动 / 重启成功后确认 Clash API 可用：最多 3 次 `GET {api_url}/version`，
/// 每次 2 秒超时、间隔 700 毫秒。成功返回核心版本号；失败返回可直接展示的说明
/// （[`API_URL_INVALID`] 或 [`API_NOT_READY`]）。
pub async fn wait_api_ready(api_url: &str, secret: &str) -> Result<String, String> {
    probe_api_version(
        api_url,
        secret,
        API_READY_ATTEMPTS,
        std::time::Duration::from_millis(700),
    )
    .await
}

async fn probe_api_version(
    api_url: &str,
    secret: &str,
    attempts: u32,
    interval: std::time::Duration,
) -> Result<String, String> {
    let base = api_url.trim().trim_end_matches('/');
    // 先校验端点本身，避免 "http://" 拼接后把 version 当成主机名
    reqwest::Url::parse(base)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
        .ok_or_else(|| API_URL_INVALID.to_string())?;
    let url = reqwest::Url::parse(&format!("{base}/version"))
        .map_err(|_| API_URL_INVALID.to_string())?;
    // 本地 API 不走系统代理
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .map_err(|_| API_NOT_READY.to_string())?;
    #[derive(serde::Deserialize)]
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

pub async fn start(ctx: &CoreContext) -> Result<(), String> {
    let (service, daemon_pid, _) = query_running_daemon(ctx).await?;
    if let Some(pid) = daemon_pid {
        match control::start_core(&service, pid).await {
            Ok(status) => return install::confirm_start(status),
            Err(ClientError::Unavailable(_)) => {}
            Err(ClientError::Rejected(msg) | ClientError::Protocol(msg)) => return Err(msg),
        }
    }
    elevation::request(ctx, Operation::Start { service })
        .await
        .map(|_| ())
}

pub async fn stop(ctx: &CoreContext) -> Result<(), String> {
    let (service, daemon_pid, _) = query_running_daemon(ctx).await?;
    if let Some(pid) = daemon_pid {
        match control::stop_core(&service, pid).await {
            Ok(_) => return Ok(()),
            Err(ClientError::Unavailable(_)) => {}
            Err(ClientError::Rejected(msg) | ClientError::Protocol(msg)) => return Err(msg),
        }
    }
    elevation::request(ctx, Operation::Stop { service })
        .await
        .map(|_| ())
}

pub async fn restart(ctx: &CoreContext) -> Result<(), String> {
    let (service, daemon_pid, _) = query_running_daemon(ctx).await?;
    if let Some(pid) = daemon_pid {
        match control::restart_core(&service, pid).await {
            Ok(status) => return install::confirm_start(status),
            Err(ClientError::Unavailable(_)) => {}
            Err(ClientError::Rejected(msg) | ClientError::Protocol(msg)) => return Err(msg),
        }
    }
    elevation::request(ctx, Operation::Restart { service })
        .await
        .map(|_| ())
}

pub async fn use_config(ctx: &CoreContext, config: &Path) -> Result<(), String> {
    let (service, daemon_pid, scm_state) = query_running_daemon(ctx).await?;
    if scm_state == "not_installed" {
        return Ok(());
    }
    if let Some(pid) = daemon_pid {
        let path_str = config.to_string_lossy().to_string();
        match control::use_config(&service, pid, &path_str).await {
            Ok(_) => return Ok(()),
            Err(ClientError::Unavailable(_)) => {}
            Err(ClientError::Rejected(msg) | ClientError::Protocol(msg)) => return Err(msg),
        }
    }
    elevation::request(
        ctx,
        Operation::UseConfig {
            service,
            config: config.to_path_buf(),
        },
    )
    .await
    .map(|_| ())
}

/// Installs (or reconfigures) the service and its autostart parameters.
/// An empty `working_dir` means the config file's directory.
pub async fn install(
    ctx: &CoreContext,
    singbox_path: &str,
    config_path: &str,
    working_dir: &str,
    startup_delay_seconds: u32,
) -> Result<(), String> {
    let core = std::fs::canonicalize(singbox_path).map_err(|e| format!("核心路径无效: {e}"))?;
    let config = PathBuf::from(config_path);
    let working_dir = if working_dir.trim().is_empty() {
        config.parent().ok_or("配置路径无效")?.to_path_buf()
    } else {
        std::fs::canonicalize(working_dir).map_err(|e| format!("工作目录无效: {e}"))?
    };
    elevation::request(
        ctx,
        Operation::Install {
            service: SERVICE_NAME.into(),
            core,
            config,
            working_dir,
            delay: startup_delay_seconds,
        },
    )
    .await
    .map(|_| ())
}

pub async fn uninstall(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::Uninstall { service })
        .await
        .map(|_| ())
}

/// Migrates a legacy service or redeploys an outdated helper. Only a
/// successful result is cached per process, so a cancelled UAC prompt can be
/// retried later. Returns `ok`, `updated` or `migrated`.
pub async fn component_sync(ctx: &CoreContext) -> Result<String, String> {
    component::sync(ctx).await
}

pub fn autostart_enabled_for(service_name: &str) -> bool {
    params::read_autostart_config(service_name)
        .map(|cfg| cfg.enabled)
        .unwrap_or_else(|| scm::startup_task_exists(service_name))
}

pub async fn autostart_enabled(ctx: &CoreContext) -> bool {
    let Ok(service) = service_name(ctx) else {
        return false;
    };
    tokio::task::spawn_blocking(move || autostart_enabled_for(&service))
        .await
        .unwrap_or(false)
}

pub async fn set_autostart(
    ctx: &CoreContext,
    enabled: bool,
    startup_delay_seconds: u32,
) -> Result<(), String> {
    let (service, daemon_pid, _) = query_running_daemon(ctx).await?;
    if let Some(pid) = daemon_pid {
        match control::set_autostart(&service, pid, enabled, startup_delay_seconds).await {
            Ok(_) => return Ok(()),
            Err(ClientError::Unavailable(_)) => {}
            Err(ClientError::Rejected(msg) | ClientError::Protocol(msg)) => return Err(msg),
        }
    }
    elevation::request(
        ctx,
        Operation::SetAutostart {
            service,
            enabled,
            delay: startup_delay_seconds,
        },
    )
    .await
    .map(|_| ())
}

pub async fn error_log(ctx: &CoreContext) -> Result<String, String> {
    let service = service_name(ctx)?;
    tokio::task::spawn_blocking(move || scm::read_service_error_log(&service))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::time::Duration;

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn failed_exit_code_only_for_stopped_services_with_nonzero_code() {
        let status = |state: &str, exit_code| ServiceStatus {
            state: state.into(),
            pid: None,
            uptime_seconds: None,
            exit_code,
            last_error: None,
            startup_progress: None,
        };
        assert_eq!(failed_exit_code(&status("stopped", 1)), Some(1));
        assert_eq!(failed_exit_code(&status("stopped", 0)), None);
        assert_eq!(failed_exit_code(&status("running", 1)), None);
        assert_eq!(failed_exit_code(&status("not_installed", 0)), None);
    }

    #[test]
    fn summarize_error_detail_prefers_panic_or_fatal_over_stack_tail() {
        let go_panic = "INFO started\npanic: incoherent Windows version\n\ngoroutine 1 [running]:\nmain.main()\n\tmain.go:10 +0x1a\n";
        assert_eq!(
            summarize_error_detail(go_panic).as_deref(),
            Some("panic: incoherent Windows version")
        );
        let fatal = "INFO booting\n+0800 FATAL[0000] decode config: bad field\nclosing...\n";
        assert_eq!(
            summarize_error_detail(fatal).as_deref(),
            Some("+0800 FATAL[0000] decode config: bad field")
        );
        assert_eq!(
            summarize_error_detail("line 1\nline 2\n").as_deref(),
            Some("line 2")
        );
        assert_eq!(summarize_error_detail("   \n\t "), None);
    }

    #[test]
    fn api_readiness_rejects_invalid_urls() {
        for url in ["", "not a url", "ftp://127.0.0.1:9090", "http://"] {
            assert_eq!(
                block_on(probe_api_version(url, "", 1, Duration::ZERO)).unwrap_err(),
                API_URL_INVALID
            );
        }
    }

    #[test]
    fn api_readiness_reports_not_ready_when_nothing_listens() {
        // 绑定后立即释放，得到一个无人监听的回环端口
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("http://127.0.0.1:{port}");
        assert_eq!(
            block_on(probe_api_version(&url, "", 2, Duration::from_millis(10))).unwrap_err(),
            API_NOT_READY
        );
    }

    #[test]
    fn api_readiness_returns_version_and_sends_bearer_secret() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 2048];
            let size = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..size]).to_string();
            let body = r#"{"version":"sing-box 1.14.4"}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            request
        });
        let url = format!("http://127.0.0.1:{port}/");
        assert_eq!(
            block_on(probe_api_version(&url, "test-secret", 1, Duration::ZERO)).unwrap(),
            "sing-box 1.14.4"
        );
        let request = server.join().unwrap();
        assert!(request.starts_with("GET /version "));
        assert!(request.to_ascii_lowercase().contains("authorization: bearer test-secret"));
    }
}
