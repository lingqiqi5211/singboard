pub mod component;
pub mod elevation;
pub mod helper;
pub mod protected;
pub mod runtime;
pub mod scm;
pub mod source_files;

pub use scm::ServiceStatus;
pub use singboard_service::SERVICE_NAME;

use std::path::PathBuf;

use crate::CoreContext;
use elevation::Operation;

/// Service registered for this panel (the current name, or a legacy one that
/// has not been migrated yet).
pub fn service_name(ctx: &CoreContext) -> Result<String, String> {
    component::current_service_name(&ctx.data_dir)
}

/// SCM state plus uptime from the service host while it is running.
pub async fn status(ctx: &CoreContext) -> Result<ServiceStatus, String> {
    let service_name = service_name(ctx)?;
    let name = service_name.clone();
    let mut status = tokio::task::spawn_blocking(move || scm::query_service_status(&name))
        .await
        .map_err(|e| e.to_string())??;
    if status.state == "running" {
        if let Some(pid) = status.pid {
            status.uptime_seconds = singboard_service::telemetry::query(&service_name, pid).await;
            // Do not attach the previous instance's time across a concurrent restart.
            let latest =
                tokio::task::spawn_blocking(move || scm::query_service_status(&service_name))
                    .await
                    .map_err(|e| e.to_string())??;
            if latest.pid != status.pid || latest.state != status.state {
                return Ok(latest);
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

/// 异常退出时的诊断：服务错误日志最后一行非空内容，缺失时回退为退出码说明。
pub async fn failure_detail(ctx: &CoreContext, exit_code: u32) -> String {
    let log = error_log(ctx).await.ok();
    log.as_deref()
        .and_then(|text| text.lines().rfind(|line| !line.trim().is_empty()))
        .map(|line| line.trim().to_owned())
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
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::Start { service })
        .await
        .map(|_| ())
}

pub async fn stop(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::Stop { service })
        .await
        .map(|_| ())
}

pub async fn restart(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::Restart { service })
        .await
        .map(|_| ())
}

/// Installs (or reconfigures) the service and its logon startup task.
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

pub async fn startup_task_exists(ctx: &CoreContext) -> bool {
    let Ok(service) = service_name(ctx) else {
        return false;
    };
    tokio::task::spawn_blocking(move || scm::startup_task_exists(&service))
        .await
        .unwrap_or(false)
}

pub async fn create_startup_task(
    ctx: &CoreContext,
    startup_delay_seconds: u32,
) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(
        ctx,
        Operation::CreateTask {
            service,
            delay: startup_delay_seconds,
        },
    )
    .await
    .map(|_| ())
}

pub async fn delete_startup_task(ctx: &CoreContext) -> Result<(), String> {
    let service = service_name(ctx)?;
    elevation::request(ctx, Operation::DeleteTask { service })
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
        };
        assert_eq!(failed_exit_code(&status("stopped", 1)), Some(1));
        assert_eq!(failed_exit_code(&status("stopped", 0)), None);
        assert_eq!(failed_exit_code(&status("running", 1)), None);
        assert_eq!(failed_exit_code(&status("not_installed", 0)), None);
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
