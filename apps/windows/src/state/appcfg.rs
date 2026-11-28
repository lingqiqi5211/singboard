//! Panel configuration (port of `stores/config.ts`), persisted as
//! `%APPDATA%\singboard\panel-config.json` using the same camelCase shape as the
//! Vue panel's `singboard-config` localStorage entry.

use std::path::PathBuf;

use gpui::{App, AppContext, Context, Entity, Global};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const DEFAULT_API_URL: &str = "http://127.0.0.1:9090";
pub const DEFAULT_TEST_URL: &str = "https://www.gstatic.com/generate_204";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClashApi {
    pub id: String,
    pub name: String,
    pub url: String,
    pub secret: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileType {
    Local,
    Remote,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigProfile {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ProfileType,
    pub source: String,
    /// Hours; 0 = manual.
    pub auto_update_interval: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fetch_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fetch_failed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_local_change_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_updated_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CoreUpdateSource {
    #[default]
    Official,
    Ref1nd,
    Lingqiqi,
    Custom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CoreUpdateChannel {
    #[default]
    Stable,
    Testing,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub clash_apis: Vec<ClashApi>,
    pub active_clash_api_id: String,
    pub singbox_path: String,
    pub working_dir: String,
    pub startup_delay_seconds: u32,
    pub latency_test_url: String,
    pub ipv6_test_enabled: bool,
    pub group_test_urls: std::collections::BTreeMap<String, String>,
    pub config_profiles: Vec<ConfigProfile>,
    pub active_config_profile_id: String,
    pub close_to_tray: bool,
    pub start_page: String,
    pub setup_completed: bool,
    pub core_update_source: CoreUpdateSource,
    pub core_update_custom_repo: String,
    pub core_update_channel: CoreUpdateChannel,
    pub core_update_mirror: String,
    pub panel_auto_check_update: bool,
    pub github_token: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        normalize(&Value::Object(Map::new()))
    }
}

fn rand6() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let mut x = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(7) as u64;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    let mut s = String::new();
    for _ in 0..6 {
        let d = (x % 36) as u32;
        x /= 36;
        s.push(std::char::from_digit(d, 36).unwrap_or('0'));
    }
    s
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// ISO-8601 UTC timestamp with milliseconds (`2026-11-25T08:00:00.000Z`), like JS `toISOString`.
pub fn now_iso() -> String {
    iso_from_ms(now_ms())
}

pub fn iso_from_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil from days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}.{millis:03}Z")
}

/// Parse an ISO timestamp produced by [`now_iso`] (or any `YYYY-MM-DDTHH:MM:SS[.fff][Z]`).
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut ms = 0;
    if b.len() > 20 && b[19] == b'.' {
        let frac: String = s[20..].chars().take_while(|c| c.is_ascii_digit()).collect();
        let f3 = format!("{frac:0<3}");
        ms = f3[..3].parse::<i64>().unwrap_or(0);
    }
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + h * 3600 + mi * 60 + se) * 1000) + ms)
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}_{}", now_ms(), rand6())
}

pub fn normalize_windows_path(p: &str) -> String {
    if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    p.strip_prefix(r"\\?\").unwrap_or(p).to_string()
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).map(|x| x.to_string())
}

fn trimmed(v: &Value, k: &str) -> String {
    s(v, k).map(|x| x.trim().to_string()).unwrap_or_default()
}

fn non_empty(v: &Value, k: &str) -> Option<String> {
    s(v, k).filter(|x| !x.is_empty())
}

pub fn normalize_interval(v: f64) -> u32 {
    if !v.is_finite() || v <= 0. {
        0
    } else {
        (v.round() as i64).clamp(1, 576) as u32
    }
}

