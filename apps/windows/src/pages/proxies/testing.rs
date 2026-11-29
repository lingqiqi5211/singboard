use std::collections::{HashMap, HashSet};

use gpui::{App, Context};

use super::{
    IPV6_URL, Proxies, is_builtin,
    measurements::{self, Job, JobKey},
};
use crate::{
    pages::settings,
    state::{
        appcfg,
        clash::{self, DelayEntry, Endpoint, Proxy},
        service, toast,
    },
};

/// Batch keys for provider checks carry a prefix no group name can contain,
/// so a provider and a group that share a name keep separate progress.
const PROVIDER_BATCH: &str = "\u{1}provider:";

pub(super) fn provider_batch(provider: &str) -> String {
    format!("{PROVIDER_BATCH}{provider}")
}

fn batch_label(batch: &str) -> &str {
    batch.strip_prefix(PROVIDER_BATCH).unwrap_or(batch)
}

/// A running group or provider test. Finished jobs leave the pending queue,
/// so progress is `total` minus the jobs of this batch still queued.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Batch {
    pub total: usize,
    pub failed: usize,
}

pub(super) fn endpoint_key(cx: &App, ep: &Endpoint) -> String {
    appcfg::with(cx, |c| {
        measurements::endpoint_key(&c.active_api().id, &ep.url, &ep.secret)
    })
}

impl Proxies {
    pub(super) fn test(
        &mut self,
        batch: Option<String>,
        names: Vec<String>,
        url: String,
        cx: &mut Context<Self>,
    ) {
        if !self.ready
            || !self.queue_restored
            || self.endpoint != endpoint_key(cx, &Endpoint::current(cx))
            || batch
                .as_ref()
                .is_some_and(|g| self.testing_groups.contains_key(g))
        {
            return;
        }
        let now = appcfg::now_ms();
        let ipv6 = appcfg::with(cx, |c| c.ipv6_test_enabled);
        let names: Vec<_> = names
            .into_iter()
            .filter(|name| !self.node(name).is_some_and(is_builtin))
            .collect();
        let data = self.measurements.get_mut(&self.endpoint);
        let mut keys: HashSet<_> = data.pending.iter().map(Job::key).collect();
        let before = data.pending.len();
        data.pending.extend(names.into_iter().filter_map(|name| {
            let job = Job {
                name,
                url: url.clone(),
                batch: batch.clone(),
                queued_at: now,
                ipv6,
                ipv6_target: None,
            };
            keys.insert(job.key()).then_some(job)
        }));
        if data.pending.len() == before {
            return;
        }
        self.measurements.save();
        if let Some(group) = batch {
            self.start_batch(&group, cx);
        }
        self.pump_tests(cx);
        cx.notify();
    }

    /// `(done, total)` for a running group (or `provider_batch`) test.
    pub(super) fn batch_progress(&self, batch: &str) -> Option<(usize, usize)> {
        let total = self.testing_groups.get(batch)?.total;
        let left = self.measurements.get(&self.endpoint).map_or(0, |data| {
            data.pending
                .iter()
                .filter(|job| job.batch.as_deref() == Some(batch))
                .count()
        });
        Some((total.saturating_sub(left), total))
    }

    fn batch_has(&self, batch: &str, name: &str) -> bool {
        match batch.strip_prefix(PROVIDER_BATCH) {
            Some(provider) => match self.providers.iter().find(|p| p.name == provider) {
                Some(provider) => provider.proxies.iter().any(|node| node.name == name),
                // Providers may not have loaded yet; the node check still applies.
                None => self.providers.is_empty(),
            },
            None => self
                .proxies
                .get(batch)
                .and_then(|p| p.all.as_ref())
                .is_some_and(|nodes| nodes.iter().any(|node| node == name)),
        }
    }

    pub(super) fn is_testing(&self, name: &str, url: &str) -> bool {
        self.queue_restored
            && self.measurements.get(&self.endpoint).is_some_and(|data| {
                data.pending
                    .iter()
                    .any(|job| job.name == name && job.url == url)
            })
    }

