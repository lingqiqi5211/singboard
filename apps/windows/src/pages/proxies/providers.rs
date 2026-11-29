//! 代理集 tab: provider cards with subscription info, latency dots and per-provider actions.

use std::time::Duration;

use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, InteractiveElement, IntoElement,
    ParentElement, StatefulInteractiveElement, Styled, Transformation, Window, canvas, div,
    prelude::FluentBuilder, px, radians, svg,
};

use super::{Proxies, contains, parts, testing};
use crate::{
    motion, prefs,
    state::{appcfg, clash::ProxyProvider},
    theme::with_alpha,
    ui::{self, tk},
};

/// `Expire` (seconds) → local date "2027-09-01", 0 → "无期限" (Vue `formatExpire`).
fn expire_label(expire: f64) -> String {
    let secs = expire as i64;
    expire_date(expire, crate::native::local_offset_secs(secs))
}

fn expire_date(expire: f64, offset_secs: i64) -> String {
    if expire <= 0. {
        "无期限".into()
    } else {
        appcfg::iso_from_ms((expire as i64 + offset_secs) * 1000)
            .chars()
            .take(10)
            .collect()
    }
}

/// The per-card check button; it shows `done/total` while the provider is being tested.
fn check_button(provider: &str, progress: Option<(usize, usize)>) -> ui::Btn {
    let button = ui::btn(ElementId::Name(
        format!("proxy-provider-check-{provider}").into(),
    ))
    .ghost()
    .small()
    .icon("zap");
    match progress {
        Some((done, total)) => button.label(format!("{done}/{total}")),
        None => button,
    }
}

