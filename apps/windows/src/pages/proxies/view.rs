use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, HoverListenerMode, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};
use gpui_kit::component::input::Input;

use super::{Proxies, Sort, Tab, contains, is_builtin, manual, parts};
use crate::{
    motion, prefs,
    state::{
        clash::{Endpoint, Proxy},
        nav::{self, Page},
        service::{self, CoreState},
    },
    theme::with_alpha,
    ui::{self, tk},
};

const LIST_W: f32 = 296.;

fn group_kind(p: &Proxy) -> &str {
    match p.kind.to_ascii_lowercase().as_str() {
        "selector" => "手动",
        "urltest" => "自动",
        "fallback" => "故障转移",
        "loadbalance" | "load-balance" => "负载均衡",
        _ => &p.kind,
    }
}

fn eid(s: String) -> ElementId {
    ElementId::Name(s.into())
}

impl Proxies {
    fn on_key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match e.keystroke.key.as_str() {
            "escape" if self.edit.is_some() => {
                cx.stop_propagation();
                self.edit = None;
                cx.notify();
            }
            "enter" if self.edit.is_some() => {
                cx.stop_propagation();
                self.save_url(false, cx);
            }
            _ => {}
        }
    }

    /// Member latency buckets (fast, slow, bad, untested), ignoring built-in outbounds.
    fn member_counts(&self, group: &Proxy, url: &str, cx: &gpui::App) -> [usize; 4] {
        let t = tk(cx);
        let mut counts = [0; 4];
        for name in group.all.iter().flatten() {
            if self.node(name).is_some_and(is_builtin) {
                continue;
            }
            counts[parts::bucket(self.delay(name, url), &t)] += 1;
        }
        counts
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let t = tk(cx);
        ui::row()
            .px(px(28.))
            .pt(px(18.))
            .pb(px(14.))
            .gap(px(14.))
            .flex_wrap()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(18.))
                    .mr(px(4.))
                    .child("代理"),
            )
            .child(
                ui::row().gap(px(4.)).children(
                    [
                        (Tab::Groups, "代理组", self.groups().len()),
                        (Tab::Providers, "代理集", self.providers.len()),
                    ]
                    .into_iter()
                    .map(|(tab, label, count)| {
                        let on = self.tab == tab;
                        let pill = div()
                            .id(label)
                            .h(px(32.))
                            .px(px(14.))
                            .rounded_full()
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .text_size(px(14.))
                            .when(on, |d| d.font_weight(FontWeight::MEDIUM))
                            .when(!on, |d| d.hover(move |s| s.bg(t.hover).text_color(t.text)))
                            .on_click(cx.listener(move |p, _, _, cx| {
                                p.tab = tab;
                                cx.notify();
                            }))
                            .child(label)
                            .child(
                                ui::mono(div())
                                    .h(px(18.))
                                    .px(px(6.))
                                    .flex()
                                    .items_center()
                                    .rounded_full()
                                    .text_size(px(11.))
                                    .bg(if on {
                                        with_alpha(t.accent, 0.14)
                                    } else {
                                        with_alpha(t.muted, 0.12)
                                    })
                                    .text_color(if on { t.accent } else { t.faint })
                                    .child(count.to_string()),
                            );
                        motion::toggle(pill, eid(format!("proxy-tab-{label}")), on, move |d, ph| {
                            let k = ph.0.clamp(0., 1.);
                            d.bg(motion::mix(
                                ph,
                                with_alpha(t.accent_weak, 0.),
                                t.accent_weak,
                            ))
                            .text_color(parts::blend(t.muted, t.accent, k))
                        })
                    }),
                ),
            )
            .child(div().flex_1())
            .child(
                div().w(px(240.)).child(
                    Input::new(&self.search)
                        .prefix(ui::icon("search", 14., t.faint))
                        .suffix(ui::kbd("Ctrl F", cx))
                        .cleanable(true),
                ),
            )
    }

    fn group_row(&self, name: &str, proxy: &Proxy, on: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tk(cx);
        let current = proxy.now.as_deref().filter(|s| !s.is_empty());
        let url = self.url(name, cx);
        let counts = self.member_counts(proxy, &url, cx);
        let pill = current
            .filter(|c| !self.node(c).is_some_and(is_builtin))
            .map(|c| parts::latency_pill(self.delay(c, &url), self.is_testing(c, &url), cx));
        let (icon, hue) = parts::group_look(name, proxy, &t);
        let ink = t.accent_ink;
        let pick = name.to_string();
        let avatar = motion::toggle(
            div()
                .flex_none()
                .mt(px(1.))
                .size(px(32.))
                .rounded(px(10.))
                .flex()
                .items_center()
                .justify_center(),
            eid(format!("proxy-group-avatar-{name}")),
            on,
            move |d, ph| {
                let k = ph.0.clamp(0., 1.);
                d.bg(parts::blend(with_alpha(hue, 0.12), hue, k))
                    .child(ui::icon(icon, 16., parts::blend(hue, ink, k)))
            },
        );
        let row = div()
            .id(eid(format!("proxy-group-{name}")))
            .cursor_pointer()
            .rounded(px(12.))
            .px(px(10.))
            .py(px(9.))
            .flex()
            .items_start()
            .gap(px(10.))
            .when(!on, |d| d.hover(move |s| s.bg(t.hover)))
            .on_click(cx.listener(move |p, _, _, cx| {
                if p.selected != pick {
                    p.selected.clone_from(&pick);
                    prefs::set_ui(cx, super::GROUP_KEY, &pick);
                }
                p.edit = None;
                cx.notify();
            }))
            .child(avatar)
            .child(
                ui::col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        ui::row()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(name.to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(t.faint)
                                    .child(group_kind(proxy).to_string()),
                            ),
                    )
                    .child(
                        ui::row()
                            .gap(px(8.))
                            .min_h(px(20.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(t.muted)
                                    .child(current.unwrap_or("—").to_string()),
                            )
                            .children(pill),
                    )
                    .when(counts.iter().sum::<usize>() > 0, |d| {
                        d.child(div().pt(px(3.)).child(parts::health_bar(counts, &t)))
                    }),
            );
        motion::toggle(
            row,
            eid(format!("proxy-group-fill-{name}")),
            on,
            move |d, ph| {
                d.bg(motion::mix(
                    ph,
                    with_alpha(t.accent_weak, 0.),
                    t.accent_weak,
                ))
            },
        )
        .into_any_element()
    }

    fn groups_view(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tk(cx);
        if self.groups().is_empty() {
            self.set_detail_group(None);
            return ui::empty_state(
                "layers",
                "当前配置里没有代理组",
                Some("在 config.json 的 outbounds 中添加 selector / urltest 类型的出站后，这里会显示代理组。".into()),
                cx,
            )
            .into_any_element();
        }
        let groups: Vec<_> = self
            .groups()
            .into_iter()
            .filter(|(name, group)| {
                contains(name, &self.query)
                    || group
                        .all
                        .iter()
                        .flatten()
                        .any(|node| contains(node, &self.query))
            })
            .map(|(name, _)| name.clone())
            .collect();
        let narrow = window.viewport_size().width < px(880.);
        let selected = groups
            .iter()
            .find(|name| **name == self.selected)
            .or_else(|| groups.first());
        self.set_detail_group(selected.cloned());
        self.speed_shown = self.group_speed(cx);
        if self.detail_focus.contains_focused(window, cx) && !self.detail_focused {
            self.detail_focused = true;
            self.update_detail_order(cx);
        }
        let list = ui::col()
            .id("proxy-group-list")
            .overflow_y_scroll()
            .flex_none()
            .gap(px(3.))
            .px(px(12.))
            .py(px(6.))
            .when(narrow, |d| {
                d.max_h(px(180.)).w_full().border_b_1().border_color(t.line)
            })
            .when(!narrow, |d| {
                d.w(px(LIST_W)).h_full().border_r_1().border_color(t.line)
            })
            .children(groups.iter().filter_map(|name| {
                let proxy = self.proxies.get(name)?;
                Some(self.group_row(name, proxy, selected == Some(name), cx))
            }));
        let body = if let Some(name) = selected
            && let Some(group) = self.proxies.get(name)
        {
            self.group_detail(name, group, window, narrow, cx)
        } else {
            div()
                .flex_1()
                .child(ui::empty_state("globe", "没有匹配的代理组", None, cx))
        };
        div()
            .flex()
            .when(narrow, |d| d.flex_col())
            .flex_1()
            .min_h_0()
            .child(list)
            .child(body)
            .into_any_element()
    }

    fn speed_chip(&self, cx: &gpui::App) -> Option<Div> {
        let t = tk(cx);
        let (down, up) = self.speed_shown;
        (down + up > 0.).then(|| {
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
        })
    }

    fn group_detail(
        &self,
        name: &str,
        group: &Proxy,
        window: &Window,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tk(cx);
        let names = group.all.as_deref().unwrap_or_default();
        let url = self.url(name, cx);
        let sorting = self.sort;
        let mut shown: Vec<&str> = names
            .iter()
            .filter(|n| contains(n, &self.query) || contains(name, &self.query))
            .map(String::as_str)
            .collect();
        match sorting {
            Sort::Name => shown.sort_by_key(|n| n.to_lowercase()),
            Sort::Delay => {
                if let Some(order) = self.frozen_orders.get(name) {
                    shown.sort_by_key(|n| {
                        order
                            .iter()
                            .position(|node| node == n)
                            .unwrap_or(usize::MAX)
                    });
                } else {
                    shown.sort_by_key(|n| self.delay_rank(n, &url));
                }
            }
            Sort::Default => {}
        }
        let edit_name = name.to_string();
        let test_name = name.to_string();
        let test_nodes = names.to_vec();
        let test_url = url.clone();
        let progress = self.batch_progress(name);
        let testing = progress.is_some();
        let editable = manual(group);
        let edit = self.edit.as_ref().filter(|e| e.group == name);
        let sort_click = cx.entity().downgrade();
        let width = window.viewport_size().width
            - px(crate::shell::SIDEBAR_W + 56. + if narrow { 0. } else { LIST_W });
        let columns = (((width + px(10.)) / px(206.)) as usize).max(1);
        let (icon, hue) = parts::group_look(name, group, &t);
        let counts = self.member_counts(group, &url, cx);
        let title = ui::row()
            .items_start()
            .flex_wrap()
            .gap(px(12.))
            .child(
                ui::row()
                    .flex_1()
                    .min_w(px(260.))
                    .items_start()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(40.))
                            .rounded(px(12.))
                            .bg(with_alpha(hue, 0.12))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(ui::icon(icon, 19., hue)),
                    )
                    .child(
                        ui::col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                ui::row()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(18.))
                                            .child(name.to_string()),
                                    )
                                    .child(ui::tag(group_kind(group).to_string(), hue, cx)),
                            )
                            .child(
                                ui::row()
                                    .flex_wrap()
                                    .gap(px(10.))
                                    .text_size(px(12.5))
                                    .text_color(t.muted)
                                    .child(format!("{} 个成员", names.len()))
                                    .children(self.speed_chip(cx)),
                            ),
                    ),
            )
            .child(ui::pills(
                "proxy-sort",
                vec![
                    (Sort::Default, "默认".into()),
                    (Sort::Delay, "延迟".into()),
                    (Sort::Name, "名称".into()),
                ],
                &sorting,
                move |sort, _, cx| {
                    let _ = sort_click.update(cx, |p, cx| {
                        p.sort = sort;
                        prefs::set_ui(cx, super::SORT_KEY, sort);
                        cx.notify();
                    });
                },
                cx,
            ))
            .child(
                ui::btn("proxy-test-group")
                    .primary()
                    .icon("zap")
                    .label(match progress {
                        Some((done, total)) => format!("测速中 {done}/{total}"),
                        None => "测速".into(),
                    })
                    .disabled(testing || !self.queue_restored || names.is_empty())
                    .on_click(cx.listener(move |p, _, _, cx| {
                        p.test(
                            Some(test_name.clone()),
                            test_nodes.clone(),
                            test_url.clone(),
                            cx,
                        )
                    })),
            );
        let meta = ui::row()
            .flex_wrap()
            .gap_x(px(16.))
            .gap_y(px(6.))
            .child(
                ui::row()
                    .flex_1()
                    .min_w(px(220.))
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(t.faint)
                    .child("测速地址")
                    .child(
                        ui::mono(div())
                            .min_w_0()
                            .truncate()
                            .text_color(t.muted)
                            .child(url.clone()),
                    )
                    .child(
                        ui::btn("proxy-edit-url")
                            .ghost()
                            .small()
                            .label("修改")
                            .on_click(cx.listener(move |p, _, window, cx| {
                                p.open_url(&edit_name, window, cx)
                            })),
                    ),
            )
            .child(
                ui::row().gap(px(14.)).children(
                    counts
                        .iter()
                        .enumerate()
                        .filter(|(_, n)| **n > 0)
                        .map(|(b, n)| parts::count_chip(b, *n, &t)),
                ),
            );
        let detail_group = name.to_owned();
        let detail_focus = self.detail_focus.clone();
        let scroll = ui::col()
            .id(eid(format!("proxy-detail-{name}")))
            .track_focus(&detail_focus)
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(move |p, hovered, _, cx| {
                if p.detail_group.as_ref() == Some(&detail_group) && p.detail_hovered != *hovered {
                    p.detail_hovered = *hovered;
                    p.update_detail_order(cx);
                }
            }))
            .overflow_y_scroll()
            .size_full()
            .px(px(24.))
            .pt(px(10.))
            .pb(px(80.))
            .gap(px(12.))
            .child(title)
            .child(meta)
            .when_some(edit, |d, edit| d.child(self.url_editor(edit, cx)))
            .when(!editable, |d| {
                d.child(
                    ui::row()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(12.))
                        .bg(with_alpha(hue, 0.08))
                        .text_size(px(13.))
                        .text_color(t.muted)
                        .child(ui::icon("info", 14., hue))
                        .child("由核心自动选择节点，这里只能查看和测速。"),
                )
            })
            .when(shown.is_empty(), |d| {
                d.child(ui::empty_state("search", "没有匹配的节点", None, cx))
            })
            .child(div().h(px(2.)))
            .children(self.node_rows(
                &shown,
                name,
                group.now.as_deref(),
                editable,
                &url,
                columns,
                true,
                cx,
            ));
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(scroll)
            .when_some(self.undo.as_ref(), |d, undo| {
                d.child(
                    ui::row()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(20.))
                        .justify_center()
                        .child(motion::enter(
                            ui::row()
                                .gap(px(12.))
                                .pl(px(14.))
                                .pr(px(8.))
                                .py(px(8.))
                                .rounded(px(14.))
                                .bg(t.raised)
                                .border_1()
                                .border_color(t.line2)
                                .shadow_lg()
                                .child(format!("已切换 {} → {}", undo.group, undo.to))
                                .child(
                                    ui::mono(div())
                                        .text_size(px(12.))
                                        .text_color(t.faint)
                                        .child("8 秒"),
                                )
                                .child(
                                    ui::btn("proxy-undo")
                                        .small()
                                        .label("撤销")
                                        .disabled(self.switching)
                                        .on_click(cx.listener(|p, _, _, cx| p.undo_switch(cx))),
                                ),
                            "proxy-undo-toast",
                            motion::POP_MS,
                            10.,
                        )),
                )
            })
    }

    fn url_editor(&self, edit: &super::UrlEdit, cx: &mut Context<Self>) -> Div {
        let t = tk(cx);
        ui::col()
            .gap(px(6.))
            .child(
                ui::row()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .child(Input::new(&edit.input)),
                    )
                    .child(
                        ui::btn("proxy-url-save")
                            .small()
                            .primary()
                            .label("保存")
                            .on_click(cx.listener(|p, _, _, cx| p.save_url(false, cx))),
                    )
                    .child(
                        ui::btn("proxy-url-reset")
                            .small()
                            .label("恢复默认")
                            .on_click(cx.listener(|p, _, _, cx| p.save_url(true, cx))),
                    )
                    .child(
                        ui::btn("proxy-url-cancel")
                            .small()
                            .ghost()
                            .label("取消")
                            .on_click(cx.listener(|p, _, _, cx| {
                                p.edit = None;
                                cx.notify();
                            })),
                    ),
            )
            .when_some(edit.error.clone(), |d, e| {
                d.child(div().text_size(px(12.)).text_color(t.err).child(e))
            })
    }

    /// Node cards laid out `columns` per row; the first cards enter with a short stagger.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn node_rows(
        &self,
        nodes: &[&str],
        group: &str,
        now: Option<&str>,
        editable: bool,
        url: &str,
        columns: usize,
        stagger: bool,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        nodes
            .chunks(columns)
            .enumerate()
            .map(|(r, row)| {
                ui::row()
                    .items_stretch()
                    .gap(px(10.))
                    .children(row.iter().enumerate().map(|(i, node)| {
                        let index = r * columns + i;
                        let cell = div().flex_1().min_w_0().flex().child(self.node_card(
                            node,
                            group,
                            now == Some(*node),
                            editable,
                            url,
                            cx,
                        ));
                        if stagger && index < parts::STAGGER_LIMIT {
                            parts::stagger(cell, eid(format!("proxy-in-{group}-{node}")), index)
                                .into_any_element()
                        } else {
                            cell.into_any_element()
                        }
                    }))
                    .children((row.len()..columns).map(|_| div().flex_1()))
            })
            .collect()
    }

    fn node_card(
        &self,
        node: &str,
        group: &str,
        selected: bool,
        editable: bool,
        url: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tk(cx);
        let proxy = self.node(node);
        let can_test = !proxy.is_some_and(is_builtin);
        let mut proto = match proxy {
            Some(p) if p.all.is_some() => match p.now.as_deref().filter(|s| !s.is_empty()) {
                Some(now) => format!("代理组 · {now}"),
                None => "代理组".into(),
            },
            Some(p) => p.kind.to_lowercase(),
            None => String::new(),
        };
        if self.is_ipv6(node, cx) {
            proto.push_str(" · IPv6");
        }
        let key = (node.to_string(), url.to_string());
        let testing = self.is_testing(node, url);
        let title = node.to_string();
        let pick = title.clone();
        let spring_id = eid(format!("proxy-node-sel-{group}-{node}"));
        let group = group.to_string();
        let click = editable && !selected && !self.switching;
        let base = ui::surface_color(t.panel, cx);
        let chosen = parts::blend(base, t.accent, if t.light { 0.07 } else { 0.14 });
        let card = ui::col()
            .id(eid(format!("proxy-node-{group}-{title}")))
            .flex_1()
            .min_w_0()
            .px(px(12.))
            .pt(px(10.))
            .pb(px(9.))
            .gap(px(7.))
            .rounded(px(12.))
            .border_1()
            .when(editable, |d| {
                d.tab_index(0)
                    .focus_visible(move |s| s.border_color(t.accent))
            })
            .when(click, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.border_color(t.line2).shadow_md())
                    .on_click(cx.listener(move |p, _, _, cx| p.switch(&group, &pick, true, cx)))
            })
            .child(
                ui::row()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(13.5))
                            .child(title),
                    )
                    .when(selected, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .size(px(18.))
                                .rounded_full()
                                .bg(t.accent)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(ui::icon("check", 11., t.accent_ink)),
                        )
                    }),
            )
            .child(
                ui::row()
                    .gap(px(6.))
                    .min_h(px(20.))
                    .child(
                        ui::mono(div())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(t.faint)
                            .child(proto),
                    )
                    .when(can_test, |d| {
                        let pill = parts::latency_pill(self.delay(node, url), testing, cx);
                        d.child(
                            div()
                                .id("proxy-single-test")
                                .flex_none()
                                .rounded_full()
                                .tab_index(0)
                                .focus_visible(move |s| s.opacity(0.75))
                                .when(!testing && self.queue_restored, |d| {
                                    d.cursor_pointer().hover(|s| s.opacity(0.75))
                                })
                                .tooltip(|window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new("点击测试延迟")
                                        .build(window, cx)
                                })
                                .on_click(cx.listener(move |p, _, _, cx| {
                                    cx.stop_propagation();
                                    p.test(None, vec![key.0.clone()], key.1.clone(), cx);
                                }))
                                .child(pill),
                        )
                    }),
            );
        let line = t.line;
        let accent = t.accent;
        motion::toggle(card, spring_id, selected, move |d, ph| {
            let k = ph.0.clamp(0., 1.);
            // A node being measured keeps an accent outline until its result lands.
            let edge = if testing { k.max(0.6) } else { k };
            d.bg(parts::blend(base, chosen, k))
                .border_color(parts::blend(line, accent, edge))
        })
        .into_any_element()
    }

    fn load_error(&self, error: &str, cx: &mut Context<Self>) -> Div {
        let t = tk(cx);
        let address = Endpoint::current(cx).url;
        let field = |label: &'static str, value: String, mono: bool| {
            ui::row()
                .items_start()
                .gap(px(12.))
                .child(
                    div()
                        .w(px(32.))
                        .flex_none()
                        .text_color(t.faint)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(t.text)
                        .when(mono, ui::mono)
                        .child(value),
                )
        };
        ui::col().flex_1().items_center().px(px(28.)).pt(px(48.)).child(motion::enter(
            ui::panel(cx)
                .w_full()
                .max_w(px(540.))
                .px(px(24.))
                .py(px(22.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(
                    ui::row()
                        .gap(px(10.))
                        .child(
                            div()
                                .size(px(32.))
                                .rounded(px(10.))
                                .bg(with_alpha(t.err, 0.12))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(ui::icon("circle-alert", 17., t.err)),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(15.))
                                .child("无法读取代理列表"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(t.muted)
                        .child("请确认 sing-box 配置里开启了 clash_api，并且地址和密钥与当前的 Clash API 配置一致。"),
                )
                .child(
                    ui::col()
                        .gap(px(6.))
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(10.))
                        .bg(t.raised)
                        .text_size(px(12.))
                        .child(field(
                            "地址",
                            if address.is_empty() { "未配置".into() } else { address },
                            true,
                        ))
                        .child(field("原因", error.to_string(), false)),
                )
                .child(
                    ui::row()
                        .gap(px(8.))
                        .child(
                            ui::btn("proxy-error-retry")
                                .primary()
                                .small()
                                .icon("refresh-cw")
                                .label(if self.loading { "重试中…" } else { "重试" })
                                .disabled(self.loading)
                                .on_click(cx.listener(|p, _, _, cx| p.load(cx))),
                        )
                        .child(
                            ui::btn("proxy-error-settings")
                                .small()
                                .icon("settings")
                                .label("检查 API 配置")
                                .on_click(|_, _, cx| {
                                    nav::go_anchor(cx, Page::Settings, Some("clash-api"))
                                }),
                        ),
                ),
            "proxy-load-error",
            motion::PAGE_MS,
            8.,
        ))
    }
}

