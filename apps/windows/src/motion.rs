//! Shared motion: short eased entrances and springs for state changes.
//!
//! All helpers go through gpui's animation elements, which honour
//! `App::reduce_motion` (they render the end state without scheduling frames).
//! Springs only request frames while they move, so settled UI costs nothing.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    Animation, AnimationElement, AnimationExt, AnimationPhase, App, Bounds, DispatchPhase, Div,
    ElementId, HitboxBehavior, Hsla, IntoElement, ListState, Pixels, ScrollEvent, ScrollHandle,
    SpringAnimation, SpringAnimationElement, SpringConfig, Stateful, StatefulInteractiveElement,
    Styled, UniformListScrollHandle, Window, canvas, ease_out_quint, point, px,
};

/// Page switch entrance.
pub const PAGE_MS: u64 = 240;
/// Section switch inside a page.
pub const SECTION_MS: u64 = 200;
/// Modals, palette and popovers.
pub const POP_MS: u64 = 180;
/// Card entrance used by staggered page intros.
pub const CARD_MS: u64 = 260;
/// Collapsing a card's body.
pub const COLLAPSE_MS: u64 = 220;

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

/// How long one mouse-wheel notch takes to glide.
const WHEEL_GLIDE: Duration = Duration::from_millis(160);

#[derive(Clone, Copy)]
struct Glide {
    from: f32,
    to: f32,
    start: Instant,
}

/// What a [`SmoothScroll`] moves: a div / uniform list handle, or a variable-height list.
#[derive(Clone)]
enum Target {
    Handle(ScrollHandle),
    List(ListState),
}

impl Target {
    /// Vertical offset, negative once scrolled down (gpui's convention for both).
    fn offset(&self) -> f32 {
        match self {
            Target::Handle(h) => h.offset().y.as_f32(),
            Target::List(l) => l.scroll_px_offset_for_scrollbar().y.as_f32(),
        }
    }

    fn max(&self) -> f32 {
        match self {
            Target::Handle(h) => h.max_offset().y.as_f32(),
            Target::List(l) => l.max_offset_for_scrollbar().y.as_f32(),
        }
    }

    fn set(&self, y: f32) {
        match self {
            Target::Handle(h) => h.set_offset(point(h.offset().x, px(y))),
            Target::List(l) => l.set_offset_from_scrollbar(point(px(0.), px(y))),
        }
    }

    fn bounds(&self) -> Bounds<Pixels> {
        match self {
            Target::Handle(h) => h.bounds(),
            Target::List(l) => l.viewport_bounds(),
        }
    }
}

/// Smooth mouse-wheel scrolling for a vertical scroll area.
///
/// gpui moves a whole notch (three lines, ~60 px) in one frame, which reads as a jump.
/// This eases each notch over [`WHEEL_GLIDE`]; notches that arrive mid-glide extend the
/// target. Touchpads already send fine pixel deltas and keep the native path.
///
/// Track the area with [`Self::handle`] (divs) or [`Self::list`] (uniform lists), or build
/// it over a [`ListState`], and render [`Self::driver`] as an earlier sibling of the area so
/// the glide steps before the area lays out each frame.
#[derive(Clone)]
pub struct SmoothScroll {
    list: Option<UniformListScrollHandle>,
    target: Target,
    glide: Rc<Cell<Option<Glide>>>,
    moved: Rc<Cell<bool>>,
}

impl Default for SmoothScroll {
    fn default() -> Self {
        Self::new()
    }
}

impl SmoothScroll {
    pub fn new() -> Self {
        let list = UniformListScrollHandle::new();
        let base = list.0.borrow().base_handle.clone();
        Self::with(Some(list), Target::Handle(base))
    }

    pub fn for_list_state(list: ListState) -> Self {
        Self::with(None, Target::List(list))
    }

    fn with(list: Option<UniformListScrollHandle>, target: Target) -> Self {
        Self {
            list,
            target,
            glide: Rc::default(),
            moved: Rc::default(),
        }
    }

