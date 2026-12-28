//! Main window shell: full-window wallpaper / Mica backdrop, custom titlebar,
//! sidebar, cached page host and the global overlays (toasts, modals, palette).

use std::{collections::HashMap, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use gpui::{
    AnyView, App, AppContext, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, Render, RenderImage, SharedString,
    StatefulInteractiveElement, StyleRefinement, Styled, StyledImage, Subscription, Task, Window,
    WindowAppearance, WindowBackgroundAppearance, WindowControlArea, actions, div, img,
    prelude::FluentBuilder, px,
};

use crate::{
    overlay::Overlay,
    palette,
    pages,
    prefs::{self, Appearance},
    state::{
        appcfg, clash, configops,
        lifecycle::{self, CoreEvent},
        mode::{self, ModeStatus},
        nav::{self, Page},
        service::{self, Busy, CoreState},
        traffic,
    },
    theme::{self, Preset, Tokens, with_alpha},
    ui::{self, MONO, R_SM, tk},
    wallpaper::{self, Builtin},
};

pub const TITLEBAR_H: f32 = 44.;
pub const SIDEBAR_W: f32 = 200.;
/// Top-left corner of the page layer where it meets the titlebar and sidebar.
const R_CONTENT: f32 = 12.;
pub const CONTEXT: &str = "Shell";

actions!(
    shell,
    [GoPage1, GoPage2, GoPage3, GoPage4, GoPage5, GoPage6, GoPage7, OpenPalette, Dismiss, FocusSearch]
);

pub fn bind_keys(cx: &mut App) {
    use gpui::KeyBinding;
    macro_rules! mod_key {
        ($k:literal) => {
            if cfg!(target_os = "macos") { concat!("cmd-", $k) } else { concat!("ctrl-", $k) }
        };
    }
    cx.bind_keys([
        KeyBinding::new(mod_key!("1"), GoPage1, Some(CONTEXT)),
        KeyBinding::new(mod_key!("2"), GoPage2, Some(CONTEXT)),
        KeyBinding::new(mod_key!("3"), GoPage3, Some(CONTEXT)),
        KeyBinding::new(mod_key!("4"), GoPage4, Some(CONTEXT)),
        KeyBinding::new(mod_key!("5"), GoPage5, Some(CONTEXT)),
        KeyBinding::new(mod_key!("6"), GoPage6, Some(CONTEXT)),
        KeyBinding::new(mod_key!("7"), GoPage7, Some(CONTEXT)),
        KeyBinding::new(mod_key!("k"), OpenPalette, Some(CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some(CONTEXT)),
        // Pages with a search box handle this on their root element.
        KeyBinding::new(mod_key!("f"), FocusSearch, Some(CONTEXT)),
    ]);
}

// ---------------------------------------------------------------- appearance

/// Wallpaper or the system blur is visible behind the UI → surfaces turn translucent.
pub fn translucent(cx: &App) -> bool {
    let a = &prefs::prefs(cx).read(cx).appearance;
    a.wallpaper_on || mica_active(a)
}

fn mica_active(a: &Appearance) -> bool {
    a.mica && !a.wallpaper_on && crate::native::supports_mica()
}

/// Background alpha for a layer over the backdrop: `mica` when Mica shows through, `wall` over
/// a wallpaper, opaque otherwise. The system blur already dims, so it needs thinner layers.
pub fn layer_alpha(cx: &App, wall: f32, mica: f32) -> f32 {
    let a = &prefs::prefs(cx).read(cx).appearance;
    if mica_active(a) {
        mica
    } else if a.wallpaper_on {
        wall
    } else {
        1.
    }
}

/// `follow_system`: a dark preset turns light while the system is light and vice versa.
pub fn effective_preset(a: &Appearance, system_light: bool) -> Preset {
    if !a.follow_system {
        return a.preset;
    }
    match (system_light, a.preset.is_light()) {
        (true, false) => Preset::Light,
        (false, true) => Preset::Dark,
        _ => a.preset,
    }
}

fn system_light(window: &Window) -> bool {
    matches!(window.appearance(), WindowAppearance::Light | WindowAppearance::VibrantLight)
}

/// Rebuild tokens from preferences + system appearance and push them everywhere.
pub fn apply_appearance(window: &mut Window, cx: &mut App) {
    let a = prefs::prefs(cx).read(cx).appearance.clone();
    let preset = effective_preset(&a, system_light(window));
    let t = Tokens::build(preset, a.accent);
    let mica = mica_active(&a);
    cx.set_global(t);
    theme::apply_component_theme(&t, mica, cx);
    window.set_background_appearance(if mica {
        WindowBackgroundAppearance::MicaBackdrop
    } else {
        WindowBackgroundAppearance::Opaque
    });
    crate::native::apply_backdrop(window, mica, !preset.is_light());
    cx.refresh_windows();
}

#[derive(Clone, Debug, PartialEq)]
struct WallKey {
    builtin: Builtin,
    custom: Option<PathBuf>,
    blur: u32,
}

impl WallKey {
    fn from(a: &Appearance) -> Option<Self> {
        a.wallpaper_on.then(|| WallKey {
            builtin: a.wallpaper,
            custom: if a.wallpaper_custom { a.wallpaper_path.clone() } else { None },
            blur: a.wallpaper_blur.min(40),
        })
    }

    fn render(&self) -> Result<Arc<RenderImage>, String> {
        match &self.custom {
            Some(p) => wallpaper::load_custom(p).map(|i| wallpaper::finish(i, self.blur)),
            None => Ok(wallpaper::render_builtin(self.builtin, self.blur)),
        }
    }
}

// ---------------------------------------------------------------- shell

struct ShellFocus(FocusHandle);
impl gpui::Global for ShellFocus {}

/// Return keyboard focus to the shell (after closing the palette or a dialog)
/// so the global shortcuts keep working.
pub fn refocus(window: &mut Window, cx: &mut App) {
    if let Some(f) = cx.try_global::<ShellFocus>().map(|f| f.0.clone()) {
        window.focus(&f, cx);
    }
}

type SearchFocus = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Default)]
struct SearchTargets(HashMap<Page, SearchFocus>);
impl gpui::Global for SearchTargets {}

