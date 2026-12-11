//! Continuous high-refresh-rate traffic and KPI charts inspired by Argus:
//!
//! - Fixed 60-second sliding time window trailing wall-clock time by a small display lag
//!   (`DISPLAY_LAG_MS`), so the right edge always glides through an already-received sample
//!   interval at full display refresh rate instead of snapping once per second.
//! - Fritsch-Carlson monotone cubic splines clipped to the plot bounds, preventing overshoot
//!   below zero and keeping edge tangents stable as points enter and leave.
//! - Log-space Y-axis ceiling transitions (420 ms ease-out cubic) on clean binary rate steps.
//! - Each chart is its own lightweight GPUI view entity so `Window::request_animation_frame`
//!   only redraws the chart layer via `gpui-fast` without rebuilding the surrounding Overview.

use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ContentMask, Context, Hsla, IntoElement, ParentElement, PathBuilder, Pixels, Point,
    Render, Styled, Window, canvas, div, fill, point, prelude::FluentBuilder, px, relative, size,
};

use crate::{
    state::{
        lifecycle,
        nav::{self, Page},
        traffic::{self, SocketState},
    },
    theme::with_alpha,
    ui,
};

/// Visible horizontal time window in milliseconds.
const WINDOW_MS: f64 = 60_000.;
/// Trail real time by one 1s sample interval plus jitter slack so the leading edge always
/// interpolates between two real samples instead of stalling and jumping once per second.
pub(super) const DISPLAY_LAG_MS: f64 = 1_350.;
/// Break the curve across sample gaps larger than this (e.g., disconnect or sleep).
const GAP_MS: f64 = 5_000.;
/// Stop requesting animation frames if no fresh sample has arrived within this window.
const STALE_MS: f64 = 4_000.;
/// Maximum lag behind target before snapping instead of catching up smoothly.
const SNAP_JUMP_MS: f64 = 2_500.;
/// Time constant (seconds) for exponential catch-up after a delayed sample arrives.
const CATCHUP_TAU_SECS: f64 = 0.18;
/// Duration of log-space Y-axis ceiling transitions.
const SCALE_TRANSITION: Duration = Duration::from_millis(420);
/// Duration of KPI sparkline vertical range transitions.
const SPARK_RANGE_TRANSITION: Duration = Duration::from_millis(320);

/// Minimum height; the plot grows to fill its card.
const PLOT_MIN_H: f32 = 184.;
/// Room above the top grid line for its label and, equally, under the baseline for the time
/// axis. Keeping both equal puts the half-way grid line at exactly 50% of the plot height.
const PLOT_PAD: f32 = 20.;

/// Placeholder points from `traffic::empty_history()` have small synthetic timestamps (`0..N`).
const REAL_TS_FLOOR: i64 = 1_000_000_000_000;

fn real_samples(history: &[traffic::Point]) -> impl Iterator<Item = (f64, f64)> + '_ {
    history.iter().filter_map(|&(ts, val)| {
        let v = val.filter(|v| v.is_finite())?;
        (ts >= REAL_TS_FLOOR).then_some((ts as f64, v))
    })
}

fn latest_sample_ts(history: &[traffic::Point]) -> Option<f64> {
    history
        .iter()
        .rev()
        .find(|&&(ts, val)| ts >= REAL_TS_FLOOR && val.is_some_and(f64::is_finite))
        .map(|&(ts, _)| ts as f64)
}

fn has_multiple_samples(history: &[traffic::Point]) -> bool {
    real_samples(history).nth(1).is_some()
}

pub(super) fn peak(history: &[traffic::Point]) -> f64 {
    history
        .iter()
        .filter_map(|(_, value)| *value)
        .filter(|v| v.is_finite())
        .fold(0., f64::max)
}

fn visible_peak(history: &[traffic::Point], win_start: f64, win_end: f64) -> f64 {
    real_samples(history)
        .filter(|&(ts, _)| ts >= win_start - 1_500. && ts <= win_end + 1_500.)
        .map(|(_, v)| v)
        .fold(0., f64::max)
}

fn ease_out_cubic(t: f64) -> f64 {
    let u = 1. - t.clamp(0., 1.);
    1. - u * u * u
}

