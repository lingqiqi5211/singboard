//! Shared building blocks matching the prototype: soft radii, pill groups, no accent bars.

use std::rc::Rc;

use gpui::{
    AnyElement, App, BoxShadow, ClickEvent, Div, ElementId, FontWeight, Hsla, InteractiveElement,
    IntoElement, ParentElement, RenderOnce, SharedString, Stateful, StatefulInteractiveElement,
    Styled, Window, div, point, prelude::FluentBuilder, px, svg,
};

use crate::{
    motion,
    theme::{Tokens, tokens, with_alpha},
};

/// Prototype fonts, bundled in `assets/fonts` (OFL). CJK glyphs fall back to the system
/// font (Microsoft YaHei UI on zh-CN Windows), like the prototype's CSS stack.
pub const MONO: &str = "JetBrains Mono";
pub const SANS: &str = "Inter";
pub const R_SM: f32 = 10.;
pub const R_MD: f32 = 12.;
pub const R_LG: f32 = 14.;

pub type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub fn tk(cx: &App) -> Tokens {
    *tokens(cx)
}

/// Lucide icon by name (see `assets.rs` for the bundled set).
pub fn icon(name: &str, size: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size))
        .flex_none()
        .text_color(color)
}

pub fn row() -> Div {
    div().flex().flex_row().items_center()
}

pub fn col() -> Div {
    div().flex().flex_col()
}

pub fn mono(d: Div) -> Div {
    d.font_family(MONO)
}

/// Small caps-ish label (11px, faint, medium).
pub fn label(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = tk(cx);
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.faint)
        .child(text.into())
}

/// Card surface. When `translucent` (wallpaper/Mica on) the panel lets the backdrop through slightly.
pub fn panel(cx: &App) -> Div {
    let t = tk(cx);
    div()
        .bg(surface_color(t.panel, cx))
        .border_1()
        .border_color(t.line)
        .rounded(px(R_LG))
}

/// Surface colour for the content layer: translucent over a wallpaper, solid otherwise.
pub fn surface_color(c: Hsla, cx: &App) -> Hsla {
    // Under the system glass the content layer is solid, so its surfaces are too.
    with_alpha(c, crate::shell::layer_alpha(cx, 0.72, 1.))
}

pub fn page_header(
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    actions: Vec<AnyElement>,
    cx: &App,
) -> Div {
    let t = tk(cx);
    row()
        .gap(px(12.))
        .flex_wrap()
        .child(
            col()
                .flex_1()
                .min_w(px(200.))
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(title.into()),
                )
                .when_some(subtitle, |d, s| {
                    d.child(div().text_size(px(12.)).text_color(t.muted).child(s))
                }),
        )
        .child(row().gap(px(8.)).children(actions))
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum BtnKind {
    #[default]
    Normal,
    Ghost,
    Primary,
    Danger,
}