impl Render for Proxies {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tk(cx);
        let error = match self.tab {
            Tab::Groups => self.error.clone(),
            Tab::Providers => self.provider_error.clone(),
        };
        let has_data = match self.tab {
            Tab::Groups => !self.proxies.is_empty(),
            Tab::Providers => !self.providers.is_empty(),
        };
        if self.tab != Tab::Groups {
            self.set_detail_group(None);
        }
        let body = if !self.ready {
            let state = service::entity(cx).read(cx).settled;
            if state == CoreState::Running {
                ui::empty_state("refresh-cw", "正在连接核心…", None, cx).into_any_element()
            } else {
                div()
                    .flex_1()
                    .flex()
                    .px(px(28.))
                    .pb(px(28.))
                    .child(
                        ui::panel(cx)
                            .flex_1()
                            .flex()
                            .child(crate::notice::service_notice(
                                "proxies-notice",
                                "代理组",
                                state,
                                cx,
                            )),
                    )
                    .into_any_element()
            }
        } else if self.loading && !has_data && error.is_none() {
            ui::empty_state("refresh-cw", "正在加载代理…", None, cx).into_any_element()
        } else if let Some(e) = error.as_deref().filter(|_| !has_data) {
            self.load_error(e, cx).into_any_element()
        } else {
            match self.tab {
                Tab::Groups => self.groups_view(window, cx),
                Tab::Providers => self.providers_view(window, cx),
            }
        };
        let banner = error.filter(|_| has_data && self.ready);
        ui::col()
            .id("proxy-page")
            .capture_key_down(cx.listener(Self::on_key))
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(self.header(cx))
            .when_some(banner, |d, error| {
                d.child(
                    div().px(px(28.)).pb(px(10.)).child(
                        ui::row()
                            .gap(px(10.))
                            .pl(px(12.))
                            .pr(px(6.))
                            .py(px(6.))
                            .rounded(px(10.))
                            .bg(with_alpha(t.err, 0.08))
                            .text_color(t.err)
                            .text_size(px(13.))
                            .child(ui::icon("circle-alert", 14., t.err))
                            .child(div().flex_1().min_w_0().truncate().child(error))
                            .child(
                                ui::btn("proxy-retry")
                                    .small()
                                    .ghost()
                                    .label("重试")
                                    .disabled(self.loading)
                                    .on_click(cx.listener(|p, _, _, cx| p.load(cx))),
                            ),
                    ),
                )
            })
            .child(body)
    }
}
