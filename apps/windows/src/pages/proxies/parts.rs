//! Small visual pieces of the proxies page: latency pills and dots, a member health bar,
//! group avatars and the staggered card entrance.

use std::time::Duration;

use gpui::{
    Animation, AnimationElement, AnimationExt, App, Div, ElementId, Hsla, IntoElement,
    ParentElement, Rgba, Styled, div, ease_out_quint, px,
};

use crate::{
    state::clash::Proxy,
    theme::{Tokens, with_alpha},
    ui::{self, tk},
};

/// Cards past this index enter together with the last staggered one.
const STAGGER_CAP: usize = 14;
const STAGGER_STEP_MS: u64 = 18;
/// Only the first cards animate; the rest are usually off screen.
pub(super) const STAGGER_LIMIT: usize = 48;

/// Latency bucket: 0 fast, 1 slow, 2 bad or failed, 3 untested. Thresholds follow `Tokens::latency`.
pub(super) fn bucket(delay: Option<i64>, t: &Tokens) -> usize {
    match delay {
        None => 3,
        Some(ms) if ms <= 0 => 2,
        Some(ms) => {
            let c = t.latency(u32::try_from(ms).ok());
            if c == t.ok {
                0
            } else if c == t.warn {
                1
            } else {
                2
            }
        }
    }
}

/// Soft tinted latency chip (same language as the overview's latency tag).
pub(super) fn latency_pill(delay: Option<i64>, testing: bool, cx: &App) -> Div {
    let t = tk(cx);
    let base = ui::mono(div())
        .flex_none()
        .h(px(20.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(3.))
        .rounded_full()
        .border_1()
        .text_size(px(11.5))
        .whitespace_nowrap();
    if testing {
        return base
            .border_color(gpui::transparent_black())
            .bg(with_alpha(t.accent, 0.10))
            .text_color(t.accent)
            .child("测速中");
    }
    match delay {
        Some(ms) if ms > 0 => {
            let c = t.latency(u32::try_from(ms).ok());
            base.border_color(gpui::transparent_black())
                .bg(with_alpha(c, if t.light { 0.11 } else { 0.16 }))
                .text_color(c)
                .child(format!("{ms} ms"))
        }
        Some(_) => base
            .border_color(gpui::transparent_black())
            .bg(with_alpha(t.err, if t.light { 0.11 } else { 0.16 }))
            .text_color(t.err)
            .child(ui::icon("x", 10., t.err))
            .child("超时"),
        None => base.border_color(t.line2).text_color(t.faint).child("未测"),
    }
}

/// One node dot: filled by tier, red with a cross when failed, a hollow ring when untested.
pub(super) fn latency_dot(delay: Option<i64>, size: f32, t: &Tokens) -> Div {
    let d = div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center();
    match delay {
        Some(ms) if ms > 0 => d.bg(t.latency(u32::try_from(ms).ok())),
        Some(_) => d.bg(t.err).child(ui::icon("x", size - 4., gpui::white())),
        None => d.border_1().border_color(with_alpha(t.faint, 0.7)),
    }
}

/// Slim segmented bar: fast / slow / bad / untested member counts.
pub(super) fn health_bar(counts: [usize; 4], t: &Tokens) -> Div {
    let colors = [t.ok, t.warn, t.err, t.line2];
    ui::row().h(px(4.)).w_full().gap(px(2.)).children(
        counts
            .into_iter()
            .zip(colors)
            .filter(|(n, _)| *n > 0)
            .map(|(n, c)| {
                div()
                    .h_full()
                    .min_w(px(4.))
                    .flex_basis(px(0.))
                    .flex_grow(n as f32)
                    .rounded_full()
                    .bg(c)
            }),
    )
}

/// Legend item for the member summary: "● 18 可用".
pub(super) fn count_chip(bucket: usize, count: usize, t: &Tokens) -> Div {
    let label = ["可用", "较慢", "超时/很慢", "未测"][bucket];
    let dot = match bucket {
        0 => latency_dot(Some(1), 8., t),
        1 => latency_dot(Some(200), 8., t),
        2 => ui::dot(t.err, 8.),
        _ => latency_dot(None, 8., t),
    };
    ui::row()
        .gap(px(5.))
        .text_size(px(12.))
        .text_color(t.muted)
        .child(dot)
        .child(ui::mono(div()).text_color(t.text).child(count.to_string()))
        .child(label)
}

/// Icon and hue for a group type.
pub(super) fn group_look(name: &str, p: &Proxy, t: &Tokens) -> (&'static str, Hsla) {
    if name == "GLOBAL" {
        return ("globe", t.accent);
    }
    match p.kind.to_ascii_lowercase().as_str() {
        "selector" => ("sliders-horizontal", t.accent),
        "urltest" => ("gauge", t.ok),
        "fallback" => ("shield-check", t.warn),
        "loadbalance" | "load-balance" => ("network", t.down),
        _ => ("layers", t.muted),
    }
}

/// Linear blend in RGB space (HSL interpolation would sweep through unrelated hues).
pub(super) fn blend(a: Hsla, b: Hsla, k: f32) -> Hsla {
    let k = k.clamp(0., 1.);
    let (x, y): (Rgba, Rgba) = (a.to_rgb(), b.to_rgb());
    Rgba {
        r: x.r + (y.r - x.r) * k,
        g: x.g + (y.g - x.g) * k,
        b: x.b + (y.b - x.b) * k,
        a: x.a + (y.a - x.a) * k,
    }
    .into()
}

/// Fade-and-rise entrance delayed by `index` (capped), replayed whenever `id` remounts.
pub(super) fn stagger<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    index: usize,
) -> AnimationElement<E> {
    let delay = (index.min(STAGGER_CAP) as u64 * STAGGER_STEP_MS).max(1);
    el.with_animations(
        id,
        vec![
            Animation::new(Duration::from_millis(delay)),
            Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
        ],
        |el, phase, t| {
            let t = if phase == 0 { 0. } else { t.clamp(0., 1.) };
            el.opacity(t).relative().top(px((1. - t) * 8.))
        },
    )
}

/// "3 小时前" style, like the Vue `formatDate`.
pub(super) fn ago(at_ms: i64, now_ms: i64) -> String {
    let d = (now_ms - at_ms).max(0);
    if d < 60_000 {
        "刚刚".into()
    } else if d < 3_600_000 {
        format!("{} 分钟前", d / 60_000)
    } else if d < 86_400_000 {
        format!("{} 小时前", d / 3_600_000)
    } else {
        format!("{} 天前", d / 86_400_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_time() {
        let now = 10 * 86_400_000;
        assert_eq!(ago(now - 5_000, now), "刚刚");
        assert_eq!(ago(now - 5 * 60_000, now), "5 分钟前");
        assert_eq!(ago(now - 21 * 3_600_000, now), "21 小时前");
        assert_eq!(ago(now - 3 * 86_400_000, now), "3 天前");
        assert_eq!(ago(now + 9_000, now), "刚刚");
    }

    #[test]
    fn blend_endpoints() {
        let a: Hsla = gpui::white();
        let b: Hsla = gpui::black();
        let mid = blend(a, b, 0.5).to_rgb();
        assert!((mid.r - 0.5).abs() < 0.01 && (mid.g - 0.5).abs() < 0.01);
        assert_eq!(blend(a, b, 0.).to_rgb().r, 1.);
    }
}
