use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const SAMPLE_TTL_MS: i64 = 7 * DAY_MS;
const PENDING_TTL_MS: i64 = DAY_MS;
const CORE_START_TOLERANCE_MS: i64 = 10_000;

pub(super) type JobKey = (String, String);

// Keep the API credentials out of the cache. If a Rust upgrade changes the
// hasher, existing cache entries expire without matching the new endpoint key.
pub(super) fn endpoint_key(id: &str, url: &str, secret: &str) -> String {
    let mut hasher = DefaultHasher::new();
    (id, url.trim_end_matches('/'), secret).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn fresh(at: i64, now: i64, ttl: i64) -> bool {
    at > 0 && (-CORE_START_TOLERANCE_MS..ttl).contains(&now.saturating_sub(at))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Job {
    pub name: String,
    pub url: String,
    pub batch: Option<String>,
    pub queued_at: i64,
    pub ipv6: bool,
    // This is set after the latency result is saved, when only IPv6 remains.
    pub ipv6_target: Option<String>,
}

impl Job {
    pub fn key(&self) -> JobKey {
        (self.name.clone(), self.url.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Sample {
    target: String,
    at: i64,
    delay: i64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Measurements {
    latency: HashMap<String, HashMap<String, Sample>>,
    ipv6: HashMap<String, Sample>,
    pub pending: Vec<Job>,
}

impl Measurements {
    pub fn delay(&self, name: &str, target: &str, url: &str, now: i64) -> Option<i64> {
        [target, name]
            .into_iter()
            .filter_map(|name| self.latency.get(name)?.get(url))
            .filter(|sample| sample.target == target && fresh(sample.at, now, SAMPLE_TTL_MS))
            .max_by_key(|sample| sample.at)
            .map(|sample| sample.delay)
    }

    pub fn ipv6(&self, target: &str, now: i64) -> bool {
        self.ipv6
            .get(target)
            .is_some_and(|sample| fresh(sample.at, now, SAMPLE_TTL_MS) && sample.delay > 0)
    }

    pub fn finish_latency(&mut self, job: &Job, target: &str, delay: i64, now: i64) {
        // A group test measures the node it resolves to. Recording the result
        // under that node too shares it with the node itself and with every
        // other group, nested or not, that currently resolves to it.
        let owners = std::iter::once(job.name.as_str()).chain((target != job.name).then_some(target));
        for owner in owners {
            let urls = self.latency.entry(owner.to_owned()).or_default();
            if urls.get(&job.url).is_none_or(|sample| sample.at <= now) {
                urls.insert(
                    job.url.clone(),
                    Sample {
                        target: target.into(),
                        at: now,
                        delay,
                    },
                );
            }
        }
        if job.ipv6 {
            if let Some(pending) = self.pending.iter_mut().find(|pending| *pending == job) {
                pending.ipv6_target = Some(target.into());
            }
        } else {
            self.pending.retain(|pending| pending != job);
        }
    }

    pub fn finish_ipv6(&mut self, job: &Job, target: &str, delay: i64, now: i64) {
        if self.ipv6.get(target).is_none_or(|sample| sample.at <= now) {
            self.ipv6.insert(
                target.into(),
                Sample {
                    target: target.into(),
                    at: now,
                    delay,
                },
            );
        }
        self.pending
            .retain(|pending| pending.name != job.name || pending.url != job.url);
    }

    pub fn observe_history(
        &mut self,
        name: &str,
        url: &str,
        ipv6: bool,
        latest: Option<(i64, i64)>,
        core_started_at: Option<i64>,
        fetched_at: i64,
    ) -> bool {
        let current = if ipv6 {
            self.ipv6.get(name)
        } else {
            self.latency.get(name).and_then(|urls| urls.get(url))
        };
        let (at, delay) = match latest {
            Some((at, delay)) if fresh(at, fetched_at, SAMPLE_TTL_MS) => (at, delay),
            // Empty history after a restart leaves the last cached result usable.
            // Empty history during the same core run can mean a failed health check.
            None if current
                .is_some_and(|sample| invalidated_by_core(sample, core_started_at, fetched_at)) =>
            {
                (fetched_at, 0)
            }
            _ => return false,
        };
        if current
            .is_some_and(|sample| sample.at >= at && fresh(sample.at, fetched_at, SAMPLE_TTL_MS))
        {
            return false;
        }
        let sample = Sample {
            target: name.into(),
            at,
            delay,
        };
        if ipv6 {
            self.ipv6.insert(name.into(), sample);
        } else {
            self.latency
                .entry(name.into())
                .or_default()
                .insert(url.into(), sample);
        }
        true
    }

    pub fn invalidate_missing_history(
        &mut self,
        nodes_without_history: &HashSet<&str>,
        core_started_at: Option<i64>,
        fetched_at: i64,
    ) -> bool {
        let mut changed = false;
        for sample in self.latency.values_mut().flat_map(|urls| urls.values_mut()) {
            if nodes_without_history.contains(sample.target.as_str())
                && invalidated_by_core(sample, core_started_at, fetched_at)
            {
                sample.delay = 0;
                sample.at = fetched_at;
                changed = true;
            }
        }
        changed
    }

    fn prune(&mut self, now: i64, prune_pending: bool) -> bool {
        let mut changed = false;
        self.latency.retain(|_, urls| {
            let before = urls.len();
            urls.retain(|_, sample| fresh(sample.at, now, SAMPLE_TTL_MS));
            changed |= urls.len() != before;
            !urls.is_empty()
        });
        let before = self.ipv6.len();
        self.ipv6
            .retain(|_, sample| fresh(sample.at, now, SAMPLE_TTL_MS));
        changed |= self.ipv6.len() != before;
        if prune_pending {
            let before = self.pending.len();
            self.pending
                .retain(|job| fresh(job.queued_at, now, PENDING_TTL_MS));
            changed |= self.pending.len() != before;
        }
        changed
    }

    fn is_empty(&self) -> bool {
        self.latency.is_empty() && self.ipv6.is_empty() && self.pending.is_empty()
    }
}

fn invalidated_by_core(sample: &Sample, core_started_at: Option<i64>, fetched_at: i64) -> bool {
    sample.delay > 0
        && sample.at < fetched_at
        && core_started_at.is_some_and(|start| sample.at > start + CORE_START_TOLERANCE_MS)
}

pub(super) struct Cache {
    path: PathBuf,
    endpoints: HashMap<String, Measurements>,
}

impl Cache {
    pub fn load(path: PathBuf, now: i64) -> Self {
        let endpoints = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut cache = Self { path, endpoints };
        if cache.prune(now, None) {
            cache.save();
        }
        cache
    }

    pub fn get(&self, key: &str) -> Option<&Measurements> {
        self.endpoints.get(key)
    }

    pub fn get_mut(&mut self, key: &str) -> &mut Measurements {
        self.endpoints.entry(key.to_owned()).or_default()
    }

    pub fn prune(&mut self, now: i64, active: Option<&str>) -> bool {
        let mut changed = false;
        self.endpoints.retain(|key, data| {
            changed |= data.prune(now, active != Some(key));
            !data.is_empty()
        });
        changed
    }

    pub fn save(&self) {
        if let Err(error) = write_cache(&self.path, &self.endpoints) {
            log::warn!("Failed to save proxy measurements: {error}");
        }
    }
}

fn write_cache(path: &Path, endpoints: &HashMap<String, Measurements>) -> io::Result<()> {
    let bytes = serde_json::to_vec(endpoints)?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 20 * DAY_MS;

    fn job(ipv6: bool) -> Job {
        Job {
            name: "node".into(),
            url: "https://example.test/204".into(),
            batch: Some("group".into()),
            queued_at: NOW,
            ipv6,
            ipv6_target: None,
        }
    }

    fn restore(data: &Measurements) -> Measurements {
        serde_json::from_slice(&serde_json::to_vec(data).unwrap()).unwrap()
    }

    #[test]
    fn in_flight_job_resumes_at_unfinished_phase() {
        let job = job(true);
        let data = Measurements {
            pending: vec![job.clone()],
            ..Measurements::default()
        };
        let mut data = restore(&data);
        assert_eq!(data.pending, [job.clone()]);
        data.finish_latency(&job, "leaf", 52, NOW);
        let mut data = restore(&data);
        assert_eq!(data.pending[0].ipv6_target.as_deref(), Some("leaf"));
        assert_eq!(data.delay("node", "leaf", &job.url, NOW), Some(52));
        let pending = data.pending[0].clone();
        data.finish_ipv6(&pending, "leaf", 1, NOW);
        let data = restore(&data);
        assert!(data.pending.is_empty());
        assert!(data.ipv6("leaf", NOW));
    }

    #[test]
    fn cache_reloads_separate_endpoint_queues_from_disk() {
        let directory =
            std::env::temp_dir().join(format!("singboard-proxy-tests-{}", std::process::id()));
        let path = directory.join("proxy-tests.json");
        let a = endpoint_key("a", "http://localhost:9090", "fake-token-a");
        let b = endpoint_key("b", "http://localhost:9090", "fake-token-b");
        let job = job(true);
        let mut cache = Cache::load(path.clone(), NOW);
        cache.get_mut(&a).pending.push(job.clone());
        cache.get_mut(&b).pending.push(job.clone());
        write_cache(&path, &cache.endpoints).unwrap();
        let mut cache = Cache::load(path.clone(), NOW);
        cache.get_mut(&a).finish_latency(&job, "leaf", 42, NOW);
        write_cache(&path, &cache.endpoints).unwrap();
        let cache = Cache::load(path.clone(), NOW);
        let contents = fs::read_to_string(&path).unwrap();
        fs::remove_dir_all(directory).unwrap();

        assert!(!contents.contains("fake-token"));
        assert_eq!(
            cache.get(&a).unwrap().pending[0].ipv6_target.as_deref(),
            Some("leaf")
        );
        assert_eq!(cache.get(&b).unwrap().pending[0].ipv6_target, None);
    }

    #[test]
    fn isolates_endpoint_credentials_url_and_group_target() {
        let key = endpoint_key("default", "http://localhost:9090/", "secret");
        assert_eq!(
            key,
            endpoint_key("default", "http://localhost:9090", "secret")
        );
        assert_ne!(
            key,
            endpoint_key("other", "http://localhost:9090", "secret")
        );
        assert_ne!(
            key,
            endpoint_key("default", "http://localhost:9999", "secret")
        );
        assert_ne!(
            key,
            endpoint_key("default", "http://localhost:9090", "new secret")
        );
        let mut data = Measurements::default();
        let job = job(false);
        data.finish_latency(&job, "leaf", 52, NOW);
        assert_eq!(data.delay("node", "other-leaf", &job.url, NOW), None);
        assert_eq!(
            data.delay("node", "leaf", "https://other.test/204", NOW),
            None
        );
    }

    #[test]
    fn expires_old_results_and_pending_jobs_independently() {
        let job = job(true);
        let mut data = Measurements {
            pending: vec![job.clone()],
            ..Measurements::default()
        };
        data.finish_latency(&job, "node", 52, NOW);
        assert!(data.prune(NOW + PENDING_TTL_MS, true));
        assert!(data.pending.is_empty());
        assert_eq!(
            data.delay("node", "node", &job.url, NOW + PENDING_TTL_MS),
            Some(52)
        );
        assert!(data.prune(NOW + SAMPLE_TTL_MS, true));
        assert!(data.is_empty());
    }

    #[test]
    fn removed_history_invalidates_results_for_resolved_group_nodes() {
        let job = job(true);
        let mut data = Measurements::default();
        data.finish_latency(&job, "leaf", 52, NOW);
        data.finish_ipv6(&job, "leaf", 1, NOW);
        let missing = ["leaf"].into_iter().collect();
        assert!(!data.invalidate_missing_history(&missing, Some(NOW + 1), NOW + 100));
        assert!(data.invalidate_missing_history(&missing, Some(NOW - 20_000), NOW + 100));
        assert_eq!(data.delay("node", "leaf", &job.url, NOW + 100), Some(0));
        assert!(data.ipv6("leaf", NOW + 100));
    }

    #[test]
    fn group_results_reach_the_resolved_node_and_sibling_groups() {
        let mut data = Measurements::default();
        let outer = Job {
            name: "outer".into(),
            ..job(false)
        };
        data.finish_latency(&outer, "leaf", 61, NOW);
        let url = outer.url.as_str();
        assert_eq!(data.delay("outer", "leaf", url, NOW), Some(61));
        assert_eq!(data.delay("leaf", "leaf", url, NOW), Some(61));
        // Another group (nested inside "outer" or not) that resolves to "leaf".
        assert_eq!(data.delay("inner", "leaf", url, NOW), Some(61));
        // Once a group is switched away from "leaf" its old result no longer applies.
        assert_eq!(data.delay("outer", "elsewhere", url, NOW), None);
        // A failure stays until a newer result arrives, also across page reloads.
        data.finish_latency(&Job { name: "leaf".into(), ..job(false) }, "leaf", 0, NOW + 5);
        let mut data = restore(&data);
        assert!(!data.observe_history("leaf", url, false, Some((NOW + 1, 70)), None, NOW + 10));
        assert_eq!(data.delay("inner", "leaf", url, NOW + 10), Some(0));
        assert_eq!(data.delay("outer", "leaf", url, NOW + 10), Some(0));
    }

    #[test]
    fn newer_history_and_same_core_failure_replace_previous_results() {
        let job = job(false);
        let mut data = Measurements::default();
        data.finish_latency(&job, "node", 50, NOW);
        let observe = |data: &mut Measurements, latest, start, fetched| {
            data.observe_history("node", &job.url, false, latest, start, fetched)
        };
        assert!(!observe(&mut data, Some((NOW - 1, 40)), None, NOW));
        assert!(!observe(&mut data, None, Some(NOW + 1), NOW + 100));
        assert!(!observe(&mut data, None, Some(NOW - 20_000), NOW));
        assert_eq!(data.delay("node", "node", &job.url, NOW + 100), Some(50));
        assert!(observe(&mut data, None, Some(NOW - 20_000), NOW + 100));
        assert_eq!(data.delay("node", "node", &job.url, NOW + 100), Some(0));
        assert!(observe(&mut data, Some((NOW + 200, 30)), None, NOW + 210));
        assert_eq!(data.delay("node", "node", &job.url, NOW + 210), Some(30));
    }
}
