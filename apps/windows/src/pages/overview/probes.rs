//! Exit address and site latency checks using the same backend and targets as Vue.

use futures::{StreamExt, stream};
use gpui::{Context, Task};
use serde::Deserialize;

use crate::{backend, runtime, state::appcfg::now_ms};

use super::Overview;

#[derive(Clone, Default)]
pub(super) enum Probe<T> {
    #[default]
    Idle,
    Pending,
    Done(T),
    Failed(String),
}

#[derive(Default)]
pub(super) struct ExitIp {
    pub ip: String,
    pub location: String,
}

pub(super) const SITES: [(&str, &str, &str); 5] = [
    ("微信", "res.wx.qq.com", "https://res.wx.qq.com/favicon.ico"),
    (
        "Bilibili",
        "i0.hdslb.com",
        "https://i0.hdslb.com/favicon.ico",
    ),
    ("GitHub", "github.github.io", "https://github.github.io"),
    (
        "Cloudflare",
        "www.cloudflare.com",
        "https://www.cloudflare.com/favicon.ico",
    ),
    (
        "YouTube",
        "yt3.ggpht.com",
        "https://yt3.ggpht.com/favicon.ico",
    ),
];

#[derive(Default)]
pub(super) struct Probes {
    pub ips: [Probe<ExitIp>; 2],
    pub sites: [Probe<f64>; SITES.len()],
    ip_task: Option<Task<()>>,
    site_task: Option<Task<()>>,
}

impl Probes {
    pub fn ip_busy(&self) -> bool {
        self.ips.iter().any(|probe| matches!(probe, Probe::Pending))
    }
    pub fn site_busy(&self) -> bool {
        self.sites
            .iter()
            .any(|probe| matches!(probe, Probe::Pending))
    }

    pub fn check_ips(&mut self, cx: &mut Context<Overview>) {
        if self.ip_busy() {
            return;
        }
        self.ips = [Probe::Pending, Probe::Pending];
        self.ip_task = Some(cx.spawn(async move |this, cx| {
            let mut results = stream::iter(
                [0, 1]
                    .into_iter()
                    .map(|i| async move { (i, check_ip(i).await) }),
            )
            .buffer_unordered(2);
            while let Some((i, result)) = results.next().await {
                if this
                    .update(cx, |page, cx| {
                        page.probes.ips[i] = outcome(result);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub fn check_sites(&mut self, cx: &mut Context<Overview>) {
        if self.site_busy() {
            return;
        }
        self.sites.fill(Probe::Pending);
        self.site_task = Some(cx.spawn(async move |this, cx| {
            let mut results = stream::iter(SITES.into_iter().enumerate().map(
                |(i, (_, _, url))| async move {
                    (
                        i,
                        runtime::io(backend::core::network::http_ping(url.into(), 3)).await,
                    )
                },
            ))
            .buffer_unordered(SITES.len());
            while let Some((i, result)) = results.next().await {
                if this
                    .update(cx, |page, cx| {
                        page.probes.sites[i] = outcome(result);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }
}

fn outcome<T>(result: Result<T, String>) -> Probe<T> {
    match result {
        Ok(value) => Probe::Done(value),
        Err(reason) if reason.eq_ignore_ascii_case("timeout") => {
            Probe::Failed("5 秒内无响应".into())
        }
        Err(reason) => Probe::Failed(reason),
    }
}

#[derive(Deserialize)]
struct IpSb {
    ip: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    organization: String,
}

async fn check_ip(index: usize) -> Result<ExitIp, String> {
    let now = now_ms();
    let result = if index == 0 {
        let body = backend::fetch_url(format!("http://myip.ipip.net?t={now}"), None).await?;
        ExitIp {
            ip: after_marker(&body, "IP")
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .into(),
            location: after_marker(&body, "来自于")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" · "),
        }
    } else {
        let body = backend::fetch_url(format!("https://api.ip.sb/geoip?t={now}"), None).await?;
        let data: IpSb = serde_json::from_str(&body).map_err(|_| "无法读取出口信息".to_owned())?;
        let location = [&data.country, &data.organization]
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" · ");
        ExitIp {
            ip: data.ip,
            location,
        }
    };
    result
        .ip
        .parse::<std::net::IpAddr>()
        .map_err(|_| "服务未返回有效的 IP 地址".to_owned())?;
    Ok(result)
}

fn after_marker<'a>(text: &'a str, marker: &str) -> &'a str {
    text.split_once(marker).map_or("", |(_, rest)| {
        rest.trim_start()
            .strip_prefix([':', '：'])
            .unwrap_or_default()
            .trim()
    })
}
