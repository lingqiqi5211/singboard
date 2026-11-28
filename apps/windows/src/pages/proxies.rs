//! Live Clash proxy groups and providers.

mod measurements;
mod parts;
mod providers;
mod testing;
mod view;

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use futures::{StreamExt, stream};
use gpui::{AnyView, App, AppContext, Context, Entity, FocusHandle, Global, Window};
use gpui_kit::component::input::{InputEvent, InputState};

use crate::{
    palette, prefs,
    state::{
        appcfg,
        clash::{self, Endpoint, Proxy, ProxyProvider},
        lifecycle::{self, CoreEvent},
        mode,
        nav::{self, Page},
        service, toast,
    },
};

use measurements::{Cache, JobKey};

const IPV6_URL: &str = "https://ipv6.google.com/generate_204";
const SORT_KEY: &str = "proxy-sort";
const EXPANDED_KEY: &str = "proxy-expanded";
const GROUP_KEY: &str = "proxy-group";

fn contains(text: &str, q: &str) -> bool {
    q.is_empty() || text.to_lowercase().contains(q)
}

#[derive(Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
enum Sort {
    #[default]
    Default,
    Delay,
    Name,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Groups,
    Providers,
}

struct Undo {
    group: String,
    from: String,
    to: String,
    until: Instant,
}

struct UrlEdit {
    group: String,
    input: Entity<InputState>,
    error: Option<String>,
}

struct Proxies {
    proxies: HashMap<String, Proxy>,
    providers: Vec<ProxyProvider>,
    selected: String,
    tab: Tab,
    sort: Sort,
    search: Entity<InputState>,
    query: String,
    edit: Option<UrlEdit>,
    loading: bool,
    error: Option<String>,
    provider_error: Option<String>,
    epoch: u64,
    ready: bool,
    switching: bool,
    switch_revision: u64,
    undo: Option<Undo>,
    endpoint: String,
    measurements: Cache,
    queue_restored: bool,
    testing_groups: HashMap<String, testing::Batch>,
    running_jobs: HashSet<JobKey>,
    frozen_orders: HashMap<String, Vec<String>>,
    detail_group: Option<String>,
    detail_focus: FocusHandle,
    detail_hovered: bool,
    detail_focused: bool,
    expanded: HashSet<String>,
    provider_work: HashSet<String>,
    global_mode: bool,
    /// Last rendered ↓/↑ speed of the detail group, so feed ticks only repaint on change.
    speed_shown: (f64, f64),
}

struct ProxyPage(Entity<Proxies>);
impl Global for ProxyPage {}

