//! Current page (port of router/nav). Pages navigate with [`go`].

use gpui::{App, AppContext, Entity, Global};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Overview,
    Proxies,
    Connections,
    Logs,
    Rules,
    Config,
    Settings,
}

impl Page {
    pub const ALL: [Page; 7] = [
        Page::Overview,
        Page::Proxies,
        Page::Connections,
        Page::Logs,
        Page::Rules,
        Page::Config,
        Page::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Page::Overview => "概览",
            Page::Proxies => "代理",
            Page::Connections => "连接",
            Page::Logs => "日志",
            Page::Rules => "规则",
            Page::Config => "配置",
            Page::Settings => "设置",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Page::Overview => "layout-dashboard",
            Page::Proxies => "globe",
            Page::Connections => "arrow-right-left",
            Page::Logs => "scroll-text",
            Page::Rules => "funnel",
            Page::Config => "file-code",
            Page::Settings => "sliders-horizontal",
        }
    }

    /// Vue route path, used for the persisted `startPage` setting.
    pub fn path(self) -> &'static str {
        match self {
            Page::Overview => "/overview",
            Page::Proxies => "/proxies",
            Page::Connections => "/connections",
            Page::Logs => "/logs",
            Page::Rules => "/rules",
            Page::Config => "/config",
            Page::Settings => "/settings",
        }
    }

    pub fn from_path(p: &str) -> Option<Page> {
        Page::ALL.into_iter().find(|x| x.path() == p)
    }
}

pub struct Nav {
    pub page: Page,
    /// Optional anchor inside the page (e.g. `clash-api` on Settings).
    pub anchor: Option<&'static str>,
}

pub struct NavStore(pub Entity<Nav>);
impl Global for NavStore {}

pub fn init(cx: &mut App) {
    // Debug builds: `SINGBOARD_START_PAGE=/logs` overrides the persisted start page.
    let debug_start = cfg!(debug_assertions)
        .then(|| std::env::var("SINGBOARD_START_PAGE").ok())
        .flatten()
        .and_then(|p| Page::from_path(&p));
    let start = debug_start
        .or_else(|| super::appcfg::with(cx, |c| Page::from_path(&c.start_page)))
        .unwrap_or(Page::Proxies);
    let e = cx.new(|_| Nav { page: start, anchor: None });
    cx.set_global(NavStore(e));
}

pub fn entity(cx: &App) -> Entity<Nav> {
    cx.global::<NavStore>().0.clone()
}

pub fn current(cx: &App) -> Page {
    cx.global::<NavStore>().0.read(cx).page
}

pub fn go(cx: &mut App, page: Page) {
    go_anchor(cx, page, None);
}

pub fn go_anchor(cx: &mut App, page: Page, anchor: Option<&'static str>) {
    if current(cx) == Page::Config && page != Page::Config &&
        !crate::pages::config::allow_leave(cx, move |cx| go_anchor(cx, page, anchor)) {
        return;
    }
    entity(cx).update(cx, |n, cx| {
        n.page = page;
        n.anchor = anchor;
        cx.notify();
    });
}
