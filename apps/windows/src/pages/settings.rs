//! Windows settings, hosted inside the desktop shell.

mod appearance;
mod diagnostics;
mod endpoints;
mod service;
mod updates;
mod wizard;

use std::{future::Future, path::PathBuf};

use gpui::{
    AnyView, App, AppContext, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_kit::component::{
    IndexPath,
    input::{Input, InputState},
    select::{SearchableVec, Select, SelectEvent, SelectState},
};

use crate::{
    palette, prefs,
    state::{appcfg, mode, nav, service as core_service, toast},
    ui,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Core,
    Endpoints,
    Network,
    Dns,
    Appearance,
    CoreUpdate,
    PanelUpdate,
}

impl Section {
    const ALL: [Self; 7] = [
        Self::Core,
        Self::Endpoints,
        Self::Network,
        Self::Dns,
        Self::Appearance,
        Self::CoreUpdate,
        Self::PanelUpdate,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Core => "内核与服务",
            Self::Endpoints => "Clash API",
            Self::Network => "网络测试",
            Self::Dns => "DNS 查询",
            Self::Appearance => "外观",
            Self::CoreUpdate => "内核更新",
            Self::PanelUpdate => "面板更新",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Core => if cfg!(target_os = "macos") {
                "管理 sing-box 核心路径、启停状态与面板启动项。"
            } else {
                "管理 sing-box 核心路径、启动方式和 Windows 后台服务。"
            },
            Self::Endpoints => "面板通过它读取连接、流量和日志。可以保存多个，比如本机和路由器。",
            Self::Network => "代理组可以单独覆盖测速地址。",
            Self::Dns => "使用系统或指定的 DNS 服务器查询记录，可选查 IP 归属地。",
            Self::Appearance => "点选后立即生效，当前这一页就是预览。",
            Self::CoreUpdate => "下载后会先校验，再替换内核。核心原本正在运行时会重新启动。",
            Self::PanelUpdate => "检查 Singboard 的新版本。",
        }
    }

    fn for_anchor(anchor: Option<&str>) -> Option<Self> {
        match anchor? {
            "core" => Some(Self::Core),
            "clash-api" => Some(Self::Endpoints),
            "network" => Some(Self::Network),
            "dns" => Some(Self::Dns),
            "appearance" => Some(Self::Appearance),
            "core-update" => Some(Self::CoreUpdate),
            "update" | "panel-update" => Some(Self::PanelUpdate),
            _ => None,
        }
    }
}

pub fn create(window: &mut Window, cx: &mut App) -> AnyView {
    let panel = updates::panel_store(cx);
    cx.new(|cx| Settings::new(panel, window, cx)).into()
}

/// Call once after the main shell and its overlay are installed.
pub fn on_window_open(window: &mut Window, cx: &mut App) {
    appearance::apply_zoom(window, cx);
    updates::on_window_open(cx);
    register_palette(cx);
    let cfg = appcfg::get(cx);
    if !cfg.setup_completed
        && (cfg.singbox_path.trim().is_empty() || cfg.working_dir.trim().is_empty())
    {
        wizard::open(window, cx);
    }
}

