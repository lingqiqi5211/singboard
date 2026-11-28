//! Clash API client (port of `api/index.ts`, `api/websocket.ts`, `utils/requestError.ts`).
//!
//! REST calls run on the shared tokio runtime; await them from gpui tasks via
//! the returned futures. WebSocket subscriptions reconnect forever with the
//! same backoff as the Vue panel (1s → ×1.5 → 10s max, 4s connect timeout).

use std::time::Duration;

use futures::{SinkExt, StreamExt, channel::mpsc};
use gpui::App;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use crate::runtime;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(15_000);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Endpoint {
    pub url: String,
    pub secret: String,
}

impl Endpoint {
    pub fn current(cx: &App) -> Self {
        super::appcfg::with(cx, |c| {
            let a = c.active_api();
            Endpoint { url: a.url.trim_end_matches('/').to_string(), secret: a.secret.clone() }
        })
    }

    /// `host:port` for display.
    pub fn address(&self) -> String {
        host_for_display(&self.url)
    }
}

pub fn host_for_display(url: &str) -> String {
    let u = url.trim();
    let rest = u.split_once("://").map(|(_, r)| r).unwrap_or(u);
    rest.trim_end_matches('/').to_string()
}

fn client() -> &'static reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("http client")
    })
}

#[derive(Clone, Debug)]
pub enum ApiError {
    Status(u16, String),
    Timeout,
    Network,
    Other(String),
}

fn map_reason(body: &str) -> String {
    let collapsed = body.split_whitespace().collect::<Vec<_>>().join(" ");
    match collapsed.as_str() {
        "" => "请求失败".into(),
        "Timeout" => "超时".into(),
        "Unauthorized" => "认证失败，请检查 Clash API 密钥".into(),
        "An error occurred in the delay test" => "测速出错".into(),
        other => other.to_string(),
    }
}

impl ApiError {
    /// Chinese reason text (port of `getRequestErrorReason`).
    pub fn reason(&self) -> String {
        match self {
            ApiError::Status(401, _) => "认证失败 (401)，请检查 Clash API 密钥".into(),
            ApiError::Status(403, _) => "没有权限 (403)".into(),
            ApiError::Status(404, _) => "接口或资源不存在 (404)".into(),
            ApiError::Status(code, body) => {
                let r = map_reason(body);
                if r == "请求失败" { format!("请求失败 ({code})") } else { r }
            }
            ApiError::Timeout => "请求超时".into(),
            ApiError::Network => "无法连接到 Clash API，请确认核心正在运行且地址正确".into(),
            ApiError::Other(m) => if m.is_empty() { "未知错误".into() } else { m.clone() },
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason())
    }
}

fn body_reason(text: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        for k in ["message", "error", "msg"] {
            if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
                return s.to_string();
            }
        }
        if let Some(s) = v.as_str() {
            return s.to_string();
        }
    }
    text.to_string()
}

fn from_reqwest(e: reqwest::Error) -> ApiError {
    if e.is_timeout() {
        ApiError::Timeout
    } else if e.is_connect() || e.is_request() {
        ApiError::Network
    } else {
        ApiError::Other(e.to_string())
    }
}

pub fn encode(s: &str) -> String {
    // encodeURIComponent
    let mut out = String::new();
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn send(
    ep: Endpoint,
    method: reqwest::Method,
    path: String,
    body: Option<Value>,
    timeout: Duration,
) -> Result<String, ApiError> {
    let url = format!("{}{}", ep.url, path);
    let mut req = client().request(method, &url).timeout(timeout);
    if !ep.secret.is_empty() {
        req = req.bearer_auth(&ep.secret);
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await.map_err(from_reqwest)?;
    let status = resp.status();
    let text = resp.text().await.map_err(from_reqwest)?;
    if status.is_success() {
        Ok(text)
    } else {
        Err(ApiError::Status(status.as_u16(), body_reason(&text)))
    }
}

/// Generic request returning parsed JSON (empty body → `Value::Null`).
pub fn request<T: DeserializeOwned + Send + 'static>(
    ep: Endpoint,
    method: reqwest::Method,
    path: impl Into<String>,
    body: Option<Value>,
    timeout: Duration,
) -> impl Future<Output = Result<T, ApiError>> + Send + 'static {
    let path = path.into();
    runtime::io(async move {
        let text = send(ep, method, path, body, timeout).await?;
        let text = if text.trim().is_empty() { "null" } else { text.as_str() };
        serde_json::from_str::<T>(text).map_err(|e| ApiError::Other(format!("返回内容无法识别：{e}")))
    })
}

