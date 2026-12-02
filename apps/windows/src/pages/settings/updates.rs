use gpui::{
    App, AppContext, Context, Div, Entity, Global, ParentElement, SharedString, Styled, Window,
    div, prelude::FluentBuilder, px,
};
use gpui_kit::component::input::InputState;
use serde::Deserialize;

use crate::{
    backend::{
        self, Progress,
        core::{self, ProgressEvent, self_update::PanelUpdateInfo, update::CoreAssetFormat},
    },
    prefs,
    state::{
        appcfg::{self, AppConfig, CoreUpdateChannel, CoreUpdateSource},
        modal, service, toast,
    },
    ui,
};

use super::{
    Settings, copy_block, description_text, endpoints::parse_http_url, error_message, field,
    input_state, line, set_text, setting, text,
};

const CORE_HASH_CACHE: &str = "settings.core.hash";
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq, Eq)]
struct CoreSource {
    repo: String,
    mirror: String,
    channel: &'static str,
    format: Option<CoreAssetFormat>,
    path: String,
}

impl CoreSource {
    fn from_config(cfg: &AppConfig) -> Self {
        let (repo, format) = match cfg.core_update_source {
            CoreUpdateSource::Official => ("SagerNet/sing-box", None),
            CoreUpdateSource::Ref1nd => ("reF1nd/sing-box-releases", None),
            CoreUpdateSource::Lingqiqi => ("lingqiqi5211/sing-box-p", cfg!(windows).then_some(CoreAssetFormat::Exe)),
            CoreUpdateSource::Custom => (cfg.core_update_custom_repo.trim(), None),
        };
        let channel = if cfg.core_update_source == CoreUpdateSource::Lingqiqi || format == Some(CoreAssetFormat::Exe) {
            "latest"
        } else if cfg.core_update_channel == CoreUpdateChannel::Testing {
            "testing"
        } else {
            "stable"
        };
        Self {
            repo: repo.to_owned(),
            mirror: cfg.core_update_mirror.trim().to_owned(),
            channel,
            format,
            path: cfg.singbox_path.clone(),
        }
    }
}

// The shared transport type exposes its fields through its serialized form.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoreRelease {
    version: String,
    prerelease: bool,
    published_at: String,
    asset_name: String,
    asset_url: String,
    asset_size: u64,
    asset_digest: String,
    asset_format: CoreAssetFormat,
}

struct CoreCheck {
    source: CoreSource,
    release: CoreRelease,
    current: Option<String>,
    different_version: bool,
    out_of_sync: bool,
}

pub(super) struct Updates {
    source: super::Choice,
    channel: super::Choice,
    repo: Entity<InputState>,
    mirror: Entity<InputState>,
    token: Entity<InputState>,
    core_result: Option<CoreCheck>,
    core_busy: Option<&'static str>,
    core_progress: Option<Progress>,
    core_error: Option<String>,
    panel: Entity<PanelUpdates>,
}

impl Updates {
    pub(super) fn new(
        cfg: &AppConfig,
        panel: Entity<PanelUpdates>,
        window: &mut Window,
        cx: &mut Context<Settings>,
    ) -> Self {
        Self {
            source: super::choice(
                vec![
                    (CoreUpdateSource::Official, "官方核心"),
                    (CoreUpdateSource::Ref1nd, "reF1nd 核心"),
                    (CoreUpdateSource::Lingqiqi, "个人核心"),
                    (CoreUpdateSource::Custom, "自定义仓库"),
                ],
                cfg.core_update_source,
                window,
                cx,
                |_, source, _, cx| appcfg::update(cx, |cfg| cfg.core_update_source = source),
            ),
            channel: super::choice(
                vec![
                    (CoreUpdateChannel::Stable, "稳定版"),
                    (CoreUpdateChannel::Testing, "测试版"),
                ],
                cfg.core_update_channel,
                window,
                cx,
                |_, channel, _, cx| appcfg::update(cx, |cfg| cfg.core_update_channel = channel),
            ),
            repo: input_state(
                window,
                cx,
                cfg.core_update_custom_repo.clone(),
                "owner/repo",
                false,
            ),
            mirror: input_state(
                window,
                cx,
                cfg.core_update_mirror.clone(),
                "https://mirror.example.com/",
                false,
            ),
            token: input_state(
                window,
                cx,
                cfg.github_token.clone(),
                "github_pat_… 或 ghp_…",
                true,
            ),
            core_result: None,
            core_busy: None,
            core_error: None,
            core_progress: None,
            panel,
        }
    }
}