/// Register what Ctrl+F does on `page` (usually: focus and select its search input).
///
/// The shell root owns the `Shell` key context and usually holds focus, so a page's own
/// `.on_action(FocusSearch)` only fires while focus is already inside that page. The shell
/// handles [`FocusSearch`] and forwards it here for the page on screen.
pub fn register_search(cx: &mut App, page: Page, focus: impl Fn(&mut Window, &mut App) + 'static) {
    cx.default_global::<SearchTargets>().0.insert(page, Rc::new(focus));
}

fn focus_search(window: &mut Window, cx: &mut App) -> bool {
    let page = nav::current(cx);
    let Some(f) = cx.try_global::<SearchTargets>().and_then(|t| t.0.get(&page).cloned()) else {
        return false;
    };
    f(window, cx);
    true
}

/// sing-box version reported by the Clash API while the core runs (shared by the sidebar
/// and the overview). The sidebar keeps it fresh.
struct CoreVersion(Entity<Option<String>>);
impl gpui::Global for CoreVersion {}

pub fn core_version(cx: &mut App) -> Entity<Option<String>> {
    if let Some(v) = cx.try_global::<CoreVersion>() {
        return v.0.clone();
    }
    let e = cx.new(|_| None);
    cx.set_global(CoreVersion(e.clone()));
    e
}

/// Update the cached running core version (e.g. from `confirm_api_ready` after start/restart).
pub fn set_core_version(version: String, cx: &mut App) {
    let store = core_version(cx);
    store.update(cx, |s, cx| {
        if s.as_deref() != Some(version.as_str()) {
            *s = Some(version);
            cx.notify();
        }
    });
}

/// "sing-box 1.14.3-88ab12c" → "1.14.3"; pre-release tags stay ("1.13.0-beta.4").
pub fn short_version(raw: &str) -> String {
    let v = raw.trim().trim_start_matches("sing-box").trim().trim_start_matches('v');
    let mut parts = v.split('-');
    let mut out = parts.next().unwrap_or_default().to_string();
    for p in parts {
        let lower = p.to_ascii_lowercase();
        if ["alpha", "beta", "rc"].iter().any(|tag| lower.starts_with(tag)) {
            out.push('-');
            out.push_str(p);
        } else {
            break;
        }
    }
    out
}