/// Settings entries beyond the four section anchors `palette.rs` already lists.
fn register_palette(cx: &mut App) {
    palette::register(cx, |cx| {
        let mut items = Vec::new();
        for (title, anchor, icon, keywords) in [
            ("网络测试", "network", "gauge", "latency delay test url 测速 延迟"),
            ("DNS 查询", "dns", "globe", "dns lookup resolve 解析 查询"),
            ("内核更新", "core-update", "download", "core update sing-box 内核 升级"),
        ] {
            items.push(
                palette::Item::new("设置", title, icon, move |_, cx| {
                    nav::go_anchor(cx, nav::Page::Settings, Some(anchor))
                })
                .keywords(keywords),
            );
        }
        items.push(
            palette::Item::new("设置", "检查面板更新", "refresh-cw", |_, cx| {
                updates::check_panel_now(cx);
                nav::go_anchor(cx, nav::Page::Settings, Some("update"));
            })
            .keywords("panel update check 面板 更新"),
        );
        items.push(
            palette::Item::new("设置", "打开首次设置向导", "wand-sparkles", |window, cx| {
                wizard::open(window, cx)
            })
            .keywords("setup wizard 向导 初始化"),
        );
        let follow = prefs::prefs(cx).read(cx).appearance.follow_system;
        items.push(
            palette::Item::new(
                "设置",
                if follow { "停止跟随系统主题" } else { "主题跟随系统" },
                "monitor",
                move |_, cx| prefs::update(cx, |p| p.appearance.follow_system = !follow),
            )
            .keywords("theme follow system dark light 主题 深色 浅色"),
        );
        let tray = appcfg::with(cx, |c| c.close_to_tray);
        items.push(
            palette::Item::new(
                "设置",
                if tray { "关闭窗口时退出面板" } else { "关闭窗口时留在托盘" },
                "pin",
                move |_, cx| appcfg::update(cx, |c| c.close_to_tray = !tray),
            )
            .keywords("tray close 托盘 关闭"),
        );
        items
    });
}

pub use diagnostics::{latency_concurrency, latency_timeout_ms};
pub use updates::panel_update_available;

/// Subscribe the shell sidebar to update availability changes.
pub fn observe_panel_updates<T: 'static>(cx: &mut Context<T>) -> Subscription {
    let updates = updates::panel_store(cx);
    cx.observe(&updates, |_, _, cx| cx.notify())
}

struct Settings {
    section: Section,
    /// Offset the section content slides in from: positive when moving down the list.
    enter_dy: f32,
    scroll: crate::motion::SmoothScroll,
    categories_scroll: crate::motion::SmoothScroll,
    service: service::ServiceSettings,
    endpoints: endpoints::Endpoints,
    diagnostics: diagnostics::Diagnostics,
    appearance: appearance::AppearanceSettings,
    updates: updates::Updates,
    _subs: Vec<Subscription>,
}

impl Settings {
    fn new(
        panel: Entity<updates::PanelUpdates>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cfg = appcfg::get(cx);
        let section =
            Section::for_anchor(nav::entity(cx).read(cx).anchor).unwrap_or(Section::Appearance);
        let subs = vec![
            cx.observe(&nav::entity(cx), |this, nav, cx| {
                let nav = nav.read(cx);
                if nav.page == nav::Page::Settings
                    && let Some(section) = Section::for_anchor(nav.anchor)
                {
                    this.select(section, cx);
                }
            }),
            cx.observe_in(&appcfg::entity(cx), window, {
                let mut previous = cfg.clone();
                move |this, config, window, cx| {
                    let current = config.read(cx).clone();
                    this.service.sync_config(&previous, &current, window, cx);
                    if previous.endpoint_key() != current.endpoint_key() {
                        this.clear_group_options();
                        this.probe_active_endpoint(cx);
                    }
                    previous = current;
                    this.refresh_version(cx);
                    cx.notify();
                }
            }),
            cx.observe(&prefs::prefs(cx), |_, _, cx| cx.notify()),
            cx.observe(&mode::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&core_service::entity(cx), {
                let mut was_running = core_service::entity(cx).read(cx).running();
                move |this, service, cx| {
                    let running = service.read(cx).running();
                    if running && !was_running {
                        this.probe_active_endpoint(cx);
                    }
                    was_running = running;
                    cx.notify();
                }
            }),
            cx.observe(&panel, |_, _, cx| cx.notify()),
        ];
        let mut settings = Self {
            section,
            enter_dy: 0.,
            scroll: crate::motion::SmoothScroll::new(),
            categories_scroll: crate::motion::SmoothScroll::new(),
            service: service::ServiceSettings::new(&cfg, window, cx),
            endpoints: endpoints::Endpoints::default(),
            diagnostics: diagnostics::Diagnostics::new(&cfg, window, cx),
            appearance: appearance::AppearanceSettings::new(window, cx),
            updates: updates::Updates::new(&cfg, panel, window, cx),
            _subs: subs,
        };
        settings.refresh_version(cx);
        settings.load_auto_launch(cx);
        settings.load_service_autostart(cx);
        settings.probe_active_endpoint(cx);
        settings
    }

