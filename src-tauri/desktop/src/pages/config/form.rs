use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{
    AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement, PathPromptOptions,
    Render, Styled, Window, prelude::*, px,
};
use gpui_kit::component::input::{Input, InputState};

use crate::{
    backend,
    state::{
        appcfg::{self, ConfigProfile, ProfileType},
        configops::OpKind,
        modal, toast,
    },
    ui,
};

use super::{ConfigPage, jsonc, ops};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Import,
    New,
    Edit,
}

struct Form {
    mode: Mode,
    original: Option<ConfigProfile>,
    kind: ProfileType,
    name: Entity<InputState>,
    source: Entity<InputState>,
    interval: Entity<InputState>,
    modal: u64,
    busy: bool,
    error: Option<String>,
    page: gpui::WeakEntity<ConfigPage>,
}

pub(super) fn open(
    page: &mut ConfigPage,
    mode: Mode,
    profile: Option<ConfigProfile>,
    window: &mut Window,
    cx: &mut Context<ConfigPage>,
) {
    page.profile_menu = None;
    let kind = profile
        .as_ref()
        .map(|p| p.kind)
        .unwrap_or(ProfileType::Local);
    let owner = cx.weak_entity();
    let form = cx.new(|cx| Form {
        name: cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(profile.as_ref().map(|p| p.name.clone()).unwrap_or_default())
                .placeholder("可留空，使用默认名称")
        }),
        source: cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(
                    profile
                        .as_ref()
                        .map(|p| p.source.clone())
                        .unwrap_or_default(),
                )
                .placeholder("选择配置文件或输入订阅地址")
        }),
        interval: cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(
                    profile
                        .as_ref()
                        .map(|p| p.auto_update_interval.to_string())
                        .unwrap_or_else(|| "0".into()),
                )
                .placeholder("0")
        }),
        mode,
        original: profile,
        kind,
        modal: 0,
        busy: false,
        error: None,
        page: owner,
    });
    let weak = form.downgrade();
    let dialog = modal::open(
        cx,
        form.clone().into(),
        440.,
        Some(Rc::new(move |_, cx| {
            if let Some(form) = weak.upgrade() {
                form.update(cx, |form, cx| form.dismiss(cx));
            }
        })),
    );
    form.update(cx, |form, _| form.modal = dialog);
    cx.notify();
}

impl Form {
    fn dismiss(&self, cx: &mut Context<Self>) {
        if !self.busy {
            modal::close(cx, self.modal);
        }
    }

