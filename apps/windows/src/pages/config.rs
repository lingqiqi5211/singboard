//! Profile management and the source-preserving JSONC configuration editor.

mod form;
mod jsonc;
mod ops;
mod view;

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, Focusable, Global, Subscription, WeakEntity, Window,
};
use gpui_kit::component::input::{EditorState, InputEvent, Position, Redo, TabSize, Undo};

use crate::{
    backend,
    state::{
        appcfg::{self, ConfigProfile},
        configops::{self, OpKind},
        modal::{self, ConfirmOpts},
        service, toast,
    },
};

pub use ops::start_auto_updates;

/// UI pref: whether the profile list beside the editor is expanded.
const PROFILES_OPEN_KEY: &str = "config-profiles-open";

struct OpenPage(WeakEntity<ConfigPage>);
impl Global for OpenPage {}

pub fn create(window: &mut Window, cx: &mut App) -> AnyView {
    let page = cx.new(|cx| ConfigPage::new(window, cx));
    cx.set_global(OpenPage(page.downgrade()));
    page.into()
}

/// Gate route changes and window close. Run the continuation when a dirty draft is discarded.
pub fn allow_leave(cx: &mut App, on_discard: impl FnOnce(&mut App) + 'static) -> bool {
    let Some(page) = cx
        .try_global::<OpenPage>()
        .and_then(|page| page.0.upgrade())
    else {
        return true;
    };
    let state = page.read(cx);
    if !state.dirty() {
        return true;
    }
    if state.saving || state.confirming {
        return false;
    }
    let confirm = page.update(cx, |state, cx| state.discard_confirmation(cx));
    cx.spawn(async move |cx| {
        let discard = confirm.await;
        let _ = cx.update(|cx| {
            page.update(cx, |state, cx| {
                state.confirming = false;
                if discard {
                    state.discard_on_render = true;
                    state.set_editing(false, cx);
                }
                cx.notify();
            });
            if discard {
                on_discard(cx);
            }
        });
    })
    .detach();
    false
}

struct Document {
    path: String,
    saved: String,
    full: String,
    module: Option<String>,
    baseline: String,
    buffer: String,
    modules: Vec<String>,
}

impl Document {
    fn new(path: String, text: String) -> Self {
        Self {
            path,
            modules: jsonc::modules(&text).unwrap_or_default(),
            saved: text.clone(),
            full: text.clone(),
            module: None,
            baseline: text.clone(),
            buffer: text,
        }
    }

    fn text(&self) -> Result<String, String> {
        if self.baseline == self.buffer {
            return Ok(self.full.clone());
        }
        match &self.module {
            Some(name) => jsonc::merge(&self.full, name, &self.buffer),
            None => Ok(self.buffer.clone()),
        }
    }

    fn set_module(&mut self, module: Option<String>) -> Result<(), String> {
        let full = self.text()?;
        let buffer = match &module {
            Some(name) => jsonc::module_text(&full, name)?,
            None => full.clone(),
        };
        self.modules = jsonc::modules(&full).unwrap_or_default();
        self.full = full;
        self.module = module;
        self.baseline = buffer.clone();
        self.buffer = buffer;
        Ok(())
    }

    fn dirty(&self) -> bool {
        self.text().map_or(true, |text| text != self.saved)
    }
}

#[derive(Clone, PartialEq)]
struct Revision {
    source: String,
    fetch: Option<String>,
    edit: Option<String>,
}

impl From<&ConfigProfile> for Revision {
    fn from(profile: &ConfigProfile) -> Self {
        Self {
            source: profile.source.clone(),
            fetch: profile.last_updated.clone(),
            edit: profile.last_local_change_at.clone(),
        }
    }
}

#[derive(Clone)]
enum Validation {
    Unchecked,
    Checking,
    Passed,
    Failed(String),
}

struct ConfigPage {
    editor: Entity<EditorState>,
    selected: String,
    revision: Option<Revision>,
    doc: Option<Document>,
    known_path: Option<String>,
    validation: Validation,
    loading: bool,
    load_error: Option<String>,
    request: u64,
    saving: bool,
    confirming: bool,
    discard_on_render: bool,
    profile_menu: Option<String>,
    profiles_open: bool,
    profiles_scroll: crate::motion::SmoothScroll,
    _subs: Vec<Subscription>,
}

