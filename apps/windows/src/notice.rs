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
    let service = service::entity(cx).read(cx);
    let failure = service.failure.as_ref().map(|(_, detail)| detail.clone());
    let busy = service.busy.is_some();
    let (title, detail, action): (&str, String, Option<bool>) = match state {
        CoreState::Stopped if failure.is_some() => (
            "sing-box 异常退出",
            format!("{}\n修复后重新启动即可查看{what}。", failure.unwrap_or_default()),
            Some(true),
        ),
        CoreState::Stopped => (
            if cfg!(target_os = "macos") { "sing-box 核心已停止" } else { "sing-box 服务已停止" },
            format!("{}后即可查看{what}。", if cfg!(target_os = "macos") { "启动核心" } else { "启动服务" }),
            Some(true),
        ),
        CoreState::Starting => ("正在启动 sing-box…", format!("核心启动后会自动显示{what}。"), None),
        CoreState::Stopping => (
            "正在停止 sing-box…",
            if cfg!(target_os = "macos") {
                "核心停止后可以在这里重新启动。".into()
            } else {
                "服务停止后可以在这里重新启动。".into()
            },
            None,
        ),
        CoreState::NotInstalled => (
            "尚未安装 singboard 服务",
            "在设置中安装服务后，即可启动 sing-box。".into(),
            Some(false),
        ),
        _ => ("无法获取核心状态", "可以在设置中查看核心状态和错误日志。".into(), Some(false)),
    };
    ui::empty_state("power", title, Some(detail.into()), cx).when_some(action, |d, start| {
        d.child(if start {
            ui::btn((id, 0usize))
                .label(if cfg!(target_os = "macos") { "启动核心" } else { "启动服务" })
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
