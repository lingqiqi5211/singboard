//! Theme-aware traffic plots drawn directly from the shared history samples.

use gpui::{
    App, Bounds, Div, Hsla, IntoElement, ParentElement, PathBuilder, Pixels, Point, Styled, Window,
    canvas, div, fill, point, prelude::FluentBuilder, px, relative, size,
};

use crate::{state::traffic, theme::with_alpha, ui};

fn values(history: &[traffic::Point]) -> impl Iterator<Item = f64> + '_ {
    history
        .iter()
        .filter_map(|(_, value)| *value)
        .filter(|v| v.is_finite())
}

pub(super) fn peak(history: &[traffic::Point]) -> f64 {
    values(history).fold(0., f64::max)
}

/// Visible runs of samples mapped into `bounds`: `lo` sits on `baseline`, `hi` `height` above it.
fn segments(
    history: &[traffic::Point],
    bounds: Bounds<Pixels>,
    baseline: Pixels,
    height: Pixels,
    (lo, hi): (f64, f64),
) -> Vec<Vec<Point<Pixels>>> {
    let step = bounds.size.width / (history.len().saturating_sub(1).max(1) as f32);
    let span = (hi - lo).max(f64::EPSILON);
    let mut lines = Vec::new();
    let mut line = Vec::new();
    for (i, (_, sample)) in history.iter().enumerate() {
        if let Some(value) = sample.filter(|v| v.is_finite()) {
            let ratio = ((value - lo) / span).clamp(0., 1.) as f32;
            line.push(point(
                bounds.origin.x + step * i as f32,
                baseline - height * ratio,
            ));
        } else if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Smooth curve through `line`: quadratic segments between midpoints, points as controls.
fn trace(path: &mut PathBuilder, line: &[Point<Pixels>]) {
    for pair in line.windows(2) {
        let mid = point((pair[0].x + pair[1].x) / 2., (pair[0].y + pair[1].y) / 2.);
        path.curve_to(mid, pair[0]);
    }
    if let Some(&last) = line.last() {
        path.line_to(last);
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
        trace(&mut shade, &line);
        shade.line_to(point(last.x, floor));
        shade.close();
        if let Ok(path) = shade.build() {
            window.paint_path(path, with_alpha(color, area));
        }
        let mut stroke = PathBuilder::stroke(px(1.5));
        stroke.move_to(first);
        trace(&mut stroke, &line);
        if let Ok(path) = stroke.build() {
            window.paint_path(path, color);
        }
    }
}

/// Trend line for a KPI card. Scaled to its own range so flat series sit in the middle
/// instead of hugging an edge.
pub(super) fn spark(history: &[traffic::Point], color: Hsla) -> impl IntoElement {
    // Only the sampled stretch, so a fresh history still spans the full width.
    let first = history.iter().position(|p| p.1.is_some()).unwrap_or(0);
    let history = history[first..].to_vec();
    let (lo, hi) =
        values(&history).fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let range = if lo > hi {
        (0., 1.)
    } else if hi - lo <= hi.abs() * 0.02 + f64::EPSILON {
        let pad = hi.abs().max(1.);
        (hi - pad, hi + pad)
    } else {
        (lo, hi)
    };
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let floor = b.origin.y + b.size.height;
            let baseline = floor - px(2.);
            paint_series(
                window,
                segments(&history, b, baseline, b.size.height - px(4.), range),
                floor,
                color,
                0.14,
            );
        },
    )
    .w(px(super::SPARK_W))
    .h(px(36.))
    .flex_none()
}

/// Minimum height; the plot grows to fill its card.
const PLOT_MIN_H: f32 = 184.;
/// Room above the top grid line for its label and, equally, under the baseline for the time
/// axis. Keeping both equal puts the half-way grid line at exactly 50% of the plot height.
const PLOT_PAD: f32 = 20.;

/// Download and upload over the sampled stretch of the last minute (one sample a second),
/// both rising from a shared baseline. Unsampled time is left out rather than drawn empty.
pub(super) fn traffic(down: &[traffic::Point], up: &[traffic::Point], cx: &App) -> Div {
    let t = ui::tk(cx);
    let len = down.len().min(up.len());
    let start = (0..len)
        .find(|&i| down[i].1.is_some() || up[i].1.is_some())
        .unwrap_or(0)
        .min(len.saturating_sub(2));
    let down = down[start..len].to_vec();
    let up = up[start..len].to_vec();
    let span = down.len().saturating_sub(1);
    let top = peak(&down).max(peak(&up));
    let max = if top > 0. {
        let magnitude = 10f64.powf(top.log10().floor());
        (top / magnitude).ceil() * magnitude
    } else {
        1.
    };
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
                    let range = (0., max);
                    paint_series(
                        window,
                        segments(&down, b, baseline, height, range),
                        baseline,
                        t.down,
                        0.16,
                    );
                    paint_series(
                        window,
                        segments(&up, b, baseline, height, range),
                        baseline,
                        t.up,
                        0.12,
                    );
                },
            )
            // Absolute: a percentage height would resolve to 0 inside the flex-grown parent.
            .absolute()
            .inset_0(),
        )
        .when(top > 0., |d| {
            d.child(axis(ui::fmt_speed(max)).right_0().top(px(PLOT_PAD - 15.)))
                .child(
                    axis(ui::fmt_speed(max / 2.))
                        .right_0()
                        .bottom(relative(0.5))
                        .mb(px(3.)),
                )
        })
        .child(axis(format!("{span} 秒前")).left_0().bottom_0())
        .child(axis("现在".into()).right_0().bottom_0())
}
