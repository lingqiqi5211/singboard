use gpui::{
    AnyElement, App, Context, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
    px, uniform_list,
};
use gpui_kit::component::input::Input;

use super::{Rules, Tab, probe};
use crate::{
    state::clash::{Rule, RuleProvider},
    ui::{self, tk},
};

fn field_label(value: &str) -> &str {
    match value {
        "domain" | "Domain" => "域名",
        "domain_suffix" | "DomainSuffix" => "域名后缀",
        "domain_keyword" | "DomainKeyword" => "域名关键词",
        "domain_regex" | "DomainRegex" => "域名正则",
        "ip_cidr" | "IPCIDR" => "IP 段",
        "source_ip_cidr" => "来源 IP 段",
        "ip_is_private" => "私有 IP",
        "ip_version" => "IP 版本",
        "source_port" => "来源端口",
        "port" => "目标端口",
        "port_range" => "端口范围",
        "protocol" => "协议",
        "network" => "网络",
        "process_name" => "进程名",
        "process_path" => "进程路径",
        "package_name" => "应用",
        "inbound" => "入站",
        "clash_mode" => "模式",
        "rule_set" | "RuleSet" => "规则集",
        _ => value,
    }
}

fn inline(p: &RuleProvider) -> bool {
    p.vehicle_type.eq_ignore_ascii_case("inline")
}

impl Rules {
    fn resolution(&self, outbound: &str) -> String {
        let label = match outbound.to_ascii_lowercase().as_str() {
            "direct" => "直连",
            "reject" => "拒绝",
            "block" => "阻断",
            _ => "",
        };
        let chain = self.chain(outbound);
        let resolved = chain.last().and_then(|name| self.proxies.get(*name));
        let delay = resolved
            .and_then(|p| p.history.last())
            .filter(|d| d.delay > 0);
        let description = if chain.len() > 1 {
            chain[1..].join(" › ")
        } else {
            label.to_string()
        };
        match (description.is_empty(), delay) {
            (true, Some(d)) => format!("{} ms", d.delay),
            (false, Some(d)) => format!("{description} · {} ms", d.delay),
            _ => description,
        }
    }