    fn select(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.section != section {
            let index = |s: Section| Section::ALL.iter().position(|x| *x == s).unwrap_or(0);
            self.enter_dy = crate::motion::list_dir(index(self.section), index(section), 12.);
            self.section = section;
            if section == Section::Core {
                self.load_service_autostart(cx);
            }
            self.scroll.reset();
            cx.notify();
        }
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::tk(cx);
        let cfg = appcfg::get(cx);
        let section = self.section;
        let selected_index = Section::ALL.iter().position(|x| *x == section).unwrap_or(0);
        let content = match section {
            Section::Core => self.render_service(&cfg, cx),
            Section::Endpoints => self.render_endpoints(&cfg, cx),
            Section::Network => self.render_network(&cfg, cx),
            Section::Dns => self.render_dns(cx),
            Section::Appearance => self.render_appearance(cx),
            Section::CoreUpdate => self.render_core_update(&cfg, cx),
            Section::PanelUpdate => self.render_panel_update(&cfg, cx),
        };
        ui::row()
            .size_full()
            .overflow_hidden()
            .child(self.categories_scroll.driver())
            .child(
                ui::col()
                    .id("settings-categories")
                    .overflow_y_scroll()
                    .track_scroll(self.categories_scroll.handle())
                    .w(px(200.))
                    .flex_none()
                    .h_full()
                    .border_r_1()
                    .border_color(t.line)
                    .px(px(10.))
                    .py(px(18.))
                    .child(
                        div()
                            .ml(px(8.))
                            .mb(px(10.))
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("设置"),
                    )
                    .child(
                        ui::col()
                            .relative()
                            .gap(px(CATEGORY_GAP))
                            // Selection fill gliding between items, drawn under them.
                            .child(crate::motion::slide(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .h(px(CATEGORY_H))
                                    .rounded(px(10.))
                                    .bg(t.accent_weak),
                                "settings-category-indicator",
                                selected_index as f32 * (CATEGORY_H + CATEGORY_GAP),
                                |d, y| d.top(px(y)),
                            ))
                            .children(Section::ALL.into_iter().enumerate().map(|(i, item)| {
                                let selected = item == section;
                                ui::row()
                                    .id(("settings-category", i))
                                    .relative()
                                    .h(px(CATEGORY_H))
                                    .px(px(10.))
                                    .items_center()
                                    .rounded(px(10.))
                                    .cursor_pointer()
                                    .text_size(px(13.))
                                    .text_color(if selected { t.text } else { t.muted })
                                    .when(selected, |d| d.font_weight(FontWeight::MEDIUM))
                                    .when(!selected, |d| d.hover(|d| d.bg(t.hover).text_color(t.text)))
                                    .on_click(cx.listener(move |this, _, _, cx| this.select(item, cx)))
                                    .child(item.title())
                            })),
                    ),
            )
            .child(self.scroll.driver())
            .child(
                div()
                    .id("settings-content")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(self.scroll.handle())
                    .child(crate::motion::section_enter(
                        ui::col()
                            .w_full()
                            .min_w_0()
                            .px(px(32.))
                            .pt(px(24.))
                            .pb(px(40.))
                            .child(
                                div()
                                    .mb(px(4.))
                                    .text_size(px(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(section.title()),
                            )
                            .child(
                                div()
                                    .mb(px(14.))
                                    .text_size(px(13.))
                                    .text_color(t.muted)
                                    .child(section.description()),
                            )
                            .child(content),
                        ("settings-section", selected_index),
                        self.enter_dy,
                    )),
            )
    }
}

const CATEGORY_H: f32 = 34.;
const CATEGORY_GAP: f32 = 2.;

fn input_state(
    window: &mut Window,
    cx: &mut App,
    value: impl Into<SharedString>,
    placeholder: &'static str,
    secret: bool,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(value)
            .placeholder(placeholder)
            .masked(secret)
    })
}

