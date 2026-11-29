//! Live Clash rules with local sing-box rule-set inspection.

mod probe;
mod view;

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use futures::{StreamExt, stream};
use gpui::{AnyView, App, AppContext, Context, Entity, Task, Window};
use gpui_kit::component::input::{InputEvent, InputState};
use desktop_core::srs::{self, RuleEntry};

use crate::{
    backend, runtime,
    state::{
        appcfg,
        clash::{self, Endpoint, Proxy, Rule, RuleProvider},
        lifecycle::{self, CoreEvent},
        nav::{self, Page},
        toast,
    },
};

/// Rules and rule sets are separate tabs so neither list is squeezed into a side column.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Rules,
    Sets,
}

#[derive(Clone, PartialEq, Eq)]
struct RuleSource {
    dir: String,
    config: String,
    binary: String,
}

impl RuleSource {
    fn list(self, tag: String) -> impl Future<Output = Result<Vec<RuleEntry>, String>> {
        runtime::blocking(move || srs::srs_list_provider(self.dir, self.config, self.binary, tag))
    }

    fn matches(self, tag: String, target: String) -> impl Future<Output = Result<bool, String>> {
        runtime::blocking(move || {
            srs::srs_match_provider(self.dir, self.config, self.binary, tag, target)
        })
    }
}

#[derive(Default)]
struct Detail {
    selected: Option<String>,
    query: String,
    entries: Vec<RuleEntry>,
    loading: bool,
    error: Option<String>,
    result: Option<Result<bool, String>>,
    list_task: Option<Task<()>>,
    match_task: Option<Task<()>>,
}

#[derive(Default)]
struct Probe {
    pending: bool,
    providers: HashMap<String, Result<bool, String>>,
    task: Option<Task<()>>,
}

struct Rules {
    rules: Vec<Rule>,
    providers: Vec<RuleProvider>,
    proxies: HashMap<String, Proxy>,
    final_outbound: String,
    source: Option<RuleSource>,
    search: Entity<InputState>,
    detail_search: Entity<InputState>,
    query: String,
    detail: Detail,
    tab: Tab,
    probe: Probe,
    ready: bool,
    loading: bool,
    loaded: bool,
    error: Option<String>,
    provider_error: Option<String>,
    config_error: Option<String>,
    epoch: u64,
    updating: HashSet<String>,
    /// Rule uuid -> the disabled state requested while the toggle is in flight.
    toggling: HashMap<String, bool>,
    /// Eased wheel scrolling for the provider list, the main column and a set's entries.
    providers_scroll: crate::motion::SmoothScroll,
    main_scroll: crate::motion::SmoothScroll,
    entries_scroll: crate::motion::SmoothScroll,
}

