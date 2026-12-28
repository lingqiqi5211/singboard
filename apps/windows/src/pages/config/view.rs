use std::path::Path;

use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::component::input::{Editor, GutterStyle};

use crate::{
    motion, prefs,
    state::{
        appcfg::{self, AppConfig, ConfigProfile, ProfileType},
        configops, service, toast,
    },
    ui,
};

/// Width of the profile list when expanded.
const PROFILES_W: f32 = 268.;

use super::{
    ConfigPage, Validation,
    form::{self, Mode},
    ops,
};

impl Render for ConfigPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.discard_on_render {
            self.discard_draft(window, cx);
            self.sync_profile(window, cx);
        }
        let cfg = appcfg::get(cx);
        let locked = ops::busy(cx) || self.saving || self.confirming;
        let t = ui::tk(cx);
        ui::row()
            .size_full()
            .items_stretch()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .text_color(t.text)
            .capture_key_down(
                cx.listener(move |page, event: &gpui::KeyDownEvent, window, cx| {
                    if locked
                        || page.doc.is_none()
                        || crate::state::modal::is_open(cx)
                        || crate::palette::is_open(cx)
                    {
                        return;
                    }
                    let key = &event.keystroke;
                    let primary = if cfg!(target_os = "macos") {
                        key.modifiers.platform && !key.modifiers.control
                    } else {
                        key.modifiers.control && !key.modifiers.platform
                    };
                    match key.key.as_str() {
                        "s" if primary && !key.modifiers.shift && !key.modifiers.alt => {
                            if page.dirty() {
                                page.save(false, false, window, cx);
                            }
                        }
                        "/" if primary && !key.modifiers.shift && !key.modifiers.alt => {
                            page.toggle_comment(window, cx)
                        }
                        "f" if key.modifiers.shift
                            && key.modifiers.alt
                            && !primary =>
                        {
                            page.format_buffer(window, cx)
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                }),
            )
            .child(self.sidebar(&cfg, locked, cx))
            .child(self.workspace(&cfg, locked, cx))
    }
}

impl ConfigPage {
    fn toggle_profiles(&mut self, cx: &mut Context<Self>) {
        self.profiles_open = !self.profiles_open;
        if !self.profiles_open {
            self.profile_menu = None;
        }
        prefs::set_ui(cx, super::PROFILES_OPEN_KEY, self.profiles_open);
        cx.notify();
    }

    /// The profile list slides closed to give the editor the full width.
    fn sidebar(&self, cfg: &AppConfig, locked: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.profile_list(cfg, locked, cx);
        let target = if self.profiles_open { PROFILES_W } else { 0. };
        motion::slide(
            div().flex().flex_none().h_full().overflow_hidden().child(list),
            "config-profiles-width",
            target,
            |d, w| {
                let w = w.clamp(0., PROFILES_W);
                d.w(px(w)).opacity((w / PROFILES_W).clamp(0., 1.))
            },
        )
    }