fn input(state: &Entity<InputState>, disabled: bool) -> Input {
    Input::new(state).h(px(32.)).disabled(disabled)
}

fn text(state: &Entity<InputState>, cx: &App) -> String {
    state.read(cx).value().to_string()
}

fn set_text(
    state: &Entity<InputState>,
    value: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    state.update(cx, |state, cx| state.set_value(value.into(), window, cx));
}

type Choices = SearchableVec<SharedString>;
type Choice = Entity<SelectState<Choices>>;

fn choice<V: Clone + PartialEq + 'static>(
    options: Vec<(V, &'static str)>,
    current: V,
    window: &mut Window,
    cx: &mut Context<Settings>,
    on_pick: impl Fn(&mut Settings, V, &mut Window, &mut Context<Settings>) + 'static,
) -> Choice {
    let index = options
        .iter()
        .position(|(value, _)| value == &current)
        .map(|i| IndexPath::default().row(i));
    let labels = options
        .iter()
        .map(|(_, label)| SharedString::from(*label))
        .collect::<Vec<_>>();
    let state = cx.new(|cx| SelectState::new(SearchableVec::new(labels), index, window, cx));
    cx.subscribe_in(
        &state,
        window,
        move |this, _, event: &SelectEvent<Choices>, window, cx| {
            if let SelectEvent::Confirm(Some(label)) = event
                && let Some((value, _)) = options
                    .iter()
                    .find(|(_, candidate)| *candidate == label.as_ref())
            {
                on_pick(this, value.clone(), window, cx);
            }
        },
    )
    .detach();
    state
}

fn select_input(state: &Choice, label: &'static str) -> Select<Choices> {
    Select::new(state).id(label).w(px(152.)).accessibility_label(label)
}

fn copy_block(title: impl Into<SharedString>, description: Option<SharedString>, cx: &App) -> Div {
    ui::col()
        .flex_1()
        .min_w_0()
        .child(div().font_weight(FontWeight::MEDIUM).child(title.into()))
        .when_some(description, |d, value| d.child(description_text(value, cx)))
}

fn description_text(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.5))
        .text_color(ui::tk(cx).muted)
        .child(text.into())
}

fn line(cx: &App) -> Div {
    ui::row()
        .items_center()
        .gap(px(20.))
        .py(px(14.))
        .border_b_1()
        .border_color(ui::tk(cx).line)
}

fn setting(title: &'static str, info: &'static str, right: impl IntoElement, cx: &App) -> Div {
    line(cx)
        .child(copy_block(title, Some(info.into()), cx))
        .child(div().flex_none().child(right))
}

fn field(title: &'static str, state: &Entity<InputState>, disabled: bool, cx: &App) -> Div {
    ui::col()
        .min_w_0()
        .gap(px(6.))
        .child(copy_block(title, None, cx))
        .child(input(state, disabled))
}

fn pick_path(
    cx: &App,
    directories: bool,
    prompt: &'static str,
) -> impl Future<Output = Result<Option<PathBuf>, String>> + 'static {
    let result = cx.prompt_for_paths(PathPromptOptions {
        files: !directories,
        directories,
        multiple: false,
        prompt: Some(prompt.into()),
    });
    async move {
        result
            .await
            .map_err(|e| e.to_string())?
            .map(|paths| paths.and_then(|paths| paths.into_iter().next()))
            .map_err(|e| e.to_string())
    }
}

fn error_message(cx: &mut App, action: &str, error: &str) {
    if crate::state::clash::is_elevation_cancelled(error) {
        toast::info(cx, "已取消管理员授权");
    } else {
        toast::error_for(
            cx,
            crate::state::clash::failure_message(action, error),
            8000,
        );
    }
}
