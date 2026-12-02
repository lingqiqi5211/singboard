use hickory_resolver::config::{ConnectionConfig, NameServerConfig, ResolverConfig, ResolverOpts};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::proto::rr::RecordType;
use hickory_resolver::Resolver;
use reqwest;
use serde::Serialize;
use std::net::IpAddr;
use std::str::FromStr;
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
const FALLBACK_DNS: [&str; 2] = ["223.5.5.5", "1.1.1.1"];

#[cfg(not(windows))]
fn get_system_proxy() -> Option<String> {
    None
}

#[cfg(windows)]
fn get_system_proxy() -> Option<String> {
    use winreg::RegKey;
    use winreg::enums::*;

    let settings = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;

    let enabled: u32 = settings.get_value("ProxyEnable").ok()?;
    if enabled == 0 {
        return None;
    }

    let server: String = settings.get_value("ProxyServer").ok()?;
    if server.is_empty() {
        return None;
    }

    parse_proxy_server(&server)
}

/// 解析 Internet Settings 的 ProxyServer：单一地址，或按协议分配的
/// `http=...;https=...;socks=...`（依次优先 https、http、socks）
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_proxy_server(server: &str) -> Option<String> {
    let (scheme, addr) = if server.contains('=') {
        let pairs: Vec<(&str, &str)> = server
            .split(';')
            .filter_map(|entry| {
                let (k, v) = entry.trim().split_once('=')?;
                let v = v.trim();
                if v.is_empty() { None } else { Some((k.trim(), v)) }
            })
            .collect();
        pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("https"))
            .or_else(|| pairs.iter().find(|(k, _)| k.eq_ignore_ascii_case("http")))
            .or_else(|| pairs.iter().find(|(k, _)| k.eq_ignore_ascii_case("socks")))
            .map(|(k, v)| {
                let scheme = if k.eq_ignore_ascii_case("socks") { "socks5://" } else { "http://" };
                (scheme, v.to_string())
            })?
    } else {
        ("http://", server.trim().to_string())
    };

    if addr.is_empty() {
        return None;
    }

    if addr.contains("://") {
        Some(addr)
    } else {
        Some(format!("{scheme}{addr}"))
    }
}

pub fn build_client(timeout: Option<Duration>) -> Result<reqwest::Client, reqwest::Error> {
    // 未设置总超时时，也避免连接或读取无限挂起
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60));

    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }

    match get_system_proxy().and_then(|url| reqwest::Proxy::all(&url).ok()) {
        Some(proxy) => builder.proxy(proxy),
        None => builder.no_proxy(),
    }
    .build()
}

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

fn describe_fetch_error(error: reqwest::Error) -> String {
    let error = error.without_url();
    if error.is_timeout() {
        "请求超时（30 秒）".into()
    } else if error.is_builder() {
        "地址无效".into()
    } else if error.is_connect() {
        "无法连接服务器，请检查网络；如果开着系统代理，确认它指向的程序在运行".into()
    } else if error.is_decode() || error.is_body() {
        "下载中断，内容不完整".into()
    } else {
        format!("下载失败：{error}")
    }
}

pub async fn fetch_url(url: String, user_agent: Option<String>) -> Result<String, String> {
    let client = build_client(Some(FETCH_TIMEOUT)).map_err(|e| e.to_string())?;
    let mut request = client.get(&url);
    if let Some(agent) = user_agent.filter(|agent| !agent.trim().is_empty()) {
        request = request.header(reqwest::header::USER_AGENT, agent);
    }
    let resp = request.send().await.map_err(describe_fetch_error)?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("服务器返回 HTTP {}", status.as_u16()));
    }
    resp.text().await.map_err(describe_fetch_error)
}

pub async fn http_ping(url: String, count: u32) -> Result<f64, String> {
    let client = build_client(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;

    let mut total = 0.0;
    let mut success = 0u32;

    for _ in 0..count {
        let start = Instant::now();
        // 只把真正可达的响应计入延迟；405 表示服务器不支持 HEAD 但可达
        if let Ok(resp) = client.head(&url).send().await {
            let status = resp.status();
            if status.is_success()
                || status.is_redirection()
                || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
            {
                total += start.elapsed().as_secs_f64() * 1000.0;
                success += 1;
            }
        }
    }

    if success == 0 {
        return Err("timeout".to_string());
    }
    Ok(total / success as f64)
}

#[derive(Serialize)]
pub struct DnsRecord {
    pub record_type: String,
    pub name: String,
    pub ttl: u32,
    pub value: String,
    pub ip: Option<String>,
}

#[derive(Serialize)]
pub struct DnsQueryResult {
    /// `custom` when `server` was given, otherwise `system`.
    pub source: String,
    pub server: Option<String>,
    pub records: Vec<DnsRecord>,
}

fn parse_record_type(record_type: &str) -> Result<RecordType, String> {
    let normalized = record_type.trim().to_ascii_uppercase();
    if normalized.is_empty() {
        return Err("DNS record type is empty".to_string());
    }
    RecordType::from_str(&normalized)
        .map_err(|_| format!("unsupported DNS record type: {}", normalized))
}

fn parse_dns_server(server: &str) -> Result<(IpAddr, u16), String> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return Err("DNS server is empty".to_string());
    }

    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok((ip, 53));
    }

    if let Some((host, port_text)) = trimmed.rsplit_once(':') {
        let ip = host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .map_err(|_| "DNS server must be an IP address".to_string())?;
        let port = port_text
            .parse::<u16>()
            .map_err(|_| "DNS server port is invalid".to_string())?;
        return Ok((ip, port));
    }

    Err("DNS server must be an IP address".to_string())
}