/// Clean binary-unit rate steps matching `ui::fmt_speed` (1024-based KB/s, MB/s, GB/s...).
fn rate_ceiling(peak: f64) -> f64 {
    if !peak.is_finite() || peak <= 0. {
        return 1.;
    }
    const STEPS: [f64; 6] = [1., 5., 10., 50., 100., 500.];
    let mut unit = 1024.0_f64;
    for _ in 0..6 {
        for &step in &STEPS {
            let candidate = step * unit;
            if candidate >= peak {
                return candidate;
            }
        }
        unit *= 1024.;
    }
    peak
}

/// Continuous display clock that trails wall-clock time by `DISPLAY_LAG_MS`, clamps to the
/// newest received sample so the curve never runs into empty space, and smoothly catches up
/// after transient jitter.
#[derive(Default)]
struct ChartClock {
    display_end: Option<f64>,
    last_tick: Option<Instant>,
}

impl ChartClock {
    fn current_or_fallback(&self) -> f64 {
        self.display_end
            .unwrap_or_else(|| traffic::now_mono_ms() - DISPLAY_LAG_MS)
    }

    fn reset(&mut self) {
        self.display_end = None;
        self.last_tick = None;
    }

    /// Returns `(display_end_ms, keep_animating)`.
    fn advance(
        &mut self,
        now_ms: f64,
        now_inst: Instant,
        latest_ts: Option<f64>,
        has_curve: bool,
        live_allowed: bool,
        reduce_motion: bool,
    ) -> (Option<f64>, bool) {
        let Some(latest) = latest_ts else {
            self.reset();
            return (None, false);
        };
        if reduce_motion {
            self.display_end = Some(latest);
            self.last_tick = Some(now_inst);
            return (Some(latest), false);
        }

        let fresh = now_ms - latest <= STALE_MS;
        let raw_end = now_ms - DISPLAY_LAG_MS;
        let target = if fresh && live_allowed {
            raw_end.min(latest)
        } else {
            latest
        };

        let dt = self
            .last_tick
            .map_or(0., |prev| now_inst.duration_since(prev).as_secs_f64())
            .clamp(0., 0.25);
        self.last_tick = Some(now_inst);

        let end = match self.display_end {
            None => target,
            Some(prev) => {
                let diff = target - prev;
                if diff.abs() > SNAP_JUMP_MS {
                    target
                } else if diff <= 0. {
                    prev
                } else if raw_end <= latest && diff <= dt * 1_500. + 2. {
                    // Steady-state vsync frame: exact 1.0x real-time velocity.
                    target
                } else {
                    // Catching up smoothly after a delayed sample arrived.
                    let alpha = 1. - (-dt / CATCHUP_TAU_SECS).exp();
                    let next = prev + diff * alpha;
                    if (target - next) < 0.25 { target } else { next }
                }
            }
        };
        self.display_end = Some(end);

        let settling = (target - end).abs() > 0.25;
        let keep_animating = live_allowed && has_curve && (fresh || settling);
        (Some(end), keep_animating)
    }
}

/// Log-space (geometric) Y-axis ceiling transition matching Argus's 420 ms ease-out curve.
#[derive(Default)]
struct SmoothScale {
    from: f64,
    to: f64,
    current: f64,
    started: Option<Instant>,
}

impl SmoothScale {
    fn sample(&mut self, target: f64, now: Instant, reduce_motion: bool) -> (f64, bool) {
        let target = target.max(1.);
        if self.current <= 0. || reduce_motion {
            self.from = target;
            self.to = target;
            self.current = target;
            self.started = None;
            return (target, false);
        }
        if (target - self.to).abs() > 1e-6 {
            self.from = self.current;
            self.to = target;
            self.started = Some(now);
        }
        let Some(started) = self.started else {
            self.current = self.to;
            return (self.to, false);
        };
        let t = (now.duration_since(started).as_secs_f64() / SCALE_TRANSITION.as_secs_f64())
            .clamp(0., 1.);
        let eased = ease_out_cubic(t);
        self.current = (self.from.ln() + (self.to.ln() - self.from.ln()) * eased).exp();
        if t >= 1. {
            self.current = self.to;
            self.started = None;
            (self.to, false)
        } else {
            (self.current, true)
        }
    }
}

