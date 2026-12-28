//! Shared "core is not running" notice (port of `ServiceNotice.vue`), used by
//! every page that needs a running sing-box.

use gpui::{App, IntoElement, ParentElement, prelude::FluentBuilder};

use crate::{
    state::{
        nav::{self, Page},
        service::{self, Busy, CoreState},
    },
    ui,
};

/// `id`: element-id prefix, unique per page. `what`: what the page shows once
/// the core runs, e.g. "实时日志" → "启动服务后即可查看实时日志。".
pub fn service_notice(id: &'static str, what: &str, state: CoreState, cx: &App) -> impl IntoElement {
    let service = service::entity(cx).read(cx);
    let failure = service.failure.as_ref().map(|(_, detail)| detail.clone());
    let busy_state = service.busy;
    let busy = busy_state.is_some();
    let progress = || service.status.startup_progress.clone()
        .unwrap_or_else(|| format!("核心启动后会自动显示{what}。"));
    let (title, detail, action): (&str, String, Option<bool>) = match (busy_state, state) {
        (Some(Busy::Stopping), _) | (_, CoreState::Stopping) => (
            "正在停止 sing-box…",
            if cfg!(target_os = "macos") {
                "核心停止后可以在这里重新启动。".into()
            } else {
                "服务停止后可以在这里重新启动。".into()
            },
            None,
        ),
        (Some(Busy::Restarting), _) => ("正在重启 sing-box…", progress(), None),
        (Some(Busy::Starting), _) | (_, CoreState::Starting) => ("正在启动 sing-box…", progress(), None),
        (_, CoreState::Stopped) if failure.is_some() => (
            "sing-box 启动失败",
            format!("{}\n修复后重新启动即可查看{what}。", failure.unwrap_or_default()),
            Some(true),
        ),
        (_, CoreState::Stopped) => (
            if cfg!(target_os = "macos") { "sing-box 核心已停止" } else { "sing-box 服务已停止" },
            format!("{}后即可查看{what}。", if cfg!(target_os = "macos") { "启动核心" } else { "启动服务" }),
            Some(true),
        ),
        (_, CoreState::NotInstalled) => (
            "尚未安装 singboard 服务",
            "在设置中安装服务后，即可启动 sing-box。".into(),
            Some(false),
        ),
        _ => ("无法获取核心状态", "可以在设置中查看核心状态和错误日志。".into(), Some(false)),
    };
    ui::empty_state("power", title, Some(detail.into()), cx)
        .when(service.can_cancel_start(), |d| {
            d.child(ui::btn((id, 2usize)).label("取消启动").small()
                .on_click(|_, _, cx| service::cancel_start(cx)))
        })
        .when_some(action, |d, start| {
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
                .on_click(|_, _, cx| nav::go_anchor(cx, Page::Settings, Some("core")))
                .into_any_element()
        })
    })
}