    pub(super) fn load_measurements(
        &mut self,
        fetched_at: i64,
        providers_loaded: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let ep = Endpoint::current(cx);
        if self.endpoint != endpoint_key(cx, &ep) {
            return false;
        }
        let now = appcfg::now_ms();
        let mut changed = self
            .measurements
            .prune(now, self.queue_restored.then_some(&self.endpoint));
        let mut histories = HashMap::new();
        let mut has_history = HashMap::new();
        let nodes =
            self.proxies
                .iter()
                .map(|(name, proxy)| (name.as_str(), proxy, None))
                .chain(
                    self.providers
                        .iter()
                        .filter(|_| providers_loaded)
                        .flat_map(|provider| {
                            provider.proxies.iter().map(|proxy| {
                                (proxy.name.as_str(), proxy, provider.test_url.as_deref())
                            })
                        }),
                );
        for (name, proxy, provider_url) in nodes.filter(|(_, proxy, _)| !is_builtin(proxy)) {
            collect_history(&mut histories, name, proxy, provider_url);
            if proxy.all.is_none() {
                *has_history.entry(name).or_insert(false) |= !proxy.history.is_empty()
                    || proxy
                        .extra
                        .as_ref()
                        .is_some_and(|extra| extra.values().any(|value| !value.history.is_empty()));
            }
        }
        // The service uptime describes the built-in controller. A remote or
        // custom controller can have a different restart history.
        let core_started_at = (providers_loaded && ep.url == appcfg::DEFAULT_API_URL)
            .then(|| service::entity(cx).read(cx).core_start_ms())
            .flatten();
        let data = self.measurements.get_mut(&self.endpoint);
        for ((name, url), latest) in histories {
            changed |= data.observe_history(name, url, false, latest, core_started_at, fetched_at);
            if url == IPV6_URL {
                changed |=
                    data.observe_history(name, url, true, latest, core_started_at, fetched_at);
            }
        }
        if core_started_at.is_some() {
            let missing = has_history
                .into_iter()
                .filter_map(|(name, has_history)| (!has_history).then_some(name))
                .collect();
            changed |= data.invalidate_missing_history(&missing, core_started_at, fetched_at);
        }
        if !self.queue_restored {
            changed |= self.restore_queue(cx);
        }
        if changed {
            self.measurements.save();
        }
        self.pump_tests(cx);
        changed
    }

    fn restore_queue(&mut self, cx: &Context<Self>) -> bool {
        self.queue_restored = true;
        let Some(data) = self.measurements.get(&self.endpoint) else {
            return false;
        };
        let before = data.pending.len();
        let mut keys = HashSet::new();
        let known = |name: &str| {
            self.node(name).map_or_else(
                || {
                    self.proxies
                        .values()
                        .any(|p| p.all.iter().flatten().any(|member| member == name))
                },
                |proxy| !is_builtin(proxy),
            )
        };
        let jobs: Vec<_> = data
            .pending
            .iter()
            .filter(|job| {
                known(&job.name)
                    && job.ipv6_target.as_deref().is_none_or(known)
                    && job.batch.as_ref().is_none_or(|batch| self.batch_has(batch, &job.name))
                    && keys.insert(job.key())
            })
            .cloned()
            .collect();
        let groups: HashSet<_> = jobs.iter().filter_map(|job| job.batch.clone()).collect();
        let changed = before != jobs.len();
        self.measurements.get_mut(&self.endpoint).pending = jobs;
        for group in groups {
            self.start_batch(&group, cx);
        }
        changed
    }

