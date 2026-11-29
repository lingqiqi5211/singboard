//! Shared motion: short eased entrances and springs for state changes.
//!
//! All helpers go through gpui's animation elements, which honour
//! `App::reduce_motion` (they render the end state without scheduling frames).
//! Springs only request frames while they move, so settled UI costs nothing.

use std::time::Duration;

use gpui::{
    Animation, AnimationElement, AnimationExt, AnimationPhase, App, Div, ElementId, Hsla,
    IntoElement, SpringAnimation, SpringAnimationElement, SpringConfig,
    Stateful, StatefulInteractiveElement, Styled, Window, ease_out_quint, px,
};

/// Page switch entrance.
pub const PAGE_MS: u64 = 240;
/// Section switch inside a page.
pub const SECTION_MS: u64 = 200;
/// Modals, palette and popovers.
pub const POP_MS: u64 = 180;
/// Card entrance used by staggered page intros.
pub const CARD_MS: u64 = 260;

/// A slightly under-damped spring (ζ≈0.86): quick, with no visible wobble.
pub fn spring() -> SpringConfig {
    SpringConfig::new(520., 39., 1.)
}

/// Positional spring for sliding thumbs and indicators (ζ≈0.95, ω≈26): settles in
/// roughly 200 ms with no overshoot you can see.
pub fn slide_spring() -> SpringConfig {
    SpringConfig::new(700., 50., 1.)
}

fn eased(ms: u64) -> Animation {
    Animation::new(Duration::from_millis(ms)).with_easing(ease_out_quint())
}

/// Gentler than quint: the movement stays visible for most of the duration.
fn ease_out_cubic(t: f32) -> f32 {
    let u = 1. - t.clamp(0., 1.);
    1. - u * u * u
}

/// Fade in while rising `rise` pixels. Replays whenever `id` changes or the element remounts.
pub fn enter<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    ms: u64,
    rise: f32,
) -> AnimationElement<E> {
    el.with_animation(id, eased(ms), move |el, t| {
        let t = t.clamp(0., 1.);
        el.opacity(t).relative().top(px((1. - t) * rise))
    })
}

/// Page switch: fade while sliding in vertically from `dy` pixels. Navigation lists are
/// vertical, so moving down the list brings the page up from below (`dy > 0`) and moving up
/// brings it down from above.
pub fn page_enter<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    dy: f32,
) -> AnimationElement<E> {
    let anim = Animation::new(Duration::from_millis(PAGE_MS)).with_easing(ease_out_cubic);
    el.with_animation(id, anim, move |el, t| {
        let t = t.clamp(0., 1.);
        el.opacity(t).relative().top(px((1. - t) * dy))
    })
}

/// Secondary navigation (settings sections, list → detail): a shorter, smaller version of
/// [`page_enter`] so it reads as nested inside the page.
pub fn section_enter<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    dy: f32,
) -> AnimationElement<E> {
    let anim = Animation::new(Duration::from_millis(SECTION_MS)).with_easing(ease_out_cubic);
    el.with_animation(id, anim, move |el, t| {
        let t = t.clamp(0., 1.);
        el.opacity(t).relative().top(px((1. - t) * dy))
    })
}

/// Signed slide distance for moving from list index `from` to `to`.
pub fn list_dir(from: usize, to: usize, distance: f32) -> f32 {
    if to >= from { distance } else { -distance }
}

/// Like [`enter`] but holds the hidden state for `delay_ms` first (staggered intros).
pub fn enter_after<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    delay_ms: u64,
    rise: f32,
) -> AnimationElement<E> {
    let steps = vec![
        Animation::new(Duration::from_millis(delay_ms.max(1))),
        Animation::new(Duration::from_millis(CARD_MS)).with_easing(ease_out_cubic),
    ];
    el.with_animations(id, steps, move |el, step, t| {
        let t = if step == 0 { 0. } else { t.clamp(0., 1.) };
        el.opacity(t).relative().top(px((1. - t) * rise))
    })
}

/// Fade-only entrance (scrims, backgrounds).
pub fn fade<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    ms: u64,
) -> AnimationElement<E> {
    el.with_animation(id, eased(ms), |el, t| el.opacity(t.clamp(0., 1.)))
}

