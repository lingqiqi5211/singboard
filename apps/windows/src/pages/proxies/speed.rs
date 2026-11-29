//! Live ↓/↑ speed of the detail group, rendered as its own view so traffic ticks repaint
//! only this chip instead of the whole proxies page.

use gpui::{App, Context, IntoElement, ParentElement, Render, Styled, Window, div, px};

use crate::{
    pages::connections::feed,
    state::nav::{self, Page},
    theme::with_alpha,
    ui::{self, tk},
};

pub(super) struct GroupSpeed {
    group: Option<String>,
    shown: (f64, f64),
}

impl GroupSpeed {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        cx.observe(&feed::entity(cx), |s, _, cx| {
            if nav::current(cx) == Page::Proxies {
                s.refresh(cx);
            }
        })
        .detach();
        Self {
            group: None,
            shown: (0., 0.),
        }
    }

    pub(super) fn set_group(&mut self, group: Option<&str>, cx: &mut Context<Self>) {
        if self.group.as_deref() != group {
            self.group = group.map(str::to_owned);
            self.refresh(cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let speed = measure(self.group.as_deref(), cx);
        if speed != self.shown {
            self.shown = speed;
            cx.notify();
        }
    }
}

/// Summed ↓/↑ speed of active connections routed through `group`.
fn measure(group: Option<&str>, cx: &App) -> (f64, f64) {
    let Some(group) = group else {
        return (0., 0.);
    };
    feed::entity(cx)
        .read(cx)
        .snapshot
        .active
        .iter()
        .filter(|row| row.conn.chains.iter().any(|c| c == group))
        .fold((0., 0.), |(d, u), row| {
            (d + row.down_speed, u + row.up_speed)
        })
}

impl Render for GroupSpeed {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tk(cx);
        let (down, up) = self.shown;
        if down + up <= 0. {
            return div();
        }
        ui::mono(ui::row())
            .h(px(22.))
            .px(px(9.))
            .gap(px(5.))
            .rounded_full()
            .bg(with_alpha(t.muted, 0.10))
            .text_size(px(11.5))
            .text_color(t.text)
            .child(ui::icon("arrow-down", 11., t.down))
            .child(ui::fmt_speed(down))
            .child(div().w(px(4.)))
            .child(ui::icon("arrow-up", 11., t.up))
            .child(ui::fmt_speed(up))
    }
}
