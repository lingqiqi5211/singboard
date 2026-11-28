//! Exit address and site latency checks using the same backend and targets as Vue.
//!
//! The two checks are independent: exit IPs come from the cache when it still
//! applies and are looked up again when the exit route changes, while site
//! latency is only measured on core start and on request.

use std::time::Duration;

use futures::{StreamExt, stream};
use gpui::{Context, Task};
use serde::Deserialize;

use crate::{
    backend, prefs, runtime,
    state::{
        appcfg::{self, now_ms},
        clash::Endpoint,
        service,
    },
};

use super::{
    Overview,
    exit_ip::{self, DIRECT, ExitCache, LookupError, PROXY, Slot},
};

/// Wait for the route to settle (e.g. several quick node switches) before
/// asking for the exit again.
const RECHECK_DELAY: Duration = Duration::from_millis(1500);

#[derive(Clone, Default)]
pub(super) enum Probe<T> {
    #[default]
    Idle,
    Pending,
    Done(T),
    Failed(String),
}

#[derive(Clone, Default)]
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

pub(super) struct Probes {
    pub ips: [Probe<ExitIp>; 2],
    pub sites: [Probe<f64>; SITES.len()],
    ip_tasks: [Option<Task<()>>; 2],
    site_task: Option<Task<()>>,
    cache: ExitCache,
    /// The exit route the shown proxy exit IP belongs to; empty when unknown.
    fingerprint: String,
    recheck: Option<(String, Task<()>)>,
}

impl Probes {
    pub fn new() -> Self {
        Self {
            ips: Default::default(),
            sites: Default::default(),
            ip_tasks: Default::default(),
            site_task: None,
            cache: ExitCache::load(prefs::data_dir().join(exit_ip::CACHE_FILE)),
            fingerprint: String::new(),
            recheck: None,
        }
    }

    /// Drops results and running checks; the cache and any ip.sb cooldown stay.
    pub fn reset(&mut self) {
        self.ips = Default::default();
        self.sites = Default::default();
        self.ip_tasks = Default::default();
        self.site_task = None;
        self.fingerprint.clear();
        self.recheck = None;
    }

    pub fn ip_busy(&self) -> bool {
        self.ips.iter().any(|probe| matches!(probe, Probe::Pending))
    }
    pub fn site_busy(&self) -> bool {
        self.sites
            .iter()
            .any(|probe| matches!(probe, Probe::Pending))
    }

    /// Shows cached exit IPs that still apply and looks up the rest.
    pub fn restore_ips(&mut self, fingerprint: Option<String>, cx: &mut Context<Overview>) {
        let (endpoint, core_started_at) = cache_scope(cx);
        let cached = self.cache.restore(&endpoint, core_started_at, now_ms());
        let mut missing = [false; 2];
        for (i, slot) in cached.into_iter().enumerate() {
            match slot {
                Some(slot) if !matches!(self.ips[i], Probe::Pending) => {
                    if i == PROXY {
                        self.fingerprint = slot.fingerprint;
                    }
                    self.ips[i] = Probe::Done(ExitIp {
                        ip: slot.ip,
                        location: slot.location,
                    });
                }
                Some(_) => {}
                None => missing[i] = true,
            }
        }
        if missing.contains(&true) {
            self.check_ips(missing, fingerprint.clone(), cx);
        }
        // A cached proxy exit from another route is rechecked shortly.
        if let Some(fingerprint) = fingerprint {
            self.exit_route(fingerprint, cx);
        }
        cx.notify();
    }

    /// Called with the current exit route whenever the proxy list refreshes.
    /// Looks the exit IPs up again, after a short delay, when the route changed.
    pub fn exit_route(&mut self, fingerprint: String, cx: &mut Context<Overview>) {
        if self.fingerprint.is_empty() {
            // The shown result was looked up before the route was known.
            if !matches!(self.ips[PROXY], Probe::Pending) {
                self.fingerprint = fingerprint;
            }
            return;
        }
        if self.fingerprint == fingerprint {
            self.recheck = None;
            return;
        }
        if self.recheck.as_ref().is_some_and(|(next, _)| *next == fingerprint) {
            return;
        }
        // Switching nodes only moves the proxy exit; a mode change can move both.
        let both = route_mode(&self.fingerprint) != route_mode(&fingerprint);
        let next = fingerprint.clone();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RECHECK_DELAY).await;
            let _ = this.update(cx, |page, cx| {
                page.probes.recheck = None;
                page.probes.check_ips([both, true], Some(next), cx);
            });
        });
        self.recheck = Some((fingerprint, task));
    }

    /// Looks up the selected exit IPs (`[direct, proxy]`), skipping any already
    /// running and ip.sb while it is rate limited.
    pub fn check_ips(
        &mut self,
        which: [bool; 2],
        fingerprint: Option<String>,
        cx: &mut Context<Overview>,
    ) {
        let (endpoint, _) = cache_scope(cx);
        for i in [DIRECT, PROXY] {
            if !which[i] || matches!(self.ips[i], Probe::Pending) {
                continue;
            }
            if i == PROXY {
                // The result describes this route whatever the outcome, so a
                // failed lookup is not retried on every proxy refresh.
                self.fingerprint = fingerprint.clone().unwrap_or_default();
                if let Some(secs) = self.cache.cooldown_left(now_ms()) {
                    self.ips[i] = Probe::Failed(exit_ip::cooldown_message(secs));
                    continue;
                }
            }
            self.ips[i] = Probe::Pending;
            let endpoint = endpoint.clone();
            let fingerprint = fingerprint.clone().unwrap_or_default();
            self.ip_tasks[i] = Some(cx.spawn(async move |this, cx| {
                let result = check_ip(i).await;
                let _ = this.update(cx, |page, cx| {
                    let probes = &mut page.probes;
                    probes.ips[i] = match result {
                        Ok(ip) => {
                            let slot = Slot {
                                ip: ip.ip.clone(),
                                location: ip.location.clone(),
                                at: now_ms(),
                                fingerprint: if i == PROXY { fingerprint } else { String::new() },
                            };
                            probes.cache.store(&endpoint, i, slot);
                            Probe::Done(ip)
                        }
                        Err(error) => {
                            if let Some(after) = error.rate_limited.filter(|_| i == PROXY) {
                                probes.cache.rate_limited(after, now_ms());
                            }
                            outcome(Err(error.message))
                        }
                    };
                    cx.notify();
                });
            }));
        }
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

/// The mode part of an exit route fingerprint (`mode|chain` or `direct`).
fn route_mode(fingerprint: &str) -> &str {
    fingerprint.split('|').next().unwrap_or_default()
}

/// Cache key for the active endpoint, plus the core start time when it is the
/// built-in controller (a remote controller restarts on its own schedule).
fn cache_scope(cx: &Context<Overview>) -> (String, Option<i64>) {
    let ep = Endpoint::current(cx);
    let core_started_at = (ep.url == appcfg::DEFAULT_API_URL)
        .then(|| service::entity(cx).read(cx).core_start_ms())
        .flatten();
    (exit_ip::endpoint_key(&ep.url, &ep.secret), core_started_at)
}

async fn check_ip(index: usize) -> Result<ExitIp, LookupError> {
    let now = now_ms();
    let result = if index == DIRECT {
        let body = exit_ip::get(format!("http://myip.ipip.net?t={now}"), "ipip.net").await?;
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
        let body = exit_ip::get(format!("https://api.ip.sb/geoip?t={now}"), "ip.sb").await?;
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