impl ConfigPage {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("jsonc")
                .line_number(true)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .soft_wrap(false)
        });
        let subs = vec![
            cx.subscribe(
                &editor,
                |page: &mut Self, editor, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change)
                        && let Some(doc) = &mut page.doc
                    {
                        doc.buffer = editor.read(cx).value().to_string();
                        if doc.module.is_none() {
                            if let Ok(modules) = jsonc::modules(&doc.buffer) {
                                doc.modules = modules;
                            }
                        }
                        page.validation = Validation::Unchecked;
                        page.set_editing(page.dirty(), cx);
                        cx.notify();
                    }
                },
            ),
            cx.observe(&editor, |_, _, cx| cx.notify()),
            cx.observe_in(&appcfg::entity(cx), window, |page, _, window, cx| {
                if !page.dirty() && !page.saving {
                    page.sync_profile(window, cx);
                }
                cx.notify();
            }),
            cx.observe(&configops::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&service::entity(cx), |_, _, cx| cx.notify()),
        ];
        let mut page = Self {
            editor,
            selected: String::new(),
            revision: None,
            doc: None,
            known_path: None,
            validation: Validation::Unchecked,
            loading: false,
            load_error: None,
            request: 0,
            saving: false,
            confirming: false,
            discard_on_render: false,
            profile_menu: None,
            profiles_scroll: crate::motion::SmoothScroll::new(),
            profiles_open: crate::prefs::prefs(cx)
                .read(cx)
                .ui_get(PROFILES_OPEN_KEY)
                .unwrap_or(true),
            _subs: subs,
        };
        page.sync_profile(window, cx);
        page
    }

    fn dirty(&self) -> bool {
        !self.discard_on_render && self.doc.as_ref().is_some_and(Document::dirty)
    }

    fn set_editing(&self, dirty: bool, cx: &mut App) {
        let id = if dirty { self.selected.as_str() } else { "" };
        configops::entity(cx).update(cx, |ops, cx| {
            if ops.editing_profile_id != id {
                ops.editing_profile_id = id.to_string();
                cx.notify();
            }
        });
    }

    fn discard_confirmation(&mut self, cx: &mut App) -> impl Future<Output = bool> + 'static + use<> {
        self.confirming = true;
        modal::confirm(
            cx,
            ConfirmOpts::new("舍弃未保存的修改？")
                .message("当前配置的修改尚未保存。")
                .confirm_label("舍弃修改")
                .danger(),
        )
    }

    fn with_discard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.saving || self.confirming {
            return;
        }
        if !self.dirty() {
            action(self, window, cx);
            return;
        }
        let confirm = self.discard_confirmation(cx);
        cx.notify();
        cx.spawn_in(window, async move |page, cx| {
            let yes = confirm.await;
            let _ = ops::in_window(&page, cx, |page, window, cx| {
                page.confirming = false;
                if yes {
                    page.discard_draft(window, cx);
                    action(page, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn discard_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.discard_on_render = false;
        self.set_editing(false, cx);
        if let Some(doc) = &mut self.doc {
            *doc = Document::new(doc.path.clone(), doc.saved.clone());
            self.editor.update(cx, |editor, cx| {
                editor.set_value(doc.buffer.clone(), window, cx)
            });
        }
        self.validation = Validation::Unchecked;
    }

    fn sync_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = appcfg::with(cx, |cfg| {
            cfg.profile(&self.selected)
                .or_else(|| cfg.active_profile())
                .or_else(|| cfg.config_profiles.first())
                .cloned()
        });
        match profile {
            Some(profile)
                if self.revision.as_ref() != Some(&Revision::from(&profile))
                    || self.selected != profile.id =>
            {
                self.open_profile(profile, window, cx);
            }
            None if !self.selected.is_empty() => {
                self.request += 1;
                self.selected.clear();
                self.revision = None;
                self.doc = None;
                self.load_error = None;
                self.known_path = None;
                self.loading = false;
            }
            _ => {}
        }
    }

    fn open_profile(
        &mut self,
        profile: ConfigProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.discard_on_render = false;
        self.set_editing(false, cx);
        self.selected.clone_from(&profile.id);
        self.revision = Some(Revision::from(&profile));
        self.doc = None;
        self.known_path = None;
        self.loading = true;
        self.load_error = None;
        self.validation = Validation::Unchecked;
        self.profile_menu = None;
        self.request += 1;
        let request = self.request;
        cx.notify();
        cx.spawn_in(window, async move |page, cx| {
            let result = async {
                let path = ops::path(&profile).await?;
                let backup = ops::has_backup(path.clone()).await;
                let text = backend::read_config(path.clone()).await;
                Ok::<_, String>((path, text, backup))
            }
            .await;
            let _ = ops::in_window(&page, cx, |page, window, cx| {
                if page.request != request {
                    return;
                }
                page.loading = false;
                match result {
                    Ok((path, text, backup)) => {
                        page.known_path = Some(path.clone());
                        ops::set_backup(cx, &profile.id, backup);
                        match text {
                            Ok(text) => {
                                if let Err(error) = jsonc::check(&text) {
                                    page.validation = Validation::Failed(error);
                                }
                                page.doc = Some(Document::new(path, text.clone()));
                                page.editor
                                    .update(cx, |editor, cx| editor.set_value(text, window, cx));
                            }
                            Err(error) => page.load_error = Some(error),
                        }
                    }
                    Err(error) => page.load_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if id != self.selected {
            self.with_discard(window, cx, move |page, window, cx| {
                if let Some(profile) = appcfg::get(cx).profile(&id).cloned() {
                    page.open_profile(profile, window, cx);
                }
            });
        } else {
            self.profile_menu = None;
            cx.notify();
        }
    }

    fn select_module(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = &mut self.doc else { return };
        if doc.module == name || self.saving || self.confirming {
            return;
        }
        match doc.set_module(name) {
            Ok(()) => {
                self.editor.update(cx, |editor, cx| {
                    editor.set_value(doc.buffer.clone(), window, cx)
                });
                self.set_editing(self.dirty(), cx);
            }
            Err(error) => toast::error(cx, format!("请先修正当前模块或配置：{error}")),
        }
        cx.notify();
    }

    fn history(&self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let handle = editor.focus_handle(cx);
        handle.focus(window, cx);
        if redo {
            handle.dispatch_action(&Redo, window, cx);
        } else {
            handle.dispatch_action(&Undo, window, cx);
        }
    }

    fn format_buffer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(doc) = &self.doc {
            match jsonc::format(&doc.buffer) {
                Ok(text) if text != doc.buffer => self
                    .editor
                    .update(cx, |editor, cx| editor.replace_all(text, window, cx)),
                Ok(_) => {}
                Err(error) => toast::error(cx, format!("无法格式化：{error}")),
            }
        }
    }

    fn toggle_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else { return };
        let input = self.editor.read(cx);
        let selection = input.selected_range();
        let cursor = input.cursor_position();
        let text = &doc.buffer;
        let start = text[..selection.start]
            .rfind('\n')
            .map_or(0, |offset| offset + 1);
        let end = if selection.end > start && text.as_bytes().get(selection.end - 1) == Some(&b'\n')
        {
            selection.end - 1
        } else {
            text[selection.end..]
                .find('\n')
                .map_or(text.len(), |offset| selection.end + offset)
        };
        let lines = &text[start..end];
        let uncomment = lines
            .split('\n')
            .filter(|line| !line.trim().is_empty())
            .all(|line| line.trim_start().starts_with("//"))
            && !lines.trim().is_empty();
        let replacement = lines
            .split('\n')
            .map(|line| {
                if line.trim().is_empty() {
                    return line.to_string();
                }
                let trimmed = line.trim_start();
                let indent = &line[..line.len() - trimmed.len()];
                if uncomment {
                    let rest = trimmed
                        .strip_prefix("//")
                        .expect("all nonempty lines are comments");
                    format!("{indent}{}", rest.strip_prefix(' ').unwrap_or(rest))
                } else {
                    format!("{indent}// {trimmed}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let selection_empty = selection.is_empty();
        let replacement_end = start + replacement.len();
        let mut result = text.clone();
        result.replace_range(start..end, &replacement);
        self.editor.update(cx, |editor, cx| {
            editor.replace_all(result, window, cx);
            if selection_empty {
                let character = if uncomment {
                    cursor.character.saturating_sub(3)
                } else {
                    cursor.character + 3
                };
                editor.set_cursor_position(Position::new(cursor.line, character), window, cx);
            } else {
                editor.set_selected_range(start..replacement_end, cx);
                editor.focus(window, cx);
            }
        });
    }

    fn current_text(&mut self, cx: &mut Context<Self>) -> Option<(String, String, String)> {
        let doc = self.doc.as_ref()?;
        match doc
            .text()
            .and_then(|text| jsonc::check(&text).map(|()| text))
        {
            Ok(text) => Some((self.selected.clone(), doc.path.clone(), text)),
            Err(error) => {
                self.validation = Validation::Failed(error.clone());
                toast::error(cx, error);
                cx.notify();
                None
            }
        }
    }

    fn validate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, path, text)) = self.current_text(cx) else {
            return;
        };
        if !ops::begin(cx, &id, OpKind::Update) {
            return;
        }
        let cfg = appcfg::get(cx);
        self.validation = Validation::Checking;
        let request = self.request;
        cx.notify();
        cx.spawn_in(window, async move |page, cx| {
            let result = ops::validate(&cfg, &path, &text).await;
            let _ = ops::in_window(&page, cx, |page, _, cx| {
                ops::finish(cx, &id);
                if page.request == request {
                    page.report_validation(result, cx);
                }
            });
        })
        .detach();
    }

    fn report_validation(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        self.validation = match result {
            Ok(()) => {
                toast::info(cx, "配置校验通过");
                Validation::Passed
            }
            Err(error) => {
                toast::error(cx, error.clone());
                Validation::Failed(error)
            }
        };
        cx.notify();
    }

    fn save(&mut self, activate: bool, restart: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, path, text)) = self.current_text(cx) else {
            return;
        };
        if !ops::begin(
            cx,
            &id,
            if activate {
                OpKind::Select
            } else {
                OpKind::Update
            },
        ) {
            return;
        }
        self.saving = true;
        self.profile_menu = None;
        let saved = self.doc.as_ref().expect("document snapshot").saved.clone();
        let cfg = appcfg::get(cx);
        let applying = activate || cfg.active_config_profile_id == id;
        cx.notify();
        cx.spawn_in(window, async move |page, cx| {
            let validation = if applying {
                Some(ops::validate(&cfg, &path, &text).await)
            } else {
                None
            };
            let mut apply = applying;
            if let Some(Err(error)) = validation.as_ref() {
                apply = false;
                let save_source = if !activate && text != saved {
                    ops::in_window(&page, cx, |_, _, cx| {
                        modal::confirm(
                            cx,
                            ConfirmOpts::new("仅保存源文件？")
                                .message(error.clone())
                                .warning("运行配置会保留当前版本。")
                                .confirm_label("仅保存源文件")
                                .danger(),
                        )
                    })
                    .ok()
                } else {
                    None
                };
                let confirmed = match save_source {
                    Some(confirm) => confirm.await,
                    None => false,
                };
                if !confirmed {
                    let _ = ops::in_window(&page, cx, |page, _, cx| {
                        page.report_validation(Err(error.clone()), cx);
                        page.saving = false;
                        ops::finish(cx, &id);
                    });
                    return;
                }
            }
            let result = async {
                if backend::read_config(path.clone()).await? != saved {
                    return Err("源文件已在外部更改，请重新载入后再保存".into());
                }
                let changed = if text != saved {
                    ops::replace(path.clone(), text.clone()).await?
                } else {
                    false
                };
                let backup = ops::has_backup(path.clone()).await;
                let applied = if apply {
                    ops::apply(path).await
                } else {
                    Ok(false)
                };
                Ok::<_, String>((changed, backup, applied))
            }
            .await;
            let restart_task = ops::in_window(&page, cx, |page, _, cx| {
                let mut task = None;
                match result {
                    Ok((changed, backup, applied)) => {
                        if let Some(doc) = &mut page.doc {
                            doc.saved = text;
                        }
                        page.set_editing(false, cx);
                        if changed {
                            ops::record_source_change(cx, &id, backup, ops::SourceChange::Edit);
                        }
                        page.revision =
                            appcfg::with(cx, |cfg| cfg.profile(&id).map(Revision::from));
                        page.validation = match validation {
                            Some(Ok(())) => Validation::Passed,
                            Some(Err(error)) => Validation::Failed(error),
                            None => Validation::Unchecked,
                        };
                        match applied {
                            Ok(changed) => {
                                if activate {
                                    appcfg::update(cx, |cfg| cfg.set_active_profile(&id));
                                }
                                ops::record_application(cx, changed);
                                if restart {
                                    let status = service::entity(cx);
                                    if status.read(cx).busy.is_some() {
                                        toast::error(
                                            cx,
                                            "配置已应用，内核正在执行另一项操作，请稍后重启",
                                        );
                                    } else if status.read(cx).running() {
                                        task = Some(service::restart_core(cx));
                                    } else {
                                        task = Some(service::start_core(cx));
                                    }
                                } else {
                                    toast::info(
                                        cx,
                                        if activate {
                                            "已设为当前配置"
                                        } else if apply {
                                            "配置已保存"
                                        } else {
                                            "源文件已保存"
                                        },
                                    );
                                }
                            }
                            Err(error) => toast::error(cx, format!("同步运行配置失败：{error}")),
                        }
                    }
                    Err(error) => toast::error(cx, format!("保存失败：{error}")),
                }
                if task.is_none() {
                    page.saving = false;
                    ops::finish(cx, &id);
                }
                cx.notify();
                task
            })
            .ok()
            .flatten();
            if let Some(task) = restart_task {
                let result = task.await;
                let _ = ops::in_window(&page, cx, |page, _, cx| {
                    page.saving = false;
                    ops::finish(cx, &id);
                    match result {
                        Ok(()) => toast::info(cx, "配置已应用，内核已启动"),
                        Err(error) => {
                            toast::error(cx, format!("配置已应用，启动或重启内核失败：{error}"))
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.selected.clone();
        let Some(path) = self.known_path.clone() else {
            return;
        };
        if !ops::begin(cx, &id, OpKind::Restore) {
            return;
        }
        let mut confirm = ConfirmOpts::new("恢复上一版本？")
            .message("源文件将换成上一版本，当前磁盘版本会保留为备份。")
            .confirm_label("恢复");
        if self.dirty() {
            confirm = confirm.warning("恢复成功后会舍弃未保存的修改。");
        }
        self.saving = true;
        let confirm = modal::confirm(cx, confirm);
        let cfg = appcfg::get(cx);
        cx.notify();
        cx.spawn_in(window, async move |page, cx| {
            let result = if confirm.await {
                Some(
                    async {
                        ops::restore(path.clone()).await?;
                        let backup = ops::has_backup(path.clone()).await;
                        let running = if cfg.active_config_profile_id == id {
                            async {
                                let text = backend::read_config(path.clone()).await?;
                                ops::validate(&cfg, &path, &text).await?;
                                ops::apply(path.clone()).await
                            }
                            .await
                        } else {
                            Ok(false)
                        };
                        Ok::<_, String>((backup, running))
                    }
                    .await,
                )
            } else {
                None
            };
            let _ = ops::in_window(&page, cx, |page, window, cx| {
                ops::finish(cx, &id);
                match result {
                    Some(Ok((backup, running))) => {
                        ops::record_source_change(cx, &id, backup, ops::SourceChange::Restore);
                        if let Some(profile) = appcfg::get(cx).profile(&id).cloned() {
                            page.open_profile(profile, window, cx);
                        }
                        match running {
                            Ok(changed) => {
                                ops::record_application(cx, changed);
                                toast::info(cx, "已恢复上一版本");
                            }
                            Err(error) => {
                                toast::error(cx, format!("源文件已恢复，同步运行配置失败：{error}"))
                            }
                        }
                    }
                    Some(Err(error)) => toast::error(cx, format!("恢复失败：{error}")),
                    None => {}
                }
                page.saving = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_profile(
        &mut self,
        profile: ConfigProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = profile.id.clone();
        if !ops::begin(cx, &id, OpKind::Delete) {
            return;
        }
        let message = if profile.kind == appcfg::ProfileType::Remote {
            "订阅及本地缓存和备份将被删除。"
        } else {
            "将从列表移除，配置文件仍保留在磁盘。"
        };
        let mut confirm = ConfirmOpts::new(format!("删除「{}」？", profile.name))
            .message(message)
            .confirm_label("删除")
            .danger();
        if self.selected == id && self.dirty() {
            confirm = confirm.warning("此配置未保存的修改也会被舍弃。");
        }
        self.saving = true;
        self.profile_menu = None;
        let confirm = modal::confirm(cx, confirm);
        cx.notify();
        cx.spawn_in(window, async move |page, cx| {
            let result = if confirm.await {
                Some(ops::delete_cache(&profile).await)
            } else {
                None
            };
            let _ = ops::in_window(&page, cx, |page, window, cx| {
                ops::finish(cx, &id);
                match result {
                    Some(Ok(())) => {
                        appcfg::update(cx, |cfg| cfg.remove_profile(&id));
                        ops::set_backup(cx, &id, false);
                        if page.selected == id {
                            page.discard_draft(window, cx);
                            page.sync_profile(window, cx);
                        }
                        toast::info(cx, "已从配置列表移除");
                    }
                    Some(Err(error)) => toast::error(cx, format!("删除失败：{error}")),
                    None => {}
                }
                page.saving = false;
                cx.notify();
            });
        })
        .detach();
    }
}
