//! Ctrl+K command palette: jump to pages, control the core, switch modes and
//! reach settings sections. Pages can contribute extra entries with [`register`].

use std::rc::Rc;

use gpui::{
    App, AppContext, Context, Entity, FontWeight, Global, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};

use crate::{
    state::{
        mode::{self, ModeStatus},
        nav::{self, Page},
        service,
    },
    theme::with_alpha,
    ui::{self, tk},
};

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct Item {
    pub group: &'static str,
    pub title: SharedString,
    pub icon: &'static str,
    pub hint: Option<SharedString>,
    /// Extra search terms (pinyin initials, English names...).
    pub keywords: SharedString,
    pub run: Run,
}

impl Item {
    pub fn new(
        group: &'static str,
        title: impl Into<SharedString>,
        icon: &'static str,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Item { group, title: title.into(), icon, hint: None, keywords: "".into(), run: Rc::new(run) }
    }
    pub fn hint(mut self, h: impl Into<SharedString>) -> Self {
        self.hint = Some(h.into());
        self
    }
    pub fn keywords(mut self, k: impl Into<SharedString>) -> Self {
        self.keywords = k.into();
        self
    }
}

pub type Provider = Rc<dyn Fn(&App) -> Vec<Item>>;

pub struct Palette {
    pub open: bool,
    input: Option<Entity<InputState>>,
    query: String,
    selected: usize,
    providers: Vec<Provider>,
    scroll: crate::motion::SmoothScroll,
    _sub: Option<Subscription>,
}

struct PaletteStore(Entity<Palette>);
impl Global for PaletteStore {}

pub fn init(cx: &mut App) {
    let e = cx.new(|_| Palette {
        open: false,
        input: None,
        query: String::new(),
        selected: 0,
        providers: vec![],
        scroll: crate::motion::SmoothScroll::new(),
        _sub: None,
    });
    cx.set_global(PaletteStore(e));
}

pub fn entity(cx: &App) -> Entity<Palette> {
    cx.global::<PaletteStore>().0.clone()
}

pub fn is_open(cx: &App) -> bool {
    cx.global::<PaletteStore>().0.read(cx).open
}

/// Add a source of palette entries (evaluated every time the palette renders).
pub fn register(cx: &mut App, provider: impl Fn(&App) -> Vec<Item> + 'static) {
    entity(cx).update(cx, |p, _| p.providers.push(Rc::new(provider)));
}

pub fn open(window: &mut Window, cx: &mut App) {
    let e = entity(cx);
    e.update(cx, |p, cx| {
        let input = match &p.input {
            Some(i) => i.clone(),
            None => {
                let i = cx.new(|cx| InputState::new(window, cx).placeholder("搜索页面、操作或节点…"));
                p._sub = Some(cx.subscribe(&i, |p: &mut Palette, i, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        p.query = i.read(cx).value().to_string();
                        p.selected = 0;
                        p.scroll.handle().scroll_to_item(0);
                        cx.notify();
                    }
                }));
                p.input = Some(i.clone());
                i
            }
        };
        input.update(cx, |s, cx| s.set_value("", window, cx));
        p.query.clear();
        p.scroll.handle().scroll_to_item(0);
        p.selected = 0;
        p.open = true;
        input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    });
}

pub fn close(window: &mut Window, cx: &mut App) {
    entity(cx).update(cx, |p, cx| {
        p.open = false;
        cx.notify();
    });
    crate::shell::refocus(window, cx);
}

pub fn toggle(window: &mut Window, cx: &mut App) {
    if is_open(cx) { close(window, cx) } else { open(window, cx) }
}

fn builtin_items(cx: &App) -> Vec<Item> {
    let mut v = vec![];
    let mod_key = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl" };
    for (i, p) in Page::ALL.iter().copied().enumerate() {
        v.push(
            Item::new("页面", p.label(), p.icon(), move |_, cx| nav::go(cx, p))
                .hint(format!("{mod_key} {}", i + 1))
                .keywords(p.path()),
        );
    }
    let svc = service::entity(cx).read(cx);
    if svc.running() {
        v.push(Item::new("核心", "重启核心", "rotate-ccw", |_, cx| service::restart_with_toast(cx)).keywords("restart core"));
        v.push(Item::new("核心", "停止核心", "power", |_, cx| service::toggle_with_toast(cx)).keywords("stop core"));
    } else {
        v.push(Item::new("核心", "启动核心", "play", |_, cx| service::start_with_toast(cx)).keywords("start core"));
    }
    let m = mode::entity(cx).read(cx);
    if m.status == ModeStatus::Ready {
        for o in m.options.iter().filter(|o| **o != m.mode) {
            let o2 = o.clone();
            v.push(
                Item::new("模式", format!("切换到「{}」模式", mode::label(o)), "layers", move |_, cx| {
                    let o = o2.clone();
                    mode::entity(cx).update(cx, |m, cx| m.change(o, cx));
                })
                .keywords(format!("mode {o}")),
            );
        }
    }
    for (title, anchor, icon, kw) in [
        ("Clash API 管理", "clash-api", "server", "clash api endpoint 控制器"),
        ("外观与主题", "appearance", "image", "theme wallpaper 壁纸 主题 背景"),
        ("核心与服务", "core", "cpu", "sing-box core service 服务"),
        ("检查更新", "update", "download", "update 更新 升级"),
    ] {
        v.push(
            Item::new("设置", title, icon, move |_, cx| nav::go_anchor(cx, Page::Settings, Some(anchor)))
                .keywords(kw),
        );
    }
    v
}