#[derive(IntoElement)]
pub struct Btn {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<&'static str>,
    kind: BtnKind,
    small: bool,
    disabled: bool,
    selected: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

pub fn btn(id: impl Into<ElementId>) -> Btn {
    Btn {
        id: id.into(),
        label: None,
        icon: None,
        kind: BtnKind::Normal,
        small: false,
        disabled: false,
        selected: false,
        tooltip: None,
        on_click: None,
    }
}

impl Btn {
    pub fn label(mut self, l: impl Into<SharedString>) -> Self {
        self.label = Some(l.into());
        self
    }
    pub fn icon(mut self, name: &'static str) -> Self {
        self.icon = Some(name);
        self
    }
    pub fn kind(mut self, k: BtnKind) -> Self {
        self.kind = k;
        self
    }
    pub fn primary(self) -> Self {
        self.kind(BtnKind::Primary)
    }
    pub fn ghost(self) -> Self {
        self.kind(BtnKind::Ghost)
    }
    pub fn danger(self) -> Self {
        self.kind(BtnKind::Danger)
    }
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }
    pub fn disabled(mut self, d: bool) -> Self {
        self.disabled = d;
        self
    }
    pub fn selected(mut self, s: bool) -> Self {
        self.selected = s;
        self
    }
    pub fn tooltip(mut self, t: impl Into<SharedString>) -> Self {
        self.tooltip = Some(t.into());
        self
    }
    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Btn {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tk(cx);
        let h = if self.small { 28. } else { 32. };
        let icon_only = self.label.is_none();
        let clear = with_alpha(t.hover, 0.);
        let (bg, fg, border, hover_bg, hover_fg) = match self.kind {
            BtnKind::Normal => (t.raised, t.text, t.line2, t.hover, t.text),
            BtnKind::Ghost => (
                if self.selected { t.hover } else { clear },
                if self.selected { t.text } else { t.muted },
                gpui::transparent_black(),
                t.hover,
                t.text,
            ),
            BtnKind::Primary => (t.accent, t.accent_ink, t.accent, with_alpha(t.accent, 0.86), t.accent_ink),
            BtnKind::Danger => (t.raised, t.err, t.line2, with_alpha(t.err, 0.12), t.err),
        };
        let disabled = self.disabled;
        let on_click = self.on_click.clone();
        let hover_key = ElementId::Name(SharedString::from(format!("{}-hover", self.id)));
        let mut el = div()
            .id(self.id)
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .h(px(h))
            .when(icon_only, |d| d.w(px(h)))
            .when(!icon_only, |d| d.px(px(if self.small { 10. } else { 12. })))
            .rounded(px(R_SM))
            .border_1()
            .border_color(border)
            .text_size(px(13.))
            .when(disabled, |d| d.opacity(0.45).bg(bg).text_color(fg))
            .when(!disabled, |d| d.cursor_pointer())
            .when_some(self.icon, |d, name| d.child(icon(name, 14., fg)))
            .when_some(self.label, |d, l| d.child(div().whitespace_nowrap().child(l)));
        if let Some(tip) = self.tooltip {
            el = el.tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            });
        }
        if disabled {
            return el.into_any_element();
        }
        if let Some(f) = on_click {
            el = el.on_click(move |e, w, cx| f(e, w, cx));
        }
        motion::hover(el, hover_key, window, cx, move |d, ph| {
            d.bg(motion::mix(ph, bg, hover_bg)).text_color(motion::mix(ph, fg, hover_fg))
        })
        .into_any_element()
    }
}

/// Segmented control: a recessed track with a raised thumb that slides to the picked option.
/// `options`: (value, label). All options share one width (estimated from the longest label,
/// see [`text_width`]), so the thumb only has to spring its x offset.
pub fn pills<T: Clone + PartialEq + 'static>(
    id: impl Into<ElementId>,
    options: Vec<(T, SharedString)>,
    selected: &T,
    on_pick: impl Fn(T, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    segmented(id, options, selected, on_pick, false, cx)
}

/// [`pills`] with a size choice: `compact` is 28 px tall (titlebar), otherwise 30 px.
pub fn segmented<T: Clone + PartialEq + 'static>(
    id: impl Into<ElementId>,
    options: Vec<(T, SharedString)>,
    selected: &T,
    on_pick: impl Fn(T, &mut Window, &mut App) + 'static,
    compact: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tk(cx);
    let on_pick = Rc::new(on_pick);
    let id: ElementId = id.into();
    let (h, pad_x) = if compact { (22., 11.) } else { (24., 13.) };
    let size = 12.;
    let longest = options.iter().map(|(_, l)| text_width(l, size)).fold(0., f32::max);
    // Round up to 4 px so a label gaining a digit doesn't nudge the layout every tick.
    let w = ((longest + pad_x * 2.) / 4.).ceil() * 4.;
    let picked = options.iter().position(|(v, _)| v == selected);
    let track = if t.light { t.raised } else { t.bg };
    let thumb_bg = if t.light { t.panel } else { motion::mix(0.55f32.into(), t.hover, t.line2) };
    let thumb_ring = if t.light { with_alpha(t.line2, 0.7) } else { with_alpha(gpui::white(), 0.07) };
    let shadow = thumb_shadow(t.light);
    let thumb = div()
        .absolute()
        .top_0()
        .h_full()
        .w(px(w))
        .rounded_full()
        .bg(thumb_bg)
        .border_1()
        .border_color(thumb_ring)
        .shadow(shadow);
    div()
        .id(id.clone())
        .flex()
        .flex_none()
        .p(px(2.))
        .rounded_full()
        // `compact` only appears in the titlebar, which stays see-through over the glass.
        .bg(if compact {
            with_alpha(track, crate::shell::layer_alpha(cx, 0.6, 0.4))
        } else {
            surface_color(track, cx)
        })
        .border_1()
        .border_color(t.line)
        .child(
            div()
                .relative()
                .flex()
                .flex_row()
                .h(px(h))
                .when_some(picked, |d, i| {
                    d.child(motion::slide(
                        thumb,
                        ElementId::Name(SharedString::from(format!("{id}-thumb"))),
                        i as f32 * w,
                        |d, x| d.left(px(x)),
                    ))
                })
                .children(options.into_iter().enumerate().map(|(i, (v, l))| {
                    let on = Some(i) == picked;
                    let f = on_pick.clone();
                    let opt = div()
                        .id(ElementId::NamedInteger(SharedString::from(format!("{id}-pill")), i as u64))
                        .w(px(w))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(size))
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .when(!on, |d| d.hover(|s| s.text_color(t.text)))
                        .on_click(move |_, w, cx| f(v.clone(), w, cx))
                        .child(l);
                    let (fg_off, fg_on) = (t.muted, t.text);
                    motion::toggle(
                        opt,
                        ElementId::NamedInteger(SharedString::from(format!("{id}-pill-fg")), i as u64),
                        on,
                        move |d, ph| d.text_color(motion::mix(ph, fg_off, fg_on)),
                    )
                })),
        )
}

