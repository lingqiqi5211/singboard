//! Page views. Each page is an entity created lazily by the shell on first visit
//! and kept alive afterwards (state such as scroll position and filters survive
//! page switches). Every page lives in its own module and exposes
//! `pub fn create(window, cx) -> AnyView`.

use gpui::{AnyView, App, Window};

use crate::state::nav::Page;

pub mod overview;
pub mod proxies;
pub mod connections;
pub mod logs;
pub mod rules;
pub mod config;
pub mod settings;

pub fn create(page: Page, window: &mut Window, cx: &mut App) -> AnyView {
    match page {
        Page::Overview => overview::create(window, cx),
        Page::Proxies => proxies::create(window, cx),
        Page::Connections => connections::create(window, cx),
        Page::Logs => logs::create(window, cx),
        Page::Rules => rules::create(window, cx),
        Page::Config => config::create(window, cx),
        Page::Settings => settings::create(window, cx),
    }
}