/// Smooth linear `(lo, hi)` range transition for auto-ranged KPI sparklines.
#[derive(Default)]
struct SmoothRange {
    from: (f64, f64),
    to: (f64, f64),
    current: Option<(f64, f64)>,
    started: Option<Instant>,
}

impl SmoothRange {
    fn sample(&mut self, target: (f64, f64), now: Instant, reduce_motion: bool) -> ((f64, f64), bool) {
        let Some(cur) = self.current else {
            self.from = target;
            self.to = target;
            self.current = Some(target);
            self.started = None;
            return (target, false);
        };
        if reduce_motion {
            self.from = target;
            self.to = target;
            self.current = Some(target);
            self.started = None;
            return (target, false);
        }
        if (target.0 - self.to.0).abs() > 1e-6 || (target.1 - self.to.1).abs() > 1e-6 {
            self.from = cur;
            self.to = target;
            self.started = Some(now);
        }
        let Some(started) = self.started else {
            self.current = Some(self.to);
            return (self.to, false);
        };
        let t = (now.duration_since(started).as_secs_f64() / SPARK_RANGE_TRANSITION.as_secs_f64())
            .clamp(0., 1.);
        let e = ease_out_cubic(t);
        let val = (
            self.from.0 + (self.to.0 - self.from.0) * e,
            self.from.1 + (self.to.1 - self.from.1) * e,
        );
        self.current = Some(val);
        if t >= 1. {
            self.current = Some(self.to);
            self.started = None;
            (self.to, false)
        } else {
            (val, true)
        }
    }
}