fn name_server(ip: IpAddr, port: u16) -> NameServerConfig {
    let mut udp = ConnectionConfig::udp();
    udp.port = port;
    let mut tcp = ConnectionConfig::tcp();
    tcp.port = port;
    NameServerConfig::new(ip, true, vec![udp, tcp])
}

#[cfg(not(target_os = "android"))]
fn system_resolver() -> Result<Resolver<TokioRuntimeProvider>, String> {
    hickory_resolver::TokioResolver::builder_tokio()
        .map_err(|e| e.to_string())?
        .with_options(ResolverOpts::default())
        .build()
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
fn system_resolver(reported: Vec<String>) -> Result<Resolver<TokioRuntimeProvider>, String> {
    let servers: Vec<IpAddr> = reported
        .iter()
        .filter_map(|s| s.trim().trim_start_matches('/').parse().ok())
        .collect();
    let servers = if servers.is_empty() {
        FALLBACK_DNS.iter().filter_map(|s| s.parse().ok()).collect()
    } else {
        servers
    };
    let name_servers = servers.into_iter().map(|ip| name_server(ip, 53)).collect();
    custom_resolver(name_servers)
}

fn custom_resolver(
    name_servers: Vec<NameServerConfig>,
) -> Result<Resolver<TokioRuntimeProvider>, String> {
    let config = ResolverConfig::from_parts(None, vec![], name_servers);
    Resolver::builder_with_config(config, TokioRuntimeProvider::default())
        .with_options(ResolverOpts::default())
        .build()
        .map_err(|e| e.to_string())
}

fn display_dns_value(data: &hickory_resolver::proto::rr::RData) -> String {
    match data {
        hickory_resolver::proto::rr::RData::TXT(txt) => txt
            .txt_data
            .iter()
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect::<Vec<_>>()
            .join(""),
        _ => data.to_string(),
    }
}

/// Resolves `domain` with `server` (`ip` or `ip:port`), or with the system
/// resolver configuration when `server` is empty.
#[cfg(not(target_os = "android"))]
pub async fn dns_query(
    domain: String,
    record_type: String,
    server: Option<String>,
) -> Result<DnsQueryResult, String> {
    dns_query_with(domain, record_type, server, system_resolver).await
}

/// Resolves `domain` with `server` (`ip` or `ip:port`), or with the servers
/// reported by `native_dns` (falling back to 223.5.5.5 / 1.1.1.1) when
/// `server` is empty. `native_dns` is only called in that case.
#[cfg(target_os = "android")]
pub async fn dns_query(
    domain: String,
    record_type: String,
    server: Option<String>,
    native_dns: impl FnOnce() -> Vec<String>,
) -> Result<DnsQueryResult, String> {
    dns_query_with(domain, record_type, server, || system_resolver(native_dns())).await
}

async fn dns_query_with(
    domain: String,
    record_type: String,
    server: Option<String>,
    system_resolver: impl FnOnce() -> Result<Resolver<TokioRuntimeProvider>, String>,
) -> Result<DnsQueryResult, String> {
    let domain = domain.trim().trim_end_matches('.').to_string();
    if domain.is_empty() {
        return Err("domain is empty".to_string());
    }

    let record_type = parse_record_type(&record_type)?;
    let server = server.and_then(|s| {
        let trimmed = s.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    });

    let resolver = if let Some(server_text) = server.as_deref() {
        let (ip, port) = parse_dns_server(server_text)?;
        custom_resolver(vec![name_server(ip, port)])?
    } else {
        system_resolver()?
    };

    let lookup = resolver
        .lookup(format!("{}.", domain), record_type)
        .await
        .map_err(|e| e.to_string())?;

    let records = lookup
        .answers()
        .iter()
        .filter_map(|record| {
            let data = &record.data;
            Some(DnsRecord {
                record_type: data.record_type().to_string(),
                name: record.name.to_string(),
                ttl: record.ttl,
                value: display_dns_value(data),
                ip: data.ip_addr().map(|ip| ip.to_string()),
            })
        })
        .collect::<Vec<_>>();

    Ok(DnsQueryResult {
        source: if server.is_some() {
            "custom".to_string()
        } else {
            "system".to_string()
        },
        server,
        records,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_and_per_protocol_proxy_servers() {
        assert_eq!(parse_proxy_server("127.0.0.1:7890").as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(parse_proxy_server("http://127.0.0.1:7890").as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(
            parse_proxy_server("http=127.0.0.1:1;https=127.0.0.1:2;socks=127.0.0.1:3").as_deref(),
            Some("http://127.0.0.1:2")
        );
        assert_eq!(
            parse_proxy_server("ftp=127.0.0.1:9; HTTP = 127.0.0.1:1").as_deref(),
            Some("http://127.0.0.1:1")
        );
        assert_eq!(parse_proxy_server("socks=127.0.0.1:3").as_deref(), Some("socks5://127.0.0.1:3"));
        assert_eq!(parse_proxy_server("ftp=127.0.0.1:9"), None);
        assert_eq!(parse_proxy_server("https=;http="), None);
        assert_eq!(parse_proxy_server("   "), None);
    }
}