/// Soft two-layer elevation for raised thumbs and lifted cards.
pub fn thumb_shadow(light: bool) -> Vec<BoxShadow> {
    let a: f32 = if light { 1. } else { 2.2 };
    vec![
        BoxShadow {
            color: gpui::hsla(0., 0., 0., (0.10 * a).min(0.4)),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: false,
        },
        BoxShadow {
            color: gpui::hsla(0., 0., 0., (0.06 * a).min(0.3)),
            offset: point(px(0.), px(2.)),
            blur_radius: px(6.),
            spread_radius: px(0.),
            inset: false,
        },
    ]
}

/// Rough advance width of `s` at `size` px, for fixed-width controls: gpui can't measure
/// text before layout. CJK/full-width glyphs count 1 em, Latin letters ~0.56–0.66 em.
/// Errs slightly wide so labels never clip; the label is centred in the measured box.
pub fn text_width(s: &str, size: f32) -> f32 {
    s.chars()
        .map(|c| match c {
            ' ' => 0.28,
            '.' | ',' | ':' | ';' | '|' | '!' | 'i' | 'l' | 'j' | '\'' => 0.3,
            c if c.is_ascii_digit() => 0.62,
            c if c.is_ascii_uppercase() => 0.68,
            c if c.is_ascii() => 0.56,
            _ => 1.0,
        })
        .sum::<f32>()
        * size
}

/// Toggle switch.
pub fn switch(
    id: impl Into<ElementId>,
    on: bool,
    on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let t = tk(cx);
    let id: ElementId = id.into();
    let accent = t.accent;
    let face = div().absolute().inset_0();
    div()
        .id(id.clone())
        .relative()
        .flex_none()
        .w(px(36.))
        .h(px(20.))
        .rounded_full()
        .cursor_pointer()
        .bg(t.line2)
        .on_click(move |_, w, cx| on_toggle(!on, w, cx))
        .child(motion::toggle(
            face,
            ElementId::Name(SharedString::from(format!("{id}-knob"))),
            on,
            move |d, ph| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_full()
                        .bg(accent)
                        .opacity(ph.0.clamp(0., 1.)),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .left(px(2. + 16. * ph.0.clamp(-0.1, 1.1)))
                        .size(px(16.))
                        .rounded_full()
                        .bg(gpui::white())
                        .shadow_sm(),
                )
            },
        ))
}

/// A settings-like row: title + description on the left, control on the right.
pub fn setting_row(
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    let t = tk(cx);
    row()
        .gap(px(16.))
        .py(px(12.))
        .border_b_1()
        .border_color(t.line)
        .child(
            col()
                .flex_1()
                .min_w_0()
                .child(div().text_size(px(14.)).text_color(t.text).child(title.into()))
                .when_some(desc, |d, s| {
                    d.child(div().text_size(px(12.)).text_color(t.muted).child(s))
                }),
        )
        .child(control)
}