/// Scrim + dialog entrance: the scrim fades in while its top padding settles at `pad_top`,
/// so the centred or top-anchored card rises into place.
pub fn pop<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    pad_top: f32,
) -> AnimationElement<E> {
    el.with_animation(id, eased(POP_MS), move |el, t| {
        let t = t.clamp(0., 1.);
        el.opacity(t).pt(px(pad_top + (1. - t) * 20.))
    })
}

/// Slide in horizontally from `dx` pixels (toasts).
pub fn enter_x<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    ms: u64,
    dx: f32,
) -> AnimationElement<E> {
    el.with_animation(id, eased(ms), move |el, t| {
        let t = t.clamp(0., 1.);
        el.opacity(t).relative().left(px((1. - t) * dx))
    })
}

/// Spring between two states; the animator gets a phase (0 = off, 1 = on, may overshoot).
/// Freshly mounted elements start at their target, so only changes animate.
pub fn toggle<E: IntoElement + 'static>(
    el: E,
    id: impl Into<ElementId>,
    on: bool,
    animator: impl FnOnce(E, AnimationPhase) -> E + 'static,
) -> SpringAnimationElement<E> {
    el.with_spring(id, SpringAnimation::new(spring()).to(on).with_epsilon(0.005), animator)
}

/// Spring a pixel value (e.g. a sliding thumb or selection indicator offset).
/// Freshly mounted elements start at `target`; later target changes glide there.
pub fn slide<E: IntoElement + 'static>(
    el: E,
    id: impl Into<ElementId>,
    target: f32,
    animator: impl FnOnce(E, f32) -> E + 'static,
) -> SpringAnimationElement<E> {
    el.with_spring(
        id,
        SpringAnimation::new(slide_spring()).to(target).with_epsilon(0.25),
        animator,
    )
}

/// Eased hover: use instead of `.hover(|s| ...)` when the hover change is large enough that
/// snapping looks cheap (cards, buttons, list items).
///
/// Hover is tracked in keyed element state and a spring drives `phase` 0 → 1 while the
/// pointer is over `el`. Blend with [`mix`], e.g.
/// `motion::hover(el, "card-hover", window, cx, move |d, ph| d.bg(motion::mix(ph, rest, hot)))`.
///
/// - `key` must be unique among the elements rendered by the same view at the same
///   id-stack depth (prefix it with the element's own id).
/// - Cost: one re-render of the owning view when the pointer enters or leaves, plus
///   ~15 frames while the spring settles. Nothing when idle. Avoid it on rows of very
///   large lists; plain `.hover()` is fine there.
/// - Respects `reduce_motion` (the phase jumps).
pub fn hover(
    el: Stateful<Div>,
    key: impl Into<ElementId>,
    window: &mut Window,
    cx: &mut App,
    animator: impl FnOnce(Stateful<Div>, AnimationPhase) -> Stateful<Div> + 'static,
) -> SpringAnimationElement<Stateful<Div>> {
    let key: ElementId = key.into();
    let state = window.use_keyed_state(key.clone(), cx, |_, _| false);
    let hovered = *state.read(cx);
    let el = el.on_hover(move |h, _, cx| {
        state.update(cx, |s, cx| {
            if *s != *h {
                *s = *h;
                cx.notify();
            }
        })
    });
    toggle(el, key, hovered, animator)
}

/// Colour between `off` and `on` for a toggle phase.
pub fn mix(phase: AnimationPhase, off: Hsla, on: Hsla) -> Hsla {
    phase.interpolate_clamped(off, on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_easing_bounds() {
        assert_eq!(ease_out_cubic(0.), 0.);
        assert_eq!(ease_out_cubic(1.), 1.);
        assert!(ease_out_cubic(0.5) > 0.5);
    }

    #[test]
    fn slide_spring_has_no_visible_overshoot() {
        let (_, zeta) = slide_spring().canonical();
        assert!(zeta > 0.9 && zeta <= 1.0, "zeta = {zeta}");
    }
}