    fn pump_tests(&mut self, cx: &mut Context<Self>) {
        let ep = Endpoint::current(cx);
        if !self.ready || !self.queue_restored || self.endpoint != endpoint_key(cx, &ep) {
            return;
        }
        let timeout = settings::latency_timeout_ms(cx);
        let concurrency = settings::latency_concurrency(cx);
        let epoch = self.epoch;
        while self.running_jobs.len() < concurrency {
            let Some(job) = self.measurements.get(&self.endpoint).and_then(|data| {
                data.pending
                    .iter()
                    .find(|job| !self.running_jobs.contains(&job.key()))
                    .cloned()
            }) else {
                return;
            };
            let key = job.key();
            self.running_jobs.insert(key.clone());
            let target = job
                .ipv6_target
                .clone()
                .unwrap_or_else(|| self.resolved(&job.name).to_owned());
            let ep = ep.clone();
            cx.spawn(async move |this, cx| {
                if !this
                    .update(cx, |p, cx| p.is_current_test(epoch, cx))
                    .unwrap_or(false)
                {
                    return;
                }
                if job.ipv6_target.is_none() {
                    let delay = clash::proxy_delay(ep.clone(), &job.name, &job.url, timeout).await;
                    let measured_at = appcfg::now_ms();
                    let reason = match &delay {
                        Err(e) => Some(e.reason()),
                        Ok(ms) if *ms <= 0 => Some("核心未返回有效延迟".to_owned()),
                        _ => None,
                    };
                    let run_ipv6 = this
                        .update(cx, |p, cx| {
                            if !p.is_current_test(epoch, cx) {
                                return false;
                            }
                            p.measurements.get_mut(&p.endpoint).finish_latency(
                                &job,
                                &target,
                                delay.unwrap_or(0).max(0),
                                measured_at,
                            );
                            p.measurements.save();
                            if let Some(reason) = reason {
                                if let Some(batch) = job
                                    .batch
                                    .as_ref()
                                    .and_then(|group| p.testing_groups.get_mut(group))
                                {
                                    batch.failed += 1;
                                } else {
                                    toast::error(
                                        cx,
                                        format!(
                                            "「{}」测速失败：{reason}\n测速地址：{}",
                                            job.name, job.url
                                        ),
                                    );
                                }
                            }
                            if !job.ipv6 {
                                p.finish_test(&key, job.batch.as_deref(), cx);
                            }
                            cx.notify();
                            job.ipv6
                        })
                        .unwrap_or(false);
                    if !run_ipv6 {
                        return;
                    }
                }
                let ipv6 = clash::proxy_delay(ep, &target, IPV6_URL, 2000)
                    .await
                    .unwrap_or(0)
                    .max(0);
                let measured_at = appcfg::now_ms();
                let _ = this.update(cx, |p, cx| {
                    if !p.is_current_test(epoch, cx) {
                        return;
                    }
                    p.measurements.get_mut(&p.endpoint).finish_ipv6(
                        &job,
                        &target,
                        ipv6,
                        measured_at,
                    );
                    p.measurements.save();
                    p.finish_test(&key, job.batch.as_deref(), cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn is_current_test(&self, epoch: u64, cx: &App) -> bool {
        self.epoch == epoch && self.endpoint == endpoint_key(cx, &Endpoint::current(cx))
    }

    fn finish_test(&mut self, key: &JobKey, batch: Option<&str>, cx: &mut Context<Self>) {
        self.running_jobs.remove(key);
        if let Some(group) = batch
            && !self.measurements.get(&self.endpoint).is_some_and(|data| {
                data.pending
                    .iter()
                    .any(|job| job.batch.as_deref() == Some(group))
            })
        {
            if let Some(batch) = self.testing_groups.remove(group).filter(|b| b.failed > 0) {
                toast::error(
                    cx,
                    format!("「{}」有 {} 个节点测速失败", batch_label(group), batch.failed),
                );
            }
            self.release_order(group);
        }
        self.pump_tests(cx);
    }

    fn start_batch(&mut self, group: &str, cx: &App) {
        self.freeze_order(group, cx);
        let total = self.measurements.get(&self.endpoint).map_or(0, |data| {
            data.pending
                .iter()
                .filter(|job| job.batch.as_deref() == Some(group))
                .count()
        });
        self.testing_groups.insert(group.into(), Batch { total, failed: 0 });
    }

    fn freeze_order(&mut self, group: &str, cx: &App) {
        if self.frozen_orders.contains_key(group) {
            return;
        }
        if let Some(mut nodes) = self.proxies.get(group).and_then(|p| p.all.clone()) {
            let url = self.url(group, cx);
            nodes.sort_by_key(|name| self.delay_rank(name, &url));
            self.frozen_orders.insert(group.into(), nodes);
        }
    }

    fn release_order(&mut self, group: &str) {
        let interacting = self.detail_group.as_deref() == Some(group)
            && (self.detail_hovered || self.detail_focused);
        if !interacting && !self.testing_groups.contains_key(group) {
            self.frozen_orders.remove(group);
        }
    }

    pub(super) fn set_detail_group(&mut self, group: Option<String>) {
        if self.detail_group == group {
            return;
        }
        let previous = std::mem::replace(&mut self.detail_group, group);
        self.node_scroll.reset();
        if self.detail_group.is_some() {
            self.replay_cards();
        }
        self.detail_hovered = false;
        self.detail_focused = false;
        if let Some(previous) = previous {
            self.release_order(&previous);
        }
    }

    /// Restart the staggered card entrance (new group, new sort order, page revisit).
    pub(super) fn replay_cards(&mut self) {
        self.detail_gen = self.detail_gen.wrapping_add(1);
        self.detail_since = std::time::Instant::now();
    }

    pub(super) fn update_detail_order(&mut self, cx: &mut Context<Self>) {
        if let Some(group) = self.detail_group.clone() {
            if self.detail_hovered || self.detail_focused {
                self.freeze_order(&group, cx);
            } else {
                self.release_order(&group);
            }
            cx.notify();
        }
    }
}

fn collect_history<'a>(
    histories: &mut HashMap<(&'a str, &'a str), Option<(i64, i64)>>,
    name: &'a str,
    proxy: &'a Proxy,
    provider_url: Option<&'a str>,
) {
    if let Some(extra) = &proxy.extra {
        for (url, value) in extra {
            add_history(histories, name, url, &value.history);
        }
    }
    let declared = proxy
        .test_url
        .as_deref()
        .filter(|url| !url.is_empty())
        .or(provider_url.filter(|url| !url.is_empty()));
    let primary = declared.or_else(|| {
        proxy
            .extra
            .as_ref()
            .is_none_or(|extra| extra.is_empty())
            .then_some(appcfg::DEFAULT_TEST_URL)
    });
    if let Some(url) = primary
        && proxy
            .extra
            .as_ref()
            .is_none_or(|extra| !extra.contains_key(url))
    {
        add_history(histories, name, url, &proxy.history);
    }
}

fn add_history<'a>(
    histories: &mut HashMap<(&'a str, &'a str), Option<(i64, i64)>>,
    name: &'a str,
    url: &'a str,
    history: &[DelayEntry],
) {
    let latest = match history.last() {
        Some(entry) => match history_time(&entry.time) {
            Some(at) => Some((at, entry.delay)),
            None => return,
        },
        None => None,
    };
    let current = histories.entry((name, url)).or_default();
    if latest.map(|(at, _)| at) > current.map(|(at, _)| at) {
        *current = latest;
    }
}

pub(super) fn history_time(time: &str) -> Option<i64> {
    let time = time.trim();
    let timestamp = appcfg::parse_iso_ms(time)?;
    let Some(index) = time.get(19..)?.find(['+', '-']) else {
        return Some(timestamp);
    };
    let offset = time.get(19 + index..)?;
    let (hours, minutes) = offset.get(1..)?.split_once(':')?;
    let minutes = hours.parse::<i64>().ok()? * 60 + minutes.parse::<i64>().ok()?;
    let signed_minutes = if offset.starts_with('-') {
        -minutes
    } else {
        minutes
    };
    Some(timestamp - signed_minutes * 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_core_history_in_utc_and_scopes_by_url() {
        let utc = history_time("2026-01-01T01:02:03.456Z").unwrap();
        assert_eq!(history_time("2026-01-01T09:02:03.456+08:00"), Some(utc));
        assert_eq!(history_time("2025-12-31T19:32:03.456-05:30"), Some(utc));
        let url = "https://provider.example/204";
        let proxy = Proxy {
            history: vec![DelayEntry {
                time: "2026-01-01T09:02:03.456+08:00".into(),
                delay: 51,
            }],
            ..Proxy::default()
        };
        let mut histories = HashMap::new();
        collect_history(&mut histories, "node", &proxy, Some(url));
        assert_eq!(histories.get(&("node", url)), Some(&Some((utc, 51))));
        assert!(!histories.contains_key(&("node", appcfg::DEFAULT_TEST_URL)));
    }
}
