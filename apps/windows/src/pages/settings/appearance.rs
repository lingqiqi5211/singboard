mod editor;
mod geometry;
mod picture;

use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use gpui::{
    App, AppContext, Context, Div, Entity, FontWeight, InteractiveElement, ObjectFit,
    ParentElement, RenderImage, StatefulInteractiveElement, Styled, StyledImage, Window, div, img, prelude::FluentBuilder, px, rgb,
};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};

use crate::{
    prefs::{self, Appearance},
    runtime,
    theme::{self, Accent, Preset},
    ui,
    wallpaper::{self, Builtin},
};

use super::{Settings, copy_block, description_text, error_message, line, pick_path, setting};

pub(super) struct AppearanceSettings {
    blur: Entity<SliderState>,
    mask: Entity<SliderState>,
    tint: Entity<SliderState>,
    zoom: super::Choice,
    importing: bool,
    removed: Option<PathBuf>,
}

fn slider_state(
    value: u32,
    max: u32,
    cx: &mut Context<Settings>,
    save: fn(&mut Appearance, u32),
) -> Entity<SliderState> {
    let state = cx.new(|_| {
        SliderState::new()
            .min(0.)
            .max(max as f32)
            .step(1.)
            .default_value(value.min(max) as f32)
    });
    cx.subscribe(&state, move |_, _, event, cx| match event {
        SliderEvent::Change(_) => cx.notify(),
        SliderEvent::Release(value) => appearance_update(cx, |appearance| {
            save(appearance, value.start().round() as u32)
        }),
    })
    .detach();
    state
}

fn appearance_update(cx: &mut App, f: impl FnOnce(&mut Appearance)) {
    prefs::update(cx, |prefs| f(&mut prefs.appearance));
}

pub(super) fn apply_zoom(window: &mut Window, cx: &App) {
    let zoom = prefs::prefs(cx).read(cx).appearance.zoom;
    let scale = if zoom == 0 { 1. } else { zoom.clamp(80, 150) as f32 / 100. };
    window.set_rem_size(px(16. * scale));
    window.refresh();
}

impl AppearanceSettings {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Settings>) -> Self {
        let appearance = prefs::prefs(cx).read(cx).appearance.clone();
        Self {
            blur: slider_state(appearance.wallpaper_blur, 40, cx, |a, v| {
                a.wallpaper_blur = v
            }),
            mask: slider_state(appearance.wallpaper_mask, 95, cx, |a, v| {
                a.wallpaper_mask = v
            }),
            tint: slider_state(appearance.mica_tint, 100, cx, |a, v| a.mica_tint = v),
            zoom: super::choice(
                vec![
                    (0, "跟随系统"),
                    (80, "80%"),
                    (90, "90%"),
                    (100, "100%"),
                    (110, "110%"),
                    (125, "125%"),
                    (150, "150%"),
                ],
                appearance.zoom,
                window,
                cx,
                |_, zoom, window, cx| {
                    appearance_update(cx, |a| a.zoom = zoom);
                    apply_zoom(window, cx);
                },
            ),
            importing: false,
            removed: None,
        }
    }
}

