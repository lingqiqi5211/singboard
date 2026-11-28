//! App-wide stores. Each store is a gpui entity held in a global; views
//! `cx.observe(&store::entity(cx), ..)` and re-render on change.

pub mod appcfg;
pub mod clash;
pub mod configops;
pub mod lifecycle;
pub mod modal;
pub mod mode;
pub mod nav;
pub mod service;
pub mod toast;
pub mod traffic;

use gpui::App;

pub fn init(cx: &mut App) {
    appcfg::init(cx);
    toast::init(cx);
    modal::init(cx);
    nav::init(cx);
    traffic::init(cx);
    mode::init(cx);
    configops::init(cx);
    service::init(cx);
    lifecycle::init(cx);
}