/// Split real samples into contiguous runs (breaking on `None` or gaps > `GAP_MS`) and project
/// visible points—plus one neighbor past each edge for stable tangents—into pixel coordinates.
fn time_segments(
    history: &[traffic::Point],
    bounds: Bounds<Pixels>,
    baseline: Pixels,
    height: Pixels,
    (win_start, win_end): (f64, f64),
    (lo, hi): (f64, f64),
) -> Vec<Vec<Point<Pixels>>> {
    let time_span = (win_end - win_start).max(1.);
    let val_span = (hi - lo).max(f64::EPSILON);

    // Split raw history into continuous runs of finite real-timestamp samples.
    let mut raw_runs: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut cur: Vec<(f64, f64)> = Vec::new();
    for &(ts, sample) in history {
        if let Some(value) = sample.filter(|v| v.is_finite())
            && ts >= REAL_TS_FLOOR
        {
            let t = ts as f64;
            if let Some(&(prev_t, _)) = cur.last()
                && (t < prev_t || t - prev_t > GAP_MS)
            {
                raw_runs.push(std::mem::take(&mut cur));
            }
            cur.push((t, value));
        } else if !cur.is_empty() {
            raw_runs.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        raw_runs.push(cur);
    }

    let mut lines = Vec::new();
    for run in raw_runs {
        if run.is_empty() {
            continue;
        }
        // Keep all points inside [win_start, win_end] plus 1 neighbor on each side so cubic
        // tangents and edge crossings stay continuous as points enter/exit the clipped viewport.
        let first_in = run.partition_point(|&(t, _)| t < win_start);
        let after_in = run.partition_point(|&(t, _)| t <= win_end);
        let start = first_in.saturating_sub(1);
        let end = (after_in + 1).min(run.len());
        if start >= end {
            continue;
        }
        let slice = &run[start..end];
        if slice.last().unwrap().0 < win_start || slice[0].0 > win_end {
            continue;
        }
        let mut pts = Vec::with_capacity(slice.len());
        for &(t, value) in slice {
            let x_ratio = ((t - win_start) / time_span) as f32;
            let y_ratio = ((value - lo) / val_span).clamp(0., 1.) as f32;
            pts.push(point(
                bounds.origin.x + bounds.size.width * x_ratio,
                baseline - height * y_ratio,
            ));
        }
        lines.push(pts);
    }
    lines
}

/// Fritsch-Carlson monotone cubic tangents (dy/dx) for a polyline with non-decreasing x.
fn monotone_tangents(pts: &[Point<Pixels>]) -> Vec<f32> {
    let n = pts.len();
    if n < 2 {
        return vec![0.; n];
    }
    let mut dx = vec![0.0_f32; n - 1];
    let mut slope = vec![0.0_f32; n - 1];
    for i in 0..n - 1 {
        let d = f32::from(pts[i + 1].x - pts[i].x);
        dx[i] = d;
        slope[i] = if d > 1e-3 {
            f32::from(pts[i + 1].y - pts[i].y) / d
        } else {
            0.
        };
    }

    let mut m = vec![0.0_f32; n];
    m[0] = slope[0];
    m[n - 1] = slope[n - 2];
    for i in 1..n - 1 {
        if slope[i - 1] * slope[i] <= 0. {
            m[i] = 0.;
        } else {
            let w1 = 2. * dx[i] + dx[i - 1];
            let w2 = dx[i] + 2. * dx[i - 1];
            m[i] = (w1 + w2) / (w1 / slope[i - 1] + w2 / slope[i]);
        }
    }

    // Clamp tangents to preserve strict monotonicity between every consecutive pair.
    for i in 0..n - 1 {
        let s = slope[i];
        if s.abs() <= 1e-6 {
            m[i] = 0.;
            m[i + 1] = 0.;
        } else {
            let alpha = m[i] / s;
            let beta = m[i + 1] / s;
            let mag = alpha.hypot(beta);
            if mag > 3. {
                let scale = 3. / mag;
                m[i] = scale * alpha * s;
                m[i + 1] = scale * beta * s;
            }
        }
    }
    m
}

/// Trace a Fritsch-Carlson monotone cubic spline through `line` (assumed already moved to `line[0]`).
fn trace_monotone(path: &mut PathBuilder, line: &[Point<Pixels>]) {
    if line.len() < 2 {
        return;
    }
    if line.len() == 2 {
        path.line_to(line[1]);
        return;
    }
    let m = monotone_tangents(line);
    for i in 0..line.len() - 1 {
        let p0 = line[i];
        let p1 = line[i + 1];
        let dx = f32::from(p1.x - p0.x);
        if dx <= 1e-3 {
            path.line_to(p1);
            continue;
        }
        let step = dx / 3.;
        let c1 = point(p0.x + px(step), p0.y + px(m[i] * step));
        let c2 = point(p1.x - px(step), p1.y - px(m[i + 1] * step));
        path.cubic_bezier_to(p1, c1, c2);
    }
}

/// Stroke each run, with a soft area down to `floor` underneath.
fn paint_series(
    window: &mut Window,
    lines: Vec<Vec<Point<Pixels>>>,
    floor: Pixels,
    color: Hsla,
    area: f32,
) {
    for line in lines {
        let Some((&first, rest)) = line.split_first() else {
            continue;
        };
        if rest.is_empty() {
            window.paint_quad(fill(
                Bounds::new(first - point(px(1.5), px(1.5)), size(px(3.), px(3.))),
                color,
            ));
            continue;
        }
        let last = *rest.last().unwrap_or(&first);
        let mut shade = PathBuilder::fill();
        shade.move_to(point(first.x, floor));
        shade.line_to(first);
        trace_monotone(&mut shade, &line);
        shade.line_to(point(last.x, floor));
        shade.close();
        if let Ok(path) = shade.build() {
            window.paint_path(path, with_alpha(color, area));
        }
        let mut stroke = PathBuilder::stroke(px(1.5));
        stroke.move_to(first);
        trace_monotone(&mut stroke, &line);
        if let Ok(path) = stroke.build() {
            window.paint_path(path, color);
        }
    }
}

fn live_animation_allowed(cx: &App) -> bool {
    lifecycle::visible(cx)
        && nav::current(cx) == Page::Overview
        && lifecycle::core_running(cx)
        && traffic::entity(cx).read(cx).state == SocketState::Open
}

/// Retained view for the main Overview download/upload traffic chart.
pub(super) struct TrafficChart {
    clock: ChartClock,
    scale: SmoothScale,
    paused: Option<(Vec<traffic::Point>, Vec<traffic::Point>, f64)>,
}

impl TrafficChart {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        cx.observe(&traffic::entity(cx), |_, _, cx| cx.notify()).detach();
        cx.observe(&nav::entity(cx), |_, _, cx| cx.notify()).detach();
        cx.observe(&crate::prefs::prefs(cx), |_, _, cx| cx.notify()).detach();
        cx.subscribe(&lifecycle::entity(cx), |chart, _, ev: &lifecycle::CoreEvent, cx| {
            if matches!(
                ev,
                lifecycle::CoreEvent::Down { .. }
                    | lifecycle::CoreEvent::Restarted
                    | lifecycle::CoreEvent::EndpointChanged { .. }
            ) {
                chart.clock.reset();
            }
            cx.notify();
        })
        .detach();
        Self {
            clock: ChartClock::default(),
            scale: SmoothScale::default(),
            paused: None,
        }
    }

    pub(super) fn current_display_end(&self) -> f64 {
        self.clock.current_or_fallback()
    }

    pub(super) fn set_paused(
        &mut self,
        snapshot: Option<(Vec<traffic::Point>, Vec<traffic::Point>, f64)>,
        cx: &mut Context<Self>,
    ) {
        self.paused = snapshot;
        if self.paused.is_none() {
            self.clock.last_tick = None;
        }
        cx.notify();
    }
}

