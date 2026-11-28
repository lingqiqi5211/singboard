//! Shared "core is not running" notice (port of `ServiceNotice.vue`), used by
//! every page that needs a running sing-box.

use gpui::{App, IntoElement, ParentElement, prelude::FluentBuilder};

use crate::{
    state::{
        nav::{self, Page},
        service::{self, CoreState},
    },
    ui,
};

/// `id`: element-id prefix, unique per page. `what`: what the page shows once
/// the core runs, e.g. "实时日志" → "启动服务后即可查看实时日志。".
pub fn service_notice(id: &'static str, what: &str, state: CoreState, cx: &App) -> impl IntoElement {
    let (title, detail, action): (&str, String, Option<bool>) = match state {
        CoreState::Stopped => ("sing-box 服务已停止", format!("启动服务后即可查看{what}。"), Some(true)),
        CoreState::Starting => ("正在启动 sing-box…", format!("核心启动后会自动显示{what}。"), None),
        CoreState::Stopping => ("正在停止 sing-box…", "服务停止后可以在这里重新启动。".into(), None),
        CoreState::NotInstalled => (
            "尚未安装 singboard 服务",
            "在设置中安装服务后，即可启动 sing-box。".into(),
            Some(false),
        ),
        _ => ("无法获取服务状态", "可以在设置中查看服务状态和错误日志。".into(), Some(false)),
    };
    let busy = service::entity(cx).read(cx).busy.is_some();
    ui::empty_state("power", title, Some(detail.into()), cx).when_some(action, |d, start| {
        d.child(if start {
            ui::btn((id, 0usize))
                .label("启动服务")
                .primary()
                .small()
                .disabled(busy)
                .on_click(|_, _, cx| service::start_with_toast(cx))
                .into_any_element()
        } else {
            ui::btn((id, 1usize))
                .label("前往设置")
                .small()
                .on_click(|_, _, cx| nav::go(cx, Page::Settings))
                .into_any_element()
        })
    })
}