    fn probe_view(&self, hit: Option<usize>, unresolved: bool, cx: &App) -> Div {
        let t = tk(cx);
        let (summary, outbound, via) = if self.loading && !self.loaded {
            ("正在载入规则".into(), String::new(), String::new())
        } else if self.probe.pending {
            ("正在匹配规则集…".into(), String::new(), String::new())
        } else if let Some(index) = hit {
            let (label, outbound) = self
                .rules
                .get(index)
                .map(|rule| {
                    (
                        format!("第 {} 条规则", index + 1),
                        probe::action(&rule.proxy).0,
                    )
                })
                .unwrap_or_else(|| ("兜底规则".into(), self.final_outbound.as_str()));
            (
                format!("{} {label}", if unresolved { "可能命中" } else { "命中" }),
                outbound.to_string(),
                self.resolution(outbound),
            )
        } else {
            (
                if unresolved {
                    "现有输入不足以确定出站"
                } else {
                    "未找到匹配规则"
                }
                .into(),
                String::new(),
                String::new(),
            )
        };
        let failures: Vec<_> = self
            .probe
            .providers
            .iter()
            .filter_map(|(tag, result)| result.as_ref().err().map(|e| (tag, e)))
            .collect();
        ui::col()
            .gap(px(4.))
            .rounded(px(14.))
            .bg(t.accent_weak)
            .px(px(14.))
            .py(px(10.))
            .text_size(px(13.))
            .child(
                ui::row()
                    .gap(px(10.))
                    .flex_wrap()
                    .child(
                        ui::mono(div())
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.query.clone()),
                    )
                    .child(div().text_color(t.muted).child(summary))
                    .when(!outbound.is_empty(), |d| {
                        d.child(div().text_color(t.faint).child("→")).child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.accent)
                                .child(outbound),
                        )
                    })
                    .child(div().flex_1())
                    .when(!via.is_empty(), |d| {
                        d.child(div().text_color(t.muted).child(via))
                    }),
            )
            .when(unresolved && !self.probe.pending, |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.muted)
                        .child("部分较早规则需要额外的连接信息或规则集数据。"),
                )
            })
            .when(!failures.is_empty(), |d| {
                d.children(failures.iter().take(2).map(|(tag, error)| {
                    div()
                        .text_size(px(12.))
                        .text_color(t.err)
                        .child(format!("无法读取「{tag}」：{error}"))
                }))
                .when(failures.len() > 2, |d| {
                    d.child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.err)
                            .child(format!("另有 {} 个规则集无法读取", failures.len() - 2)),
                    )
                })
            })
    }

    fn rule_row(
        &self,
        index: usize,
        rule: Option<&Rule>,
        hit: Option<usize>,
        narrow: bool,
        toggles: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tk(cx);
        let disabled = rule.is_some_and(Rule::is_disabled);
        let toggle = rule.and_then(Rule::toggle_id).map(|uuid| {
            let busy = self.toggling.contains_key(uuid);
            let uuid = uuid.to_owned();
            let view = cx.entity().downgrade();
            let tip = if disabled {
                "已临时禁用，重启核心或重载配置后恢复。点击重新启用"
            } else {
                "临时禁用此规则"
            };
            ui::switch(
                ("rule-toggle", index),
                !disabled,
                move |_, _, cx| {
                    let _ = view.update(cx, |p, cx| p.toggle_rule(uuid.clone(), cx));
                },
                cx,
            )
            .when(busy || !self.ready, |d| d.opacity(0.5).cursor_default())
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
            })
            .into_any_element()
        });
        let (outbound, chain, condition) = match rule {
            Some(rule) => {
                let (target, _) = probe::action(&rule.proxy);
                let resolution = if target != rule.proxy && !rule.proxy.starts_with("route(") {
                    String::new()
                } else {
                    self.resolution(target)
                };
                (target.to_string(), resolution, self.condition(rule, cx))
            }
            None => (
                self.final_outbound.clone(),
                self.resolution(&self.final_outbound),
                ui::row()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.faint)
                            .child("其余流量"),
                    )
                    .child(ui::tag("final", t.muted, cx)),
            ),
        };
        let color = match outbound.to_ascii_lowercase().as_str() {
            "拒绝" | "丢弃" | "reject" | "block" => t.err,
            "direct" | "劫持 dns" | "嗅探" | "解析" | "解析 · 仅匹配" | "路由选项" => {
                t.muted
            }
            _ => t.accent,
        };
        let on = hit == Some(index);
        let passed = hit.is_some_and(|hit| index < hit);
        ui::row()
            .id(("rule-row", index))
            .gap(px(10.))
            .pl(px(8.))
            .pr(px(14.))
            .py(px(8.))
            .min_h(px(42.))
            .when(index != 0, |d| d.border_t_1().border_color(t.line))
            .when(on, |d| d.bg(t.accent_weak))
            .when(!on && rule.is_none(), |d| d.bg(t.raised))
            // The panel clips to a rectangle; round edge rows to its 14px radius minus border.
            .when(index == 0, |d| d.rounded_t(px(13.)))
            .when(rule.is_none(), |d| d.rounded_b(px(13.)))
            .when(passed && !disabled, |d| d.opacity(0.65))
            .child(
                ui::mono(div())
                    .when(disabled, |d| d.opacity(0.45))
                    .w(px(30.))
                    .flex_none()
                    .text_center()
                    .text_size(px(12.))
                    .text_color(t.faint)
                    .child(if rule.is_some() {
                        (index + 1).to_string()
                    } else {
                        "兜底".into()
                    }),
            )
            .child(
                condition
                    .when(disabled, |d| {
                        d.opacity(0.45).child(ui::tag("已禁用", t.warn, cx))
                    })
                    .flex_1()
                    .min_w_0(),
            )
            .child(
                ui::row()
                    .when(disabled, |d| d.opacity(0.45))
                    .gap(px(10.))
                    .w(px(if narrow { 120. } else { 170. }))
                    .flex_none()
                    .child(div().text_color(t.faint).child("→"))
                    .child(
                        ui::col()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color)
                                    .truncate()
                                    .child(outbound),
                            )
                            .when(!chain.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(t.faint)
                                        .truncate()
                                        .child(chain),
                                )
                            }),
                    ),
            )
            // Only cores that report rule uuids can toggle; keep the column
            // aligned with a spacer on rows that have no handle.
            .when(toggles, |d| {
                d.child(toggle.unwrap_or_else(|| div().w(px(36.)).flex_none().into_any_element()))
            })
            .into_any_element()
    }

    fn condition(&self, rule: &Rule, cx: &mut Context<Self>) -> Div {
        let t = tk(cx);
        let caption = if rule.kind == "Default" || rule.kind.is_empty() {
            "条件"
        } else {
            field_label(&rule.kind)
        };
        let mut row = ui::row().flex_wrap().gap(px(6.)).child(
            div()
                .text_size(px(12.))
                .text_color(t.faint)
                .child(caption.to_string()),
        );
        if rule.payload.is_empty() {
            return row.child(ui::tag("所有流量", t.muted, cx));
        }
        if probe::fields(&rule.payload).next().is_none()
            || rule.payload.contains(" && ")
            || rule.payload.contains(" || ")
            || rule.payload.trim_start().starts_with('!')
        {
            if !self.providers.iter().any(|p| p.name == rule.payload) {
                row = row.child(
                    ui::mono(div())
                        .text_size(px(12.))
                        .min_w_0()
                        .child(rule.payload.clone()),
                );
            }
            for name in probe::tags(&rule.payload).chain(std::iter::once(rule.payload.as_str())) {
                if self.providers.iter().any(|p| p.name == name) {
                    row = row.child(self.set_link(name, cx));
                }
            }
            return row;
        }
        for field in probe::fields(&rule.payload) {
            if field.key != "rule_set" {
                row = row.child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.muted)
                        .child(field_label(field.key).to_string()),
                );
            }
            for value in probe::values(field.value) {
                row = if field.key == "rule_set" && self.providers.iter().any(|p| p.name == value) {
                    row.child(self.set_link(value, cx))
                } else {
                    row.child(ui::tag(value.to_string(), t.muted, cx))
                };
            }
        }
        row
    }

    fn set_link(&self, name: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tk(cx);
        let name = name.to_string();
        div()
            .id(format!("rule-provider-link-{name}"))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .child(ui::tag(name.clone(), t.accent, cx))
            .on_click(cx.listener(move |p, _, w, cx| p.select(&name, w, cx)))
            .into_any_element()
    }

    fn update_all_btn(&self, cx: &mut Context<Self>) -> AnyElement {
        let tags: Vec<_> = self
            .providers
            .iter()
            .filter(|p| !inline(p))
            .map(|p| p.name.clone())
            .collect();
        let busy = self.loading || !self.updating.is_empty();
        ui::btn("rules-update-all")
            .label(if self.updating.is_empty() { "全部更新" } else { "更新中…" })
            .disabled(busy || tags.is_empty())
            .on_click(cx.listener(move |p, _, _, cx| p.update_providers(tags.clone(), cx)))
            .into_any_element()
    }

    /// Rule-set tab: the list on the left, the selected set's contents filling the rest.
    /// Below `narrow` the two stack and the page scrolls.
    fn sets_view(&self, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tk(cx);
        let list = ui::col()
            .gap(px(2.))
            .p(px(6.))
            .when_some(self.provider_error.clone(), |d, error| {
                d.child(div().p(px(8.)).text_size(px(12.)).text_color(t.err).child(error))
            })
            .when(self.providers.is_empty() && self.provider_error.is_none(), |d| {
                d.child(
                    div()
                        .p(px(8.))
                        .text_size(px(13.))
                        .text_color(t.muted)
                        .child(if self.loading { "正在加载规则集…" } else { "没有规则集" }),
                )
            })
            .children(self.providers.iter().map(|provider| self.provider_row(provider, cx)));
        let selected = self
            .detail
            .selected
            .as_ref()
            .and_then(|s| self.providers.iter().find(|p| &p.name == s));
        let detail = match selected {
            Some(provider) => self.detail_view(provider, !narrow, cx).into_any_element(),
            None if self.providers.is_empty() => div().into_any_element(),
            None => ui::panel(cx)
                .when(!narrow, |d| d.h_full())
                .child(ui::empty_state("list", "选择一个规则集查看内容", None, cx))
                .into_any_element(),
        };
        if narrow {
            return ui::col()
                .gap(px(14.))
                .child(ui::panel(cx).child(list))
                .child(detail)
                .into_any_element();
        }
        ui::row()
            .items_start()
            .flex_1()
            .min_h_0()
            .gap(px(14.))
            .child(self.providers_scroll.driver())
            .child(
                ui::panel(cx)
                    .id("rules-providers")
                    .flex_none()
                    .w(px(320.))
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(self.providers_scroll.handle())
                    .child(list),
            )
            .child(div().flex_1().min_w_0().h_full().child(detail))
            .into_any_element()
    }

    fn provider_row(&self, provider: &RuleProvider, cx: &mut Context<Self>) -> AnyElement {
        let t = tk(cx);
        let name = provider.name.clone();
        let selected = self.detail.selected.as_ref() == Some(&name);
        let matched = self
            .probe
            .providers
            .get(&name)
            .is_some_and(|r| matches!(r, Ok(true)));
        let format = provider
            .format
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| provider.behavior.clone());
        let updated = provider
            .updated_at
            .as_ref()
            .map(|d| d.chars().take(10).collect())
            .unwrap_or_else(|| "—".to_string());
        ui::col()
            .id(format!("rule-provider-{name}"))
            .gap(px(2.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(10.))
            .cursor_pointer()
            .when(selected, |d| d.bg(t.accent_weak))
            .when(!selected, |d| d.hover(move |s| s.bg(t.hover)))
            .on_click(cx.listener(move |p, _, w, cx| p.select(&name, w, cx)))
            .child(
                ui::row()
                    .gap(px(8.))
                    .child(
                        ui::mono(div())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .child(provider.name.clone()),
                    )
                    .child(div().text_size(px(12.)).text_color(t.faint).child(format)),
            )
            .child(
                ui::row()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(ui::mono(div()).child(format!("{} 条", provider.rule_count)))
                    .child("·")
                    .child(updated)
                    .when(matched, |d| {
                        d.child(div().text_color(t.accent).child("命中"))
                    }),
            )
            .into_any_element()
    }

    /// `fill`: the card takes the full height and the entry list grows into it.
    fn detail_view(&self, provider: &RuleProvider, fill: bool, cx: &mut Context<Self>) -> Div {
        let t = tk(cx);
        let tag = provider.name.clone();
        let update = tag.clone();
        let retry = self.detail.error.is_some();
        let used: Vec<_> = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, r)| probe::tags(&r.payload).any(|s| s == tag) || r.payload == tag)
            .map(|(i, r)| format!("#{} → {}", i + 1, probe::action(&r.proxy).0))
            .collect();
        let usage = if used.is_empty() {
            "未被路由规则引用".to_string()
        } else {
            format!("被规则 {} 使用", used.join("、"))
        };
        let entries: Vec<_> = self
            .detail
            .entries
            .iter()
            .filter(|row| {
                let q = &self.detail.query;
                if q.is_empty() {
                    return true;
                }
                row.value.to_lowercase().contains(q)
                    || row.rule_type.to_lowercase().contains(q)
                    || probe::domain_or_ip_matches(&row.rule_type, &row.value, q) == Some(true)
            })
            .map(|entry| format!("{} {}", entry.rule_type, entry.value))
            .collect();
        let count = entries.len();
        let total = self.detail.entries.len();
        let own_result = self.detail.result.as_ref();
        ui::panel(cx)
            .flex()
            .flex_col()
            .when(fill, |d| d.h_full())
            .p(px(16.))
            .gap(px(10.))
            .child(
                ui::row()
                    .gap(px(8.))
                    .child(
                        ui::mono(div())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tag),
                    )
                    .when(!inline(provider), |d| {
                        d.child(
                            ui::btn("rule-update-one")
                                .label("更新")
                                .disabled(self.loading || self.updating.contains(&update))
                                .on_click(cx.listener(move |p, _, _, cx| {
                                    p.update_providers(vec![update.clone()], cx)
                                })),
                        )
                    }),
            )
            .child(div().text_size(px(12.)).text_color(t.muted).child(usage))
            .child(Input::new(&self.detail_search).cleanable(true))
            .when_some(own_result, |d, result| {
                let (label, color) = match result {
                    Ok(true) => ("命中此规则集".to_string(), t.ok),
                    Ok(false) => ("未命中此规则集".to_string(), t.muted),
                    Err(e) => (e.clone(), t.err),
                };
                d.child(div().text_size(px(12.)).text_color(color).child(label))
            })
            .when(self.detail.loading, |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.muted)
                        .child("正在读取规则集…"),
                )
            })
            .when_some(self.detail.error.clone(), |d, error| {
                d.child(div().text_size(px(12.)).text_color(t.err).child(error))
            })
            .when(retry, |d| {
                d.child(
                    ui::btn("rule-detail-retry")
                        .small()
                        .label("重试")
                        .on_click(cx.listener(|p, _, _, cx| p.load_detail(cx))),
                )
            })
            .when(count > 0, |d| {
                d.child(self.entries_scroll.driver()).child(
                    uniform_list("rule-detail-entries", count, move |range, _, _| {
                        range
                            .map(|i| {
                                ui::mono(div())
                                    .h(px(20.))
                                    .line_height(px(20.))
                                    .text_size(px(12.))
                                    .text_color(t.muted)
                                    .truncate()
                                    .child(entries[i].clone())
                            })
                            .collect()
                    })
                    .when(fill, |d| d.flex_1().min_h(px(60.)))
                    .when(!fill, |d| d.h(px(20. * count.min(8) as f32)))
                    .track_scroll(self.entries_scroll.list())
                    .w_full(),
                )
            })
            .when(!self.detail.loading && !retry, |d| {
                d.child(
                    ui::mono(div())
                        .text_size(px(12.))
                        .text_color(t.faint)
                        .child(if self.detail.query.is_empty() {
                            format!("共 {total} 条")
                        } else {
                            format!("显示 {count} / {total} 条")
                        }),
                )
            })
    }
}