fn normalize_profile(p: &Value) -> Option<ConfigProfile> {
    let id = p.get("id")?.as_str()?.to_string();
    let name = s(p, "name").map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
    let kind = if s(p, "type").as_deref() == Some("remote") { ProfileType::Remote } else { ProfileType::Local };
    let interval = p
        .get("autoUpdateInterval")
        .and_then(|x| x.as_f64())
        .filter(|x| *x >= 0.)
        .map(|x| (x.round() as i64).min(576) as u32)
        .unwrap_or(0);
    Some(ConfigProfile {
        id,
        name: name.unwrap_or_else(|| "未命名配置".into()),
        kind,
        source: normalize_windows_path(&s(p, "source").unwrap_or_default()),
        auto_update_interval: interval,
        last_updated: non_empty(p, "lastUpdated"),
        last_fetch_error: non_empty(p, "lastFetchError"),
        last_fetch_failed_at: non_empty(p, "lastFetchFailedAt"),
        last_local_change_at: non_empty(p, "lastLocalChangeAt"),
        backup_updated_at: non_empty(p, "backupUpdatedAt"),
    })
}

/// Port of `normalizeConfig` (desktop branch).
pub fn normalize(raw: &Value) -> AppConfig {
    let mut apis: Vec<ClashApi> = raw
        .get("clashApis")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|a| a.is_object())
                .map(|a| ClashApi {
                    id: non_empty(a, "id").unwrap_or_else(|| new_id("api")),
                    name: Some(trimmed(a, "name")).filter(|x| !x.is_empty()).unwrap_or_else(|| "API".into()),
                    url: Some(trimmed(a, "url")).filter(|x| !x.is_empty()).unwrap_or_else(|| DEFAULT_API_URL.into()),
                    secret: s(a, "secret").unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    if apis.is_empty() {
        apis.push(ClashApi {
            id: new_id("api"),
            name: "默认 API".into(),
            url: non_empty(raw, "clashApiUrl").unwrap_or_else(|| DEFAULT_API_URL.into()),
            secret: s(raw, "clashApiSecret").unwrap_or_default(),
        });
    }
    let active_api = s(raw, "activeClashApiId")
        .filter(|id| apis.iter().any(|a| &a.id == id))
        .unwrap_or_else(|| apis[0].id.clone());

    let delay = raw
        .get("startupDelaySeconds")
        .and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok())))
        .filter(|x| x.is_finite())
        .map(|x| x.round().clamp(0., 3600.) as u32)
        .unwrap_or(30);

    let mut profiles: Vec<ConfigProfile> = raw
        .get("configProfiles")
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().filter_map(normalize_profile).collect())
        .unwrap_or_default();
    if profiles.is_empty() {
        if let Some(legacy) = non_empty(raw, "configPath") {
            profiles.push(ConfigProfile {
                id: new_id("cfg"),
                name: "默认配置".into(),
                kind: ProfileType::Local,
                source: normalize_windows_path(&legacy),
                auto_update_interval: 0,
                last_updated: None,
                last_fetch_error: None,
                last_fetch_failed_at: None,
                last_local_change_at: None,
                backup_updated_at: None,
            });
        }
    }
    let active_profile = s(raw, "activeConfigProfileId")
        .filter(|id| id.is_empty() || profiles.iter().any(|p| &p.id == id))
        .unwrap_or_else(|| profiles.first().map(|p| p.id.clone()).unwrap_or_default());

    let group_test_urls = raw
        .get("groupTestUrls")
        .and_then(|x| x.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().filter(|s| !s.is_empty()).map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    let source = match s(raw, "coreUpdateSource").as_deref() {
        Some("ref1nd") => CoreUpdateSource::Ref1nd,
        Some("lingqiqi") => CoreUpdateSource::Lingqiqi,
        Some("custom") => CoreUpdateSource::Custom,
        _ => CoreUpdateSource::Official,
    };
    let channel = if s(raw, "coreUpdateChannel").as_deref() == Some("testing") {
        CoreUpdateChannel::Testing
    } else {
        CoreUpdateChannel::Stable
    };

    AppConfig {
        clash_apis: apis,
        active_clash_api_id: active_api,
        singbox_path: normalize_windows_path(&s(raw, "singboxPath").unwrap_or_default()),
        working_dir: normalize_windows_path(&s(raw, "workingDir").unwrap_or_default()),
        startup_delay_seconds: delay,
        latency_test_url: non_empty(raw, "latencyTestUrl").unwrap_or_else(|| DEFAULT_TEST_URL.into()),
        ipv6_test_enabled: raw.get("ipv6TestEnabled").and_then(|x| x.as_bool()).unwrap_or(false),
        group_test_urls,
        config_profiles: profiles,
        active_config_profile_id: active_profile,
        close_to_tray: raw.get("closeToTray").and_then(|x| x.as_bool()).unwrap_or(false),
        start_page: s(raw, "startPage").unwrap_or_default(),
        setup_completed: raw.get("setupCompleted").and_then(|x| x.as_bool()).unwrap_or(false),
        core_update_source: source,
        core_update_custom_repo: trimmed(raw, "coreUpdateCustomRepo"),
        core_update_channel: channel,
        core_update_mirror: trimmed(raw, "coreUpdateMirror"),
        panel_auto_check_update: raw.get("panelAutoCheckUpdate").and_then(|x| x.as_bool()).unwrap_or(true),
        github_token: trimmed(raw, "githubToken"),
    }
}