pub fn create(window: &mut Window, cx: &mut App) -> AnyView {
    let search = cx.new(|cx| {
        InputState::new(window, cx).placeholder("搜索规则和出站，或输入域名、IP 看它走哪条规则")
    });
    let detail_search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索规则集内容"));
    let ready = lifecycle::core_running(cx);
    let search_target = search.downgrade();
    crate::shell::register_search(cx, Page::Rules, move |window, cx| {
        if let Some(search) = search_target.upgrade() {
            search.update(cx, |s, cx| {
                s.focus(window, cx);
                s.select_all(window, cx);
            });
        }
    });
    let page = cx.new(|cx: &mut Context<Rules>| {
        cx.subscribe(&search, |p, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                p.query = input.read(cx).value().trim().to_lowercase();
                p.start_probe(cx);
            }
        })
        .detach();
        cx.subscribe(&detail_search, |p, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                p.detail.query = input.read(cx).value().trim().to_lowercase();
                p.match_detail(cx);
            }
        })
        .detach();
        cx.subscribe(
            &lifecycle::entity(cx),
            |p, _, event: &CoreEvent, cx| match event {
                CoreEvent::Down { .. } => p.reset(false, cx),
                CoreEvent::Up { .. } | CoreEvent::Restarted | CoreEvent::EndpointChanged { .. } => {
                    p.reset(lifecycle::core_running(cx), cx);
                    p.load(cx);
                }
                CoreEvent::Visibility(true) if nav::current(cx) == Page::Rules => p.load(cx),
                CoreEvent::Visibility(_) => {}
            },
        )
        .detach();
        cx.observe(&nav::entity(cx), |p, _, cx| {
            if nav::current(cx) == Page::Rules {
                p.load(cx);
            }
        })
        .detach();
        cx.observe(&crate::state::service::entity(cx), |_, _, cx| cx.notify())
            .detach();
        Rules {
            rules: Vec::new(),
            providers: Vec::new(),
            proxies: HashMap::new(),
            final_outbound: String::new(),
            source: None,
            search,
            detail_search,
            query: String::new(),
            detail: Detail::default(),
            tab: Tab::Rules,
            probe: Probe::default(),
            ready,
            loading: false,
            loaded: false,
            error: None,
            provider_error: None,
            config_error: None,
            epoch: 0,
            updating: HashSet::new(),
            toggling: HashMap::new(),
            providers_scroll: crate::motion::SmoothScroll::new(),
            main_scroll: crate::motion::SmoothScroll::new(),
            entries_scroll: crate::motion::SmoothScroll::new(),
        }
    });
    page.update(cx, |p, cx| {
        p.load(cx);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            loop {
                executor.timer(Duration::from_secs(2)).await;
                if this
                    .update(cx, |p, cx| {
                        if lifecycle::visible(cx)
                            && nav::current(cx) == Page::Rules
                            && (p.error.is_some() || p.provider_error.is_some())
                        {
                            p.load(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    });
    page.into()
}

impl Rules {
    fn reset(&mut self, ready: bool, cx: &mut Context<Self>) {
        self.epoch += 1;
        self.ready = ready;
        self.loading = false;
        self.loaded = false;
        self.error = None;
        self.provider_error = None;
        self.config_error = None;
        self.rules.clear();
        self.providers.clear();
        self.proxies.clear();
        self.final_outbound.clear();
        self.source = None;
        self.detail = Detail::default();
        self.probe = Probe::default();
        self.updating.clear();
        self.toggling.clear();
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if !self.ready || self.loading || !self.updating.is_empty() || !self.toggling.is_empty() {
            return;
        }
        self.loading = true;
        let epoch = self.epoch;
        let ep = Endpoint::current(cx);
        let (dir, binary) = appcfg::with(cx, |c| (c.working_dir.clone(), c.singbox_path.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let config = async move {
                let path = backend::running_config_path().await;
                let source = RuleSource {
                    dir,
                    binary,
                    config: path.clone().unwrap_or_default(),
                };
                let final_outbound = match path {
                    Ok(path) => backend::read_config(path)
                        .await
                        .and_then(|config| probe::final_outbound(&config)),
                    Err(e) => Err(e),
                };
                (source, final_outbound)
            };
            let (rules, providers, proxies, (source, final_outbound)) = futures::join!(
                clash::rules(ep.clone()),
                clash::rule_providers(ep.clone()),
                clash::proxies(ep),
                config
            );
            let _ = this.update(cx, |p, cx| {
                if p.epoch != epoch {
                    return;
                }
                p.loading = false;
                p.loaded = true;
                match rules {
                    Ok(rules) => {
                        p.rules = rules;
                        apply_pending(&mut p.rules, &p.toggling);
                        p.error = None;
                    }
                    Err(e) => p.error = Some(e.reason()),
                }
                match providers {
                    Ok(mut providers) => {
                        providers.sort_by_key(|p| p.name.to_lowercase());
                        p.providers = providers;
                        p.provider_error = None;
                    }
                    Err(e) => p.provider_error = Some(e.reason()),
                }
                if let Ok(proxies) = proxies {
                    p.proxies = proxies;
                }
                match final_outbound {
                    Ok(tag) => {
                        p.final_outbound = tag;
                        p.config_error = None;
                    }
                    Err(e) => {
                        p.final_outbound.clear();
                        p.config_error = Some(e);
                    }
                }
                p.source = Some(source);
                if let Some(tag) = &p.detail.selected {
                    if p.providers.iter().any(|provider| &provider.name == tag) {
                        p.load_detail(cx);
                    } else {
                        p.detail = Detail::default();
                    }
                }
                if p.detail.selected.is_none() {
                    if let Some(first) = p.providers.first() {
                        p.detail.selected = Some(first.name.clone());
                        p.load_detail(cx);
                    }
                }
                p.start_probe(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_probe(&mut self, cx: &mut Context<Self>) {
        self.probe = Probe::default();
        cx.notify();
        if !self.ready || !probe::is_target(&self.query) || self.providers.is_empty() {
            return;
        }
        let Some(source) = self.source.clone() else {
            return;
        };
        let query = self.query.clone();
        let tags: Vec<_> = self.providers.iter().map(|p| p.name.clone()).collect();
        let executor = cx.background_executor().clone();
        self.probe.pending = true;
        self.probe.task = Some(cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(400)).await;
            let results = stream::iter(tags)
                .map(|tag| {
                    let source = source.clone();
                    let query = query.clone();
                    async move {
                        let result = source.matches(tag.clone(), query).await;
                        (tag, result)
                    }
                })
                .buffer_unordered(4)
                .collect()
                .await;
            let _ = this.update(cx, |p, cx| {
                p.probe.pending = false;
                p.probe.providers = results;
                cx.notify();
            });
        }));
    }

    /// Open a rule set in the rule-set tab (from its list row or a tag in a rule).
    fn select(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.providers.iter().any(|p| p.name == tag) {
            return;
        }
        self.tab = Tab::Sets;
        if self.detail.selected.as_deref() != Some(tag) {
            self.detail = Detail::default();
            self.detail_search
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.detail.selected = Some(tag.to_owned());
            self.load_detail(cx);
        }
        cx.notify();
    }

    fn load_detail(&mut self, cx: &mut Context<Self>) {
        let (Some(tag), Some(source)) = (self.detail.selected.clone(), self.source.clone()) else {
            return;
        };
        self.detail.loading = true;
        self.detail.error = None;
        self.detail.list_task = Some(cx.spawn(async move |this, cx| {
            let entries = source.list(tag).await;
            let _ = this.update(cx, |p, cx| {
                p.detail.loading = false;
                match entries {
                    Ok(entries) => p.detail.entries = entries,
                    Err(error) => {
                        p.detail.entries.clear();
                        p.detail.error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
        self.match_detail(cx);
    }

    fn match_detail(&mut self, cx: &mut Context<Self>) {
        self.detail.match_task = None;
        self.detail.result = None;
        cx.notify();
        let (Some(tag), Some(source)) = (self.detail.selected.clone(), self.source.clone()) else {
            return;
        };
        let query = self.detail.query.clone();
        if !probe::is_target(&query) {
            return;
        }
        let executor = cx.background_executor().clone();
        self.detail.match_task = Some(cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(400)).await;
            let result = source.matches(tag, query).await;
            let _ = this.update(cx, |p, cx| {
                p.detail.result = Some(result);
                cx.notify();
            });
        }));
    }

    fn update_providers(&mut self, tags: Vec<String>, cx: &mut Context<Self>) {
        if !self.ready || self.loading {
            return;
        }
        let tags: Vec<_> = tags
            .into_iter()
            .filter(|tag| self.updating.insert(tag.clone()))
            .collect();
        if tags.is_empty() {
            return;
        }
        let ep = Endpoint::current(cx);
        let epoch = self.epoch;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut updates = stream::iter(tags)
                .map(|tag| {
                    let ep = ep.clone();
                    async move {
                        let result = clash::update_rule_provider(ep, &tag).await;
                        (tag, result)
                    }
                })
                .buffer_unordered(4);
            let mut updated = 0;
            while let Some((tag, result)) = updates.next().await {
                if result.is_ok() {
                    updated += 1;
                }
                if !this
                    .update(cx, |p, cx| {
                        if p.epoch != epoch {
                            return false;
                        }
                        p.updating.remove(&tag);
                        if let Err(e) = result {
                            toast::error(cx, format!("更新「{tag}」失败：{}", e.reason()));
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let _ = this.update(cx, |p, cx| {
                if p.epoch != epoch {
                    return;
                }
                if updated > 0 {
                    toast::info(cx, format!("已更新 {updated} 个规则集"));
                }
                p.load(cx);
            });
        })
        .detach();
    }

    /// Temporarily disables or re-enables a rule. The row flips at once and
    /// reverts if the core refuses; a reload follows once no toggle is pending.
    fn toggle_rule(&mut self, uuid: String, cx: &mut Context<Self>) {
        if !self.ready || self.toggling.contains_key(&uuid) {
            return;
        }
        let Some(rule) = self.rules.iter().find(|r| r.toggle_id() == Some(uuid.as_str())) else {
            return;
        };
        let previous = rule.is_disabled();
        self.toggling.insert(uuid.clone(), !previous);
        apply_pending(&mut self.rules, &self.toggling);
        let ep = Endpoint::current(cx);
        let epoch = self.epoch;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = clash::toggle_rule(ep, &uuid).await;
            let _ = this.update(cx, |p, cx| {
                if p.epoch != epoch {
                    return;
                }
                p.toggling.remove(&uuid);
                if let Err(e) = result {
                    set_disabled(&mut p.rules, &uuid, previous);
                    toast::error(cx, format!("切换规则失败：{}", e.reason()));
                }
                cx.notify();
                if p.toggling.is_empty() {
                    p.load(cx);
                }
            });
        })
        .detach();
    }

    fn chain<'a>(&'a self, outbound: &'a str) -> Vec<&'a str> {
        let mut chain = vec![outbound];
        let mut current = outbound;
        while let Some(next) = self
            .proxies
            .get(current)
            .and_then(|p| p.now.as_deref())
            .filter(|name| !name.is_empty())
        {
            if chain.contains(&next) {
                break;
            }
            chain.push(next);
            current = next;
        }
        chain
    }
}

fn set_disabled(rules: &mut [Rule], uuid: &str, disabled: bool) {
    for rule in rules.iter_mut().filter(|r| r.toggle_id() == Some(uuid)) {
        rule.disabled = Some(disabled);
    }
}

/// Keeps optimistic toggles visible when a refresh started before them lands.
fn apply_pending(rules: &mut [Rule], pending: &HashMap<String, bool>) {
    for (uuid, disabled) in pending {
        set_disabled(rules, uuid, *disabled);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(uuid: Option<&str>, disabled: Option<bool>) -> Rule {
        Rule {
            kind: "DomainSuffix".into(),
            payload: "a.com".into(),
            proxy: "DIRECT".into(),
            uuid: uuid.map(Into::into),
            disabled,
            ..Rule::default()
        }
    }

    #[test]
    fn pending_toggles_survive_refresh() {
        let mut rules = vec![rule(Some("a"), Some(false)), rule(Some("b"), None), rule(None, None)];
        let pending = HashMap::from([("a".to_owned(), true)]);
        apply_pending(&mut rules, &pending);
        assert!(rules[0].is_disabled());
        assert!(!rules[1].is_disabled());
        set_disabled(&mut rules, "a", false);
        assert!(!rules[0].is_disabled());
        assert_eq!(rules[2].disabled, None);
    }
}
