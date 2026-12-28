use std::path::Path;

use gpui::{
    App, Context, Div, Entity, IntoElement, ParentElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_kit::component::input::{InputEvent, InputState};

use crate::{
    backend,
    state::{
        appcfg::{self, AppConfig},
        clash, modal, mode, nav,
        service::{self, CoreState},
        toast,
    },
    ui,
};

use super::{
    Settings, copy_block, description_text, error_message, field, input, input_state, line,
    pick_path, set_text, setting, text,
};

pub(super) struct ServiceSettings {
    executable: Entity<InputState>,
    directory: Entity<InputState>,
    delay: Entity<InputState>,
    start_page: super::Choice,
    pub(super) version: Option<Result<String, String>>,
    pub(super) version_path: Option<String>,
    auto_launch: Option<bool>,
    auto_launch_busy: bool,
    service_autostart: Option<bool>,
    service_autostart_busy: bool,
    operation: Option<&'static str>,
    action_error: Option<String>,
    picking: bool,
}

impl ServiceSettings {
    pub(super) fn new(cfg: &AppConfig, window: &mut Window, cx: &mut Context<Settings>) -> Self {
        use crate::state::nav::Page;
        let settings = Self {
            executable: input_state(
                window,
                cx,
                cfg.singbox_path.clone(),
                if cfg!(windows) { "sing-box.exe 的路径" } else { "sing-box 的路径" },
                false,
            ),
            directory: input_state(window, cx, cfg.working_dir.clone(), "工作目录的路径", false),
            delay: input_state(
                window,
                cx,
                cfg.startup_delay_seconds.to_string(),
                "0–3600",
                false,
            ),
            start_page: super::choice(
                Page::ALL.into_iter().map(|p| (p, p.label())).collect(),
                Page::from_path(&cfg.start_page).unwrap_or(Page::Proxies),
                window,
                cx,
                |_, page, _, cx| appcfg::update(cx, |cfg| cfg.start_page = page.path().into()),
            ),
            version: None,
            version_path: None,
            auto_launch: None,
            auto_launch_busy: false,
            service_autostart: None,
            service_autostart_busy: false,
            operation: None,
            action_error: None,
            picking: false,
        };
        for state in [&settings.executable, &settings.directory, &settings.delay] {
            cx.subscribe(state, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) { cx.notify(); }
            }).detach();
        }
        settings
    }

    pub(super) fn sync_config(
        &self,
        before: &AppConfig,
        after: &AppConfig,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (state, old, new) in [
            (
                &self.executable,
                before.singbox_path.as_str(),
                after.singbox_path.as_str(),
            ),
            (
                &self.directory,
                before.working_dir.as_str(),
                after.working_dir.as_str(),
            ),
        ] {
            if old != new && text(state, cx) == old {
                set_text(state, new.to_owned(), window, cx);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Start,
    Restart,
    Stop,
    Install,
    Uninstall,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Start => "启动核心",
            Self::Restart => "重启核心",
            Self::Stop => "停止核心",
            Self::Install => "安装服务",
            Self::Uninstall => "卸载服务",
        }
    }

    fn confirmation(self, installed: bool) -> Option<modal::ConfirmOpts> {
        let title = match self {
            Self::Stop => "停止核心？",
            Self::Uninstall => "卸载 Windows 服务？",
            Self::Install if installed => "重新安装 Windows 服务？",
            _ => return None,
        };
        let message = match self {
            Self::Stop => "代理会中断，直到再次启动核心。",
            Self::Uninstall => {
                "如果核心正在运行，代理会中断。之后要在后台运行核心，需要重新安装服务。"
            }
            _ => "将使用已保存的核心路径、工作目录和启动延迟。运行中的服务可能中断。",
        };
        Some(
            modal::ConfirmOpts::new(title)
                .message(message)
                .confirm_label(self.label())
                .danger(),
        )
    }
}