pub fn create(window: &mut Window, cx: &mut App) -> AnyView {
    let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索节点或组"));
    let ready = lifecycle::core_running(cx);
    let endpoint = testing::endpoint_key(cx, &Endpoint::current(cx));
    let measurements = Cache::load(prefs::data_dir().join("proxy-tests.json"), appcfg::now_ms());
    let sort = prefs::prefs(cx)
        .read(cx)
        .ui_get(SORT_KEY)
        .unwrap_or_default();
    let stored = prefs::prefs(cx).read(cx);
    let expanded: HashSet<String> = stored
        .ui_get::<Vec<String>>(EXPANDED_KEY)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let selected: String = stored.ui_get(GROUP_KEY).unwrap_or_default();
    let tab = if cfg!(debug_assertions)
        && std::env::var("SINGBOARD_PROXIES_TAB").is_ok_and(|v| v == "providers")
    {
        Tab::Providers
    } else {
        Tab::Groups
    };
    let page = cx.new(|cx: &mut Context<Proxies>| {
        cx.subscribe(&search, |p, input, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                p.query = input.read(cx).value().trim().to_lowercase();
                cx.notify();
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
                CoreEvent::Visibility(true) => p.load(cx),
                CoreEvent::Visibility(false) => {}
            },
        )
        .detach();
        cx.observe(&nav::entity(cx), |p, _, cx| {
            if nav::current(cx) == Page::Proxies {
                p.load(cx);
            } else {
                p.set_detail_group(None);
            }
        })
        .detach();
        cx.observe(&mode::entity(cx), |p, m, cx| {
            p.global_mode = m.read(cx).mode.eq_ignore_ascii_case("global");
            let first = p.groups().first().map(|(name, _)| (*name).clone());
            if first.is_some() && p.groups().iter().all(|(name, _)| **name != p.selected) {
                p.selected = first.unwrap_or_default();
            }
            cx.notify();
        })
        .detach();
        cx.observe(&super::connections::feed::entity(cx), |p, _, cx| {
            if p.ready
                && p.tab == Tab::Groups
                && nav::current(cx) == Page::Proxies
                && p.group_speed(cx) != p.speed_shown
            {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&service::entity(cx), |p, _, cx| {
            if !p.ready {
                cx.notify();
            }
        })
        .detach();
        let detail_focus = cx.focus_handle();
        cx.on_focus_in(&detail_focus, window, |p, _, cx| {
            p.detail_focused = true;
            p.update_detail_order(cx);
        })
        .detach();
        cx.on_focus_out(&detail_focus, window, |p, _, _, cx| {
            p.detail_focused = false;
            p.update_detail_order(cx);
        })
        .detach();
        Proxies {
            proxies: HashMap::new(),
            providers: Vec::new(),
            selected,
            tab,
            sort,
            search,
            query: String::new(),
            edit: None,
            loading: false,
            error: None,
            provider_error: None,
            epoch: 0,
            ready,
            switching: false,
            switch_revision: 0,
            undo: None,
            endpoint,
            measurements,
            queue_restored: false,
            testing_groups: HashMap::new(),
            running_jobs: HashSet::new(),
            frozen_orders: HashMap::new(),
            detail_group: None,
            detail_focus,
            detail_hovered: false,
            detail_focused: false,
            global_mode: mode::entity(cx)
                .read(cx)
                .mode
                .eq_ignore_ascii_case("global"),
            expanded,
            provider_work: HashSet::new(),
            speed_shown: (0., 0.),
        }
    });
    cx.set_global(ProxyPage(page.clone()));
    let weak = page.downgrade();
    crate::shell::register_search(cx, Page::Proxies, move |window, cx| {
        if let Some(page) = weak.upgrade() {
            let search = page.read(cx).search.clone();
            search.update(cx, |s, cx| {
                s.focus(window, cx);
                s.select_all(window, cx);
            });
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
                            && p.ready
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
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            loop {
                executor.timer(Duration::from_secs(20)).await;
                if this
                    .update(cx, |p, cx| {
                        if lifecycle::visible(cx) && nav::current(cx) == Page::Proxies {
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

/// Register once after palette initialization. Creating the page early also preloads its nodes.
pub fn register_palette(cx: &mut App) {
    palette::register(cx, |cx| {
        let Some(page) = cx.try_global::<ProxyPage>() else {
            return Vec::new();
        };
        let p = page.0.read(cx);
        let mut seen = HashSet::new();
        let mut groups = p.groups();
        groups.sort_by_key(|(_, proxy)| !manual(proxy));
        groups
            .into_iter()
            .flat_map(|(group, proxy)| {
                proxy
                    .all
                    .iter()
                    .flatten()
                    .filter_map(|node| {
                        let proxy = p.proxies.get(node)?;
                        if proxy.all.is_some() || is_builtin(proxy) {
                            return None;
                        }
                        Some((group.clone(), node.clone(), proxy.kind.clone()))
                    })
                    .collect::<Vec<_>>()
            })
            .filter_map(|(group, name, kind)| {
                if !seen.insert(name.clone()) {
                    return None;
                }
                let target = name.clone();
                Some(
                    palette::Item::new("节点", name, "globe", move |window, cx| {
                        let Some(page) = cx.try_global::<ProxyPage>().map(|g| g.0.clone()) else {
                            return;
                        };
                        page.update(cx, |p, cx| {
                            p.tab = Tab::Groups;
                            p.selected = group.clone();
                            prefs::set_ui(cx, GROUP_KEY, &group);
                            p.query = target.to_lowercase();
                            p.search
                                .update(cx, |s, cx| s.set_value(target.clone(), window, cx));
                            p.switch(&group, &target, true, cx);
                            cx.notify();
                        });
                        nav::go(cx, Page::Proxies);
                    })
                    .hint(kind)
                    .keywords("代理 节点 proxy"),
                )
            })
            .collect()
    });
}

fn is_builtin(p: &Proxy) -> bool {
    matches!(
        p.kind.to_ascii_lowercase().as_str(),
        "direct" | "reject" | "rejectdrop" | "pass" | "compatible" | "dns"
    )
}

fn manual(p: &Proxy) -> bool {
    p.kind.eq_ignore_ascii_case("selector")
}

impl Proxies {
    fn reset(&mut self, ready: bool, cx: &mut Context<Self>) {
        self.epoch += 1;
        self.ready = ready;
        self.proxies.clear();
        self.providers.clear();
        self.loading = false;
        self.error = None;
        self.provider_error = None;
        self.switching = false;
        self.undo = None;
        self.edit = None;
        self.endpoint = testing::endpoint_key(cx, &Endpoint::current(cx));
        self.queue_restored = false;
        self.testing_groups.clear();
        self.running_jobs.clear();
        self.set_detail_group(None);
        self.frozen_orders.clear();
        self.provider_work.clear();
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if !self.ready || self.loading || self.switching || !self.provider_work.is_empty() {
            return;
        }
        self.loading = true;
        let ep = Endpoint::current(cx);
        if self.endpoint != testing::endpoint_key(cx, &ep) {
            self.loading = false;
            return;
        }
        let epoch = self.epoch;
        let revision = self.switch_revision;
        let fetched_at = appcfg::now_ms();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (proxies, providers) =
                futures::join!(clash::proxies(ep.clone()), clash::proxy_providers(ep));
            let _ = this.update(cx, |p, cx| {
                if p.epoch != epoch
                    || p.endpoint != testing::endpoint_key(cx, &Endpoint::current(cx))
                {
                    return;
                }
                p.loading = false;
                if p.switch_revision != revision {
                    p.load(cx);
                    return;
                }
                let has_proxies = proxies.is_ok();
                let has_providers = providers.is_ok();
                match proxies {
                    Ok(proxies) => {
                        p.proxies = proxies;
                        p.error = None;
                    }
                    Err(e) => p.error = Some(e.reason()),
                }
                match providers {
                    Ok(providers) => {
                        p.providers = providers
                            .into_values()
                            .filter(|p| {
                                p.name != "default"
                                    && !p.vehicle_type.eq_ignore_ascii_case("Compatible")
                            })
                            .collect();
                        p.providers.sort_by_key(|p| p.name.to_lowercase());
                        p.provider_error = None;
                    }
                    Err(e) => p.provider_error = Some(e.reason()),
                }
                if p.groups().iter().all(|(name, _)| **name != p.selected) {
                    p.selected = p
                        .groups()
                        .first()
                        .map(|(name, _)| (*name).clone())
                        .unwrap_or_default();
                }
                if has_proxies {
                    p.load_measurements(fetched_at, has_providers, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn groups(&self) -> Vec<(&String, &Proxy)> {
        let order = self
            .proxies
            .get("GLOBAL")
            .and_then(|p| p.all.as_deref())
            .unwrap_or_default();
        let mut groups: Vec<_> = self
            .proxies
            .iter()
            .filter(|(name, p)| p.all.is_some() && (self.global_mode || name.as_str() != "GLOBAL"))
            .collect();
        groups.sort_by(|(a, _), (b, _)| {
            let rank = |name: &String| {
                (
                    name == "GLOBAL",
                    order.iter().position(|n| n == name).unwrap_or(usize::MAX),
                )
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
        });
        groups
    }

    /// Summed ↓/↑ speed of active connections routed through the detail group.
    fn group_speed(&self, cx: &App) -> (f64, f64) {
        let Some(group) = self.detail_group.as_deref() else {
            return (0., 0.);
        };
        super::connections::feed::entity(cx)
            .read(cx)
            .snapshot
            .active
            .iter()
            .filter(|row| row.conn.chains.iter().any(|c| c == group))
            .fold((0., 0.), |(d, u), row| {
                (d + row.down_speed, u + row.up_speed)
            })
    }

    fn node(&self, name: &str) -> Option<&Proxy> {
        self.proxies.get(name).or_else(|| {
            self.providers
                .iter()
                .flat_map(|p| &p.proxies)
                .find(|p| p.name == name)
        })
    }

    fn resolved<'a>(&'a self, name: &'a str) -> &'a str {
        let mut name = name;
        let mut seen = HashSet::new();
        while seen.insert(name) {
            let Some(next) = self
                .node(name)
                .and_then(|p| p.now.as_deref())
                .filter(|s| !s.is_empty())
            else {
                break;
            };
            name = next;
        }
        name
    }

    fn url(&self, group: &str, cx: &App) -> String {
        appcfg::with(cx, |c| {
            c.group_test_urls
                .get(group)
                .filter(|s| !s.is_empty())
                .cloned()
                .or_else(|| {
                    self.node(group)
                        .and_then(|p| p.test_url.clone())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| c.group_test_url(None))
        })
    }

    fn delay(&self, name: &str, url: &str) -> Option<i64> {
        self.measurements.get(&self.endpoint)?.delay(
            name,
            self.resolved(name),
            url,
            appcfg::now_ms(),
        )
    }

    fn delay_rank(&self, name: &str, url: &str) -> (i32, i64) {
        match self.delay(name, url) {
            Some(ms) if ms > 0 => (0, ms),
            None => (1, 0),
            _ => (2, 0),
        }
    }

    fn is_ipv6(&self, name: &str, cx: &App) -> bool {
        appcfg::with(cx, |c| c.ipv6_test_enabled)
            && self
                .measurements
                .get(&self.endpoint)
                .is_some_and(|data| data.ipv6(self.resolved(name), appcfg::now_ms()))
    }

    fn switch(&mut self, group: &str, to: &str, undoable: bool, cx: &mut Context<Self>) {
        if !self.ready || self.switching {
            return;
        }
        let Some(proxy) = self.proxies.get(group).filter(|p| manual(p)) else {
            return;
        };
        let from = proxy.now.clone().unwrap_or_default();
        if from == to
            || !proxy
                .all
                .as_ref()
                .is_some_and(|names| names.iter().any(|n| n == to))
        {
            return;
        }
        let (group, to) = (group.to_owned(), to.to_owned());
        self.switching = true;
        let epoch = self.epoch;
        let ep = Endpoint::current(cx);
        let executor = cx.background_executor().clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = clash::switch_proxy(ep, &group, &to).await;
            let until = Instant::now() + Duration::from_secs(8);
            let recorded = this
                .update(cx, |p, cx| {
                    if p.epoch != epoch {
                        return false;
                    }
                    p.switching = false;
                    cx.notify();
                    if let Err(e) = result {
                        toast::error(cx, format!("切换「{group}」失败：{}", e.reason()));
                        return false;
                    }
                    p.switch_revision += 1;
                    if let Some(proxy) = p.proxies.get_mut(&group) {
                        proxy.now = Some(to.clone());
                    }
                    p.undo = (undoable && !from.is_empty()).then_some(Undo {
                        group,
                        from,
                        to,
                        until,
                    });
                    p.load(cx);
                    p.undo.is_some()
                })
                .unwrap_or(false);
            if recorded {
                executor.timer(Duration::from_secs(8)).await;
                let _ = this.update(cx, |p, cx| {
                    if p.undo.as_ref().is_some_and(|u| u.until == until) {
                        p.undo = None;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn undo_switch(&mut self, cx: &mut Context<Self>) {
        if self.switching {
            return;
        }
        if let Some(undo) = self.undo.take().filter(|u| Instant::now() < u.until) {
            self.switch(&undo.group, &undo.from, false, cx);
        }
        cx.notify();
    }

    fn open_url(&mut self, group: &str, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url(group, cx);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(url));
        self.edit = Some(UrlEdit {
            group: group.to_string(),
            input: input.clone(),
            error: None,
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn save_url(&mut self, reset: bool, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.edit else { return };
        let url = if reset {
            String::new()
        } else {
            edit.input.read(cx).value().trim().to_string()
        };
        if !url.is_empty()
            && !reqwest::Url::parse(&url)
                .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
        {
            edit.error = Some("请输入有效的 HTTP 或 HTTPS 地址".into());
            cx.notify();
            return;
        }
        let group = edit.group.clone();
        appcfg::update(cx, |cfg| {
            if url.is_empty() {
                cfg.group_test_urls.remove(&group);
            } else {
                cfg.group_test_urls.insert(group, url);
            }
        });
        self.edit = None;
        cx.notify();
    }

    /// Tests each node of the given providers through the regular queue with the
    /// provider's test URL, so results stream in node by node with progress
    /// instead of waiting for the core's provider health check to finish.
    fn check_providers(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        for name in names {
            let Some(provider) = self.providers.iter().find(|p| p.name == name) else {
                continue;
            };
            let url = provider
                .test_url
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| self.url(&name, cx));
            let nodes = provider.proxies.iter().map(|n| n.name.clone()).collect();
            self.test(Some(testing::provider_batch(&name)), nodes, url, cx);
        }
    }

    fn update_providers(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        if !self.ready || self.loading {
            return;
        }
        let names: Vec<_> = names
            .into_iter()
            .filter(|n| self.provider_work.insert(n.clone()))
            .collect();
        if names.is_empty() {
            return;
        }
        let ep = Endpoint::current(cx);
        let epoch = self.epoch;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut work = stream::iter(names)
                .map(|name| {
                    let ep = ep.clone();
                    async move {
                        let result = clash::update_proxy_provider(ep, &name).await;
                        (name, result)
                    }
                })
                .buffer_unordered(4);
            while let Some((name, result)) = work.next().await {
                if !this
                    .update(cx, |p, cx| {
                        if p.epoch != epoch {
                            return false;
                        }
                        p.provider_work.remove(&name);
                        if let Err(e) = result {
                            toast::error(cx, format!("「{name}」更新失败：{}", e.reason()));
                        }
                        p.load(cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
        })
        .detach();
    }
}