impl Render for Rules {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tk(cx);
        let width = window.viewport_size().width;
        let narrow = width < px(850.);
        let sets = self.ready && self.tab == Tab::Sets;
        let target = probe::is_target(&self.query);
        let mut unresolved = false;
        let mut hit = None;
        if target && !self.probe.pending && self.error.is_none() && self.loaded {
            for (i, rule) in self.rules.iter().enumerate() {
                if rule.is_disabled() || !probe::action(&rule.proxy).1 {
                    continue;
                }
                match probe::matches(rule, &self.query, &self.probe.providers) {
                    Some(true) => {
                        hit = Some(i);
                        break;
                    }
                    None => unresolved = true,
                    Some(false) => {}
                }
            }
            if hit.is_none() && !self.final_outbound.is_empty() {
                hit = Some(self.rules.len());
            }
            unresolved |= hit.is_none() && self.config_error.is_some();
        }
        let listed: Vec<_> = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| {
                target
                    || self.query.is_empty()
                    || [&rule.payload, &rule.kind, &rule.proxy]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&self.query))
            })
            .collect();
        let show_final = !self.final_outbound.is_empty()
            && (target
                || self.query.is_empty()
                || self.final_outbound.to_lowercase().contains(&self.query)
                || "其余流量 final".contains(&self.query));
        let show_empty = listed.is_empty() && !show_final;
        let toggles = self.rules.iter().any(|rule| rule.toggle_id().is_some());
        let main =
            ui::col()
                .id("rules-main-scroll")
                .min_w_0()
                .gap(px(14.))
                .px(px(28.))
                .pt(px(18.))
                .pb(px(24.))
                .h_full()
                .flex_1()
                .when(!sets || narrow, |d| d.overflow_y_scroll().track_scroll(self.main_scroll.handle()))
                .child(
                    ui::row()
                        .flex_wrap()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_size(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("规则"),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(t.muted)
                                .child(if sets {
                                    format!("{} 个规则集", self.providers.len())
                                } else {
                                    "从上到下依次匹配，命中即停止".to_string()
                                }),
                        )
                        .child(div().flex_1())
                        .when(sets, |d| d.child(self.update_all_btn(cx)))
                        .when(self.ready, |d| {
                            d.child(ui::segmented(
                                "rules-tab",
                                vec![(Tab::Rules, "规则".into()), (Tab::Sets, "规则集".into())],
                                &self.tab,
                                {
                                    let page = cx.weak_entity();
                                    move |tab, _, cx| {
                                        let _ = page.update(cx, |p, cx| {
                                            p.tab = tab;
                                            cx.notify();
                                        });
                                    }
                                },
                                false,
                                cx,
                            ))
                        }),
                )
                .when(sets, |d| d.child(self.sets_view(narrow, cx)))
                .when(!sets && self.ready, |d| {
                    d.child(
                        Input::new(&self.search)
                            .prefix(ui::icon("search", 15., t.faint))
                            .suffix(ui::kbd("Ctrl F", cx))
                            .cleanable(true),
                    )
                })
                .when(!sets && self.ready && target, |d| {
                    d.child(self.probe_view(hit, unresolved, cx))
                })
                .when_some(self.error.clone(), |d, error| {
                    d.child(
                        ui::row()
                            .gap(px(8.))
                            .text_size(px(13.))
                            .text_color(t.err)
                            .child(div().flex_1().min_w_0().child(error))
                            .child(
                                ui::btn("rule-load-retry")
                                    .small()
                                    .label("重试")
                                    .disabled(self.loading)
                                    .on_click(cx.listener(|p, _, _, cx| p.load(cx))),
                            ),
                    )
                })
                .when_some(self.config_error.clone().filter(|_| target && !sets), |d, error| {
                    d.child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.err)
                            .child(format!("无法确认兜底出站：{error}")),
                    )
                })
                .when(!self.ready, |d| {
                    let state = crate::state::service::entity(cx).read(cx).settled;
                    d.child(ui::panel(cx).flex_1().child(crate::notice::service_notice(
                        "rules-notice",
                        "规则",
                        state,
                        cx,
                    )))
                })
                .when(!sets && self.ready && show_empty && self.error.is_none(), |d| {
                    d.child(ui::empty_state(
                        "list-filter",
                        if self.loading {
                            "正在加载规则…"
                        } else {
                            "没有匹配的规则"
                        },
                        None,
                        cx,
                    ))
                })
                .when(!sets && !show_empty, |d| {
                    d.child(
                        ui::panel(cx)
                            .flex_none()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .children(listed.iter().map(|(idx, rule)| {
                                self.rule_row(*idx, Some(rule), hit, narrow, toggles, cx)
                            }))
                            .when(show_final, |d| {
                                d.child(self.rule_row(
                                    self.rules.len(),
                                    None,
                                    hit,
                                    narrow,
                                    toggles,
                                    cx,
                                ))
                            }),
                    )
                });
        div()
            .id("rules-page")
            .size_full()
            .min_h_0()
            .flex()
            .overflow_hidden()
            .child(self.main_scroll.driver())
            .child(main)
    }
}