impl Settings {
    pub(super) fn refresh_version(&mut self, cx: &mut Context<Self>) {
        let path = appcfg::with(cx, |c| c.singbox_path.clone());
        if self.service.version_path.as_deref() == Some(path.as_str()) {
            return;
        }
        self.service.version_path = Some(path.clone());
        self.service.version = None;
        if path.trim().is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let detected = backend::singbox_version(path.clone()).await;
            let _ = this.update(cx, |this, cx| {
                if this.service.version_path.as_deref() == Some(path.as_str()) {
                    this.service.version = Some(detected);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn load_auto_launch(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let enabled =
                backend::call_blocking(|_| backend::core::autolaunch::get_auto_launch()).await;
            let _ = this.update(cx, |this, cx| {
                this.service.auto_launch = Some(enabled);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_auto_launch(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.service.auto_launch_busy {
            return;
        }
        self.service.auto_launch_busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = backend::call_blocking(move |_| {
                backend::core::autolaunch::set_auto_launch(enabled)
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.service.auto_launch_busy = false;
                match result {
                    Ok(()) => this.service.auto_launch = Some(enabled),
                    Err(error) => error_message(cx, "修改面板开机自启失败", &error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn load_service_autostart(&mut self, cx: &mut Context<Self>) {
        if !cfg!(windows) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let enabled = backend::service_autostart_enabled().await;
            let _ = this.update(cx, |this, cx| {
                this.service.service_autostart = Some(enabled);
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(windows)]
    fn set_service_autostart(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.service.service_autostart_busy || self.service.operation.is_some() {
            return;
        }
        let draft = text(&self.service.delay, cx);
        let fallback_delay = appcfg::with(cx, |cfg| cfg.startup_delay_seconds);
        let seconds = match draft.trim().parse::<u32>() {
            Ok(value) if value <= 3600 && draft.trim().bytes().all(|b| b.is_ascii_digit()) => value,
            _ if enabled => {
                toast::error(cx, "请填写 0–3600 之间的整数秒数");
                return;
            }
            _ => fallback_delay,
        };
        self.service.service_autostart_busy = true;
        self.service.action_error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = backend::service_set_autostart(enabled, seconds).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.service.service_autostart_busy = false;
                match result {
                    Ok(()) => {
                        this.service.service_autostart = Some(enabled);
                        if enabled {
                            appcfg::update(cx, |cfg| cfg.startup_delay_seconds = seconds);
                            set_text(&this.service.delay, seconds.to_string(), window, cx);
                        }
                        toast::info(
                            cx,
                            if enabled {
                                "已开启服务开机自启"
                            } else {
                                "已关闭服务开机自启"
                            },
                        );
                    }
                    Err(error) => {
                        this.load_service_autostart(cx);
                        error_message(cx, "修改服务开机自启失败", &error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(not(windows))]
    fn set_service_autostart(
        &mut self,
        _enabled: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn select_service_path(
        &mut self,
        directories: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.service.picking {
            return;
        }
        self.service.picking = true;
        let picker = pick_path(
            cx,
            directories,
            if directories {
                "选择工作目录"
            } else {
                "选择 sing-box 可执行文件"
            },
        );
        cx.spawn_in(window, async move |this, cx| {
            let selected = picker.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.service.picking = false;
                match selected {
                    Ok(Some(path)) if !directories && !is_executable(&path) => {
                        toast::error(cx, if cfg!(windows) { "请选择 .exe 可执行文件" } else { "请选择有效的文件" })
                    }
                    Ok(Some(path)) => {
                        let target = if directories {
                            &this.service.directory
                        } else {
                            &this.service.executable
                        };
                        set_text(
                            target,
                            appcfg::normalize_windows_path(&path.to_string_lossy()),
                            window,
                            cx,
                        );
                    }
                    Ok(None) => {}
                    Err(error) => error_message(cx, "选择路径失败", &error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_paths(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let executable = appcfg::normalize_windows_path(text(&self.service.executable, cx).trim());
        let directory = appcfg::normalize_windows_path(text(&self.service.directory, cx).trim());
        if !executable.is_empty() && !is_executable(Path::new(&executable)) {
            toast::error(cx, if cfg!(windows) { "核心路径应指向 .exe 可执行文件" } else { "核心路径应指向有效的可执行文件" });
            return;
        }
        set_text(&self.service.executable, executable.clone(), window, cx);
        set_text(&self.service.directory, directory.clone(), window, cx);
        appcfg::update(cx, |cfg| {
            cfg.singbox_path = executable;
            cfg.working_dir = directory;
        });
        toast::info(cx, if cfg!(windows) { "服务路径已保存" } else { "核心路径已保存" });
        cx.notify();
    }

    #[cfg(not(windows))]
    fn apply_delay(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    #[cfg(windows)]
    fn apply_delay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.service.operation.is_some() || self.service.service_autostart_busy {
            return;
        }
        let draft = text(&self.service.delay, cx);
        let seconds = match draft.trim().parse::<u32>() {
            Ok(value) if value <= 3600 && draft.trim().bytes().all(|b| b.is_ascii_digit()) => value,
            _ => {
                toast::error(cx, "请填写 0–3600 之间的整数秒数");
                return;
            }
        };
        let installed =
            !matches!(service::status(cx).state, CoreState::NotInstalled | CoreState::Unknown);
        self.service.operation = Some("正在应用启动延迟");
        self.service.action_error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                if installed {
                    let enabled = backend::service_autostart_enabled().await;
                    backend::service_set_autostart(enabled, seconds).await?;
                }
                Ok::<_, String>(installed)
            }
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.service.operation = None;
                match result {
                    Ok(applied) => {
                        appcfg::update(cx, |cfg| cfg.startup_delay_seconds = seconds);
                        set_text(&this.service.delay, seconds.to_string(), window, cx);
                        toast::info(
                            cx,
                            if applied {
                                format!("已更新网络就绪后额外延迟为 {seconds} 秒")
                            } else {
                                format!("已保存 {seconds} 秒，安装服务时写入")
                            },
                        );
                    }
                    Err(error) => error_message(cx, "修改启动延迟失败", &error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn request_service_action(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.service.operation.is_some() || service::entity(cx).read(cx).busy.is_some() {
            return;
        }
        if let Some(opts) =
            action.confirmation(service::status(cx).state != CoreState::NotInstalled)
        {
            let confirmation = modal::confirm(cx, opts);
            cx.spawn(async move |this, cx| {
                if confirmation.await {
                    let _ = this.update(cx, |this, cx| this.run_service_action(action, cx));
                }
            })
            .detach();
        } else {
            self.run_service_action(action, cx);
        }
    }

    fn run_service_action(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.service.operation.is_some() || service::entity(cx).read(cx).busy.is_some() {
            return;
        }
        let cfg = appcfg::get(cx);
        if matches!(action, Action::Install)
            && (cfg.singbox_path.is_empty() || cfg.working_dir.is_empty())
        {
            toast::error(cx, "请先保存核心程序和工作目录");
            return;
        }
        self.service.operation = Some(action.label());
        self.service.action_error = None;
        let service_task = match action {
            Action::Start => Some(service::start_core(cx)),
            Action::Restart => Some(service::restart_core(cx)),
            Action::Stop => Some(service::stop_core(cx)),
            _ => None,
        };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = if let Some(task) = service_task {
                task.await
            } else if matches!(action, Action::Install) {
                async {
                    service::prepare_core_start(&cfg).await?;
                    let running = backend::running_config_path().await?;
                    backend::service_install(
                        cfg.singbox_path,
                        running,
                        cfg.working_dir,
                        cfg.startup_delay_seconds,
                    )
                    .await
                }
                .await
            } else {
                backend::service_uninstall().await
            };
            let _ = this.update(cx, |this, cx| {
                this.service.operation = None;
                service::entity(cx).update(cx, |service, cx| service.refresh(cx));
                match result {
                    Ok(()) => {
                        if matches!(action, Action::Install | Action::Uninstall) {
                            this.load_service_autostart(cx);
                        }
                        if matches!(action, Action::Install) {
                            toast::info(cx, "服务已安装，点击「启动」运行核心。");
                        } else if !matches!(action, Action::Start | Action::Restart) {
                            toast::info(cx, format!("{}成功", action.label()));
                        }
                    }
                    Err(error) if error == service::START_CANCELLED => {}
                    Err(error) => {
                        if !clash::is_elevation_cancelled(&error) {
                            this.service.action_error = Some(error.clone());
                        }
                        error_message(cx, &format!("{}失败", action.label()), &error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_service(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> Div {
        let status = service::status(cx);
        let running = status.state == CoreState::Running;
        let can_cancel = service::entity(cx).read(cx).can_cancel_start();
        let installed = !matches!(status.state, CoreState::NotInstalled | CoreState::Unknown);
        let busy = self.service.operation.is_some()
            || service::entity(cx).read(cx).busy.is_some()
            || matches!(status.state, CoreState::Starting | CoreState::Stopping);
        let tokens = ui::tk(cx);
        let mut status_detail = match &self.service.version {
            Some(Ok(version)) => version.clone(),
            Some(Err(error)) => format!("版本检测失败：{error}"),
            None if cfg.singbox_path.is_empty() => "未设置核心程序".to_string(),
            None => "正在检测核心版本…".to_string(),
        };
        if let Some(pid) = status.pid {
            status_detail.push_str(&format!(" · PID {pid}"));
        }
        if let Some(seconds) = status.uptime_seconds {
            status_detail.push_str(&format!(" · 已运行 {}", ui::fmt_clock(seconds)));
        }
        let action =
            |id, action: Action, label: &'static str, disabled, danger, cx: &Context<Self>| {
                ui::btn(id)
                    .label(label)
                    .disabled(disabled)
                    .kind(if danger {
                        ui::BtnKind::Danger
                    } else {
                        ui::BtnKind::Normal
                    })
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.request_service_action(action, cx)),
                    )
            };
        let current_mode = mode::entity(cx);
        let mode_state = current_mode.read(cx);
        let mode_choice = if mode_state.status == mode::ModeStatus::Ready && !mode_state.switching {
            ui::pills(
                "settings-mode",
                mode_state
                    .options
                    .iter()
                    .map(|m| (m.clone(), mode::label(m)))
                    .collect(),
                &mode_state.mode,
                |next, _, cx| mode::entity(cx).update(cx, |mode, cx| mode.change(next, cx)),
                cx,
            )
            .into_any_element()
        } else {
            description_text(
                mode_state.error.clone().unwrap_or_else(|| {
                    if mode_state.switching {
                        "正在切换…".into()
                    } else {
                        "等待 Clash API".into()
                    }
                }),
                cx,
            )
            .into_any_element()
        };
        let paths_dirty = text(&self.service.executable, cx).trim() != cfg.singbox_path
            || text(&self.service.directory, cx).trim() != cfg.working_dir;
        let working_dir = cfg.working_dir.clone();
        let entity = cx.entity();
        let auto_launch = match self.service.auto_launch {
            Some(value) if !self.service.auto_launch_busy => ui::switch(
                "panel-auto-launch",
                value,
                move |enabled, _, cx| {
                    entity.update(cx, |this, cx| this.set_auto_launch(enabled, cx));
                },
                cx,
            )
            .into_any_element(),
            _ => description_text(
                if self.service.auto_launch_busy {
                    "正在保存…"
                } else {
                    "读取中…"
                },
                cx,
            )
            .into_any_element(),
        };
        ui::col()
            .child(
                ui::panel(cx)
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .px(px(16.))
                    .py(px(14.))
                    .mb(px(8.))
                    .child(ui::dot(
                        if running {
                            tokens.ok
                        } else if busy {
                            tokens.warn
                        } else {
                            tokens.faint
                        },
                        10.,
                    ))
                    .child(copy_block(
                        status.state.text(),
                        Some(status_detail.into()),
                        cx,
                    ))
                    .when(running, |d| {
                        d.child(action(
                            "restart-core",
                            Action::Restart,
                            "重启",
                            busy,
                            false,
                            cx,
                        ))
                        .child(action(
                            "stop-core",
                            Action::Stop,
                            "停止",
                            busy,
                            true,
                            cx,
                        ))
                    })
                    .when(can_cancel, |d| {
                        d.child(ui::btn("cancel-core-start").label("取消启动")
                            .on_click(|_, _, cx| service::cancel_start(cx)))
                    })
                    .when(!running && !can_cancel, |d| {
                        d.child(action(
                            "start-core",
                            Action::Start,
                            "启动",
                            busy || !installed,
                            false,
                            cx,
                        ))
                    }),
            )
            .when(!running && !busy && !paths_dirty, |d| {
                if cfg.singbox_path.trim().is_empty() || cfg.working_dir.trim().is_empty() {
                    d.child(setting("准备内核", "选择包含 sing-box 的工作目录。",
                        ui::btn("setup-core").label("打开向导")
                            .on_click(|_, window, cx| super::wizard::open(window, cx)), cx))
                } else if cfg.active_profile().is_none() {
                    d.child(setting("选择配置", "可导入文件或订阅并点「设为当前」。未选时沿用已有运行配置。",
                        ui::btn("setup-profile").label("前往配置")
                            .on_click(|_, _, cx| nav::go(cx, nav::Page::Config)), cx))
                } else if status.state == CoreState::NotInstalled {
                    d.child(description_text("请先点击「安装服务」并确认系统授权，安装完成后再启动核心。", cx))
                } else {
                    d
                }
            })
            .when_some(status.startup_progress, |d, progress| {
                d.child(description_text(progress, cx))
            })
            .when_some(self.service.operation, |d, operation| {
                d.child(description_text(format!("{operation}…"), cx))
            })
            .when_some(self.service.action_error.as_ref().or(status.last_error.as_ref()), |d, error| {
                d.child(
                    div()
                        .text_size(px(13.))
                        .text_color(tokens.err)
                        .child(error.clone()),
                )
            })
            .child(setting(
                "运行方式",
                if cfg!(target_os = "macos") {
                    "面板直接启停 sing-box 子进程。若配置启用 TUN，请先以 sudo 在外部启动后通过 Clash API 接管。"
                } else {
                    "Windows 服务独立于面板运行。"
                },
                ui::tag(if cfg!(target_os = "macos") { "子进程" } else { "服务模式" }, tokens.accent, cx),
                cx,
            ))
            .when(cfg!(windows), |d| {
                d.child(
                    line(cx)
                        .child(copy_block(
                            "Windows 服务",
                            Some(status.state.text().into()),
                            cx,
                        ))
                        .child(
                            ui::row()
                                .gap(px(8.))
                                .flex_wrap()
                                .justify_end()
                                .child(action(
                                    "install-service",
                                    Action::Install,
                                    if installed {
                                        "重新安装"
                                    } else {
                                        "安装服务"
                                    },
                                    busy || paths_dirty || status.state == CoreState::Unknown,
                                    false,
                                    cx,
                                ))
                                .child(action(
                                    "uninstall-service",
                                    Action::Uninstall,
                                    "卸载服务",
                                    busy || !installed,
                                    true,
                                    cx,
                                )),
                        ),
                )
            })
            .child(setting(
                "当前代理模式",
                "选项由当前 Clash API 提供。",
                mode_choice,
                cx,
            ))
            .child(
                line(cx)
                    .items_end()
                    .child(field("内核程序", &self.service.executable, busy, cx).flex_1())
                    .child(
                        ui::btn("browse-executable")
                            .label("选择…")
                            .disabled(busy || self.service.picking)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.select_service_path(false, window, cx)
                            })),
                    ),
            )
            .child(
                line(cx)
                    .items_end()
                    .child(field("工作目录", &self.service.directory, busy, cx).flex_1())
                    .child(
                        ui::row()
                            .gap(px(8.))
                            .flex_wrap()
                            .justify_end()
                            .child(
                                ui::btn("open-working-dir")
                                    .label("打开")
                                    .disabled(working_dir.is_empty())
                                    .on_click(move |_, _, cx| {
                                        open_folder(cx, Path::new(&working_dir))
                                    }),
                            )
                            .child(
                                ui::btn("browse-working-dir")
                                    .label("选择…")
                                    .disabled(busy || self.service.picking)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.select_service_path(true, window, cx)
                                    })),
                            ),
                    ),
            )
            .child(
                line(cx)
                    .child(copy_block(
                        if cfg!(windows) { "服务参数" } else { "核心参数" },
                        Some(if cfg!(windows) {
                            "安装服务时写入新路径。".into()
                        } else {
                            "保存核心程序路径与工作目录。".into()
                        }),
                        cx,
                    ))
                    .child(
                        ui::btn("save-service-paths")
                            .label("保存路径")
                            .disabled(!paths_dirty || busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_paths(window, cx)),
                            ),
                    ),
            )
            .when(cfg!(windows), |d| {
                let autostart = installed && self.service.service_autostart.unwrap_or(false);
                let toggle_busy = busy || self.service.service_autostart_busy;
                let autostart_desc = if !installed {
                    "安装 Windows 服务后可开启开机自启。"
                } else if self.service.service_autostart_busy {
                    "正在更新服务开机自启配置…"
                } else if autostart {
                    "已启用，开机网络就绪后由常驻守护服务自动启动核心。"
                } else {
                    "未启用，开机后守护服务保持待机，不会自动启动核心。"
                };
                let service_autostart_control = if !installed {
                    description_text("未安装", cx).into_any_element()
                } else if self.service.service_autostart_busy {
                    description_text("正在保存…", cx).into_any_element()
                } else if let Some(enabled) = self.service.service_autostart {
                    let entity = cx.entity();
                    ui::switch(
                        "service-autostart",
                        enabled,
                        move |next, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.set_service_autostart(next, window, cx)
                            });
                        },
                        cx,
                    )
                    .into_any_element()
                } else {
                    description_text("读取中…", cx).into_any_element()
                };
                d.child(setting(
                    "服务开机自启",
                    autostart_desc,
                    service_autostart_control,
                    cx,
                ))
                .child(setting(
                    "网络就绪后额外延迟",
                    "开机检测到默认网络路由后额外等待的时间，0 表示就绪即启动。",
                    ui::row()
                        .items_center()
                        .gap(px(8.))
                        .child(div().w(px(64.)).child(input(&self.service.delay, toggle_busy)))
                        .child(description_text("秒", cx))
                        .child(
                            ui::btn("apply-delay")
                                .label("应用")
                                .disabled(
                                    toggle_busy
                                        || text(&self.service.delay, cx).trim()
                                            == cfg.startup_delay_seconds.to_string(),
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.apply_delay(window, cx)),
                                ),
                        ),
                    cx,
                ))
            })
            .child(setting(
                "开机自启",
                if cfg!(target_os = "macos") {
                    "登录 macOS 后自动打开面板。"
                } else {
                    "登录 Windows 后自动打开面板。"
                },
                auto_launch,
                cx,
            ))
            .child(setting(
                "关闭窗口时留在托盘",
                "关闭窗口后可以通过托盘重新打开面板。",
                ui::switch(
                    "close-to-tray",
                    cfg.close_to_tray,
                    |value, _, cx| appcfg::update(cx, |cfg| cfg.close_to_tray = value),
                    cx,
                ),
                cx,
            ))
            .child(setting(
                "默认启动页",
                "下次启动面板时首先打开此页面。",
                super::select_input(&self.service.start_page, "默认启动页"),
                cx,
            ))
            .child(setting(
                "首次设置向导",
                "自动查找内核和本地配置文件。",
                ui::btn("open-setup-wizard")
                    .label("打开向导")
                    .disabled(busy)
                    .on_click(|_, window, cx| super::wizard::open(window, cx)),
                cx,
            ))
    }
}

fn is_executable(path: &Path) -> bool {
    if cfg!(windows) {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    } else {
        path.is_file()
    }
}

pub(super) fn open_folder(cx: &mut App, path: &Path) {
    let cmd = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let result = std::process::Command::new(cmd).arg(path).spawn();
    if let Err(error) = result {
        toast::error(cx, format!("打开目录失败：{error}"));
    }
}