impl Render for TrafficChart {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::tk(cx);
        let now_inst = Instant::now();
        let now_ms = traffic::now_mono_ms();
        let reduce_motion = cx.reduce_motion();

        let (down, up, win_end, clock_animating) = if let Some((d, u, frozen)) = &self.paused {
            (d.clone(), u.clone(), Some(*frozen), false)
        } else {
            let store = traffic::entity(cx);
            let tr = store.read(cx);
            let down = tr.down_hist.clone();
            let up = tr.up_hist.clone();
            let latest = match (latest_sample_ts(&down), latest_sample_ts(&up)) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let has_curve = has_multiple_samples(&down) || has_multiple_samples(&up);
            let live_allowed = live_animation_allowed(cx);
            let (end, anim) =
                self.clock
                    .advance(now_ms, now_inst, latest, has_curve, live_allowed, reduce_motion);
            (down, up, end, anim)
        };

        let win_end = win_end.unwrap_or(now_ms - DISPLAY_LAG_MS);
        let win_start = win_end - WINDOW_MS;
        let top = visible_peak(&down, win_start, win_end)
            .max(visible_peak(&up, win_start, win_end));
        let target_max = rate_ceiling(top);
        let (display_max, scale_animating) = if top > 0. {
            self.scale.sample(target_max, now_inst, reduce_motion)
        } else {
            self.scale = SmoothScale::default();
            (1., false)
        };

        if clock_animating || (scale_animating && self.paused.is_none()) {
            window.request_animation_frame();
        }

        let axis = |text: String| {
            ui::mono(
                div()
                    .absolute()
                    .text_size(px(10.))
                    .text_color(t.faint)
                    .child(text),
            )
        };

        div()
            .relative()
            .flex_1()
            .min_h(px(PLOT_MIN_H))
            .w_full()
            .child(
                canvas(
                    |_, _, _| (),
                    move |b, _, window, _| {
                        let height = (b.size.height - px(2. * PLOT_PAD)).max(px(1.));
                        let baseline = b.origin.y + b.size.height - px(PLOT_PAD);
                        let grid = with_alpha(t.line, 0.6);
                        for ratio in [1., 0.5] {
                            let y = baseline - height * ratio;
                            window.paint_quad(fill(
                                Bounds::new(point(b.origin.x, y), size(b.size.width, px(1.))),
                                grid,
                            ));
                        }
                        window.paint_quad(fill(
                            Bounds::new(point(b.origin.x, baseline), size(b.size.width, px(1.))),
                            t.line,
                        ));

                        let clip = Bounds::new(
                            point(b.origin.x, baseline - height - px(3.)),
                            size(b.size.width, height + px(6.)),
                        );
                        let time_win = (win_start, win_end);
                        let range = (0., display_max);
                        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                            paint_series(
                                window,
                                time_segments(&down, b, baseline, height, time_win, range),
                                baseline,
                                t.down,
                                0.16,
                            );
                            paint_series(
                                window,
                                time_segments(&up, b, baseline, height, time_win, range),
                                baseline,
                                t.up,
                                0.12,
                            );
                        });
                    },
                )
                // Absolute: a percentage height would resolve to 0 inside the flex-grown parent.
                .absolute()
                .inset_0(),
            )
            .when(top > 0., |d| {
                d.child(
                    axis(ui::fmt_speed(target_max))
                        .right_0()
                        .top(px(PLOT_PAD - 15.)),
                )
                .child(
                    axis(ui::fmt_speed(target_max / 2.))
                        .right_0()
                        .bottom(relative(0.5))
                        .mb(px(3.)),
                )
            })
            .child(axis("60 秒前".into()).left_0().bottom_0())
            .child(axis("现在".into()).right_0().bottom_0())
    }
}