    fn profile_list(&self, cfg: &AppConfig, locked: bool, cx: &mut Context<Self>) -> Div {
        let t = ui::tk(cx);
        let mut groups = Vec::new();
        for (kind, label) in [(ProfileType::Remote, "订阅"), (ProfileType::Local, "本地")] {
            let profiles: Vec<_> = cfg
                .config_profiles
                .iter()
                .filter(|p| p.kind == kind)
                .collect();
            if profiles.is_empty() {
                continue;
            }
            groups.push(
                ui::label(label, cx)
                    .px(px(8.))
                    .pt(px(10.))
                    .pb(px(4.))
                    .into_any_element(),
            );
            groups.extend(
                profiles
                    .into_iter()
                    .map(|p| self.profile_row(cfg, p, locked, cx)),
            );
        }
        ui::col()
            .w(px(PROFILES_W))
            .flex_none()
            .min_h_0()
            .border_r_1()
            .border_color(t.line)
            .bg(ui::surface_color(t.panel, cx))
            .child(
                ui::row()
                    .flex_none()
                    .gap(px(8.))
                    .pt(px(18.))
                    .pb(px(12.))
                    .px(px(16.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("配置"),
                    )
                    .child(
                        ui::btn("config-import")
                            .label("导入")
                            .small()
                            .disabled(locked)
                            .on_click(cx.listener(|page, _, window, cx| {
                                page.with_discard(window, cx, |page, window, cx| {
                                    form::open(page, Mode::Import, None, window, cx)
                                });
                            })),
                    )
                    .child(
                        ui::btn("config-new")
                            .label("新建")
                            .small()
                            .disabled(locked)
                            .on_click(cx.listener(|page, _, window, cx| {
                                page.with_discard(window, cx, |page, window, cx| {
                                    form::open(page, Mode::New, None, window, cx)
                                });
                            })),
                    ),
            )
            .child(self.profiles_scroll.driver())
            .child(
                ui::col()
                    .id("config-profiles")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(self.profiles_scroll.handle())
                    .px(px(8.))
                    .pb(px(12.))
                    .gap(px(2.))
                    .children(groups),
            )
    }

    fn profile_row(
        &self,
        cfg: &AppConfig,
        profile: &ConfigProfile,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = ui::tk(cx);
        let active = cfg.active_config_profile_id == profile.id;
        let running = active && service::entity(cx).read(cx).running();
        let selected = self.selected == profile.id;
        let opened = self.profile_menu.as_deref() == Some(&profile.id);
        let id = profile.id.clone();
        let menu_id = id.clone();
        let profile_busy = configops::entity(cx).read(cx).is_busy(&id);
        let refresh_profile = profile.clone();
        let edit_profile = profile.clone();
        let delete_profile = profile.clone();
        let reload_profile = profile.clone();
        let meta = if profile_busy {
            "处理中…".into()
        } else {
            profile_meta(profile)
        };
        ui::col().id(SharedString::from(format!("config-profile-{}", profile.id)))
            .min_w_0().rounded(px(12.)).border_1()
            .border_color(if selected { t.line2 } else { gpui::transparent_black() })
            .bg(if selected { t.raised } else { gpui::transparent_black() })
            .hover(|s| s.bg(if selected { t.raised } else { t.hover }))
            .child(ui::row().gap(px(4.)).pr(px(4.))
                .child(ui::col().id("select").flex_1().min_w_0().px(px(9.)).py(px(8.)).gap(px(3.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |page, _, window, cx| page.select(id.clone(), window, cx)))
                    .child(ui::row().gap(px(6.)).min_w_0()
                        .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(profile.name.clone()))
                        .when(active, |d| d.child(div().flex_none().px(px(6.)).rounded(px(6.))
                            .bg(t.accent_weak).text_color(t.accent).text_size(px(11.)).font_weight(FontWeight::MEDIUM)
                            .child(if running { "运行中" } else { "当前" }))))
                    .child(div().truncate().text_size(px(12.)).text_color(if profile.last_fetch_error.is_some() { t.err } else { t.muted }).child(meta)))
                .child(ui::btn("profile-actions").icon("chevron-down").tooltip("配置操作").small().ghost().selected(opened).disabled(locked)
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.profile_menu = if page.profile_menu.as_ref() == Some(&menu_id) { None } else { Some(menu_id.clone()) };
                        cx.notify();
                    }))))
            .when(opened, |d| d.child(ui::col().gap(px(5.)).px(px(8.)).pb(px(8.))
                .child(ui::row().gap(px(4.)).flex_wrap()
                    .child(ui::btn("edit-profile").label("编辑").small().disabled(locked)
                        .on_click(cx.listener(move |page, _, window, cx| {
                            let profile = edit_profile.clone();
                            if profile.id == page.selected {
                                page.with_discard(window, cx, move |page, window, cx| form::open(page, Mode::Edit, Some(profile), window, cx));
                            } else {
                                form::open(page, Mode::Edit, Some(profile), window, cx);
                            }
                        })))
                    .when(profile.kind == ProfileType::Remote, |d| d.child(ui::btn("refresh-profile").label("更新").small().disabled(locked)
                        .on_click(cx.listener(move |page, _, window, cx| {
                            let profile = refresh_profile.clone();
                            let selected = page.selected == profile.id;
                            let refresh = move |page: &mut ConfigPage, _: &mut Window, cx: &mut Context<ConfigPage>| {
                                page.profile_menu = None;
                                if let Some(task) = ops::refresh(cx, profile, false) {
                                    task.detach();
                                } else {
                                    toast::error(cx, "另一项配置或内核操作正在进行，请稍后重试");
                                }
                                cx.notify();
                            };
                            if selected { page.with_discard(window, cx, refresh); }
                            else { refresh(page, window, cx); }
                        }))))
                    .when(selected && !active && self.doc.is_some(), |d| d.child(ui::btn("activate-profile").label("设为当前").small().disabled(locked)
                        .on_click(cx.listener(|page, _, window, cx| page.save(true, false, window, cx)))))
                    .when(selected, |d| d.child(ui::btn("reload-profile").label("重新载入").small().disabled(locked)
                        .on_click(cx.listener(move |page, _, window, cx| {
                            let profile = reload_profile.clone();
                            page.with_discard(window, cx, move |page, window, cx| page.open_profile(profile, window, cx));
                        }))))
                    .child(ui::btn("delete-profile").label("删除").small().danger().disabled(locked)
                        .on_click(cx.listener(move |page, _, window, cx| page.delete_profile(delete_profile.clone(), window, cx)))))
                .when_some(profile.last_fetch_error.clone(), |d, error| d.child(div().text_size(px(11.)).text_color(t.err).child(error)))))
            .into_any_element()
    }

    fn workspace(&self, cfg: &AppConfig, locked: bool, cx: &mut Context<Self>) -> Div {
        let t = ui::tk(cx);
        let profile = cfg.profile(&self.selected);
        let clean = !self.dirty();
        let active = profile.is_some_and(|p| cfg.active_config_profile_id == p.id);
        let pending = configops::entity(cx).read(cx).pending_restart.clone();
        let can_edit = self.doc.is_some() && !locked;
        let has_backup = configops::entity(cx)
            .read(cx)
            .backup_ids
            .contains(&self.selected)
            && self.known_path.is_some();
        let current_path = self.known_path.clone().or_else(|| {
            profile
                .filter(|p| p.kind == ProfileType::Local)
                .map(|p| p.source.clone())
        });
        // A fixed basis keeps the tools on the title row until the title truly lacks room.
        let details = ui::col()
            .flex_1()
            .flex_basis(px(220.))
            .min_w(px(220.))
            .gap(px(3.))
            .child(
                ui::row()
                    .gap(px(8.))
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(
                                profile
                                    .map(|p| p.name.clone())
                                    .unwrap_or_else(|| "配置编辑器".into()),
                            ),
                    )
                    .when(!clean, |d| {
                        d.child(
                            ui::row()
                                .flex_none()
                                .gap(px(5.))
                                .text_color(t.warn)
                                .text_size(px(12.))
                                .child(div().size(px(6.)).rounded_full().bg(t.warn))
                                .child("未保存"),
                        )
                    }),
            )
            .when_some(current_path.clone(), |d, path| {
                d.child(
                    ui::mono(div())
                        .id("config-path")
                        .truncate()
                        .text_size(px(12.))
                        .text_color(t.faint)
                        .child(path.clone())
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(path.clone())
                                .build(window, cx)
                        }),
                )
            });
        let tools = ui::row()
            .gap(px(2.))
            .flex_wrap()
            .child(
                ui::btn("undo-config")
                    .ghost()
                    .icon("undo-2")
                    .tooltip(if cfg!(target_os = "macos") { "撤销 ⌘Z" } else { "撤销 Ctrl+Z" })
                    .disabled(!can_edit)
                    .on_click(cx.listener(|page, _, window, cx| page.history(false, window, cx))),
            )
            .child(
                ui::btn("redo-config")
                    .ghost()
                    .icon("redo-2")
                    .tooltip(if cfg!(target_os = "macos") { "重做 ⌘⇧Z" } else { "重做 Ctrl+Y" })
                    .disabled(!can_edit)
                    .on_click(cx.listener(|page, _, window, cx| page.history(true, window, cx))),
            )
            .child(div().w(px(1.)).h(px(18.)).mx(px(6.)).bg(t.line2))
            .child(
                ui::btn("comment-config")
                    .label("注释")
                    .tooltip(if cfg!(target_os = "macos") { "⌘/" } else { "Ctrl+/" })
                    .ghost()
                    .disabled(!can_edit)
                    .on_click(cx.listener(|page, _, window, cx| page.toggle_comment(window, cx))),
            )
            .child(
                ui::btn("format-config")
                    .label("格式化")
                    .tooltip(if cfg!(target_os = "macos") { "⇧⌥F" } else { "Shift+Alt+F" })
                    .ghost()
                    .disabled(!can_edit)
                    .on_click(cx.listener(|page, _, window, cx| page.format_buffer(window, cx))),
            )
            .child(
                ui::btn("restore-config")
                    .label("恢复上一版")
                    .tooltip("恢复保存前的 .bak")
                    .ghost()
                    .disabled(locked || !has_backup)
                    .on_click(cx.listener(|page, _, window, cx| page.restore(window, cx))),
            )
            .child(
                ui::btn("validate-config")
                    .label("校验")
                    .ghost()
                    .disabled(!can_edit)
                    .on_click(cx.listener(|page, _, window, cx| page.validate(window, cx))),
            )
            .child(div().w(px(1.)).h(px(18.)).mx(px(6.)).bg(t.line2))
            .child(
                ui::btn("save-config")
                    .label("保存")
                    .tooltip(if cfg!(target_os = "macos") { "⌘S" } else { "Ctrl+S" })
                    .primary()
                    .disabled(!can_edit || clean)
                    .on_click(
                        cx.listener(|page, _, window, cx| page.save(false, false, window, cx)),
                    ),
            );
        ui::col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(ui::surface_color(t.bg, cx))
            .child(
                ui::row()
                    .flex_none()
                    .flex_wrap()
                    .gap(px(10.))
                    .pt(px(16.))
                    .pb(px(10.))
                    .px(px(20.))
                    .child(
                        ui::btn("toggle-config-profiles")
                            .ghost()
                            .icon(if self.profiles_open {
                                "panel-left-close"
                            } else {
                                "panel-left-open"
                            })
                            .tooltip(if self.profiles_open {
                                "收起配置列表"
                            } else {
                                "展开配置列表"
                            })
                            .on_click(cx.listener(|page, _, _, cx| page.toggle_profiles(cx))),
                    )
                    .child(details)
                    .child(tools),
            )
            .when(!pending.is_empty(), |d| d.child(pending_banner(pending.clone(), cx)))
            .when(
                !cfg.config_profiles.is_empty() && cfg.active_profile().is_none(),
                |d| {
                    d.child(
                        banner(cx).child(
                            "还没有选用配置，核心使用的是上次写入的运行配置。选中一份配置后点「设为当前」或「应用并重启内核」。",
                        ),
                    )
                },
            )
            .child(self.modules(locked, cx))
            .child(self.editor_area(profile.cloned(), locked, cx))
            .child(self.footer(active, can_edit, cx))
    }

    fn modules(&self, locked: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = ui::tk(cx);
        let tabs = self
            .doc
            .iter()
            .flat_map(|doc| {
                std::iter::once(None).chain(doc.modules.iter().map(|name| Some(name.clone())))
            })
            .map(|name| {
                let selected = self.doc.as_ref().is_some_and(|doc| doc.module == name);
                let label = name.clone().unwrap_or_else(|| "全部".into());
                ui::row()
                    .id(SharedString::from(format!("config-module-{label}")))
                    .flex_none()
                    .h(px(28.))
                    .px(px(10.))
                    .rounded(px(ui::R_SM))
                    .when(selected, |d| {
                        d.bg(t.accent_weak).text_color(t.accent).font_weight(FontWeight::MEDIUM)
                    })
                    .when(!selected, |d| d.text_color(t.muted))
                    .text_size(px(12.5))
                    .when(!locked, |d| {
                        d.cursor_pointer()
                            .when(!selected, |d| d.hover(|s| s.bg(t.hover).text_color(t.text)))
                            .on_click(cx.listener(move |page, _, window, cx| {
                                page.select_module(name.clone(), window, cx)
                            }))
                    })
                    .child(label)
            })
            .collect::<Vec<_>>();
        ui::row()
            .id("config-modules")
            .flex_none()
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .gap(px(2.))
            .pb(px(8.))
            .px(px(16.))
            .border_b_1()
            .border_color(t.line)
            .children(tabs)
            .into_any_element()
    }

    fn editor_area(
        &self,
        profile: Option<ConfigProfile>,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = ui::tk(cx);
        let area = ui::col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden();
        if self.loading {
            return area.child(ui::empty_state("file-code", "正在读取配置…", None, cx));
        }
        if let Some(error) = &self.load_error {
            return area.child(
                ui::col()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .px(px(16.))
                    .child(ui::icon("circle-alert", 24., t.err))
                    .child(
                        div()
                            .text_color(t.err)
                            .text_size(px(13.))
                            .child(error.clone()),
                    )
                    .when_some(profile, |d, p| {
                        d.child(
                            ui::btn("reload-config")
                                .label("重试")
                                .small()
                                .disabled(locked)
                                .on_click(cx.listener(move |page, _, window, cx| {
                                    page.open_profile(p.clone(), window, cx)
                                })),
                        )
                    }),
            );
        }
        if self.doc.is_none() {
            return area.child(ui::empty_state(
                "file-code",
                "暂无配置",
                Some("导入本地文件、订阅地址，或新建配置。".into()),
                cx,
            ));
        }
        area.py(px(10.)).child(
            Editor::new(&self.editor)
                .aria_label("配置内容")
                .appearance(false)
                .bordered(false)
                .readonly(locked)
                .h(gpui::relative(1.))
                .w_full()
                .font_family(ui::MONO)
                .text_size(px(13.))
                .line_height(px(21.))
                .gutter_style(
                    GutterStyle::default()
                        .with_gap(px(16.))
                        .with_line_number_color(t.faint)
                        .with_active_line_number_color(t.muted)
                        .with_line_number_font_size(px(13.)),
                ),
        )
    }

    fn footer(&self, active: bool, can_edit: bool, cx: &mut Context<Self>) -> Div {
        let t = ui::tk(cx);
        let cursor = self.editor.read(cx).cursor_position();
        let (icon, color, result, error) = match &self.validation {
            Validation::Unchecked => ("minus", t.faint, "尚未校验", None),
            Validation::Checking => ("clock-3", t.muted, "正在校验…", None),
            Validation::Passed => ("check", t.ok, "校验通过", None),
            Validation::Failed(error) => ("circle-alert", t.err, "校验失败", Some(error.clone())),
        };
        let hint: SharedString = if active && service::entity(cx).read(cx).running() {
            "这是正在运行的配置".into()
        } else if active {
            "这是当前配置".into()
        } else {
            "应用后会替换正在运行的配置".into()
        };
        let status = ui::row()
            .id("config-validation-status")
            .gap(px(6.))
            .text_color(color)
            .child(ui::icon(icon, 14., color))
            .child(result)
            .when_some(error, |d, error| {
                d.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(error.clone()).build(window, cx)
                })
            });
        ui::row()
            .flex_none()
            .flex_wrap()
            .min_h(px(44.))
            .py(px(6.))
            .px(px(20.))
            .gap(px(14.))
            .border_t_1()
            .border_color(t.line)
            .text_color(t.muted)
            .text_size(px(12.))
            .when(self.doc.is_some(), |d| {
                d.child(status)
                    .child(ui::mono(div()).child(format!(
                        "第 {} 行，第 {} 列",
                        cursor.line + 1,
                        cursor.character + 1
                    )))
                    .child(ui::mono(div()).child("JSONC · UTF-8"))
            })
            .child(div().flex_1())
            .when(self.doc.is_some(), |d| d.child(div().child(hint)))
            .child(
                ui::btn("apply-config")
                    .label("应用并重启内核")
                    .primary()
                    .disabled(!can_edit)
                    .on_click(cx.listener(|page, _, window, cx| page.save(true, true, window, cx))),
            )
    }
}