pub fn get<T: DeserializeOwned + Send + 'static>(
    ep: Endpoint,
    path: impl Into<String>,
) -> impl Future<Output = Result<T, ApiError>> + Send + 'static {
    request(ep, reqwest::Method::GET, path, None, DEFAULT_TIMEOUT)
}

// ---------- typed endpoints ----------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DelayEntry {
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub delay: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Proxy {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub all: Option<Vec<String>>,
    #[serde(default)]
    pub now: Option<String>,
    #[serde(default)]
    pub history: Vec<DelayEntry>,
    #[serde(default)]
    pub udp: Option<bool>,
    #[serde(default)]
    pub xudp: Option<bool>,
    #[serde(default)]
    pub extra: Option<std::collections::HashMap<String, ExtraHistory>>,
    #[serde(rename = "testUrl", default)]
    pub test_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ExtraHistory {
    #[serde(default)]
    pub history: Vec<DelayEntry>,
    #[serde(default)]
    pub alive: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SubscriptionInfo {
    #[serde(rename = "Download", default)]
    pub download: f64,
    #[serde(rename = "Upload", default)]
    pub upload: f64,
    #[serde(rename = "Total", default)]
    pub total: f64,
    #[serde(rename = "Expire", default)]
    pub expire: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ProxyProvider {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub proxies: Vec<Proxy>,
    #[serde(rename = "testUrl", default)]
    pub test_url: Option<String>,
    #[serde(rename = "updatedAt", default)]
    pub updated_at: Option<String>,
    #[serde(rename = "vehicleType", default)]
    pub vehicle_type: String,
    #[serde(rename = "subscriptionInfo", default)]
    pub subscription_info: Option<SubscriptionInfo>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Rule {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub payload: String,
    #[serde(default)]
    pub proxy: String,
    #[serde(default)]
    pub size: Option<i64>,
    /// Only sing-box builds that support temporary rule toggles report these.
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub disabled: Option<bool>,
}

impl Rule {
    /// The toggle handle, if the core exposes one for this rule.
    pub fn toggle_id(&self) -> Option<&str> {
        self.uuid.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    pub fn is_disabled(&self) -> bool {
        self.disabled == Some(true)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RuleProvider {
    #[serde(default)]
    pub behavior: String,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "ruleCount", default)]
    pub rule_count: i64,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(rename = "updatedAt", default)]
    pub updated_at: Option<String>,
    #[serde(rename = "vehicleType", default)]
    pub vehicle_type: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ClashConfigs {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(rename = "mode-list", default)]
    pub mode_list: Option<Vec<String>>,
    #[serde(default)]
    pub modes: Option<Vec<String>>,
    #[serde(rename = "log-level", default)]
    pub log_level: Option<String>,
    #[serde(rename = "allow-lan", default)]
    pub allow_lan: Option<bool>,
    #[serde(default)]
    pub port: Option<i64>,
    #[serde(rename = "mixed-port", default)]
    pub mixed_port: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ConnMetadata {
    #[serde(default)]
    pub network: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(rename = "sourceIP", default)]
    pub source_ip: String,
    #[serde(rename = "destinationIP", default)]
    pub destination_ip: String,
    #[serde(rename = "sourcePort", default)]
    pub source_port: Value,
    #[serde(rename = "destinationPort", default)]
    pub destination_port: Value,
    #[serde(default)]
    pub host: String,
    #[serde(rename = "dnsMode", default)]
    pub dns_mode: String,
    #[serde(default)]
    pub process: String,
    #[serde(rename = "processPath", default)]
    pub process_path: String,
    #[serde(rename = "sniffHost", default)]
    pub sniff_host: String,
}

impl ConnMetadata {
    pub fn port_str(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Connection {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub metadata: ConnMetadata,
    #[serde(default)]
    pub upload: f64,
    #[serde(default)]
    pub download: f64,
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub chains: Vec<String>,
    #[serde(default)]
    pub rule: String,
    #[serde(rename = "rulePayload", default)]
    pub rule_payload: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ConnectionsMsg {
    #[serde(rename = "downloadTotal", default)]
    pub download_total: f64,
    #[serde(rename = "uploadTotal", default)]
    pub upload_total: f64,
    #[serde(default)]
    pub connections: Option<Vec<Connection>>,
    #[serde(default)]
    pub memory: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TrafficMsg {
    #[serde(default)]
    pub up: f64,
    #[serde(default)]
    pub down: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct MemoryMsg {
    #[serde(default)]
    pub inuse: f64,
    #[serde(default)]
    pub oslimit: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct LogMsg {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub payload: String,
}

#[derive(Deserialize)]
struct ProxiesResp {
    #[serde(default)]
    proxies: std::collections::HashMap<String, Proxy>,
}
#[derive(Deserialize)]
struct ProvidersResp<T> {
    #[serde(default = "Default::default")]
    providers: std::collections::HashMap<String, T>,
}
#[derive(Deserialize)]
struct RulesResp {
    #[serde(default)]
    rules: Vec<Rule>,
}
#[derive(Deserialize)]
struct DelayResp {
    #[serde(default)]
    delay: i64,
}
#[derive(Deserialize)]
struct VersionResp {
    #[serde(default)]
    version: String,
}

pub async fn proxies(ep: Endpoint) -> Result<std::collections::HashMap<String, Proxy>, ApiError> {
    Ok(get::<ProxiesResp>(ep, "/proxies").await?.proxies)
}

pub async fn switch_proxy(ep: Endpoint, group: &str, name: &str) -> Result<(), ApiError> {
    request::<Value>(
        ep,
        reqwest::Method::PUT,
        format!("/proxies/{}", encode(group)),
        Some(serde_json::json!({ "name": name })),
        DEFAULT_TIMEOUT,
    )
    .await
    .map(|_| ())
}

pub async fn proxy_delay(ep: Endpoint, name: &str, url: &str, timeout_ms: u64) -> Result<i64, ApiError> {
    let path = format!("/proxies/{}/delay?url={}&timeout={timeout_ms}", encode(name), encode(url));
    // Give the HTTP request a little more room than the core's own timeout.
    let r: DelayResp = request(ep, reqwest::Method::GET, path, None, Duration::from_millis(timeout_ms + 3000)).await?;
    Ok(r.delay)
}

pub async fn proxy_providers(ep: Endpoint) -> Result<std::collections::HashMap<String, ProxyProvider>, ApiError> {
    Ok(get::<ProvidersResp<ProxyProvider>>(ep, "/providers/proxies").await?.providers)
}

pub async fn update_proxy_provider(ep: Endpoint, name: &str) -> Result<(), ApiError> {
    request::<Value>(ep, reqwest::Method::PUT, format!("/providers/proxies/{}", encode(name)), None, Duration::from_secs(120))
        .await
        .map(|_| ())
}

pub async fn rules(ep: Endpoint) -> Result<Vec<Rule>, ApiError> {
    Ok(get::<RulesResp>(ep, "/rules").await?.rules)
}

pub async fn rule_providers(ep: Endpoint) -> Result<Vec<RuleProvider>, ApiError> {
    Ok(get::<ProvidersResp<RuleProvider>>(ep, "/providers/rules").await?.providers.into_values().collect())
}

pub async fn update_rule_provider(ep: Endpoint, name: &str) -> Result<(), ApiError> {
    request::<Value>(ep, reqwest::Method::PUT, format!("/providers/rules/{}", encode(name)), None, Duration::from_secs(120))
        .await
        .map(|_| ())
}

/// Flips a rule's temporary disabled state; the core toggles it, no body is sent.
/// The change lasts until the core restarts or reloads its config.
pub async fn toggle_rule(ep: Endpoint, uuid: &str) -> Result<(), ApiError> {
    request::<Value>(ep, reqwest::Method::PUT, format!("/rules/{}", encode(uuid)), None, DEFAULT_TIMEOUT)
        .await
        .map(|_| ())
}

pub async fn close_connection(ep: Endpoint, id: &str) -> Result<(), ApiError> {
    request::<Value>(ep, reqwest::Method::DELETE, format!("/connections/{id}"), None, DEFAULT_TIMEOUT)
        .await
        .map(|_| ())
}

pub async fn close_all_connections(ep: Endpoint) -> Result<(), ApiError> {
    request::<Value>(ep, reqwest::Method::DELETE, "/connections", None, DEFAULT_TIMEOUT).await.map(|_| ())
}

pub async fn version(ep: Endpoint) -> Result<String, ApiError> {
    let r: VersionResp = request(ep, reqwest::Method::GET, "/version", None, Duration::from_millis(3000)).await?;
    Ok(r.version)
}

pub async fn configs(ep: Endpoint) -> Result<ClashConfigs, ApiError> {
    get(ep, "/configs").await
}

pub async fn patch_configs(ep: Endpoint, body: Value) -> Result<(), ApiError> {
    request::<Value>(ep, reqwest::Method::PATCH, "/configs", Some(body), DEFAULT_TIMEOUT).await.map(|_| ())
}

// ---------- WebSocket ----------

#[derive(Debug)]
pub enum WsEvent {
    Open,
    Message(Value),
    Closed,
}

/// Dropping this stops the subscription.
pub struct WsGuard(tokio::task::JoinHandle<()>);
impl Drop for WsGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn ws_url(ep: &Endpoint, path: &str, params: &[(&str, String)]) -> String {
    let base = if let Some(rest) = ep.url.strip_prefix("http") { format!("ws{rest}") } else { ep.url.clone() };
    let mut q: Vec<String> = Vec::new();
    if !ep.secret.is_empty() {
        q.push(format!("token={}", encode(&ep.secret)));
    }
    for (k, v) in params {
        q.push(format!("{k}={}", encode(v)));
    }
    let mut u = format!("{}{}", base.trim_end_matches('/'), path);
    if !q.is_empty() {
        u.push('?');
        u.push_str(&q.join("&"));
    }
    u
}

/// Subscribe to a Clash websocket stream. `latest_only` debounces messages
/// (100 ms trailing, only the last message in a quiet window is delivered).
pub fn subscribe(
    ep: &Endpoint,
    path: &str,
    params: &[(&str, String)],
    latest_only: bool,
) -> (mpsc::UnboundedReceiver<WsEvent>, WsGuard) {
    let url = ws_url(ep, path, params);
    let (tx, rx) = mpsc::unbounded();
    let handle = runtime::rt().spawn(async move {
        let mut delay = 1000f64;
        loop {
            let conn = tokio::time::timeout(Duration::from_secs(4), tokio_tungstenite::connect_async(&url)).await;
            match conn {
                Ok(Ok((mut ws, _))) => {
                    delay = 1000.;
                    if tx.unbounded_send(WsEvent::Open).is_err() {
                        return;
                    }
                    let mut pending: Option<Value> = None;
                    loop {
                        let next = if latest_only && pending.is_some() {
                            match tokio::time::timeout(Duration::from_millis(100), ws.next()).await {
                                Ok(n) => n,
                                Err(_) => {
                                    if let Some(v) = pending.take() {
                                        if tx.unbounded_send(WsEvent::Message(v)).is_err() {
                                            return;
                                        }
                                    }
                                    continue;
                                }
                            }
                        } else {
                            ws.next().await
                        };
                        match next {
                            Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) => {
                                if let Ok(v) = serde_json::from_str::<Value>(t.as_str()) {
                                    if latest_only {
                                        pending = Some(v);
                                    } else if tx.unbounded_send(WsEvent::Message(v)).is_err() {
                                        return;
                                    }
                                }
                            }
                            Some(Ok(tokio_tungstenite::tungstenite::Message::Ping(p))) => {
                                let _ = ws.send(tokio_tungstenite::tungstenite::Message::Pong(p)).await;
                            }
                            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) | Some(Err(_)) | None => break,
                            Some(Ok(_)) => {}
                        }
                    }
                    if let Some(v) = pending.take() {
                        let _ = tx.unbounded_send(WsEvent::Message(v));
                    }
                    if tx.unbounded_send(WsEvent::Closed).is_err() {
                        return;
                    }
                }
                _ => {
                    if tx.unbounded_send(WsEvent::Closed).is_err() {
                        return;
                    }
                }
            }
            if tx.is_closed() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
            delay = (delay * 1.5).min(10_000.);
        }
    });
    (rx, WsGuard(handle))
}

// ---------- humanized errors for update / file operations ----------

/// Port of `humanizeError`; returns a short Chinese sentence.
pub fn humanize_error(msg: &str) -> String {
    let l = msg.to_lowercase();
    let has = |pats: &[&str]| pats.iter().any(|p| l.contains(p));
    let word = |w: &str| {
        l.match_indices(w).any(|(i, _)| {
            let before = l[..i].chars().last().map_or(true, |c| !c.is_alphanumeric());
            let after = l[i + w.len()..].chars().next().map_or(true, |c| !c.is_alphanumeric());
            before && after
        })
    };
    let http5xx = l.match_indices("http 5").any(|(i, _)| {
        let tail: Vec<char> = l[i + 6..].chars().take(3).collect();
        tail.len() >= 2 && tail[0].is_ascii_digit() && tail[1].is_ascii_digit() && tail.get(2).map_or(true, |c| !c.is_alphanumeric())
    });
    if msg.contains("GitHub Token 无效") || word("http 401") || l.contains("401 unauthorized") {
        "GitHub Token 无效或已过期，请在设置里重新填写".into()
    } else if word("http 404") || l.contains("(404)") {
        "下载地址不存在 (404)，请检查镜像前缀".into()
    } else if http5xx {
        "服务器暂时出错，请稍后再试".into()
    } else if has(&["timed out", "timeout", "time out", "deadline has elapsed", "超时"]) {
        "连接超时，请检查网络后重试".into()
    } else if has(&["dns error", "failed to lookup", "no such host", "name or service not known"]) {
        "无法解析域名，请检查网络或 DNS 设置".into()
    } else if l.contains("certificate") || word("tls") || word("ssl") || l.contains("handshake") {
        "HTTPS 证书校验失败，网络或镜像可能被拦截".into()
    } else if has(&["connection refused", "actively refused", "积极拒绝"]) {
        "对方拒绝了连接，请检查地址是否正确".into()
    } else if has(&[
        "error sending request",
        "connection reset",
        "connection closed",
        "connection aborted",
        "network is unreachable",
        "broken pipe",
        "unexpected eof",
    ]) {
        "网络连接失败，请检查网络，或设置下载镜像后重试".into()
    } else if has(&["being used by another process", "os error 32"]) {
        "文件正被其他程序占用，请关闭后重试".into()
    } else if has(&["access is denied", "permission denied"]) || word("os error 5") {
        "没有权限访问该文件或目录".into()
    } else if has(&["cannot find the file", "cannot find the path", "no such file"]) || word("os error 2") || word("os error 3") {
        "找不到该文件或目录".into()
    } else {
        let stripped: String = msg
            .split_whitespace()
            .filter(|w| !(w.starts_with("http://") || w.starts_with("https://")))
            .collect::<Vec<_>>()
            .join(" ");
        let stripped = stripped.trim_end_matches([':', '：', ' ']).to_string();
        if stripped.is_empty() { "未知错误".into() } else { stripped }
    }
}

pub fn failure_message(action: &str, err: &str) -> String {
    format!("{action}：{}", humanize_error(err))
}

pub fn is_elevation_cancelled(err: &str) -> bool {
    err.contains("elevation_cancelled")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn humanize() {
        assert_eq!(humanize_error("HTTP 404 Not Found"), "下载地址不存在 (404)，请检查镜像前缀");
        assert_eq!(humanize_error("HTTP 502"), "服务器暂时出错，请稍后再试");
        assert_eq!(humanize_error("operation timed out"), "连接超时，请检查网络后重试");
        assert_eq!(humanize_error("Access is denied. (os error 5)"), "没有权限访问该文件或目录");
        assert_eq!(humanize_error("boom: https://x.y/z"), "boom");
    }

    #[test]
    fn urls() {
        let ep = Endpoint { url: "http://127.0.0.1:9090".into(), secret: "a b".into() };
        assert_eq!(ws_url(&ep, "/logs", &[("level", "info".into())]), "ws://127.0.0.1:9090/logs?token=a%20b&level=info");
        assert_eq!(encode("🇭🇰 HK/1"), "%F0%9F%87%AD%F0%9F%87%B0%20HK%2F1");
        assert_eq!(ep.address(), "127.0.0.1:9090");
    }

    #[test]
    fn rule_toggle_fields() {
        let rules: RulesResp = serde_json::from_str(
            r#"{"rules":[
                {"type":"DomainSuffix","payload":"a.com","proxy":"DIRECT","uuid":" 9f2c ","disabled":true},
                {"type":"Match","payload":"","proxy":"Proxy","uuid":"  "},
                {"type":"GeoIP","payload":"cn","proxy":"DIRECT"}
            ]}"#,
        )
        .unwrap();
        let r = &rules.rules;
        assert_eq!(r[0].toggle_id(), Some("9f2c"));
        assert!(r[0].is_disabled());
        assert_eq!(r[1].toggle_id(), None);
        assert!(!r[1].is_disabled());
        assert_eq!(r[2].toggle_id(), None);
    }
}