#[derive(Clone, Copy)]
pub(super) enum SparkMetric {
    Down,
    Up,
    Connections,
    Memory,
}

/// Retained view for a single KPI card trend line.
pub(super) struct SparkChart {
    metric: SparkMetric,
    clock: ChartClock,
    range: SmoothRange,
    paused: Option<(Vec<traffic::Point>, f64)>,
}

impl SparkChart {
    pub(super) fn new(metric: SparkMetric, cx: &mut Context<Self>) -> Self {
        cx.observe(&traffic::entity(cx), |_, _, cx| cx.notify()).detach();
        cx.observe(&nav::entity(cx), |_, _, cx| cx.notify()).detach();
        cx.observe(&crate::prefs::prefs(cx), |_, _, cx| cx.notify()).detach();
        cx.subscribe(&lifecycle::entity(cx), |chart, _, ev: &lifecycle::CoreEvent, cx| {
            if matches!(
                ev,
                lifecycle::CoreEvent::Down { .. }
                    | lifecycle::CoreEvent::Restarted
                    | lifecycle::CoreEvent::EndpointChanged { .. }
            ) {
                chart.clock.reset();
            }
            cx.notify();
        })
        .detach();
        Self {
            metric,
            clock: ChartClock::default(),
            range: SmoothRange::default(),
            paused: None,
        }
    }

    pub(super) fn set_paused(
        &mut self,
        snapshot: Option<(Vec<traffic::Point>, f64)>,
        cx: &mut Context<Self>,
    ) {
        self.paused = snapshot;
        if self.paused.is_none() {
            self.clock.last_tick = None;
        }
        cx.notify();
    }

    fn color(&self, cx: &App) -> Hsla {
        let t = ui::tk(cx);
        match self.metric {
            SparkMetric::Down => t.down,
            SparkMetric::Up => t.up,
            SparkMetric::Connections => t.accent,
            SparkMetric::Memory => t.ok,
        }
    }

    fn live_history(&self, cx: &App) -> Vec<traffic::Point> {
        let store = traffic::entity(cx);
        let tr = store.read(cx);
        match self.metric {
            SparkMetric::Down => tr.down_hist.clone(),
            SparkMetric::Up => tr.up_hist.clone(),
            SparkMetric::Connections => tr.conn_hist.clone(),
            SparkMetric::Memory => tr.mem_hist.clone(),
        }
    }
}

fn spark_target_range(history: &[traffic::Point], win_start: f64, win_end: f64) -> (f64, f64) {
    let (lo, hi) = real_samples(history)
        .filter(|&(ts, _)| ts >= win_start - 1_500. && ts <= win_end + 1_500.)
        .map(|(_, v)| v)
        .fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
    if lo > hi {
        (0., 1.)
    } else if hi - lo <= hi.abs() * 0.02 + f64::EPSILON {
        let pad = hi.abs().max(1.);
        (hi - pad, hi + pad)
    } else {
        (lo, hi)
    }
}

impl Render for SparkChart {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = self.color(cx);
        let now_inst = Instant::now();
        let now_ms = traffic::now_mono_ms();
        let reduce_motion = cx.reduce_motion();

        let (history, win_end, clock_animating) = if let Some((h, frozen)) = &self.paused {
            (h.clone(), Some(*frozen), false)
        } else {
            let history = self.live_history(cx);
            let latest = latest_sample_ts(&history);
            let has_curve = has_multiple_samples(&history);
            let live_allowed = live_animation_allowed(cx);
            let (end, anim) =
                self.clock
                    .advance(now_ms, now_inst, latest, has_curve, live_allowed, reduce_motion);
            (history, end, anim)
        };