pub struct Shell {
    focus: FocusHandle,
    titlebar: Entity<TitleBar>,
    sidebar: Entity<Sidebar>,
    overlay: Entity<Overlay>,
    pages: HashMap<Page, AnyView>,
    appearance: Appearance,
    wall: Option<(WallKey, Arc<RenderImage>)>,
    wall_pending: Option<WallKey>,
    wall_task: Option<Task<()>>,
    wall_error_for: Option<WallKey>,
    drop_queue: Vec<Arc<RenderImage>>,
    /// Page currently on screen and, while its entrance plays, the task ending it.
    /// The entering page renders uncached so the fade/rise reaches its content.
    shown: Page,
    entering: Option<Task<()>>,
    /// Vertical offset the entering page slides in from: positive when moving down the sidebar.
    enter_dy: f32,
    _subs: Vec<Subscription>,
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let titlebar = cx.new(|cx| TitleBar::new(cx));
        let sidebar = cx.new(|cx| Sidebar::new(cx));
        let overlay = cx.new(|cx| Overlay::new(window, cx));
        let subs = vec![
            cx.observe(&nav::entity(cx), |this: &mut Shell, _, cx| {
                let page = nav::current(cx);
                if page != this.shown {
                    let index = |p: Page| Page::ALL.iter().position(|x| *x == p).unwrap_or(0);
                    this.enter_dy = crate::motion::list_dir(index(this.shown), index(page), 18.);
                    this.shown = page;
                    this.entering = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(crate::motion::PAGE_MS + 40))
                            .await;
                        let _ = this.update(cx, |s, cx| {
                            s.entering = None;
                            cx.notify();
                        });
                    }));
                }
                cx.notify();
            }),
            cx.observe_in(&prefs::prefs(cx), window, |this, _, window, cx| {
                let appearance = prefs::prefs(cx).read(cx).appearance.clone();
                if this.appearance == appearance { return; }
                this.appearance = appearance;
                apply_appearance(window, cx);
                this.sync_wallpaper(cx);
                cx.notify();
            }),
            cx.observe_window_activation(window, |_, window, cx| crate::native::sync_visibility(window, cx)),
            cx.observe_window_bounds(window, |_, window, cx| crate::native::sync_visibility(window, cx)),
            cx.observe_window_appearance(window, |_, window, cx| {
                if prefs::prefs(cx).read(cx).appearance.follow_system {
                    apply_appearance(window, cx);
                }
            }),
        ];
        window.focus(&focus, cx);
        cx.set_global(ShellFocus(focus.clone()));
        let mut s = Shell {
            focus,
            titlebar,
            sidebar,
            overlay,
            pages: HashMap::new(),
            appearance: prefs::prefs(cx).read(cx).appearance.clone(),
            wall: None,
            wall_pending: None,
            wall_task: None,
            wall_error_for: None,
            drop_queue: vec![],
            shown: nav::current(cx),
            entering: None,
            enter_dy: 0.,
            _subs: subs,
        };
        s.page_view(Page::Proxies, window, cx);
        s.sync_wallpaper(cx);
        s
    }

    fn sync_wallpaper(&mut self, cx: &mut Context<Self>) {
        let key = WallKey::from(&prefs::prefs(cx).read(cx).appearance);
        let Some(key) = key else {
            if let Some((_, old)) = self.wall.take() {
                self.drop_queue.push(old);
            }
            self.wall_pending = None;
            self.wall_error_for = None;
            self.wall_task = None;
            return;
        };
        if self.wall.as_ref().is_some_and(|w| w.0 == key) {
            self.wall_pending = None;
            self.wall_task = None;
            return;
        }
        if self.wall_pending.as_ref() == Some(&key) {
            return;
        }
        if self.wall_error_for.as_ref() == Some(&key) {
            return;
        }
        self.wall_pending = Some(key.clone());
        self.wall_task = Some(cx.spawn(async move |this, cx| {
            let k = key.clone();
            let r = cx.background_executor().spawn(async move { k.render() }).await;
            let _ = this.update(cx, |s, cx| {
                if s.wall_pending.as_ref() != Some(&key) {
                    return;
                }
                s.wall_pending = None;
                match r {
                    Ok(img) => {
                        s.wall_error_for = None;
                        if let Some((_, old)) = s.wall.replace((key, img)) {
                            s.drop_queue.push(old);
                        }
                    }
                    Err(e) => {
                        s.wall_error_for = Some(key);
                        cx.defer(move |cx| crate::state::toast::error(cx, format!("壁纸加载失败：{e}")));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn page_view(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) -> AnyView {
        if let Some(v) = self.pages.get(&page) {
            return v.clone();
        }
        let v = pages::create(page, window, cx);
        self.pages.insert(page, v.clone());
        v
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for old in self.drop_queue.drain(..) {
            let _ = window.drop_image(old);
        }
        let t = tk(cx);
        let a = prefs::prefs(cx).read(cx).appearance.clone();
        let page = nav::current(cx);
        let view = self.page_view(page, window, cx);
        let root_bg = if mica_active(&a) {
            // The tint slider tops out at 60% so Mica always shows through.
            with_alpha(t.bg, a.mica_tint.min(100) as f32 * 0.006)
        } else {
            // The frame colour, so the page layer's rounded corner reads against it.
            t.panel
        };
        // Pages sit on their own layer, inset from the titlebar and sidebar frame by a rounded
        // corner. With the system glass only that frame is see-through.
        let content_bg = if a.wallpaper_on && !mica_active(&a) { with_alpha(t.bg, 0.18) } else { t.bg };
        let wall = if a.wallpaper_on { self.wall.as_ref().map(|w| w.1.clone()) } else { None };
        let mask = a.wallpaper_mask.min(100) as f32 / 100.;

        div()
            .id("shell")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &GoPage1, _, cx| nav::go(cx, Page::ALL[0])))
            .on_action(cx.listener(|_, _: &GoPage2, _, cx| nav::go(cx, Page::ALL[1])))
            .on_action(cx.listener(|_, _: &GoPage3, _, cx| nav::go(cx, Page::ALL[2])))
            .on_action(cx.listener(|_, _: &GoPage4, _, cx| nav::go(cx, Page::ALL[3])))
            .on_action(cx.listener(|_, _: &GoPage5, _, cx| nav::go(cx, Page::ALL[4])))
            .on_action(cx.listener(|_, _: &GoPage6, _, cx| nav::go(cx, Page::ALL[5])))
            .on_action(cx.listener(|_, _: &GoPage7, _, cx| nav::go(cx, Page::ALL[6])))
            .on_action(cx.listener(|_, _: &OpenPalette, window, cx| palette::toggle(window, cx)))
            .on_action(cx.listener(|_, _: &FocusSearch, window, cx| {
                if palette::is_open(cx) || crate::state::modal::is_open(cx) || !focus_search(window, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|_, _: &Dismiss, window, cx| {
                if palette::is_open(cx) {
                    palette::close(window, cx);
                } else if !crate::state::modal::dismiss_top(window, cx) {
                    cx.propagate();
                }
            }))
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(root_bg)
            .text_color(t.text)
            .text_size(px(14.))
            // Backdrop: the wallpaper spans the whole window, titlebar and sidebar included.
            .when_some(wall, |d, image| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .child(img(image).size_full().object_fit(ObjectFit::Cover)),
                )
                .child(div().absolute().inset_0().bg(with_alpha(t.bg, mask)))
            })
            .child(
                ui::col()
                    .absolute()
                    .inset_0()
                    // One frame layer under titlebar, sidebar and the page layer's rounded corner,
                    // so the corner never shows a different shade than the frame around it.
                    .bg(with_alpha(t.panel, layer_alpha(cx, 0.3, 0.)))
                    .child(
                        self.titlebar
                            .clone()
                            .cached(StyleRefinement::default().w_full().h(px(TITLEBAR_H)).flex_none()),
                    )
                    .child(
                        ui::row()
                            .items_start()
                            .flex_1()
                            .min_h_0()
                            .child(
                                self.sidebar
                                    .clone()
                                    .cached(StyleRefinement::default().w(px(SIDEBAR_W)).h_full().flex_none()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .overflow_hidden()
                                    .bg(content_bg)
                                    .rounded_tl(px(R_CONTENT))
                                    .border_t_1()
                                    .border_l_1()
                                    .border_color(with_alpha(t.line, 0.7))
                                    .child(crate::motion::page_enter(
                                        div().size_full().map(|d| {
                                            if self.entering.is_some() {
                                                d.child(view)
                                            } else {
                                                d.child(view.cached(StyleRefinement::default().size_full()))
                                            }
                                        }),
                                        ("page-enter", page as usize),
                                        self.enter_dy,
                                    )),
                            ),
                    ),
            )
            .child(self.overlay.clone())
    }
}

// ---------------------------------------------------------------- titlebar

pub struct TitleBar {
    _subs: Vec<Subscription>,
}

impl TitleBar {
    fn new(cx: &mut Context<Self>) -> Self {
        let subs = vec![
            cx.observe(&service::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&mode::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&traffic::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&appcfg::entity(cx), |_, _, cx| cx.notify()),
        ];
        TitleBar { _subs: subs }
    }

    fn status_pill(&self, narrow: bool, cx: &App) -> impl IntoElement {
        let t = tk(cx);
        let svc = service::entity(cx).read(cx);
        let state = svc.settled;
        let (color, text): (gpui::Hsla, SharedString) = match (svc.busy, state) {
            (Some(Busy::Starting), _) => (t.warn, "启动中…".into()),
            (Some(Busy::Stopping), _) => (t.warn, "停止中…".into()),
            (Some(Busy::Restarting), _) => (t.warn, "重启中…".into()),
            (None, CoreState::Running) => (t.ok, "运行中".into()),
            (None, CoreState::Starting | CoreState::Stopping) => (t.warn, state.text().into()),
            (None, CoreState::Unknown) if !svc.ready => (t.faint, "检测中".into()),
            (None, s) => (if s == CoreState::NotInstalled { t.err } else { t.faint }, s.text().into()),
        };
        let uptime = (!narrow && state == CoreState::Running && svc.busy.is_none())
            .then(|| svc.status.uptime_seconds)
            .flatten();
        let cancel = svc.can_cancel_start();
        let tip: SharedString = if cancel {
            svc.status.startup_progress.clone().unwrap_or_else(|| "点击取消启动".into()).into()
        } else if state == CoreState::Running {
            "点击停止核心".into()
        } else if state == CoreState::NotInstalled {
            "前往内核设置".into()
        } else {
            "点击启动核心".into()
        };
        div()
            .id("tb-status")
            .occlude()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.))
            .h(px(28.))
            .px(px(11.))
            .rounded_full()
            .bg(with_alpha(t.raised, layer_alpha(cx, 0.6, 0.4)))
            .border_1()
            .border_color(t.line)
            .cursor_pointer()
            .hover(|s| s.bg(t.hover))
            .text_size(px(12.))
            .child(ui::dot(color, 7.))
            .child(div().text_color(t.text).child(if cancel { "启动中 · 取消".into() } else { text }))
            .when_some(uptime, |d, u| {
                d.child(div().font_family(MONO).text_color(t.faint).child(ui::fmt_clock(u)))
            })
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
            .on_click(move |_, _, cx| {
                if cancel {
                    service::cancel_start(cx);
                } else {
                    service::toggle_with_toast(cx);
                }
            })
    }


    /// `compact`: narrow window, keep only the icon and shortcut.
    fn search_box(&self, compact: bool, cx: &App) -> impl IntoElement {
        let t = tk(cx);
        div()
            .id("tb-search")
            .occlude()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .w_full()
            .max_w(px(360.))
            .h(px(28.))
            .px(px(10.))
            .rounded(px(10.))
            .bg(with_alpha(t.bg, layer_alpha(cx, 0.6, 0.4)))
            .border_1()
            .border_color(t.line2)
            .cursor_pointer()
            .hover(|s| s.border_color(t.faint))
            .child(ui::icon("search", 14., t.faint))
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(t.faint)
                    .child(if compact { "搜索" } else { "搜索页面、操作或节点" }),
            )
            .child(ui::kbd(if cfg!(target_os = "macos") { "⌘ K" } else { "Ctrl K" }, cx))
            .on_click(|_, window, cx| palette::open(window, cx))
    }

    fn speeds(&self, cx: &App) -> impl IntoElement {
        let t = tk(cx);
        let tr = traffic::entity(cx).read(cx);
        let fmt = |v: Option<f64>| v.map(ui::fmt_speed).unwrap_or_else(|| "—".into());
        ui::row()
            .flex_none()
            .gap(px(14.))
            .font_family(MONO)
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .child(
                ui::row()
                    .gap(px(4.))
                    .child(ui::icon("arrow-down", 12., t.down))
                    .child(div().min_w(px(72.)).whitespace_nowrap().text_color(t.text).child(fmt(tr.down))),
            )
            .child(
                ui::row()
                    .gap(px(4.))
                    .child(ui::icon("arrow-up", 12., t.up))
                    .child(div().min_w(px(72.)).whitespace_nowrap().text_color(t.text).child(fmt(tr.up))),
            )
    }

    /// Prototype: "● 本机 :9090 ⌄" — status dot, endpoint name, port.
    fn endpoint(&self, compact: bool, cx: &App) -> impl IntoElement {
        let t = tk(cx);
        let (name, host) = appcfg::with(cx, |c| {
            let a = c.active_api();
            (a.name.clone(), clash::host_for_display(&a.url))
        });
        let port = host
            .rsplit_once(':')
            .map(|(_, p)| p.trim_end_matches('/'))
            .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .map(|p| format!(":{p}"));
        let live = traffic::entity(cx).read(cx).state == traffic::SocketState::Open;
        let label: SharedString = match (name.trim().is_empty(), port) {
            (false, Some(p)) => format!("{} {p}", name.trim()).into(),
            (false, None) => name.trim().to_string().into(),
            (true, _) => host.clone().into(),
        };
        let tip: SharedString = format!("Clash API：{name}（{host}，点击管理）").into();
        div()
            .id("tb-endpoint")
            .occlude()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .px(px(8.))
            .rounded(px(10.))
            .text_size(px(12.))
            .text_color(t.muted)
            .cursor_pointer()
            .hover(|s| s.bg(t.hover).text_color(t.text))
            .child(ui::dot(if live { t.ok } else { t.faint }, 6.))
            .when(!compact, |d| {
                d.child(div().max_w(px(160.)).truncate().whitespace_nowrap().child(label))
            })
            .child(ui::icon("chevron-down", 12., t.faint))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
            .on_click(|_, _, cx| nav::go_anchor(cx, Page::Settings, Some("clash-api")))
    }
}

/// Clash mode segmented control (规则 / 全局 / 直连), shared by the titlebar and the overview.
/// Dimmed and inert until the mode is loaded or while a switch is in flight.
pub fn mode_switch(id: &'static str, compact: bool, cx: &App) -> impl IntoElement + use<> {
    let m = mode::entity(cx).read(cx);
    let ready = m.status == ModeStatus::Ready && !m.switching;
    let opts: Vec<String> = if m.options.is_empty() {
        vec!["rule".into(), "global".into(), "direct".into()]
    } else {
        m.options.clone()
    };
    let options = opts.into_iter().map(|o| (o.clone(), mode::label(&o))).collect();
    let selected = m.mode.clone();
    div()
        .id(id)
        .occlude()
        .flex_none()
        .when(!ready, |d| d.opacity(0.55))
        .child(ui::segmented(
            SharedString::from(format!("{id}-pills")),
            options,
            &selected,
            move |v: String, _, cx| {
                if ready {
                    mode::entity(cx).update(cx, |m, cx| m.change(v, cx));
                }
            },
            compact,
            cx,
        ))
}

fn window_button(
    id: &'static str,
    icon: &'static str,
    area: WindowControlArea,
    danger: bool,
    cx: &App,
) -> impl IntoElement {
    let t = tk(cx);
    let hover_bg = if danger { gpui::rgb(0xE81123).into() } else { t.hover };
    div()
        .id(id)
        .occlude()
        .window_control_area(area)
        .flex()
        .items_center()
        .justify_center()
        .w(px(46.))
        .h_full()
        .text_color(t.muted)
        .hover(move |s| s.bg(hover_bg).text_color(if danger { gpui::white() } else { t.text }))
        .child(ui::icon(icon, 12., t.muted))
}

impl Render for TitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tk(cx);
        let maximized = window.is_maximized();
        let width = window.viewport_size().width;
        let compact = width < px(1140.);
        let narrow = width < px(960.);
        div()
            .id("titlebar")
            .window_control_area(WindowControlArea::Drag)
            .flex()
            .flex_row()
            .items_center()
            .size_full()
            .pl(px(if cfg!(target_os = "macos") { 76. } else { 14. }))
            .when(cfg!(target_os = "macos"), |d| d.pr(px(14.)))
            .gap(px(if narrow { 5. } else { 14. }))
            .child(
                ui::row()
                    .gap(px(9.))
                    .flex_none()
                    .child(ui::icon("layers", 18., t.accent))
                    .when(!narrow, |d| d.child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Singboard"))),
            )
            .child(self.status_pill(narrow, cx))
            .child(mode_switch("tb-mode", true, cx))
            .child(div().flex_1().min_w(px(90.)).flex().justify_center().child(self.search_box(compact, cx)))
            .child(self.speeds(cx))
            .child(self.endpoint(compact, cx))
            .when(!cfg!(target_os = "macos"), |d| {
                d.child(
                    ui::row()
                        .h_full()
                        .flex_none()
                        .child(window_button("wc-min", "minus", WindowControlArea::Min, false, cx))
                        .child(window_button(
                            "wc-max",
                            if maximized { "copy" } else { "square" },
                            WindowControlArea::Max,
                            false,
                            cx,
                        ))
                        .child(window_button("wc-close", "x", WindowControlArea::Close, true, cx)),
                )
            })
    }
}

// ---------------------------------------------------------------- sidebar

pub struct Sidebar {
    version: Entity<Option<String>>,
    version_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

const NAV_ITEM_H: f32 = 36.;
const NAV_GAP: f32 = 2.;

impl Sidebar {
    fn new(cx: &mut Context<Self>) -> Self {
        let version = core_version(cx);
        let subs = vec![
            pages::settings::observe_panel_updates(cx),
            cx.observe(&nav::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&appcfg::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&service::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&configops::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&version, |_, _, cx| cx.notify()),
            cx.subscribe(&lifecycle::entity(cx), |this, _, ev: &CoreEvent, cx| match ev {
                CoreEvent::Up { .. } | CoreEvent::Restarted => this.fetch_version(cx),
                CoreEvent::EndpointChanged { .. } => {
                    this.version.update(cx, |v, cx| {
                        *v = None;
                        cx.notify();
                    });
                    if lifecycle::core_running(cx) {
                        this.fetch_version(cx);
                    } else {
                        this.version_task = None;
                    }
                }
                CoreEvent::Down { .. } => {
                    this.version_task = None;
                    this.version.update(cx, |v, cx| {
                        *v = None;
                        cx.notify();
                    });
                }
                CoreEvent::Visibility(true) => {
                    if lifecycle::core_running(cx) && this.version.read(cx).is_none() {
                        this.fetch_version(cx);
                    }
                }
                CoreEvent::Visibility(false) => {}
            }),
        ];
        let mut s = Sidebar { version, version_task: None, _subs: subs };
        if lifecycle::core_running(cx) {
            s.fetch_version(cx);
        }
        s
    }

    /// The sidebar owns the version fetch; the overview reads the shared store.
    /// Retries briefly after a start or restart because Clash API can take a moment to bind.
    fn fetch_version(&mut self, cx: &mut Context<Self>) {
        let ep = clash::Endpoint::current(cx);
        let store = self.version.clone();
        self.version_task = Some(cx.spawn(async move |_, cx| {
            const DELAYS_MS: &[u64] = &[0, 400, 600, 800, 1000, 1000, 1500, 1500, 2000, 2000];
            for &delay_ms in DELAYS_MS {
                if delay_ms > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(delay_ms))
                        .await;
                }
                let still_running = cx.update(|cx| lifecycle::core_running(cx));
                if !still_running {
                    return;
                }
                if let Ok(v) = clash::version(ep.clone()).await {
                    let _ = store.update(cx, |s, cx| {
                        *s = Some(v);
                        cx.notify();
                    });
                    return;
                }
            }
        }));
    }

    fn nav_item(&self, page: Page, index: usize, selected: bool, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tk(cx);
        let rest = with_alpha(t.hover, 0.);
        let hot = with_alpha(t.hover, 0.55);
        let badge = page == Page::Settings && pages::settings::panel_update_available(cx);
        let item = div()
            .id(("nav", index))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .h(px(NAV_ITEM_H))
            .px(px(10.))
            .rounded(px(R_SM))
            .cursor_pointer()
            .text_size(px(14.))
            .text_color(if selected { t.text } else { t.muted })
            .when(selected, |d| d.font_weight(FontWeight::MEDIUM))
            .when(!selected, |d| d.hover(|s| s.text_color(t.text)))
            .child(ui::icon(page.icon(), 16., if selected { t.accent } else { t.faint }))
            .child(div().flex_1().child(page.label()))
            .when(badge, |d| d.child(ui::tag("有更新", t.accent, cx)))
            .on_click(move |_, _, cx| nav::go(cx, page));
        // The selection fill is the sliding indicator; hover only tints the other items.
        crate::motion::hover(item, ("nav-hover", index), window, cx, move |d, ph| {
            if selected { d } else { d.bg(crate::motion::mix(ph, rest, hot)) }
        })
    }

    /// Selection fill that glides between nav items on a spring.
    fn indicator(&self, index: usize, cx: &App) -> impl IntoElement {
        let t = tk(cx);
        let fill = with_alpha(t.hover, if translucent(cx) { 0.85 } else { 1. });
        crate::motion::slide(
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(px(NAV_ITEM_H))
                .rounded(px(R_SM))
                .bg(fill),
            "nav-indicator",
            index as f32 * (NAV_ITEM_H + NAV_GAP),
            |d, y| d.top(px(y)),
        )
    }

    /// Current profile as one compact row: icon, name over status, chevron to the config page.
    fn profile_card(&self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tk(cx);
        let status = profile_status(cx);
        let rest = with_alpha(t.panel, layer_alpha(cx, 0.72, 0.35));
        let hot = with_alpha(t.hover, layer_alpha(cx, 0.72, 0.55));
        let (icon_fg, icon_bg) = if status.failed {
            (t.err, with_alpha(t.err, 0.12))
        } else {
            (t.accent, with_alpha(t.accent, 0.12))
        };
        let card = ui::row()
            .id("sb-profile")
            .gap(px(10.))
            .mx(px(2.))
            .pl(px(8.))
            .pr(px(6.))
            .py(px(8.))
            .rounded(px(14.))
            .border_1()
            .border_color(t.line)
            .cursor_pointer()
            .child(
                div()
                    .flex_none()
                    .size(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(9.))
                    .bg(icon_bg)
                    .child(ui::icon("file-code", 15., icon_fg)),
            )
            .child(
                ui::col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(17.))
                            .text_color(t.text)
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(status.name),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(if status.failed { t.err } else { t.faint })
                            .truncate()
                            .child(status.detail),
                    ),
            )
            .child(div().flex_none().child(ui::icon("chevron-right", 14., t.faint)))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("当前配置 · 点击管理配置").build(window, cx))
            .on_click(|_, _, cx| nav::go(cx, Page::Config));
        crate::motion::hover(card, "sb-profile-hover", window, cx, move |d, ph| {
            d.bg(crate::motion::mix(ph, rest, hot))
        })
    }

    /// Compact two-line core status footer so prerelease versions (e.g. `1.15.0-alpha.17`)
    /// never crowd or overflow the mode badge past the sidebar edge; full version is in the tooltip.
    fn core_line(&self, cx: &App) -> impl IntoElement {
        let t = tk(cx);
        let svc = service::entity(cx).read(cx);
        let running = svc.running();
        let full = self.version.read(cx).clone().filter(|_| running);
        let short: SharedString = match &full {
            Some(v) => short_version(v).into(),
            None if running => "…".into(),
            None if matches!(svc.settled, CoreState::Starting | CoreState::Stopping) => svc.settled.text().into(),
            None => "未运行".into(),
        };
        let tip: SharedString = if cfg!(target_os = "macos") {
            match &full {
                Some(v) => format!("sing-box {} · 由 singboard 子进程托管", v.trim_start_matches("sing-box").trim()).into(),
                None => "sing-box 由 singboard 子进程托管".into(),
            }
        } else {
            match &full {
                Some(v) => format!("sing-box {} · 由 singboard 服务托管", v.trim_start_matches("sing-box").trim()).into(),
                None => "sing-box 由 singboard 服务托管".into(),
            }
        };
        ui::col()
            .id("sb-core")
            .min_w_0()
            .overflow_hidden()
            .gap(px(2.))
            .mx(px(2.))
            .px(px(6.))
            .py(px(2.))
            .child(
                ui::row()
                    .w_full()
                    .min_w_0()
                    .gap(px(5.))
                    .h(px(20.))
                    .text_size(px(11.))
                    .whitespace_nowrap()
                    .child(ui::dot(if full.is_some() { t.ok } else { t.faint }, 6.))
                    .child(div().flex_1().min_w_0().truncate().text_color(t.muted).child("sing-box"))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .h(px(18.))
                            .px(px(6.))
                            .rounded_full()
                            .bg(with_alpha(t.accent, 0.10))
                            .text_color(t.accent)
                            .text_size(px(10.))
                            .child(if cfg!(target_os = "macos") { "子进程" } else { "服务模式" }),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(11.))
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .font_family(MONO)
                    .text_color(t.faint)
                    .truncate()
                    .child(short),
            )
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
    }
}

