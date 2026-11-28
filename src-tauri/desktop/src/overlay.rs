//! Window-level overlays rendered above every page: modal stack, command
//! palette and the bottom-right toast stack.

use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Subscription, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    palette,
    state::{
        modal::{self, ConfirmOpts, ModalKind},
        toast::{self, ToastKind},
    },
    theme::with_alpha,
    ui::{self, MONO, tk},
};

pub struct Overlay {
    _subs: Vec<Subscription>,
}

impl Overlay {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subs = vec![
            cx.observe(&toast::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&modal::entity(cx), |_, _, cx| cx.notify()),
            cx.observe(&palette::entity(cx), |_, _, cx| cx.notify()),
        ];
        Overlay { _subs: subs }
    }
}

fn card(width: f32, cx: &App) -> gpui::Stateful<gpui::Div> {
    let t = tk(cx);
    div()
        .id("modal-card")
        .occlude()
        .w(px(width))
        .max_w_full()
        .max_h(gpui::relative(0.86))
        .flex()
        .flex_col()
        .bg(t.panel)
        .border_1()
        .border_color(t.line2)
        .rounded(px(16.))
        .shadow_lg()
        .overflow_hidden()
}

fn confirm_card(id: u64, o: &ConfirmOpts, cx: &App) -> AnyElement {
    let t = tk(cx);
    let link = o.link.clone();
    let confirm = ui::btn(("confirm-ok", id))
        .label(o.confirm.clone())
        .map(|b| if o.danger { b.danger() } else { b.primary() })
        .on_click(move |_, window, cx| {
            modal::resolve(cx, id, true);
            crate::shell::refocus(window, cx);
        });
    let cancel = ui::btn(("confirm-cancel", id)).label(o.cancel.clone()).on_click(move |_, window, cx| {
        modal::resolve(cx, id, false);
        crate::shell::refocus(window, cx);
    });
    card(420., cx)
        .p(px(20.))
        .gap(px(12.))
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(o.title.clone()),
        )
        .when_some(o.message.clone(), |d, m| {
            d.child(div().text_size(px(13.)).text_color(t.muted).line_height(px(20.)).child(m))
        })
        .when(!o.details.is_empty(), |d| {
            d.child(
                ui::col()
                    .gap(px(6.))
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(t.raised)
                    .children(o.details.iter().map(|det| {
                        ui::row()
                            .items_start()
                            .gap(px(12.))
                            .text_size(px(12.))
                            .child(div().w(px(72.)).flex_none().text_color(t.faint).child(det.label.clone()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(t.text)
                                    .when(det.mono, |d| d.font_family(MONO))
                                    .child(det.value.clone()),
                            )
                    })),
            )
        })
        .when_some(o.warning.clone(), |d, w| {
            d.child(
                ui::row()
                    .items_start()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(10.))
                    .bg(with_alpha(t.warn, 0.12))
                    .text_size(px(12.))
                    .text_color(t.warn)
                    .child(ui::icon("triangle-alert", 14., t.warn))
                    .child(div().flex_1().child(w)),
            )
        })
        .child(
            ui::row()
                .gap(px(8.))
                .pt(px(4.))
                .when_some(link, |d, (label, f)| {
                    d.child(ui::btn(("confirm-link", id)).ghost().small().label(label).on_click(move |_, w, cx| f(w, cx)))
                })
                .child(div().flex_1())
                .child(cancel)
                .child(confirm),
        )
        .into_any_element()
}

fn toast_item(item: &toast::Toast, cx: &App) -> gpui::Stateful<gpui::Div> {
    let t = tk(cx);
    let id = item.id;
    let (icon, color) = match item.kind {
        ToastKind::Info => ("info", t.accent),
        ToastKind::Error => ("circle-alert", t.err),
    };
    let frac = if item.duration_ms == 0 { 0. } else { item.remaining_ms as f32 / item.duration_ms as f32 };
    div()
        .id(("toast", id))
        .occlude()
        .relative()
        .w(px(340.))
        .bg(t.panel)
        .border_1()
        .border_color(t.line2)
        .rounded(px(12.))
        .shadow_lg()
        .overflow_hidden()
        .on_hover(move |hovered, _, cx| toast::set_paused(cx, id, *hovered))
        .child(
            ui::row()
                .items_start()
                .gap(px(10.))
                .pl(px(14.))
                .pr(px(8.))
                .py(px(12.))
                .child(div().pt(px(1.)).child(ui::icon(icon, 16., color)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(t.text)
                        .child(item.message.clone()),
                )
                .child(
                    ui::btn(("toast-close", id))
                        .ghost()
                        .small()
                        .icon("x")
                        .on_click(move |_, _, cx| toast::remove(cx, id)),
                ),
        )
        .child(
            // Inset from the rounded corners: gpui clips overflow to a rectangle.
            div()
                .absolute()
                .left(px(12.))
                .right(px(12.))
                .bottom(px(1.))
                .h(px(2.))
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(frac))
                        .rounded_full()
                        .bg(with_alpha(color, 0.7)),
                ),
        )
}

impl Render for Overlay {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let modals: Vec<AnyElement> = {
            let stack = &modal::entity(cx).read(cx).stack;
            stack
                .iter()
                .map(|m| {
                    let id = m.id;
                    let body = match &m.kind {
                        ModalKind::Confirm(o, _) => confirm_card(id, o, cx),
                        ModalKind::Custom { view, width, .. } => {
                            card(*width, cx).child(view.clone()).into_any_element()
                        }
                    };
                    let scrim = div()
                        .id(("modal-scrim", id))
                        .occlude()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(px(24.))
                        .pb(px(24.))
                        .bg(with_alpha(gpui::black(), 0.38))
                        .on_click(move |_, window, cx| {
                            let top = modal::entity(cx).read(cx).stack.last().map(|m| m.id);
                            if top == Some(id) {
                                modal::dismiss_top(window, cx);
                            }
                        })
                        .child(body);
                    crate::motion::pop(scrim, ("modal-in", id), 24.).into_any_element()
                })
                .collect()
        };
        let toasts = toast::entity(cx).read(cx).items.clone();
        let palette_open = palette::is_open(cx);
        div()
            .absolute()
            .inset_0()
            .children(modals)
            .when(palette_open, |d| d.child(palette::entity(cx)))
            .when(!toasts.is_empty(), |d| {
                d.child(
                    ui::col()
                        .absolute()
                        .right(px(16.))
                        .bottom(px(16.))
                        .gap(px(8.))
                        .items_end()
                        .children(toasts.iter().map(|i| {
                            crate::motion::enter_x(toast_item(i, cx), ("toast-in", i.id), crate::motion::POP_MS, 28.)
                        })),
                )
            })
    }
}