impl AppConfig {
    pub fn active_api(&self) -> &ClashApi {
        self.clash_apis
            .iter()
            .find(|a| a.id == self.active_clash_api_id)
            .unwrap_or(&self.clash_apis[0])
    }

    /// `${url}\n${secret}` — changes whenever the effective endpoint changes.
    pub fn endpoint_key(&self) -> String {
        let a = self.active_api();
        format!("{}\n{}", a.url, a.secret)
    }

    pub fn active_profile(&self) -> Option<&ConfigProfile> {
        self.config_profiles.iter().find(|p| p.id == self.active_config_profile_id)
    }

    pub fn profile(&self, id: &str) -> Option<&ConfigProfile> {
        self.config_profiles.iter().find(|p| p.id == id)
    }

    pub fn profile_mut(&mut self, id: &str) -> Option<&mut ConfigProfile> {
        self.config_profiles.iter_mut().find(|p| p.id == id)
    }

    /// Re-run normalisation (clamps, fallbacks, active ids).
    pub fn renormalize(&mut self) {
        if let Ok(v) = serde_json::to_value(&*self) {
            *self = normalize(&v);
        }
    }

    // ----- Clash API endpoints -----
    pub fn set_active_api(&mut self, id: &str) {
        if self.clash_apis.iter().any(|a| a.id == id) {
            self.active_clash_api_id = id.to_string();
        }
    }
    pub fn add_api(&mut self, name: &str, url: &str, secret: &str) -> String {
        let id = new_id("api");
        self.clash_apis.push(ClashApi {
            id: id.clone(),
            name: name.trim().to_string(),
            url: url.trim().to_string(),
            secret: secret.to_string(),
        });
        self.renormalize();
        id
    }
    pub fn update_active_api(&mut self, name: Option<&str>, url: Option<&str>, secret: Option<&str>) {
        let id = self.active_clash_api_id.clone();
        if let Some(a) = self.clash_apis.iter_mut().find(|a| a.id == id) {
            if let Some(n) = name {
                a.name = n.trim().to_string();
            }
            if let Some(u) = url {
                a.url = u.trim().to_string();
            }
            if let Some(s) = secret {
                a.secret = s.to_string();
            }
        }
        self.renormalize();
    }
    pub fn remove_api(&mut self, id: &str) -> bool {
        if self.clash_apis.len() <= 1 || !self.clash_apis.iter().any(|a| a.id == id) {
            return false;
        }
        self.clash_apis.retain(|a| a.id != id);
        if self.active_clash_api_id == id {
            self.active_clash_api_id = self.clash_apis[0].id.clone();
        }
        true
    }
    pub fn set_single_api(&mut self, url: &str, secret: &str, name: &str) {
        let id = new_id("api");
        self.clash_apis = vec![ClashApi {
            id: id.clone(),
            name: name.to_string(),
            url: url.trim().to_string(),
            secret: secret.to_string(),
        }];
        self.active_clash_api_id = id;
        self.renormalize();
    }