    fn use_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.source.update(cx, |input, cx| {
            input.set_value(path.to_string_lossy().into_owned(), window, cx)
        });
        if self.name.read(cx).value().trim().is_empty()
            && let Some(name) = path.file_stem()
        {
            self.name.update(cx, |input, cx| {
                input.set_value(name.to_string_lossy().into_owned(), window, cx)
            });
        }
        self.error = None;
        cx.notify();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::New {
            let directory = PathBuf::from(appcfg::get(cx).working_dir);
            let directory = if directory.is_dir() {
                directory
            } else {
                backend::data_dir()
            };
            let selection = cx.prompt_for_new_path(&directory, Some("config.jsonc"));
            cx.spawn_in(window, async move |form, cx| {
                let result = selection
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()));
                let _ = ops::in_window(&form, cx, |form, window, cx| {
                    form.picked(result, window, cx)
                });
            })
            .detach();
        } else {
            let selection = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("选择 sing-box 配置".into()),
            });
            cx.spawn_in(window, async move |form, cx| {
                let result = selection
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()))
                    .map(|paths| paths.and_then(|paths| paths.into_iter().next()));
                let _ = ops::in_window(&form, cx, |form, window, cx| {
                    form.picked(result, window, cx)
                });
            })
            .detach();
        }
    }

    fn picked(
        &mut self,
        result: Result<Option<PathBuf>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Some(path)) => self.use_path(path, window, cx),
            Ok(None) => {}
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = appcfg::get(cx);
        let kind = self.kind;
        let source = self.source.read(cx).value();
        let source = match kind {
            ProfileType::Local => ops::local_path(&cfg, &source),
            ProfileType::Remote => ops::subscription_url(&source),
        };
        let source = match source {
            Ok(source) => source,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        let name = self.name.read(cx).value();
        let name = if name.trim().is_empty() {
            match kind {
                ProfileType::Local => Path::new(&source)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("本地配置")
                    .to_owned(),
                ProfileType::Remote => reqwest::Url::parse(&source)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .unwrap_or_else(|| "订阅".into()),
            }
        } else {
            name.trim().to_string()
        };
        let interval = if kind == ProfileType::Remote {
            match self.interval.read(cx).value().trim().parse::<f64>() {
                Ok(value) if value.is_finite() && value >= 0. => appcfg::normalize_interval(value),
                _ => {
                    self.error = Some("请输入有效的更新间隔（小时，0 为手动）".into());
                    cx.notify();
                    return;
                }
            }
        } else {
            0
        };
        let original = self.original.clone();
        let id = original
            .as_ref()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| appcfg::new_id("cfg"));
        if !ops::begin(cx, &id, OpKind::Update) {
            self.error = Some("另一项配置或内核操作正在进行，请稍后重试".into());
            cx.notify();
            return;
        }
        let mut profile = ConfigProfile {
            id,
            name,
            kind,
            source,
            auto_update_interval: interval,
            last_updated: Some(appcfg::now_iso()),
            last_fetch_error: None,
            last_fetch_failed_at: None,
            last_local_change_at: None,
            backup_updated_at: None,
        };
        let mode = self.mode;
        let owner = self.page.clone();
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |form, cx| {
            let source_change = original.as_ref().is_none_or(|p| p.source != profile.source);
            let result = async {
                if !source_change && let Some(old) = original.as_ref() {
                    return Ok::<_, String>((
                        ConfigProfile {
                            name: profile.name.clone(),
                            auto_update_interval: interval,
                            ..old.clone()
                        },
                        None,
                        Ok(false),
                    ));
                }
                let path = ops::path(&profile).await?;
                let active = cfg.active_config_profile_id == profile.id;
                match kind {
                    ProfileType::Local => {
                        ops::protect_managed_path(&path, &cfg, Some(&profile.id)).await?;
                        if mode == Mode::New {
                            ops::create_local(path.clone()).await?;
                        } else {
                            let text = backend::read_config(path.clone()).await?;
                            jsonc::check(&text)?;
                            if active {
                                ops::validate(&cfg, &path, &text).await?;
                            }
                        }
                    }
                    ProfileType::Remote => {
                        let text = ops::read_subscription(profile.source.clone()).await?;
                        if active || !cfg.singbox_path.is_empty() {
                            ops::validate(&cfg, &path, &text).await?;
                        }
                        ops::replace(path.clone(), text).await?;
                    }
                }
                let backup = ops::has_backup(path.clone()).await;
                if backup {
                    profile.backup_updated_at = Some(appcfg::now_iso());
                }
                let applied = if active {
                    ops::apply(path).await
                } else {
                    Ok(false)
                };
                Ok((profile.clone(), Some(backup), applied))
            }
            .await;
            let completed = ops::in_window(&form, cx, |form, _, cx| {
                ops::finish(cx, &profile.id);
                form.busy = false;
                match result {
                    Ok((profile, backup, applied)) => {
                        appcfg::update(cx, |cfg| {
                            if let Some(entry) = cfg.profile_mut(&profile.id) {
                                *entry = profile.clone();
                            } else {
                                cfg.config_profiles.push(profile.clone());
                            }
                        });
                        if let Some(backup) = backup {
                            ops::set_backup(cx, &profile.id, backup);
                        }
                        match applied {
                            Ok(changed) => {
                                ops::record_application(cx, changed);
                                toast::info(
                                    cx,
                                    match mode {
                                        Mode::Import => "配置已导入",
                                        Mode::New => "配置已创建",
                                        Mode::Edit => "配置资料已保存",
                                    },
                                );
                            }
                            Err(error) => toast::error(
                                cx,
                                format!("配置资料已保存，同步运行配置失败：{error}"),
                            ),
                        }
                        modal::close(cx, form.modal);
                        Some(profile)
                    }
                    Err(error) => {
                        form.error = Some(error);
                        cx.notify();
                        None
                    }
                }
            })
            .ok()
            .flatten();
            if let Some(profile) = completed {
                let _ = ops::in_window(&owner, cx, |page, window, cx| {
                    if mode != Mode::Edit || (source_change && page.selected == profile.id) {
                        page.open_profile(profile, window, cx);
                    }
                });
            }
        })
        .detach();
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::tk(cx);
        let busy = self.busy;
        let remote = self.kind == ProfileType::Remote;
        let source_label = if remote {
            "订阅地址"
        } else {
            "文件路径"
        };
        ui::col()
            .gap(px(14.))
            .p(px(20.))
            .child(
                gpui::div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(match self.mode {
                        Mode::Import => "导入配置",
                        Mode::New => "新建本地配置",
                        Mode::Edit => "编辑配置资料",
                    }),
            )
            .when(self.mode == Mode::Import, |d| {
                d.child(
                    ui::row().gap(px(6.)).children([
                        ui::btn("import-local")
                            .label("本地文件")
                            .small()
                            .ghost()
                            .selected(!remote)
                            .disabled(busy)
                            .on_click(cx.listener(|form, _, window, cx| {
                                if form.kind != ProfileType::Local {
                                    form.kind = ProfileType::Local;
                                    form.source.update(cx, |s, cx| s.set_value("", window, cx));
                                    form.error = None;
                                    cx.notify();
                                }
                            })),
                        ui::btn("import-url")
                            .label("订阅地址")
                            .small()
                            .ghost()
                            .selected(remote)
                            .disabled(busy)
                            .on_click(cx.listener(|form, _, window, cx| {
                                if form.kind != ProfileType::Remote {
                                    form.kind = ProfileType::Remote;
                                    form.source.update(cx, |s, cx| s.set_value("", window, cx));
                                    form.error = None;
                                    cx.notify();
                                }
                            })),
                    ]),
                )
            })
            .child(
                ui::col()
                    .gap(px(6.))
                    .child(ui::label("名称", cx))
                    .child(Input::new(&self.name).disabled(busy)),
            )
            .child(
                ui::col()
                    .gap(px(6.))
                    .child(ui::label(source_label, cx))
                    .child(
                        ui::row()
                            .gap(px(8.))
                            .child(
                                gpui::div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(Input::new(&self.source).disabled(busy)),
                            )
                            .when(!remote, |d| {
                                d.child(
                                    ui::btn("browse-config")
                                        .label("浏览")
                                        .disabled(busy)
                                        .on_click(cx.listener(|form, _, window, cx| {
                                            form.browse(window, cx)
                                        })),
                                )
                            }),
                    ),
            )
            .when(remote, |d| {
                d.child(
                    ui::col()
                        .gap(px(6.))
                        .child(ui::label("自动更新间隔（小时，0 为手动）", cx))
                        .child(Input::new(&self.interval).disabled(busy)),
                )
            })
            .when_some(self.error.clone(), |d, error| {
                d.child(
                    gpui::div()
                        .text_size(px(12.))
                        .text_color(t.err)
                        .child(error),
                )
            })
            .child(
                ui::row()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        ui::btn("config-cancel")
                            .label("取消")
                            .disabled(busy)
                            .on_click(cx.listener(|form, _, _, cx| form.dismiss(cx))),
                    )
                    .child(
                        ui::btn("config-submit")
                            .label(if busy {
                                "处理中…"
                            } else {
                                match self.mode {
                                    Mode::Import => "导入",
                                    Mode::New => "新建",
                                    Mode::Edit => "保存",
                                }
                            })
                            .primary()
                            .disabled(busy)
                            .on_click(cx.listener(|form, _, window, cx| form.submit(window, cx))),
                    ),
            )
    }
}
