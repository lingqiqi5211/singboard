use std::rc::Rc;

use gpui::{
    App, AppContext, Context, Entity, Focusable, FontWeight, ParentElement, Render, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_kit::component::input::InputState;

use crate::{
    backend,
    state::{
        appcfg::{self, ProfileType},
        configops, modal, nav, toast,
    },
    ui,
};

use super::{
    description_text, endpoints::normalize_endpoint, field, input_state, pick_path, set_text, text,
};

struct Wizard {
    id: u64,
    directory: Entity<InputState>,
    url: Entity<InputState>,
    secret: Entity<InputState>,
    pending: bool,
    picking: bool,
    error: Option<String>,
}

pub(super) fn open(window: &mut Window, cx: &mut App) {
    let config = appcfg::get(cx);
    let api = config.active_api();
    let view = cx.new(|cx| Wizard {
        id: 0,
        directory: input_state(
            window,
            cx,
            config.working_dir.clone(),
            if cfg!(windows) { "包含 sing-box.exe 的目录" } else { "包含 sing-box 的目录" },
            false,
        ),
        url: input_state(window, cx, api.url.clone(), "http://127.0.0.1:9090", false),
        secret: input_state(window, cx, api.secret.clone(), "可选", true),
        pending: false,
        picking: false,
        error: None,
    });
    let weak = view.downgrade();
    let id = modal::open(
        cx,
        view.clone().into(),
        500.,
        Some(Rc::new(move |_, cx| {
            if let Some(view) = weak.upgrade() {
                view.update(cx, |wizard, cx| wizard.dismiss(false, cx));
            }
        })),
    );
    view.update(cx, |wizard, _| wizard.id = id);
    let focus = view.read(cx).directory.read(cx).focus_handle(cx);
    window.defer(cx, move |window, cx| {
        if modal::entity(cx).read(cx).stack.last().is_some_and(|top| top.id == id) {
            window.focus(&focus, cx);
        }
    });
}

impl Wizard {
    fn dismiss(&mut self, settings: bool, cx: &mut Context<Self>) {
        if self.pending || self.picking {
            return;
        }
        modal::close(cx, self.id);
        if settings {
            nav::go_anchor(cx, nav::Page::Settings, Some("core"));
        }
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending || self.picking {
            return;
        }
        self.picking = true;
        self.error = None;
        cx.notify();
        let selected = pick_path(cx, true, "选择 sing-box 工作目录");
        cx.spawn_in(window, async move |this, cx| {
            let result = selected.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.picking = false;
                match result {
                    Ok(Some(path)) => set_text(
                        &this.directory,
                        appcfg::normalize_windows_path(&path.to_string_lossy()),
                        window,
                        cx,
                    ),
                    Ok(None) => {}
                    Err(error) => this.error = Some(format!("选择目录失败：{error}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.pending || self.picking {
            return;
        }
        let directory = text(&self.directory, cx).trim().to_string();
        if directory.is_empty() {
            self.error = Some("请选择或填写工作目录".into());
            cx.notify();
            return;
        }
        let api = match normalize_endpoint(&text(&self.url, cx)) {
            Ok(api) => api,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        let secret = text(&self.secret, cx);
        let first_profile = appcfg::with(cx, |c| c.config_profiles.is_empty());
        self.pending = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = backend::call(move |context| async move {
                let detected = backend::core::config::detect_runtime_files(Some(directory)).await?;
                let executable = detected
                    .singbox_path
                    .ok_or(if cfg!(windows) { "目录及子目录中未找到 sing-box.exe" } else { "目录及子目录中未找到 sing-box" })?;
                let profile = match detected.config_path {
                    Some(path) if first_profile => {
                        let copy = backend::core::config::copy_to_running_config(
                            &context.data_dir,
                            path.clone(),
                        )
                        .await?;
                        Some((path, copy.changed))
                    }
                    _ => None,
                };
                Ok::<_, String>((detected.base_dir, executable, profile))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok((directory, executable, profile)) => {
                        let found_profile = profile.is_some();
                        let changed = profile.as_ref().is_some_and(|(_, changed)| *changed);
                        appcfg::update(cx, |cfg| {
                            cfg.working_dir = appcfg::normalize_windows_path(&directory);
                            cfg.singbox_path = appcfg::normalize_windows_path(&executable);
                            cfg.update_active_api(None, Some(&api), Some(&secret));
                            if cfg.config_profiles.is_empty()
                                && let Some((source, _)) = profile
                            {
                                let id =
                                    cfg.add_profile("默认配置", ProfileType::Local, &source, 0);
                                cfg.set_active_profile(&id);
                            }
                            cfg.setup_completed = true;
                        });
                        if changed {
                            configops::note_running_changed(cx, "首次设置已同步运行配置".into());
                        }
                        modal::close(cx, this.id);
                        toast::info(
                            cx,
                            if found_profile {
                                "设置完成，已导入默认配置"
                            } else {
                                "设置完成"
                            },
                        );
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Wizard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let busy = self.pending || self.picking;
        ui::col()
            .p(px(20.))
            .gap(px(14.))
            .child(
                ui::col()
                    .gap(px(4.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(18.))
                            .child("首次设置"),
                    )
                    .child(description_text(
                        "选择 sing-box 工作目录，面板会自动查找核心和本地配置。",
                        cx,
                    )),
            )
            .child(
                ui::row()
                    .items_end()
                    .gap(px(8.))
                    .child(field("工作目录", &self.directory, busy, cx).flex_1())
                    .child(
                        ui::btn("setup-directory")
                            .label("选择…")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|wizard, _, window, cx| wizard.browse(window, cx)),
                            ),
                    ),
            )
            .child(field("Clash API 地址", &self.url, busy, cx))
            .child(field("访问密钥", &self.secret, busy, cx))
            .when_some(self.error.as_ref(), |d, error| {
                d.child(
                    div()
                        .text_color(ui::tk(cx).err)
                        .text_size(px(13.))
                        .child(error.clone()),
                )
            })
            .child(
                ui::row()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(
                        ui::btn("setup-skip")
                            .ghost()
                            .label("稍后设置")
                            .disabled(busy)
                            .on_click(cx.listener(|wizard, _, _, cx| wizard.dismiss(false, cx))),
                    )
                    .child(
                        ui::btn("setup-manual")
                            .label("手动设置")
                            .disabled(busy)
                            .on_click(cx.listener(|wizard, _, _, cx| wizard.dismiss(true, cx))),
                    )
                    .child(
                        ui::btn("setup-save")
                            .primary()
                            .label(if self.pending {
                                "正在检测…"
                            } else {
                                "检测并保存"
                            })
                            .disabled(busy)
                            .on_click(cx.listener(|wizard, _, _, cx| wizard.save(cx))),
                    ),
            )
    }
}