/// Active profile name plus its update state, phrased like the Vue overview.
pub struct ProfileStatus {
    pub name: SharedString,
    pub detail: SharedString,
    pub failed: bool,
}

pub fn profile_status(cx: &App) -> ProfileStatus {
    let ops = configops::entity(cx).read(cx);
    appcfg::with(cx, |c| match c.active_profile() {
        None => ProfileStatus { name: "未选择配置".into(), detail: "前往配置页选择".into(), failed: false },
        Some(p) => {
            let remote = p.kind == appcfg::ProfileType::Remote;
            let updating = matches!(
                ops.running.get(&p.id),
                Some(configops::OpKind::Update | configops::OpKind::AutoUpdate)
            );
            let failed = remote && !updating && p.last_fetch_error.as_deref().is_some_and(|e| !e.is_empty());
            let detail: SharedString = if updating {
                "正在更新订阅…".into()
            } else if failed {
                "上次更新失败".into()
            } else if remote {
                match &p.last_updated {
                    Some(u) => format!("订阅 · 更新于 {}", ui::fmt_ago(u)).into(),
                    None => "订阅 · 尚未更新".into(),
                }
            } else {
                "本地配置".into()
            };
            ProfileStatus { name: p.name.clone().into(), detail, failed }
        }
    })
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = nav::current(cx);
        let selected = Page::ALL.iter().position(|p| *p == current).unwrap_or(0);
        let items: Vec<_> = Page::ALL
            .iter()
            .enumerate()
            .map(|(i, p)| self.nav_item(*p, i, i == selected, window, cx).into_any_element())
            .collect();
        ui::col()
            .size_full()
            .overflow_hidden()
            .px(px(8.))
            .pt(px(10.))
            .pb(px(10.))
            .child(
                ui::col()
                    .relative()
                    .gap(px(NAV_GAP))
                    .child(self.indicator(selected, cx))
                    .children(items),
            )
            .child(div().flex_1())
            .child(self.profile_card(window, cx))
            .child(div().h(px(6.)))
            .child(self.core_line(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::short_version;

    #[test]
    fn short_version_drops_build_suffix() {
        assert_eq!(short_version("sing-box 1.14.3-88ab12c"), "1.14.3");
        assert_eq!(short_version("v1.12.0"), "1.12.0");
        assert_eq!(short_version("1.13.0-beta.4-abc"), "1.13.0-beta.4");
        assert_eq!(short_version("1.11.0-rc.1"), "1.11.0-rc.1");
    }
}