    // ----- profiles -----
    pub fn add_profile(&mut self, name: &str, kind: ProfileType, source: &str, interval: u32) -> String {
        let id = new_id("cfg");
        self.config_profiles.push(ConfigProfile {
            id: id.clone(),
            name: name.trim().to_string(),
            kind,
            source: source.to_string(),
            auto_update_interval: interval,
            last_updated: Some(now_iso()),
            last_fetch_error: None,
            last_fetch_failed_at: None,
            last_local_change_at: None,
            backup_updated_at: None,
        });
        self.renormalize();
        id
    }
    pub fn remove_profile(&mut self, id: &str) -> bool {
        let before = self.config_profiles.len();
        self.config_profiles.retain(|p| p.id != id);
        if self.active_config_profile_id == id {
            self.active_config_profile_id.clear();
        }
        before != self.config_profiles.len()
    }
    pub fn set_active_profile(&mut self, id: &str) {
        if self.config_profiles.iter().any(|p| p.id == id) {
            self.active_config_profile_id = id.to_string();
        }
    }

    pub fn group_test_url(&self, group: Option<&str>) -> String {
        if let Some(g) = group {
            if let Some(u) = self.group_test_urls.get(g) {
                return u.clone();
            }
        }
        if self.latency_test_url.is_empty() {
            DEFAULT_TEST_URL.into()
        } else {
            self.latency_test_url.clone()
        }
    }
}

pub fn config_path() -> PathBuf {
    crate::prefs::data_dir().join("panel-config.json")
}

fn load() -> AppConfig {
    let raw = std::fs::read(config_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or(Value::Object(Map::new()));
    normalize(&raw)
}

fn save(cfg: &AppConfig) {
    crate::persistence::save(config_path(), cfg);
}

pub struct ConfigStore(pub Entity<AppConfig>);
impl Global for ConfigStore {}

pub fn init(cx: &mut App) {
    let e = cx.new(|_| load());
    cx.set_global(ConfigStore(e));
}

pub fn entity(cx: &App) -> Entity<AppConfig> {
    cx.global::<ConfigStore>().0.clone()
}

/// Snapshot of the current config.
pub fn get(cx: &App) -> AppConfig {
    cx.global::<ConfigStore>().0.read(cx).clone()
}

/// Read a value from the current config without cloning everything.
pub fn with<R>(cx: &App, f: impl FnOnce(&AppConfig) -> R) -> R {
    f(cx.global::<ConfigStore>().0.read(cx))
}

/// Mutate, persist and notify observers (only when something changed).
pub fn update<R>(cx: &mut App, f: impl FnOnce(&mut AppConfig) -> R) -> R {
    let e = entity(cx);
    e.update(cx, |c, cx: &mut Context<AppConfig>| {
        let before = c.clone();
        let r = f(c);
        if *c != before {
            save(c);
            cx.notify();
        }
        r
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let c = AppConfig::default();
        assert_eq!(c.clash_apis.len(), 1);
        assert_eq!(c.clash_apis[0].name, "默认 API");
        assert_eq!(c.clash_apis[0].url, DEFAULT_API_URL);
        assert_eq!(c.startup_delay_seconds, 30);
        assert!(c.panel_auto_check_update);
        assert_eq!(c.active_clash_api_id, c.clash_apis[0].id);
    }

    #[test]
    fn roundtrip_and_clamp() {
        let raw = serde_json::json!({
            "startupDelaySeconds": 99999,
            "configPath": "\\\\?\\C:\\cfg.json",
            "configProfiles": [],
            "clashApis": [{"id": "a", "name": " ", "url": "", "secret": "s"}],
        });
        let c = normalize(&raw);
        assert_eq!(c.startup_delay_seconds, 3600);
        assert_eq!(c.config_profiles[0].source, "C:\\cfg.json");
        assert_eq!(c.config_profiles[0].name, "默认配置");
        assert_eq!(c.active_config_profile_id, c.config_profiles[0].id);
        assert_eq!(c.clash_apis[0].name, "API");
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(normalize(&v), c);
    }

    #[test]
    fn iso() {
        assert_eq!(iso_from_ms(0), "1970-01-01T00:00:00.000Z");
        let ms = 1_764_057_600_123;
        assert_eq!(parse_iso_ms(&iso_from_ms(ms)), Some(ms));
        assert_eq!(parse_iso_ms("2024-02-29T12:00:00Z"), Some(1_709_208_000_000));
    }
}
