//! Exit IP lookups with a small on-disk cache and ip.sb rate-limit guards.
//!
//! The panel used to ask ipip.net and ip.sb on every launch and core event.
//! ip.sb answers bursts with HTTP 429, so results are kept per Clash API
//! endpoint next to `desktop.json`, reused until the core restarts or they age
//! out, and ip.sb is left alone for the `Retry-After` period after a 429.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    time::Duration,
};

use reqwest::{StatusCode, header};
use serde::{Deserialize, Serialize};

use crate::{backend, persistence};

pub(super) const CACHE_FILE: &str = "exit-ip.json";
/// Lookups older than this are refreshed even without a core restart, so a
/// changed local network shows up eventually.
const SLOT_TTL_MS: i64 = 30 * 60 * 1000;
/// Core start times come from whole-second uptimes.
const CORE_START_SKEW_MS: i64 = 5_000;
const DEFAULT_COOLDOWN_SECS: u64 = 45;
const MIN_COOLDOWN_SECS: u64 = 10;
const MAX_COOLDOWN_SECS: u64 = 120;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Which lookup a slot belongs to: 0 = direct (ipip.net), 1 = proxy (ip.sb).
pub(super) const DIRECT: usize = 0;
pub(super) const PROXY: usize = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Slot {
    pub ip: String,
    pub location: String,
    /// Unix milliseconds of the lookup.
    pub at: i64,
    /// The exit route the proxy lookup saw (mode and resolved node chain).
    #[serde(default)]
    pub fingerprint: String,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct CacheFile {
    /// Hash of the Clash API address and secret; the secret itself is never written.
    endpoint: String,
    direct: Option<Slot>,
    proxy: Option<Slot>,
}

impl CacheFile {
    fn slot_mut(&mut self, index: usize) -> &mut Option<Slot> {
        if index == DIRECT { &mut self.direct } else { &mut self.proxy }
    }
}

pub(super) fn endpoint_key(url: &str, secret: &str) -> String {
    let mut hasher = DefaultHasher::new();
    (url.trim_end_matches('/'), secret).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn usable(slot: &Slot, core_started_at: Option<i64>, now: i64) -> bool {
    !slot.ip.is_empty()
        && slot.at <= now + CORE_START_SKEW_MS
        && now - slot.at < SLOT_TTL_MS
        && core_started_at.is_none_or(|start| slot.at + CORE_START_SKEW_MS >= start)
}

pub(super) struct ExitCache {
    path: PathBuf,
    file: CacheFile,
    /// Unix milliseconds until which ip.sb is not asked again.
    cooldown_until: i64,
}

impl ExitCache {
    pub fn load(path: PathBuf) -> Self {
        let file = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            file,
            cooldown_until: 0,
        }
    }

    /// Cached results that still describe the current endpoint and core run.
    /// `core_started_at` is only known for the built-in controller.
    pub fn restore(&self, endpoint: &str, core_started_at: Option<i64>, now: i64) -> [Option<Slot>; 2] {
        if self.file.endpoint != endpoint {
            return [None, None];
        }
        [&self.file.direct, &self.file.proxy]
            .map(|slot| slot.clone().filter(|slot| usable(slot, core_started_at, now)))
    }

    pub fn store(&mut self, endpoint: &str, index: usize, slot: Slot) {
        if self.file.endpoint != endpoint {
            self.file = CacheFile {
                endpoint: endpoint.to_owned(),
                ..CacheFile::default()
            };
        }
        *self.file.slot_mut(index) = Some(slot);
        persistence::save(self.path.clone(), &self.file);
    }

    /// Seconds left before ip.sb may be asked again.
    pub fn cooldown_left(&self, now: i64) -> Option<u64> {
        (now < self.cooldown_until).then(|| ((self.cooldown_until - now + 999) / 1000) as u64)
    }

    pub fn rate_limited(&mut self, retry_after: Option<u64>, now: i64) {
        let secs = retry_after
            .unwrap_or(DEFAULT_COOLDOWN_SECS)
            .clamp(MIN_COOLDOWN_SECS, MAX_COOLDOWN_SECS);
        self.cooldown_until = self.cooldown_until.max(now + secs as i64 * 1000);
    }
}

pub(super) fn cooldown_message(secs: u64) -> String {
    format!("ip.sb 触发频率限制，请约 {secs} 秒后再试")
}

#[derive(Debug)]
pub(super) struct LookupError {
    pub message: String,
    /// `Some` after an HTTP 429, with the server's `Retry-After` seconds if given.
    pub rate_limited: Option<Option<u64>>,
}

impl From<String> for LookupError {
    fn from(message: String) -> Self {
        Self {
            message,
            rate_limited: None,
        }
    }
}

fn retry_after(value: Option<&str>) -> Option<u64> {
    value?.trim().parse().ok()
}

/// GET through the same system-proxy-aware client as other panel downloads,
/// keeping the status and `Retry-After` that a plain fetch would drop.
pub(super) async fn get(url: String, service: &'static str) -> Result<String, LookupError> {
    let request = async move {
        let client = backend::core::network::build_client(Some(LOOKUP_TIMEOUT))
            .map_err(|e| LookupError::from(e.to_string()))?;
        let response = client
            .get(&url)
            .header(header::CACHE_CONTROL, "no-cache")
            .send()
            .await
            .map_err(|e| {
                let e = e.without_url();
                LookupError::from(if e.is_timeout() {
                    format!("{} 秒内无响应", LOOKUP_TIMEOUT.as_secs())
                } else if e.is_connect() {
                    "无法连接服务器".to_owned()
                } else {
                    format!("请求失败：{e}")
                })
            })?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let after = retry_after(
                response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
            );
            return Err(LookupError {
                message: format!("{service} 触发频率限制（HTTP 429）"),
                rate_limited: Some(after),
            });
        }
        if !status.is_success() {
            return Err(format!("{service} 返回 HTTP {}", status.as_u16()).into());
        }
        response
            .text()
            .await
            .map_err(|_| LookupError::from("响应中断，内容不完整".to_owned()))
    };
    crate::runtime::io(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn slot(at: i64, fingerprint: &str) -> Slot {
        Slot {
            ip: "203.0.113.7".into(),
            location: "Example".into(),
            at,
            fingerprint: fingerprint.into(),
        }
    }

    #[test]
    fn cache_round_trips_per_endpoint_without_the_secret() {
        let dir = std::env::temp_dir().join(format!("singboard-exit-ip-{}", std::process::id()));
        let path = dir.join(CACHE_FILE);
        let key = endpoint_key("http://127.0.0.1:9090/", "fake-secret");
        assert_eq!(key, endpoint_key("http://127.0.0.1:9090", "fake-secret"));
        assert_ne!(key, endpoint_key("http://127.0.0.1:9090", "other"));

        let mut cache = ExitCache::load(path.clone());
        cache.store(&key, PROXY, slot(NOW, "rule|Proxy>HK"));
        cache.store(&key, DIRECT, slot(NOW, ""));
        futures::executor::block_on(persistence::flush());
        let contents = std::fs::read_to_string(&path).unwrap();
        let cache = ExitCache::load(path.clone());
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(!contents.contains("fake-secret"));
        let [direct, proxy] = cache.restore(&key, None, NOW + 1000);
        assert_eq!(direct, Some(slot(NOW, "")));
        assert_eq!(proxy.unwrap().fingerprint, "rule|Proxy>HK");
        assert_eq!(cache.restore("other", None, NOW), [None, None]);
    }

    #[test]
    fn slots_expire_with_core_restarts_and_age() {
        let mut cache = ExitCache::load(std::env::temp_dir().join("singboard-exit-ip-unused.json"));
        cache.file = CacheFile {
            endpoint: "k".into(),
            direct: Some(slot(NOW, "")),
            proxy: Some(slot(NOW, "x")),
        };
        // Same core run (start within the uptime rounding) keeps both.
        assert!(cache.restore("k", Some(NOW + 2_000), NOW + 3_000).iter().all(Option::is_some));
        // A core started after the lookup invalidates it.
        assert_eq!(cache.restore("k", Some(NOW + 60_000), NOW + 61_000), [None, None]);
        // So does age, even without a known core start.
        assert_eq!(cache.restore("k", None, NOW + SLOT_TTL_MS), [None, None]);
        // A lookup from the future (clock change) is not trusted.
        assert_eq!(cache.restore("k", None, NOW - 60_000), [None, None]);
    }

    #[test]
    fn rate_limit_cooldown_is_clamped_and_never_shortened() {
        let mut cache = ExitCache::load(std::env::temp_dir().join("singboard-exit-ip-unused.json"));
        assert_eq!(cache.cooldown_left(NOW), None);
        cache.rate_limited(None, NOW);
        assert_eq!(cache.cooldown_left(NOW), Some(DEFAULT_COOLDOWN_SECS));
        cache.rate_limited(Some(1), NOW);
        assert_eq!(cache.cooldown_left(NOW + 500), Some(DEFAULT_COOLDOWN_SECS));
        cache.rate_limited(Some(3600), NOW);
        assert_eq!(cache.cooldown_left(NOW), Some(MAX_COOLDOWN_SECS));
        assert_eq!(cache.cooldown_left(NOW + MAX_COOLDOWN_SECS as i64 * 1000), None);
        assert_eq!(retry_after(Some(" 30 ")), Some(30));
        assert_eq!(retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")), None);
    }
}