fn banner(cx: &gpui::App) -> Div {
    let t = ui::tk(cx);
    ui::row()
        .flex_none()
        .flex_wrap()
        .gap(px(8.))
        .mx(px(20.))
        .mb(px(10.))
        .px(px(12.))
        .py(px(6.))
        .rounded(px(ui::R_SM))
        .border_1()
        .border_color(t.line)
        .bg(ui::surface_color(t.raised, cx))
        .text_size(px(12.))
        .text_color(t.text)
}

/// Port of the ConfigPage "restart to apply" banner (立即重启核心 / 稍后).
fn pending_banner(message: String, cx: &gpui::App) -> Div {
    let t = ui::tk(cx);
    let restarting = service::entity(cx).read(cx).busy.is_some();
    banner(cx)
        .child(ui::dot(t.warn, 7.))
        .child(div().flex_1().min_w_0().child(message))
        .child(
            ui::btn("config-restart-now")
                .label(if restarting { "正在重启…" } else { "立即重启核心" })
                .small()
                .ghost()
                .disabled(restarting)
                .on_click(|_, _, cx| {
                    let task = service::restart_core(cx);
                    cx.spawn(async move |cx| {
                        let result = task.await;
                        let _ = cx.update(|cx| match result {
                            Ok(()) => {
                                configops::clear_pending(cx);
                                toast::info(cx, "核心已重启，新配置已生效");
                            }
                            Err(error) if error == service::START_CANCELLED => {}
                            Err(error) if !crate::state::clash::is_elevation_cancelled(&error) => {
                                toast::error_for(cx, format!("重启核心失败：{error}"), 8000)
                            }
                            Err(_) => {}
                        });
                    })
                    .detach();
                }),
        )
        .child(
            ui::btn("config-restart-later")
                .label("稍后")
                .small()
                .ghost()
                .disabled(restarting)
                .on_click(|_, _, cx| configops::clear_pending(cx)),
        )
}

fn profile_meta(profile: &ConfigProfile) -> String {
    match profile.kind {
        ProfileType::Local => Path::new(&profile.source)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&profile.source)
            .to_string(),
        ProfileType::Remote => {
            let interval = match profile.auto_update_interval {
                0 => "手动更新".into(),
                hours => format!("每 {hours} 小时更新"),
            };
            let time = if profile.last_fetch_error.is_some() {
                Some("更新失败".into())
            } else {
                profile
                    .last_updated
                    .as_deref()
                    .and_then(appcfg::parse_iso_ms)
                    .map(|time| {
                        let minutes = (appcfg::now_ms() - time).max(0) / 60_000;
                        match minutes {
                            0 => "刚刚".into(),
                            1..60 => format!("{minutes} 分钟前"),
                            60..1440 => format!("{} 小时前", minutes / 60),
                            _ => format!("{} 天前", minutes / 1440),
                        }
                    })
            };
            time.map_or(interval.clone(), |time| format!("{interval} · {time}"))
        }
    }
}