fn matches(item: &Item, q: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    q.split_whitespace().all(|w| {
        item.title.to_lowercase().contains(w)
            || item.keywords.to_lowercase().contains(w)
            || item.group.contains(w)
    })
}

impl Palette {
    fn items(&self, cx: &App) -> Vec<Item> {
        let mut all = builtin_items(cx);
        for p in &self.providers {
            all.extend(p(cx));
        }
        let q = self.query.trim().to_lowercase();
        let mut counts = std::collections::HashMap::new();
        all.into_iter().filter(|item| {
            let count = counts.entry(item.group).or_insert(0);
            let limit = if !q.is_empty() { 20 } else if item.group == "页面" { 7 } else { 4 };
            if *count >= limit || !matches(item, &q) { return false; }
            *count += 1;
            true
        }).collect()
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(ev.keystroke.key.as_str(), "down" | "up" | "enter" | "escape") { return; }
        let items = self.items(cx);
        let n = items.len();
        match ev.keystroke.key.as_str() {
            "down" if n > 0 => {
                self.selected = (self.selected + 1).min(n - 1);
            }
            "up" if n > 0 => {
                self.selected = self.selected.saturating_sub(1).min(n - 1);
            }
            "enter" => {
                if let Some(item) = items.get(self.selected) {
                    self.open = false;
                    cx.notify();
                    let run = item.run.clone();
                    window.defer(cx, move |window, cx| {
                        crate::shell::refocus(window, cx);
                        run(window, cx);
                    });
                }
            }
            "escape" => {
                self.open = false;
                cx.notify();
                window.defer(cx, crate::shell::refocus);
            }
            _ => return,
        }
        if self.open && n > 0 {
            let headers = 1 + items[..=self.selected].windows(2).filter(|w| w[0].group != w[1].group).count();
            self.scroll.handle().scroll_to_item(self.selected + headers);
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tk(cx);
        let items = self.items(cx);
        let selected = self.selected.min(items.len().saturating_sub(1));
        let Some(input) = self.input.clone() else { return div().into_any_element() };
        let mut last_group = "";
        let mut rows: Vec<gpui::AnyElement> = vec![];
        for (i, item) in items.iter().enumerate() {
            if item.group != last_group {
                last_group = item.group;
                rows.push(
                    div()
                        .px(px(12.))
                        .pt(px(if i == 0 { 4. } else { 10. }))
                        .pb(px(4.))
                        .child(ui::label(item.group, cx))
                        .into_any_element(),
                );
            }
            let run = item.run.clone();
            let on = i == selected;
            rows.push(
                div()
                    .id(("pal-item", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .h(px(40.))
                    .mx(px(6.))
                    .px(px(10.))
                    .rounded(px(12.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .when(on, |d| d.bg(t.accent_weak))
                    .hover(|s| s.bg(with_alpha(t.hover, 0.7)))
                    .child(ui::icon(item.icon, 15., if on { t.accent } else { t.faint }))
                    .child(div().flex_1().text_color(t.text).truncate().child(item.title.clone()))
                    .when_some(item.hint.clone(), |d, h| d.child(ui::kbd(h, cx)))
                    .on_click(cx.listener(move |p, _, window, cx| {
                        p.open = false;
                        cx.notify();
                        let run = run.clone();
                        window.defer(cx, move |window, cx| {
                            crate::shell::refocus(window, cx);
                            run(window, cx);
                        });
                    }))
                    .into_any_element(),
            );
        }
        let empty = items.is_empty();
        let scrim = div()
            .id("palette-scrim")
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .px(px(24.))
            .bg(with_alpha(gpui::black(), if t.light { 0.32 } else { 0.62 }))
            .on_click(|_, window, cx| close(window, cx))
            .child(
                div()
                    .id("palette")
                    .occlude()
                    .w(px(620.))
                    .max_w_full()
                    .max_h(px(560.))
                    .flex()
                    .flex_col()
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.line2)
                    .rounded(px(18.))
                    .shadow_lg()
                    .overflow_hidden()
                    .capture_key_down(cx.listener(Self::on_key))
                    .child(
                        ui::row()
                            .gap(px(10.))
                            .h(px(54.))
                            .flex_none()
                            .px(px(14.))
                            .border_b_1()
                            .border_color(t.line)
                            .child(ui::icon("search", 16., t.faint))
                            .child(div().flex_1().child(Input::new(&input).appearance(false)))
                            .child(ui::kbd("Esc", cx)),
                    )
                    .child(self.scroll.driver())
                    .child(
                        div()
                            .id("palette-list")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(self.scroll.handle())
                            .py(px(6.))
                            .when(empty, |d| {
                                d.child(
                                    div()
                                        .py(px(28.))
                                        .flex()
                                        .justify_center()
                                        .text_size(px(13.))
                                        .text_color(t.faint)
                                        .child("没有匹配的结果"),
                                )
                            })
                            .children(rows),
                    )
                    .child(
                        ui::row()
                            .gap(px(14.))
                            .h(px(38.))
                            .flex_none()
                            .px(px(14.))
                            .border_t_1()
                            .border_color(t.line)
                            .text_size(px(11.))
                            .text_color(t.faint)
                            .child("↑↓ 选择")
                            .child("Enter 执行")
                            .child("Esc 关闭")
                            .child(div().flex_1())
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!("{} 项", items.len())),
                            ),
                    ),
            );
        crate::motion::pop(scrim, "palette-in", 96.).into_any_element()
    }
}