impl Settings {
    fn import_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.appearance.importing {
            return;
        }
        self.appearance.importing = true;
        cx.notify();
        let pick = pick_path(cx, false, "选择壁纸图片（PNG、JPEG、WebP、BMP）");
        cx.spawn_in(window, async move |this, cx| {
            let picture = match pick.await {
                Ok(Some(path)) => runtime::blocking(move || picture::Picture::open(&path))
                    .await
                    .map(Some),
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            let result = match picture {
                Ok(Some(picture)) => {
                    match this.update_in(cx, |_, window, cx| editor::open(picture, window, cx)) {
                        Ok(editor) => Ok(editor.await.ok()),
                        Err(_) => Ok(None),
                    }
                }
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                this.appearance.importing = false;
                match result {
                    Ok(Some(saved)) => {
                        let path = saved.commit();
                        if let Some(removed) = this.appearance.removed.take() {
                            remove_managed_picture(removed);
                        }
                        appearance_update(cx, |appearance| {
                            appearance.wallpaper_path = Some(path);
                            appearance.wallpaper_custom = true;
                            appearance.wallpaper_on = true;
                        });
                    }
                    Ok(None) => {}
                    Err(error) => error_message(cx, "设置壁纸失败", &error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_wallpaper(&mut self, cx: &mut Context<Self>) {
        if self.appearance.importing {
            return;
        }
        let removed = prefs::prefs(cx).read(cx).appearance.wallpaper_path.clone();
        self.appearance.removed = removed.clone();
        appearance_update(cx, |appearance| {
            if appearance.wallpaper_custom {
                appearance.wallpaper_on = false;
            }
            appearance.wallpaper_custom = false;
            appearance.wallpaper_path = None;
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(8))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.appearance.removed == removed {
                    if let Some(path) = this.appearance.removed.take() {
                        remove_managed_picture(path);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_appearance(&self, cx: &mut Context<Self>) -> Div {
        let t = ui::tk(cx);
        let appearance = &prefs::prefs(cx).read(cx).appearance;
        let style = appearance.preset;
        let effective = theme::Tokens::build(style, Accent::Default);
        let wall_on = appearance.wallpaper_on;
        let custom = appearance.wallpaper_custom;
        let has_custom = appearance.wallpaper_path.is_some();
        let presets = Preset::ALL.into_iter().enumerate().map(|(i, preset)| {
            let [bg, side, block, accent, border] = preset.swatch();
            let selected = style == preset;
            ui::col()
                .id(("appearance-preset", i))
                .flex_1()
                .min_w(px(108.))
                .max_w(px(200.))
                .p(px(6.))
                .pb(px(8.))
                .rounded(px(14.))
                .border_1()
                .border_color(if selected { t.accent } else { t.line })
                .bg(if selected {
                    t.accent_weak
                } else {
                    ui::surface_color(t.panel, cx)
                })
                .hover(|style| style.border_color(t.accent))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    appearance_update(cx, |a| {
                        a.preset = preset;
                        if preset != Preset::Light {
                            a.follow_system = false;
                        }
                    })
                })
                .child(
                    ui::row()
                        .h(px(66.))
                        .rounded(px(10.))
                        .overflow_hidden()
                        .bg(rgb(bg))
                        .border_1()
                        .border_color(rgb(border))
                        .child(
                            div()
                                .w(px(26.))
                                .h_full()
                                // gpui clips overflow to a rectangle, so the strip
                                // has to follow the frame's inner radius itself.
                                .rounded_l(px(9.))
                                .border_r_1()
                                .border_color(rgb(border))
                                .bg(rgb(side)),
                        )
                        .child(
                            ui::col()
                                .flex_1()
                                .p(px(8.))
                                .gap(px(6.))
                                .child(div().w(px(27.)).h(px(8.)).rounded_full().bg(rgb(accent)))
                                .child(
                                    div()
                                        .flex_1()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(rgb(border))
                                        .bg(rgb(block)),
                                ),
                        ),
                )
                .child(
                    ui::row()
                        .items_center()
                        .justify_between()
                        .px(px(4.))
                        .pt(px(8.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(preset.label()),
                        )
                        .child(div().text_size(px(11.)).text_color(t.faint).child(
                            if preset.is_light() {
                                "浅色"
                            } else {
                                "深色"
                            },
                        )),
                )
        });
        let accents = Accent::ALL.into_iter().enumerate().map(|(i, accent)| {
            let color = accent
                .colors()
                .map(|(dark, light)| {
                    gpui::Hsla::from(rgb(if effective.light { light } else { dark }))
                })
                .unwrap_or(effective.accent);
            div()
                .id(("appearance-accent", i))
                .flex_none()
                .size(px(28.))
                .p(px(2.))
                .rounded_full()
                .border_1()
                .border_color(if accent == appearance.accent {
                    color
                } else {
                    t.line2
                })
                .hover(|style| style.border_color(t.text))
                .cursor_pointer()
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(accent.label()).build(window, cx)
                })
                .on_click(move |_, _, cx| appearance_update(cx, |a| a.accent = accent))
                .child(div().size_full().rounded_full().bg(color))
        });
        let thumbnails = builtin_thumbnails();
        let wallpapers = Builtin::ALL.into_iter().enumerate().map(|(i, wallpaper)| {
            let picked = wall_on && !custom && wallpaper == appearance.wallpaper;
            div()
                .id(("appearance-wallpaper", i))
                .group("wp-tile")
                .relative()
                .flex_1()
                .min_w(px(74.))
                .max_w(px(165.))
                .h(px(78.))
                .rounded(px(12.))
                .overflow_hidden()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    appearance_update(cx, |a| {
                        a.wallpaper = wallpaper;
                        a.wallpaper_custom = false;
                        a.wallpaper_on = true;
                    })
                })
                .child(
                    // Fixed height: gpui sizes an image from its aspect ratio, which overflowed the
                    // tile and left the clipped bottom corners square.
                    img(thumbnails[i].clone())
                        .w_full()
                        .h(px(78.))
                        .rounded(px(12.))
                        .object_fit(ObjectFit::Cover),
                )
                .child(
                    div()
                        .absolute()
                        .bottom(px(6.))
                        .left(px(6.))
                        .px(px(7.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(theme::with_alpha(gpui::black(), 0.32))
                        .text_color(gpui::white())
                        .text_size(px(11.))
                        .child(wallpaper.label()),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(if picked { t.accent } else { t.line2 })
                        .group_hover("wp-tile", move |style| style.border_color(t.accent)),
                )
        });
        let custom_tile = ui::col()
            .id("appearance-custom-wallpaper")
            .items_center()
            .justify_center()
            .gap(px(2.))
            .flex_1()
            .min_w(px(92.))
            .max_w(px(165.))
            .h(px(78.))
            .rounded(px(12.))
            .border_1()
            .border_color(if wall_on && custom { t.accent } else { t.line2 })
            .hover(|style| style.border_color(t.accent))
            .cursor_pointer()
            .text_color(t.muted)
            .on_click(cx.listener(|this, _, window, cx| this.import_wallpaper(window, cx)))
            .child(div().text_size(px(18.)).child("+"))
            .child(
                div()
                    .text_size(px(12.))
                    .child(if self.appearance.importing {
                        "导入中…"
                    } else {
                        "自己的图片"
                    }),
            );
        ui::col()
            .child(ui::label("风格", cx).mb(px(8.)))
            .child(
                ui::row()
                    .flex_wrap()
                    .gap(px(10.))
                    .mb(px(6.))
                    .children(presets),
            )
            .child(
                line(cx)
                    .flex_wrap()
                    .child(copy_block(
                        "主题色",
                        Some(
                            format!("当前使用{}。主题色与风格独立。", appearance.accent.label())
                                .into(),
                        ),
                        cx,
                    ))
                    .child(ui::row().flex_wrap().gap(px(10.)).children(accents)),
            )
            .child(setting(
                "随系统切换深浅色",
                "系统为浅色时使用「浅色」，切回深色时恢复所选风格。",
                ui::switch(
                    "appearance-follow",
                    appearance.follow_system,
                    |v, _, cx| appearance_update(cx, |a| a.follow_system = v),
                    cx,
                ),
                cx,
            ))
            .child(setting(
                "界面缩放",
                "调整基础字号及随字号缩放的控件。",
                super::select_input(&self.appearance.zoom, "界面缩放"),
                cx,
            ))
            .child(setting(
                "背景壁纸",
                "选择下方任意一张壁纸即可开启。",
                ui::switch(
                    "appearance-wall-on",
                    wall_on,
                    |v, _, cx| appearance_update(cx, |a| a.wallpaper_on = v),
                    cx,
                ),
                cx,
            ))
            .child(
                ui::col()
                    .py(px(14.))
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        ui::row()
                            .flex_wrap()
                            .gap(px(10.))
                            .children(wallpapers)
                            .child(custom_tile),
                    )
                    .when(has_custom, |d| {
                        d.child(
                            ui::row()
                                .gap(px(8.))
                                .flex_wrap()
                                .child(
                                    ui::btn("appearance-use-custom")
                                        .small()
                                        .label("使用自定义图片")
                                        .disabled(wall_on && custom)
                                        .on_click(|_, _, cx| {
                                            appearance_update(cx, |a| {
                                                a.wallpaper_custom = true;
                                                a.wallpaper_on = true;
                                            })
                                        }),
                                )
                                .child(
                                    ui::btn("appearance-remove-custom")
                                        .small()
                                        .label("移除图片")
                                        .disabled(self.appearance.importing)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.clear_wallpaper(cx)),
                                        ),
                                ),
                        )
                    })
                    .when(self.appearance.removed.is_some(), |d| {
                        d.child(
                            ui::btn("appearance-undo-custom")
                                .small()
                                .label("撤销移除")
                                .disabled(self.appearance.importing)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(path) = this.appearance.removed.take() {
                                        appearance_update(cx, |a| {
                                            a.wallpaper_path = Some(path);
                                            a.wallpaper_custom = true;
                                            a.wallpaper_on = true;
                                        });
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .child(appearance_slider(
                        "模糊",
                        "px",
                        &self.appearance.blur,
                        !wall_on,
                        cx,
                    ))
                    .child(appearance_slider(
                        "遮罩",
                        "%",
                        &self.appearance.mask,
                        !wall_on,
                        cx,
                    )),
            )
            .when(cfg!(windows), |d| {
                d.child(setting(
                    "毛玻璃窗口",
                    if crate::native::supports_mica() {
                        "模糊透出窗口后方的桌面与窗口，需要 Windows 11。启用壁纸时优先显示壁纸。"
                    } else {
                        "需要 Windows 11，当前系统不支持。"
                    },
                    ui::switch(
                        "appearance-mica",
                        appearance.mica,
                        |v, _, cx| appearance_update(cx, |a| a.mica = v),
                        cx,
                    ),
                    cx,
                ))
                .child(
                    line(cx)
                        .flex_wrap()
                        .child(copy_block(
                            "毛玻璃色调",
                            Some("数值越大，背景越不透明。".into()),
                            cx,
                        ))
                        .child(
                            appearance_slider(
                                "色调",
                                "%",
                                &self.appearance.tint,
                                !appearance.mica || wall_on || !crate::native::supports_mica(),
                                cx,
                            )
                            .w(px(220.)),
                        ),
                )
            })
    }
}

fn appearance_slider(
    label: &'static str,
    unit: &'static str,
    state: &Entity<SliderState>,
    disabled: bool,
    cx: &App,
) -> Div {
    let value = state.read(cx).value().start().round() as u32;
    ui::row()
        .items_center()
        .gap(px(12.))
        .opacity(if disabled { 0.55 } else { 1. })
        .child(description_text(label, cx).w(px(36.)))
        .child(
            div().flex_1().min_w(px(80.)).child(
                Slider::new(state)
                    .disabled(disabled)
                    .accessibility_label(label),
            ),
        )
        .child(
            ui::mono(description_text(format!("{value}{unit}"), cx))
                .w(px(50.))
                .text_right(),
        )
}

fn builtin_thumbnails() -> &'static [Arc<RenderImage>; 5] {
    static THUMBNAILS: OnceLock<[Arc<RenderImage>; 5]> = OnceLock::new();
    THUMBNAILS.get_or_init(|| {
        Builtin::ALL.map(|wall| wallpaper::finish(wallpaper::gradient_image(wall, 144, 108), 0))
    })
}

fn wallpaper_dir() -> PathBuf {
    prefs::data_dir().join("wallpapers")
}

fn remove_managed_picture(path: PathBuf) {
    if path
        .parent()
        .is_some_and(|parent| parent == wallpaper_dir())
    {
        runtime::rt().spawn_blocking(move || {
            let _ = std::fs::remove_file(path);
        });
    }
}