impl Settings {
    fn save_update_field(
        &mut self,
        which: &'static str,
        clear: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = match which {
            "repo" => &self.updates.repo,
            "mirror" => &self.updates.mirror,
            _ => &self.updates.token,
        };
        let draft = text(input, cx);
        let value = if clear { "" } else { draft.trim() };
        let error = match which {
            "repo" if !valid_repo(value) => Some("仓库格式应为 owner/repo，例如 SagerNet/sing-box"),
            "mirror" if !value.is_empty() => normalize_mirror(value).err(),
            "token"
                if !value.is_empty()
                    && (!(20..=255).contains(&value.len())
                        || !value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_')) =>
            {
                Some("请填写完整的 GitHub Token。只能包含字母、数字和下划线。")
            }
            _ => None,
        };
        if let Some(error) = error {
            toast::error(cx, error);
            return;
        }
        let value = value.to_owned();
        set_text(input, value.clone(), window, cx);
        appcfg::update(cx, |cfg| match which {
            "repo" => cfg.core_update_custom_repo = value,
            "mirror" => cfg.core_update_mirror = value,
            _ => cfg.github_token = value,
        });
        self.updates.core_error = None;
        toast::info(cx, if clear { "已清除" } else { "已保存" });
        cx.notify();
    }

    fn watch_core_progress(&mut self, cx: &mut Context<Self>) -> gpui::Task<()> {
        backend::reset_progress(ProgressEvent::Core);
        self.updates.core_progress = None;
        let mut receiver = backend::progress(ProgressEvent::Core);
        cx.spawn(async move |this, cx| {
            while receiver.changed().await.is_ok() {
                let value = *receiver.borrow_and_update();
                if this
                    .update(cx, |this, cx| {
                        this.updates.core_progress = value;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    fn check_core_update(&mut self, cx: &mut Context<Self>) {
        if self.updates.core_busy.is_some() || self.updates.panel.read(cx).updating {
            return;
        }
        let cfg = appcfg::get(cx);
        let source = CoreSource::from_config(&cfg);
        if !valid_repo(&source.repo) {
            toast::error(cx, "请先保存有效的 GitHub 仓库");
            return;
        }
        self.updates.core_busy = Some("正在检查核心更新…");
        self.updates.core_error = None;
        self.updates.core_result = None;
        let progress = self.watch_core_progress(cx);
        let cache: Option<(String, String)> = prefs::prefs(cx).read(cx).ui_get(CORE_HASH_CACHE);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = backend::call(move |context| async move {
                let (release, current) = tokio::join!(
                    core::update::check_core_update(
                        source.repo.clone(),
                        source.channel.into(),
                        nonempty(cfg.github_token),
                        source.format
                    ),
                    async {
                        if source.path.is_empty() {
                            None
                        } else {
                            core::binary::get_singbox_version(source.path.clone())
                                .await
                                .ok()
                        }
                    },
                );
                let serialized = serde_json::to_value(release?).map_err(|e| e.to_string())?;
                let release: CoreRelease =
                    serde_json::from_value(serialized).map_err(|e| e.to_string())?;
                let version = release.version.trim_start_matches(['v', 'V']);
                let different_version =
                    current.as_deref().and_then(version_number) != Some(version);
                let mut new_cache = None;
                let mut out_of_sync = false;
                if !different_version
                    && !release.asset_digest.is_empty()
                    && !source.path.is_empty()
                    && let Ok(local) = core::binary::get_file_hash(source.path.clone()).await
                {
                    let upstream = match cache {
                        Some((digest, hash)) if digest == release.asset_digest => hash,
                        _ => {
                            let hash = core::update::probe_asset_core_hash(
                                &context,
                                release.asset_url.clone(),
                                release.asset_size,
                                release.asset_digest.clone(),
                                Some(release.asset_format),
                                nonempty(source.mirror.clone()),
                            )
                            .await?;
                            new_cache = Some((release.asset_digest.clone(), hash.clone()));
                            hash
                        }
                    };
                    out_of_sync = !local.eq_ignore_ascii_case(&upstream);
                }
                Ok::<_, String>((
                    CoreCheck {
                        source,
                        release,
                        current,
                        different_version,
                        out_of_sync,
                    },
                    new_cache,
                ))
            })
            .await;
            drop(progress);
            let _ = this.update(cx, |this, cx| {
                this.updates.core_busy = None;
                this.updates.core_progress = None;
                match result {
                    Ok((checked, cache)) => {
                        if let Some(cache) = cache {
                            prefs::set_ui(cx, CORE_HASH_CACHE, cache);
                        }
                        if appcfg::with(cx, CoreSource::from_config) == checked.source {
                            this.updates.core_result = Some(checked);
                        }
                    }
                    Err(error) => {
                        error_message(cx, "检查核心更新失败", &error);
                        this.updates.core_error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn offer_core_update(&mut self, cx: &mut Context<Self>) {
        let Some(checked) = &self.updates.core_result else {
            return;
        };
        if self.updates.core_busy.is_some() || self.updates.panel.read(cx).updating {
            return;
        }
        if checked.source.path.is_empty() {
            toast::error(cx, "请先保存 sing-box 可执行文件路径");
            return;
        }
        let release = checked.release.clone();
        let source = checked.source.clone();
        let confirm = modal::confirm(
            cx,
            modal::ConfirmOpts::new(if checked.out_of_sync {
                "重新安装当前核心版本？"
            } else {
                "下载并替换核心？"
            })
            .message("下载并校验后会替换核心文件。运行中的服务会短暂中断。")
            .detail("发布版本", release.version.clone(), true)
            .detail("下载大小", ui::fmt_bytes(release.asset_size as f64), true)
            .confirm_label("下载并替换"),
        );
        cx.spawn(async move |this, cx| {
            if confirm.await {
                let _ = this.update(cx, |this, cx| this.install_core_update(source, release, cx));
            }
        })
        .detach();
    }

    fn install_core_update(
        &mut self,
        source: CoreSource,
        release: CoreRelease,
        cx: &mut Context<Self>,
    ) {
        if self.updates.core_busy.is_some()
            || self.updates.panel.read(cx).updating
            || appcfg::with(cx, CoreSource::from_config) != source
        {
            return;
        }
        self.updates.core_busy = Some("准备更新核心…");
        self.updates.core_error = None;
        let progress = self.watch_core_progress(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = backend::call(move |context| async move {
                let updated = core::update::perform_core_update(
                    &context,
                    release.asset_url,
                    release.asset_size,
                    release.asset_digest.clone(),
                    Some(release.asset_format),
                    nonempty(source.mirror),
                    source.path.clone(),
                )
                .await?;
                let cache = core::binary::get_file_hash(source.path)
                    .await
                    .ok()
                    .map(|hash| (release.asset_digest, hash));
                Ok::<_, String>((updated, cache))
            })
            .await;
            drop(progress);
            let _ = this.update(cx, |this, cx| {
                this.updates.core_busy = None;
                this.updates.core_progress = None;
                service::entity(cx).update(cx, |service, cx| service.refresh(cx));
                match result {
                    Ok((result, cache)) => {
                        if let Some(cache) = cache {
                            prefs::set_ui(cx, CORE_HASH_CACHE, cache);
                        }
                        toast::info(
                            cx,
                            format!(
                                "核心已更新到 {}{}",
                                result.version,
                                if result.restarted {
                                    "，服务已重启"
                                } else {
                                    ""
                                }
                            ),
                        );
                        this.updates.core_result = None;
                        this.service.version_path = None;
                        this.refresh_version(cx);
                    }
                    Err(error) => {
                        error_message(cx, "更新核心失败", &error);
                        if !crate::state::clash::is_elevation_cancelled(&error) {
                            this.updates.core_error = Some(error);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_core_update(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> Div {
        let busy = self.updates.core_busy.is_some();
        let source = CoreSource::from_config(cfg);
        let checked = self
            .updates
            .core_result
            .as_ref()
            .filter(|check| source == check.source);
        let current = checked
            .and_then(|check| check.current.as_deref())
            .or_else(|| {
                self.service
                    .version
                    .as_ref()?
                    .as_ref()
                    .ok()
                    .map(String::as_str)
            })
            .unwrap_or("未检测");
        let (title, detail) = if let Some(check) = checked {
            let release = &check.release;
            let label = if check.different_version {
                "可安装版本"
            } else if check.out_of_sync {
                "本地文件与发布资产不同"
            } else {
                "已是最新版本"
            };
            (
                format!("{label} {}", release.version),
                format!(
                    "当前 {current} · {} · {} · {}{}",
                    release.asset_name,
                    ui::fmt_bytes(release.asset_size as f64),
                    release.published_at.split('T').next().unwrap_or_default(),
                    if release.prerelease {
                        " · 测试版"
                    } else {
                        ""
                    }
                ),
            )
        } else {
            ("当前核心".into(), current.to_owned())
        };
        let available = checked.is_some_and(|check| check.different_version || check.out_of_sync);
        let release_page = checked.map(|check| {
            format!(
                "https://github.com/{}/releases/tag/{}",
                source.repo, check.release.version
            )
        });
        let prerelease = cfg.core_update_source == CoreUpdateSource::Lingqiqi;
        ui::col()
            .child(
                ui::panel(cx)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(14.))
                    .px(px(16.))
                    .py(px(14.))
                    .mb(px(8.))
                    .child(copy_block(title, Some(detail.into()), cx).min_w(px(160.)))
                    .when_some(release_page, |d, url| {
                        d.child(
                            ui::btn("settings-core-changelog")
                                .ghost()
                                .label("更新说明")
                                .on_click(move |_, _, cx| {
                                    if core::update::is_release_page_url(&url) {
                                        cx.open_url(&url);
                                    }
                                }),
                        )
                    })
                    .child(
                        ui::btn("settings-check-core-update")
                            .label("检查更新")
                            .disabled(busy || self.updates.panel.read(cx).updating)
                            .on_click(cx.listener(|this, _, _, cx| this.check_core_update(cx))),
                    )
                    .when(available, |d| {
                        d.child(
                            ui::btn("settings-install-core-update")
                                .primary()
                                .label("下载并替换")
                                .disabled(busy || self.updates.panel.read(cx).updating)
                                .on_click(cx.listener(|this, _, _, cx| this.offer_core_update(cx))),
                        )
                    }),
            )
            .when_some(self.updates.core_busy, |d, busy| {
                d.child(progress_view(busy, self.updates.core_progress, cx))
            })
            .when_some(self.updates.core_error.as_ref(), |d, error| {
                d.child(update_error(error, cx))
            })
            .child(setting(
                "更新通道",
                if prerelease {
                    "个人核心使用最新发布，包含测试版本。"
                } else {
                    "测试版可能包含尚未稳定的功能。"
                },
                super::select_input(&self.updates.channel, "更新通道").disabled(busy || prerelease),
                cx,
            ))
            .child(setting(
                "下载来源",
                "从所选 GitHub 仓库读取发布信息。",
                super::select_input(&self.updates.source, "下载来源").disabled(busy),
                cx,
            ))
            .when(cfg.core_update_source == CoreUpdateSource::Custom, |d| {
                d.child(self.update_field(
                    "repo",
                    "自定义 GitHub 仓库",
                    &self.updates.repo,
                    busy,
                    false,
                    cx,
                ))
            })
            .child(self.update_field(
                "mirror",
                "下载镜像前缀（核心和面板）",
                &self.updates.mirror,
                busy,
                true,
                cx,
            ))
            .child(self.update_field(
                "token",
                "GitHub Token（可选）",
                &self.updates.token,
                busy,
                true,
                cx,
            ))
            .child(setting(
                "校验 SHA-256",
                "资产校验通过后才会替换核心或面板。",
                ui::tag("始终启用", ui::tk(cx).ok, cx),
                cx,
            ))
    }

    fn update_field(
        &self,
        name: &'static str,
        label: &'static str,
        state: &Entity<InputState>,
        busy: bool,
        clear: bool,
        cx: &Context<Self>,
    ) -> Div {
        line(cx)
            .items_end()
            .flex_wrap()
            .child(field(label, state, busy, cx).flex_1().min_w(px(140.)))
            .child(
                ui::row()
                    .gap(px(8.))
                    .child(
                        ui::btn(format!("save-update-field-{name}"))
                            .label("保存")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_update_field(name, false, window, cx)
                            })),
                    )
                    .when(clear, |d| {
                        d.child(
                            ui::btn(format!("clear-update-field-{name}"))
                                .label("清除")
                                .ghost()
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_update_field(name, true, window, cx)
                                })),
                        )
                    }),
            )
    }

    pub(super) fn render_panel_update(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> Div {
        let entity = self.updates.panel.clone();
        let check = entity.clone();
        let install = entity.clone();
        let state = entity.read(cx);
        let available = state.release.as_ref().is_some_and(|release| {
            release.has_update
                || (state.manual
                    && release.out_of_sync
                    && release.latest_version == release.current_version)
        });
        let title = match state.release.as_ref() {
            Some(release) if release.has_update => format!("有新版本 {}", release.latest_version),
            Some(release) if available => {
                format!("本地文件与发布资产不同 ({})", release.latest_version)
            }
            Some(_) => format!("已是最新版本 {VERSION}"),
            None => format!("当前版本 {VERSION}"),
        };
        let detail = state
            .checked_at
            .as_deref()
            .map(|time| format!("当前 {VERSION} · 上次检查 {time}"));
        let data_dir = prefs::data_dir();
        ui::col()
            .child(
                ui::panel(cx)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(14.))
                    .px(px(16.))
                    .py(px(14.))
                    .mb(px(8.))
                    .child(copy_block(title, detail.map(SharedString::from), cx).min_w(px(160.)))
                    .child(
                        ui::btn("settings-panel-changelog")
                            .ghost()
                            .label("更新日志")
                            .on_click(|_, _, cx| {
                                let url = format!(
                                    "https://github.com/{}/releases",
                                    core::self_update::default_panel_repo()
                                );
                                if core::update::is_release_page_url(&url) {
                                    cx.open_url(&url);
                                } else {
                                    toast::error(cx, "打开更新日志失败：发布页地址无效");
                                }
                            }),
                    )
                    .child(
                        ui::btn("settings-panel-check")
                            .label(if state.checking {
                                "正在检查…"
                            } else {
                                "检查更新"
                            })
                            .disabled(state.checking || state.updating)
                            .on_click(move |_, _, cx| {
                                check.update(cx, |state, cx| state.check(false, cx))
                            }),
                    )
                    .when(available, |d| {
                        d.child(
                            ui::btn("settings-panel-install")
                                .primary()
                                .label("下载并安装")
                                .disabled(
                                    state.checking
                                        || state.updating
                                        || self.updates.core_busy.is_some(),
                                )
                                .on_click(move |_, _, cx| {
                                    install.update(cx, |state, cx| state.offer(cx))
                                }),
                        )
                    }),
            )
            .when(state.updating, |d| {
                d.child(progress_view("准备面板更新…", state.progress, cx))
            })
            .when_some(state.error.as_ref(), |d, error| {
                d.child(update_error(error, cx))
            })
            .child(setting(
                "自动检查更新",
                "启动时检查新版本，由你决定何时安装。",
                ui::switch(
                    "settings-panel-auto-check",
                    cfg.panel_auto_check_update,
                    |value, _, cx| appcfg::update(cx, |cfg| cfg.panel_auto_check_update = value),
                    cx,
                ),
                cx,
            ))
            .child(
                line(cx)
                    .child(copy_block(
                        "数据目录",
                        Some(data_dir.to_string_lossy().into_owned().into()),
                        cx,
                    ))
                    .child(
                        ui::btn("settings-open-data-dir")
                            .label("打开")
                            .on_click(move |_, _, cx| super::service::open_folder(cx, &data_dir)),
                    ),
            )
            .child(self.update_field(
                "token",
                "GitHub Token（可选）",
                &self.updates.token,
                state.updating,
                true,
                cx,
            ))
    }
}

#[derive(Default)]
pub(super) struct PanelUpdates {
    startup_checked: bool,
    checking: bool,
    updating: bool,
    manual: bool,
    release: Option<PanelUpdateInfo>,
    checked_at: Option<String>,
    progress: Option<Progress>,
    error: Option<String>,
}

struct PanelStore(Entity<PanelUpdates>);
impl Global for PanelStore {}

pub(super) fn panel_store(cx: &mut App) -> Entity<PanelUpdates> {
    if let Some(store) = cx.try_global::<PanelStore>() {
        return store.0.clone();
    }
    let entity = cx.new(|_| PanelUpdates::default());
    cx.set_global(PanelStore(entity.clone()));
    entity
}

pub fn panel_update_available(cx: &App) -> bool {
    cx.try_global::<PanelStore>().is_some_and(|store| {
        store
            .0
            .read(cx)
            .release
            .as_ref()
            .is_some_and(|release| release.has_update)
    })
}

/// Manual panel update check (palette entry); results show in the panel update section.
pub(super) fn check_panel_now(cx: &mut App) {
    panel_store(cx).update(cx, |state, cx| state.check(false, cx));
}

pub(super) fn on_window_open(cx: &mut App) {
    let store = panel_store(cx);
    store.update(cx, |state, cx| {
        if state.startup_checked {
            return;
        }
        state.startup_checked = true;
        cx.spawn(async move |this, cx| {
            let previous = backend::call_blocking(|context| {
                core::self_update::take_panel_update_error(&context.data_dir)
            })
            .await;
            let _ = this.update(cx, |state, cx| {
                if let Some(error) = previous {
                    error_message(cx, "上次面板更新失败", &error);
                }
                if appcfg::with(cx, |cfg| cfg.panel_auto_check_update) {
                    state.check(true, cx);
                }
            });
        })
        .detach();
    });
}

impl PanelUpdates {
    fn check(&mut self, automatic: bool, cx: &mut Context<Self>) {
        if self.checking || self.updating {
            return;
        }
        self.checking = true;
        self.error = None;
        self.manual = !automatic;
        let token = appcfg::with(cx, |cfg| nonempty(cfg.github_token.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = backend::call(move |context| async move {
                core::self_update::check_panel_update(
                    &context.panel_repo,
                    &context.panel_version,
                    token.as_deref(),
                )
                .await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.checking = false;
                match result {
                    Ok(release) => {
                        if automatic && release.has_update {
                            toast::info(
                                cx,
                                format!("面板 {} 可更新。请在设置中查看。", release.latest_version),
                            );
                        }
                        let now = appcfg::now_iso();
                        this.checked_at =
                            Some(now.replace('T', " ").trim_end_matches('Z').to_owned());
                        this.release = Some(release);
                    }
                    Err(error) if !automatic => {
                        error_message(cx, "检查面板更新失败", &error);
                        this.error = Some(error);
                        this.release = None;
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn offer(&self, cx: &mut Context<Self>) {
        let Some(release) = self.release.as_ref() else {
            return;
        };
        if self.updating
            || self.checking
            || !(release.has_update
                || (self.manual
                    && release.out_of_sync
                    && release.latest_version == release.current_version))
        {
            return;
        }
        let confirmed = modal::confirm(
            cx,
            modal::ConfirmOpts::new("下载并安装面板更新？")
                .message(if cfg!(target_os = "macos") {
                    "下载和校验完成后，将打开新版 .dmg 安装包。"
                } else {
                    "下载和校验完成后，面板会退出并重新打开。"
                })
                .detail("当前版本", release.current_version.clone(), true)
                .detail("发布版本", release.latest_version.clone(), true)
                .detail("下载大小", ui::fmt_bytes(release.asset_size as f64), true)
                .confirm_label("下载并安装"),
        );
        cx.spawn(async move |this, cx| {
            if confirmed.await {
                let _ = this.update(cx, |this, cx| this.install(cx));
            }
        })
        .detach();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(release) = self.release.as_ref() else {
            return;
        };
        if self.updating || self.checking {
            return;
        }
        let (url, api_url, size, digest) = (
            release.asset_url.clone(),
            Some(release.asset_api_url.clone()),
            release.asset_size,
            release.asset_digest.clone(),
        );
        let (mirror, token) = appcfg::with(cx, |cfg| {
            (
                nonempty(cfg.core_update_mirror.clone()),
                nonempty(cfg.github_token.clone()),
            )
        });
        self.updating = true;
        self.progress = None;
        self.error = None;
        backend::reset_progress(ProgressEvent::Panel);
        let mut receiver = backend::progress(ProgressEvent::Panel);
        let progress = cx.spawn(async move |this, cx| {
            while receiver.changed().await.is_ok() {
                let value = *receiver.borrow_and_update();
                if this
                    .update(cx, |this, cx| {
                        this.progress = value;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = backend::call(move |context| async move {
                core::self_update::perform_panel_update(
                    &context, url, api_url, size, digest, mirror, token,
                )
                .await
            })
            .await;
            drop(progress);
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    if cfg!(target_os = "macos") {
                        this.updating = false;
                        this.progress = None;
                        toast::info(cx, "已打开新版安装包，请拖入「应用程序」替换");
                        cx.notify();
                    } else {
                        cx.quit();
                    }
                }
                Err(error) => {
                    this.updating = false;
                    this.progress = None;
                    error_message(cx, "面板更新失败", &error);
                    if !crate::state::clash::is_elevation_cancelled(&error) {
                        this.error = Some(error);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn progress_view(fallback: &'static str, progress: Option<Progress>, cx: &App) -> Div {
    let t = ui::tk(cx);
    let title = progress
        .map(|progress| match progress.phase {
            "download" => "正在下载",
            "extract" => "正在验证并解压",
            "verify" => "正在校验 SHA-256",
            "replace" => "正在替换文件",
            "restart" => "正在重启核心",
            phase => phase,
        })
        .unwrap_or(fallback);
    let fraction = progress.as_ref().and_then(Progress::fraction);
    ui::col()
        .gap(px(6.))
        .py(px(8.))
        .child(
            ui::row()
                .justify_between()
                .child(description_text(title, cx))
                .when_some(fraction, |d, fraction| {
                    d.child(ui::mono(description_text(
                        format!("{:.0}%", fraction * 100.),
                        cx,
                    )))
                }),
        )
        .when_some(fraction, |d, fraction| {
            d.child(
                div().w_full().h(px(5.)).rounded_full().bg(t.raised).child(
                    div()
                        .w(gpui::relative(fraction))
                        .h_full()
                        .rounded_full()
                        .bg(t.accent),
                ),
            )
        })
}

fn update_error(error: &str, cx: &App) -> Div {
    div()
        .py(px(8.))
        .text_size(px(13.))
        .text_color(ui::tk(cx).err)
        .child(error.to_owned())
}

fn version_number(value: &str) -> Option<&str> {
    value
        .split_whitespace()
        .find(|part| core::update::parse_version(part).is_some())
        .map(|part| part.trim_start_matches(['v', 'V']))
}

fn nonempty(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

fn normalize_mirror(value: &str) -> Result<(), &'static str> {
    let url = parse_http_url(value)?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("镜像前缀不能包含查询参数或片段");
    }
    Ok(())
}

fn valid_repo(repo: &str) -> bool {
    let valid_part = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    repo.split_once('/')
        .is_some_and(|(owner, repo)| valid_part(owner) && valid_part(repo))
}