/// Small rounded tag.
pub fn tag(text: impl Into<SharedString>, color: Hsla, cx: &App) -> Div {
    let _ = cx;
    div()
        .flex_none()
        .px(px(7.))
        .h(px(20.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .bg(with_alpha(color, 0.14))
        .text_color(color)
        .text_size(px(11.))
        .whitespace_nowrap()
        .child(text.into())
}

pub fn dot(color: Hsla, size: f32) -> Div {
    div().flex_none().size(px(size)).rounded_full().bg(color)
}

/// Empty / error placeholder in the middle of a panel.
pub fn empty_state(
    icon_name: &'static str,
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    cx: &App,
) -> Div {
    let t = tk(cx);
    col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .py(px(40.))
        .child(icon(icon_name, 28., t.faint))
        .child(div().text_size(px(14.)).text_color(t.muted).child(title.into()))
        .when_some(desc, |d, s| {
            d.child(div().text_size(px(12.)).text_color(t.faint).child(s))
        })
}

/// Keyboard hint chip ("Ctrl K").
pub fn kbd(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = tk(cx);
    div()
        .flex_none()
        .px(px(5.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.line2)
        .font_family(MONO)
        .text_size(px(11.))
        .text_color(t.faint)
        .child(text.into())
}

// ---------- formatting helpers shared by pages ----------

pub fn fmt_bytes(v: f64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = v.max(0.);
    let mut i = 0;
    while v >= 1024. && i < U.len() - 1 {
        v /= 1024.;
        i += 1;
    }
    if i == 0 {
        format!("{v:.0} {}", U[i])
    } else if v >= 100. {
        format!("{v:.0} {}", U[i])
    } else if v >= 10. {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.2} {}", U[i])
    }
}

pub fn fmt_speed(v: f64) -> String {
    format!("{}/s", fmt_bytes(v))
}

/// "2 小时 14 分" style.
pub fn fmt_duration_zh(secs: u64) -> String {
    let d = secs / 86400;
    let h = (secs % 86400) / 3600;
    let m = (secs % 3600) / 60;
    if d > 0 {
        format!("{d} 天 {h} 小时")
    } else if h > 0 {
        format!("{h} 小时 {m} 分")
    } else if m > 0 {
        format!("{m} 分")
    } else {
        format!("{secs} 秒")
    }
}

/// "2:14:08" style.
pub fn fmt_clock(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// ISO timestamp → "刚刚" / "5 分钟前" / "3 小时前" / "2 天前" (unparsable input is returned as is).
pub fn fmt_ago(iso: &str) -> String {
    match crate::state::appcfg::parse_iso_ms(iso) {
        Some(ms) => ago_from_mins(((crate::state::appcfg::now_ms() - ms) / 60_000).max(0)),
        None => iso.to_string(),
    }
}

fn ago_from_mins(mins: i64) -> String {
    if mins < 1 {
        "刚刚".into()
    } else if mins < 60 {
        format!("{mins} 分钟前")
    } else if mins < 60 * 24 {
        format!("{} 小时前", mins / 60)
    } else {
        format!("{} 天前", mins / 60 / 24)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_format() {
        assert_eq!(fmt_bytes(0.), "0 B");
        assert_eq!(fmt_bytes(1536.), "1.50 KB");
        assert_eq!(fmt_bytes(2.41 * 1024. * 1024.), "2.41 MB");
        assert_eq!(fmt_bytes(312. * 1024.), "312 KB");
    }

    #[test]
    fn ago_format() {
        assert_eq!(ago_from_mins(0), "刚刚");
        assert_eq!(ago_from_mins(5), "5 分钟前");
        assert_eq!(ago_from_mins(130), "2 小时前");
        assert_eq!(ago_from_mins(3 * 24 * 60), "3 天前");
    }

    #[test]
    fn text_width_estimate() {
        assert_eq!(text_width("规则", 12.), 24.);
        assert!(text_width("TCP", 12.) < text_width("代理组", 12.));
        assert!(text_width("活跃 72", 12.) > text_width("活跃", 12.));
    }

    #[test]
    fn clock_format() {
        assert_eq!(fmt_clock(2 * 3600 + 14 * 60 + 8), "2:14:08");
        assert_eq!(fmt_clock(65), "1:05");
    }
}