        let win_end = win_end.unwrap_or(now_ms - DISPLAY_LAG_MS);
        let win_start = win_end - WINDOW_MS;
        let target_range = spark_target_range(&history, win_start, win_end);
        let (range, range_animating) = self.range.sample(target_range, now_inst, reduce_motion);

        if clock_animating || (range_animating && self.paused.is_none()) {
            window.request_animation_frame();
        }

        canvas(
            |_, _, _| (),
            move |b, _, window, _| {
                let floor = b.origin.y + b.size.height;
                let baseline = floor - px(2.);
                window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                    paint_series(
                        window,
                        time_segments(
                            &history,
                            b,
                            baseline,
                            b.size.height - px(4.),
                            (win_start, win_end),
                            range,
                        ),
                        floor,
                        color,
                        0.14,
                    );
                });
            },
        )
        .w(px(super::SPARK_W))
        .h(px(36.))
        .flex_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_ceiling_picks_clean_binary_steps() {
        assert_eq!(rate_ceiling(0.), 1.);
        assert_eq!(rate_ceiling(500.), 1024.);
        assert_eq!(rate_ceiling(1024.), 1024.);
        assert_eq!(rate_ceiling(1025.), 5. * 1024.);
        assert_eq!(rate_ceiling(120. * 1024.), 500. * 1024.);
        assert_eq!(rate_ceiling(2.5 * 1024. * 1024.), 5. * 1024. * 1024.);
        assert_eq!(rate_ceiling(150. * 1024. * 1024.), 500. * 1024. * 1024.);
    }

    #[test]
    fn monotone_tangents_never_overshoot_extrema() {
        let pts = vec![
            point(px(0.), px(100.)),
            point(px(10.), px(100.)),
            point(px(20.), px(10.)),
            point(px(30.), px(100.)),
            point(px(40.), px(100.)),
        ];
        let m = monotone_tangents(&pts);
        // Flat segments and sharp peaks/valleys must have zero slope to prevent overshoot.
        assert_eq!(m[0], 0.);
        assert_eq!(m[1], 0.);
        assert_eq!(m[2], 0.);
        assert_eq!(m[3], 0.);
        assert_eq!(m[4], 0.);
    }

    #[test]
    fn chart_clock_glides_at_realtime_and_freezes_when_stale() {
        let mut clock = ChartClock::default();
        let t0 = Instant::now();
        let base = 1_700_000_000_000.0;
        let latest = base + 5_000.;

        // Steady-state: now - lag <= latest -> exact real-time velocity.
        let (end1, anim1) = clock.advance(base + 5_200., t0, Some(latest), true, true, false);
        assert_eq!(end1, Some(base + 5_200. - DISPLAY_LAG_MS));
        assert!(anim1);

        let t1 = t0 + Duration::from_millis(8);
        let (end2, anim2) = clock.advance(base + 5_208., t1, Some(latest), true, true, false);
        assert_eq!(end2, Some(base + 5_208. - DISPLAY_LAG_MS));
        assert!(anim2);

        // Stale sample (> STALE_MS old) -> smoothly glides to the final sample, then stops.
        let mut t = t1;
        let mut anim = true;
        let mut end = end2.unwrap();
        for _ in 0..120 {
            t += Duration::from_millis(16);
            let (next_end, next_anim) =
                clock.advance(latest + STALE_MS + 500., t, Some(latest), true, true, false);
            end = next_end.unwrap();
            anim = next_anim;
            if !anim {
                break;
            }
        }
        assert!((end - latest).abs() < 1.);
        assert!(!anim);
    }

    #[test]
    fn smooth_scale_interpolates_geometrically() {
        let mut scale = SmoothScale::default();
        let t0 = Instant::now();
        let (v0, a0) = scale.sample(100., t0, false);
        assert_eq!(v0, 100.);
        assert!(!a0);

        let (v1, a1) = scale.sample(10_000., t0, false);
        assert!((v1 - 100.).abs() < 1e-6);
        assert!(a1);

        let (vmid, amid) = scale.sample(10_000., t0 + Duration::from_millis(210), false);
        assert!(vmid > 100. && vmid < 10_000.);
        assert!(amid);

        let (vend, aend) = scale.sample(10_000., t0 + Duration::from_millis(450), false);
        assert_eq!(vend, 10_000.);
        assert!(!aend);
    }
}