    /// Handle for `uniform_list(..).track_scroll(..)`.
    pub fn list(&self) -> &UniformListScrollHandle {
        self.list
            .as_ref()
            .expect("SmoothScroll::new() owns a uniform list handle")
    }

    /// Handle for `div().overflow_y_scroll().track_scroll(..)`.
    pub fn handle(&self) -> &ScrollHandle {
        match &self.target {
            Target::Handle(h) => h,
            Target::List(_) => panic!("SmoothScroll over a ListState has no ScrollHandle"),
        }
    }

    /// Where the area is heading (the glide's target, or its offset once settled) if a wheel
    /// notch moved it since the last call. Notches skip the area's own scroll callbacks, so
    /// views that watch the position check this instead.
    pub fn take_moved(&self) -> Option<f32> {
        self.moved
            .replace(false)
            .then(|| self.glide.get().map_or_else(|| self.target.offset(), |g| g.to))
    }

    /// Back to the top with no glide (the area now shows other content).
    pub fn reset(&self) {
        self.glide.set(None);
        self.target.set(0.);
    }

    /// Invisible element that steps the glide and takes over wheel notches over the area.
    pub fn driver(&self) -> impl IntoElement {
        let (target, glide, moved) = (
            self.target.clone(),
            self.glide.clone(),
            self.moved.clone(),
        );
        let (wheel_target, wheel_glide, wheel_moved) =
            (target.clone(), glide.clone(), moved.clone());
        canvas(
            move |_, window, _| {
                if let Some(g) = glide.get() {
                    let t = g.start.elapsed().as_secs_f32() / WHEEL_GLIDE.as_secs_f32();
                    let y = (g.from + (g.to - g.from) * ease_out_cubic(t))
                        .clamp(-target.max(), 0.);
                    target.set(y);
                    moved.set(true);
                    if t >= 1. {
                        glide.set(None);
                    } else {
                        window.request_animation_frame();
                    }
                }
                // Below the area's own hitbox, so it reports whether the area would take the
                // wheel (not covered by a dialog) without blocking it.
                window.insert_hitbox(target.bounds(), HitboxBehavior::Normal)
            },
            move |_, hitbox, window, _| {
                let view = window.current_view();
                window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    if e.delta.precise() || cx.reduce_motion() {
                        wheel_glide.set(None);
                        return;
                    }
                    if e.modifiers.control || e.modifiers.shift {
                        return;
                    }
                    let dy = e.delta.pixel_delta(window.line_height()).y.as_f32();
                    let current = wheel_target.offset();
                    let running = wheel_glide.get();
                    let from_target = running.map_or(current, |g| g.to);
                    let to = (from_target + dy).clamp(-wheel_target.max(), 0.);
                    if running.is_none() && to == current {
                        // At an end: let an enclosing scroller have it.
                        return;
                    }
                    cx.stop_propagation();
                    if to != from_target {
                        wheel_glide.set(Some(Glide {
                            from: current,
                            to,
                            start: Instant::now(),
                        }));
                        wheel_moved.set(true);
                        cx.notify(view);
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }
}

fn collapsing() -> Animation {
    Animation::new(Duration::from_millis(COLLAPSE_MS)).with_easing(ease_out_cubic)
}

/// Collapse: clip `el` from one measured height to another (a card's body folding into its
/// summary). Pair it with [`fade_out`] on what leaves and [`fade`] on what stays.
pub fn fold<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
    from: f32,
    to: f32,
) -> AnimationElement<E> {
    el.with_animation(id, collapsing(), move |el, t| {
        let t = t.clamp(0., 1.);
        el.overflow_hidden().flex_none().h(px(from + (to - from) * t))
    })
}

/// Fade-out over a [`fold`].
pub fn fade_out<E: IntoElement + Styled + 'static>(
    el: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    el.with_animation(id, collapsing(), |el, t| el.opacity(1. - t.clamp(0., 1.)))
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