impl Proxies {
    pub(super) fn providers_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tk(cx);
        let providers: Vec<_> = self
            .providers
            .iter()
            .filter(|p| {
                contains(&p.name, &self.query)
                    || p.proxies.iter().any(|n| contains(&n.name, &self.query))
            })
            .collect();
        let all: Vec<_> = self.providers.iter().map(|p| p.name.clone()).collect();
        let check = all.clone();
        let busy = self.loading || !self.provider_work.is_empty() || all.is_empty();
        let checking = self
            .providers
            .iter()
            .filter_map(|p| self.batch_progress(&testing::provider_batch(&p.name)))
            .fold(None, |sum: Option<(usize, usize)>, (done, total)| {
                let (d, t) = sum.unwrap_or_default();
                Some((d + done, t + total))
            });
        let width = window.viewport_size().width - px(crate::shell::SIDEBAR_W + 56. + 40.);
        let columns = (((width + px(8.)) / px(198.)) as usize).max(1);
        let scroller = ui::col()
            .id("proxy-providers")
            .overflow_y_scroll()
            .track_scroll(self.provider_scroll.handle())
            .flex_1()
            .min_h_0()
            .px(px(28.))
            .pt(px(8.))
            .pb(px(28.))
            .gap(px(12.))
            .child(
                ui::row()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .text_color(t.muted)
                            .child(format!(
                                "{} 个代理集 · 共 {} 个节点",
                                providers.len(),
                                providers.iter().map(|p| p.proxies.len()).sum::<usize>()
                            )),
                    )
                    .child(
                        ui::btn("proxy-providers-check")
                            .icon("zap")
                            .label(match checking {
                                Some((done, total)) => format!("测速中 {done}/{total}"),
                                None => "全部健康检查".into(),
                            })
                            .disabled(busy || checking.is_some() || !self.queue_restored)
                            .on_click(cx.listener(move |p, _, _, cx| {
                                p.check_providers(check.clone(), cx)
                            })),
                    )
                    .child(
                        ui::btn("proxy-providers-update")
                            .primary()
                            .icon("refresh-cw")
                            .label("全部更新")
                            .disabled(busy)
                            .on_click(cx.listener(move |p, _, _, cx| {
                                p.update_providers(all.clone(), cx)
                            })),
                    ),
            )
            .when(self.providers.is_empty(), |d| {
                d.child(ui::empty_state(
                    "layers",
                    "暂无代理集",
                    Some("配置中的代理集（proxy providers）会显示在这里。".into()),
                    cx,
                ))
            })
            .when(providers.is_empty() && !self.providers.is_empty(), |d| {
                d.child(ui::empty_state("search", "没有匹配的代理集", None, cx))
            })
            .children(providers.into_iter().enumerate().map(|(ix, provider)| {
                parts::stagger(
                    self.provider_card(provider, columns, cx),
                    ElementId::Name(format!("proxy-provider-in-{}", provider.name).into()),
                    ix,
                )
            }));
        ui::col()
            .flex_1()
            .min_h_0()
            .child(self.provider_scroll.driver())
            .child(scroller)
            .into_any_element()
    }

    /// Plays the collapse of `name`'s node grid, then drops back to the plain dots.
    fn fold(&mut self, name: String, cx: &mut Context<Self>) {
        self.fold_gen += 1;
        let generation = self.fold_gen;
        self.folding.insert(name.clone(), generation);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor
                .timer(Duration::from_millis(motion::COLLAPSE_MS + 40))
                .await;
            this.update(cx, |p, cx| {
                if p.folding.get(&name) == Some(&generation) {
                    p.folding.remove(&name);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn provider_card(&self, p: &ProxyProvider, columns: usize, cx: &mut Context<Self>) -> Div {
        let t = tk(cx);
        let expanded = self.expanded.contains(&p.name) || !self.query.is_empty();
        let toggle = p.name.clone();
        let check = p.name.clone();
        let update = p.name.clone();
        let busy = self.provider_work.contains(&p.name);
        let disabled = busy || self.loading;
        let progress = self.batch_progress(&testing::provider_batch(&p.name));
        let url = p
            .test_url
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.url(&p.name, cx));
        let delays: Vec<_> = p
            .proxies
            .iter()
            .map(|n| {
                (
                    n.name.as_str(),
                    self.delay(&n.name, &url),
                    self.is_testing(&n.name, &url),
                )
            })
            .collect();
        let tested = delays.iter().filter(|(_, d, _)| d.is_some()).count();
        let now = appcfg::now_ms();
        let updated = p
            .updated_at
            .as_deref()
            .and_then(testing::history_time)
            .map(|at| parts::ago(at, now));
        let usage = p.subscription_info.as_ref().filter(|i| i.total > 0.);

        let chevron = motion::slide(
            svg()
                .path("icons/chevron-right.svg")
                .size(px(14.))
                .flex_none()
                .text_color(t.faint),
            ElementId::Name(format!("proxy-provider-chev-{}", p.name).into()),
            if expanded { 90. } else { 0. },
            |s, deg| s.with_transformation(Transformation::rotate(radians(deg.to_radians()))),
        );
        let head = div()
            .id(ElementId::Name(format!("proxy-provider-{}", p.name).into()))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .cursor_pointer()
            .on_click(cx.listener(move |p, _, _, cx| {
                if p.expanded.remove(&toggle) {
                    p.fold(toggle.clone(), cx);
                } else {
                    p.expanded.insert(toggle.clone());
                    p.folding.remove(&toggle);
                }
                let mut names: Vec<_> = p.expanded.iter().cloned().collect();
                names.sort();
                prefs::set_ui(cx, super::EXPANDED_KEY, names);
                cx.notify();
            }))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(15.))
                    .child(p.name.clone()),
            )
            .child(ui::tag(p.vehicle_type.clone(), t.muted, cx))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(format!("{} 个节点 ({tested} 已测试)", p.proxies.len())),
            )
            .child(chevron);

        let meta = |icon: &'static str, text: String| {
            ui::row()
                .gap(px(5.))
                .child(ui::icon(icon, 12., t.faint))
                .child(text)
        };
        let info = ui::row()
            .flex_wrap()
            .gap_x(px(16.))
            .gap_y(px(6.))
            .text_size(px(12.))
            .text_color(t.muted)
            .when_some(usage, |d, info| {
                d.child(meta(
                    "clock-3",
                    format!("到期: {}", expire_label(info.expire)),
                ))
            })
            .when_some(updated, |d, ago| {
                d.child(meta("refresh-cw", format!("更新于 {ago}")))
            });

        let usage_row = usage.map(|info| {
            let used = info.upload + info.download;
            let ratio = (used / info.total).max(0.);
            let color = if ratio < 0.8 {
                t.accent
            } else if ratio < 0.95 {
                t.warn
            } else {
                t.err
            };
            ui::row()
                .gap(px(10.))
                .text_size(px(12.))
                .child(ui::icon("activity", 12., t.faint))
                .child(ui::mono(div()).text_color(t.text).child(format!(
                    "{} / {}",
                    ui::fmt_bytes(used),
                    ui::fmt_bytes(info.total)
                )))
                .child(
                    ui::mono(div())
                        .text_color(t.muted)
                        .child(format!("({:.2}%)", ratio * 100.)),
                )
                .child(
                    div()
                        .flex_1()
                        .max_w(px(260.))
                        .min_w(px(60.))
                        .h(px(6.))
                        .rounded_full()
                        .bg(with_alpha(t.muted, 0.14))
                        .child(
                            div()
                                .h_full()
                                .min_w(px(6.))
                                .w(gpui::relative(ratio.min(1.) as f32))
                                .rounded_full()
                                .bg(color),
                        ),
                )
        });

        let actions = ui::row()
            .flex_none()
            .gap(px(2.))
            .child(
                check_button(&p.name, progress)
                .tooltip(match progress {
                    Some((done, total)) => format!("测速中 {done}/{total}"),
                    None if busy => "处理中…".into(),
                    None => "健康检查".into(),
                })
                .disabled(disabled || progress.is_some() || !self.queue_restored)
                .on_click(cx.listener(move |p, _, _, cx| {
                    p.check_providers(vec![check.clone()], cx)
                })),
            )
            .when(!p.vehicle_type.eq_ignore_ascii_case("inline"), |d| {
                d.child(
                    ui::btn(ElementId::Name(
                        format!("proxy-provider-update-{}", p.name).into(),
                    ))
                    .ghost()
                    .small()
                    .icon("refresh-cw")
                    .tooltip(if busy { "处理中…" } else { "更新" })
                    .disabled(disabled)
                    .on_click(cx.listener(move |p, _, _, cx| {
                        p.update_providers(vec![update.clone()], cx)
                    })),
                )
            });

        let dots = ui::row()
            .flex_wrap()
            .gap(px(5.))
            .children(delays.iter().enumerate().map(|(i, (name, delay, testing))| {
                let tip = match delay {
                    _ if *testing => format!("{name}: 测速中"),
                    Some(ms) if *ms > 0 => format!("{name}: {ms} ms"),
                    Some(_) => format!("{name}: 超时"),
                    None => format!("{name}: 未测速"),
                };
                parts::latency_dot(*delay, 12., &t)
                    .when(*testing, |d| d.border_2().border_color(t.accent))
                    .id(ElementId::NamedInteger(
                        format!("proxy-provider-dot-{}", p.name).into(),
                        i as u64,
                    ))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    })
            }));

        let nodes: Vec<&str> = delays
            .iter()
            .map(|(n, _, _)| *n)
            .filter(|n| contains(n, &self.query) || contains(&p.name, &self.query))
            .collect();

        // Expanded: the node grid, measured so a collapse knows where it starts. Collapsing: the
        // grid clips down to the dots' height and fades while the dots fade in over it.
        let grid = |cx: &mut Context<Self>| {
            let sizes = self.grid_sizes.clone();
            let measured = p.name.clone();
            ui::col()
                .relative()
                .gap(px(8.))
                .children(self.node_rows(&nodes, &p.name, None, false, &url, columns, Some(0), cx))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            let size = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
                            sizes.borrow_mut().insert(measured, size);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
        };
        let folding = if expanded {
            None
        } else {
            self.folding
                .get(&p.name)
                .and_then(|g| Some((*g, *self.grid_sizes.borrow().get(&p.name)?)))
        };
        let body = if expanded {
            Some(
                motion::enter(
                    grid(cx),
                    ElementId::Name(format!("proxy-provider-grid-{}", p.name).into()),
                    motion::PAGE_MS,
                    4.,
                )
                .into_any_element(),
            )
        } else if let Some((generation, (width, height))) = folding {
            let id = |part: &str| {
                ElementId::Name(format!("proxy-provider-{part}-{}-{generation}", p.name).into())
            };
            let has_dots = !p.proxies.is_empty();
            let to = if has_dots { dots_height(p.proxies.len(), width) } else { 0. };
            Some(
                motion::fold(
                    div()
                        .relative()
                        .w_full()
                        .child(motion::fade_out(grid(cx), id("fold-grid")))
                        .when(has_dots, |d| {
                            d.child(motion::fade(
                                dots.absolute().top_0().left_0().w_full(),
                                id("fold-dots"),
                                motion::COLLAPSE_MS,
                            ))
                        }),
                    id("fold"),
                    height,
                    to,
                )
                .into_any_element(),
            )
        } else {
            (!p.proxies.is_empty()).then(|| dots.into_any_element())
        };

        ui::panel(cx)
            .px(px(18.))
            .py(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                ui::row()
                    .items_start()
                    .gap(px(12.))
                    .child(
                        ui::col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(8.))
                            .child(head)
                            .child(info)
                            .children(usage_row),
                    )
                    .child(actions),
            )
            .children(body)
    }
}

/// Height of the collapsed latency dots (12 px, 5 px gaps, wrapping) at `width`.
fn dots_height(count: usize, width: f32) -> f32 {
    let per_row = (((width + 5.) / 17.).floor() as usize).max(1);
    let rows = count.div_ceil(per_row) as f32;
    rows * 12. + (rows - 1.) * 5.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expire_labels() {
        assert_eq!(expire_date(0., 0), "无期限");
        assert_eq!(expire_date(1_819_756_800., 0), "2027-09-01");
        // 2027-08-31T16:00Z is already Sep 1 at UTC+8.
        assert_eq!(expire_date(1_819_728_000., 8 * 3600), "2027-09-01");
        assert_eq!(expire_date(1_819_728_000., 0), "2027-08-31");
    }
}
