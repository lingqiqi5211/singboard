use std::{collections::HashMap, net::IpAddr, time::Duration};

use futures::{StreamExt, stream};
use gpui::{
    App, Context, Div, Entity, FontWeight, ParentElement, SharedString, Styled, Window,
    div, prelude::FluentBuilder, px,
};
use gpui_kit::component::input::{InputEvent, InputState};
use serde::Deserialize;

use crate::{
    backend::{self, core::network::DnsQueryResult},
    prefs, runtime,
    state::{
        appcfg::{self, AppConfig, DEFAULT_TEST_URL},
        clash, toast,
    },
    ui,
};

use super::{
    Settings, copy_block, description_text, endpoints::parse_http_url, field, input, input_state,
    line, set_text, setting, text,
};

const DNS_HISTORY: &str = "settings.dns.history";
const DNS_GEO: &str = "settings.dns.geo";
const LATENCY_TIMEOUT: &str = "settings.latency.timeoutMs";
const LATENCY_CONCURRENCY: &str = "settings.latency.concurrency";
const HISTORY_LIMIT: usize = 3;
const DNS_TYPES: [&str; 3] = ["A", "AAAA", "CNAME"];

pub fn latency_timeout_ms(cx: &App) -> u64 {
    prefs::prefs(cx)
        .read(cx)
        .ui_get::<u64>(LATENCY_TIMEOUT)
        .unwrap_or(5000)
        .clamp(100, 60_000)
}

pub fn latency_concurrency(cx: &App) -> usize {
    prefs::prefs(cx)
        .read(cx)
        .ui_get::<usize>(LATENCY_CONCURRENCY)
        .unwrap_or(8)
        .clamp(1, 64)
}

pub(super) struct Diagnostics {
    latency_url: Entity<InputState>,
    timeout: Entity<InputState>,
    concurrency: Entity<InputState>,
    group: Entity<InputState>,
    group_url: Entity<InputState>,
    group_error: Option<String>,
    editing_group: Option<String>,
    removed: Option<(String, String)>,
    group_options: Vec<String>,
    loading_groups: bool,
    domain: Entity<InputState>,
    dns_type: &'static str,
    dns_server: super::Choice,
    custom_server: Entity<InputState>,
    selected_server: &'static str,
    result: Option<DnsQueryResult>,
    dns_error: Option<String>,
    dns_busy: bool,
    geo: HashMap<IpAddr, String>,
    geo_busy: bool,
    geo_generation: u64,
}

impl Diagnostics {
    pub(super) fn new(cfg: &AppConfig, window: &mut Window, cx: &mut Context<Settings>) -> Self {
        let domain = input_state(window, cx, "", "域名，如 example.com", false);
        cx.subscribe(&domain, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.query_dns(cx);
            }
        })
        .detach();
        let timeout = latency_timeout_ms(cx).to_string();
        let concurrency = latency_concurrency(cx).to_string();
        Self {
            latency_url: input_state(
                window,
                cx,
                cfg.latency_test_url.clone(),
                DEFAULT_TEST_URL,
                false,
            ),
            timeout: input_state(
                window,
                cx,
                timeout,
                "100–60000",
                false,
            ),
            concurrency: input_state(
                window,
                cx,
                concurrency,
                "1–64",
                false,
            ),
            group: input_state(window, cx, "", "代理组名称", false),
            group_url: input_state(window, cx, "", "https://example.com/generate_204", false),
            group_error: None,
            editing_group: None,
            removed: None,
            group_options: vec![],
            loading_groups: false,
            domain,
            dns_type: "A",
            dns_server: super::choice(
                vec![
                    ("", "系统 DNS"),
                    ("1.1.1.1", "Cloudflare（1.1.1.1）"),
                    ("223.5.5.5", "AliDNS（223.5.5.5）"),
                    ("8.8.8.8", "Google（8.8.8.8）"),
                    ("119.29.29.29", "DNSPod（119.29.29.29）"),
                    ("custom", "自定义 DNS"),
                ],
                "",
                window,
                cx,
                |this, server, _, cx| {
                    this.diagnostics.selected_server = server;
                    cx.notify();
                },
            ),
            custom_server: input_state(window, cx, "", "IP 或 IP:端口", false),
            selected_server: "",
            result: None,
            dns_error: None,
            dns_busy: false,
            geo: HashMap::new(),
            geo_busy: false,
            geo_generation: 0,
        }
    }
}

impl Settings {
    fn save_latency_url(&mut self, reset: bool, window: &mut Window, cx: &mut Context<Self>) {
        let draft = text(&self.diagnostics.latency_url, cx);
        let value = if reset || draft.trim().is_empty() {
            DEFAULT_TEST_URL
        } else {
            draft.trim()
        };
        if let Err(error) = parse_http_url(value) {
            toast::error(cx, error);
            return;
        }
        appcfg::update(cx, |cfg| cfg.latency_test_url = value.to_owned());
        set_text(&self.diagnostics.latency_url, value.to_owned(), window, cx);
        toast::info(cx, "默认测速地址已保存");
    }

    fn save_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let group = text(&self.diagnostics.group, cx).trim().to_owned();
        let url = text(&self.diagnostics.group_url, cx).trim().to_owned();
        let old = self.diagnostics.editing_group.as_deref();
        let result = if group.is_empty() || group == "GLOBAL" {
            Err("请输入有效的代理组名称")
        } else if appcfg::with(cx, |cfg| {
            Some(group.as_str()) != old && cfg.group_test_urls.contains_key(&group)
        }) {
            Err("此代理组已有自定义测速地址，请编辑现有记录")
        } else {
            parse_http_url(&url).map(|_| ())
        };
        self.diagnostics.group_error = result.err().map(str::to_owned);
        if result.is_ok() {
            appcfg::update(cx, |cfg| {
                if let Some(old_group) = old {
                    cfg.group_test_urls.remove(old_group);
                }
                cfg.group_test_urls.insert(group, url);
            });
            self.clear_group(window, cx);
        }
        cx.notify();
    }

    fn clear_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.diagnostics.editing_group = None;
        self.diagnostics.group_error = None;
        set_text(&self.diagnostics.group, "", window, cx);
        set_text(&self.diagnostics.group_url, "", window, cx);
        cx.notify();
    }

    fn remove_group(&mut self, group: &str, cx: &mut Context<Self>) {
        let value = appcfg::update(cx, |cfg| cfg.group_test_urls.remove(group));
        let Some(value) = value else {
            return;
        };
        let removed = (group.to_owned(), value);
        self.diagnostics.removed = Some(removed.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(8)).await;
            let _ = this.update(cx, |this, cx| {
                if this.diagnostics.removed.as_ref() == Some(&removed) {
                    this.diagnostics.removed = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn fetch_groups(&mut self, cx: &mut Context<Self>) {
        if self.diagnostics.loading_groups {
            return;
        }
        let ep = clash::Endpoint::current(cx);
        let endpoint_key = appcfg::with(cx, AppConfig::endpoint_key);
        self.diagnostics.loading_groups = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = clash::proxies(ep).await;
            let _ = this.update(cx, |this, cx| {
                this.diagnostics.loading_groups = false;
                if appcfg::with(cx, AppConfig::endpoint_key) == endpoint_key {
                    match result {
                        Ok(groups) => {
                            let mut names: Vec<_> = groups
                                .into_iter()
                                .filter(|(name, proxy)| name != "GLOBAL" && proxy.all.is_some())
                                .map(|(name, _)| name)
                                .collect();
                            names.sort_unstable();
                            this.diagnostics.group_options = names;
                        }
                        Err(error) => {
                            toast::error(cx, format!("获取代理组失败：{}", error.reason()))
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn clear_group_options(&mut self) {
        self.diagnostics.group_options.clear();
    }

    pub(super) fn render_network(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> Div {
        let t = ui::tk(cx);
        let entity = cx.entity();
        let mut body = ui::col()
            .child(
                line(cx)
                    .items_end()
                    .flex_wrap()
                    .child(
                        field("默认测试地址", &self.diagnostics.latency_url, false, cx)
                            .flex_1()
                            .min_w(px(180.)),
                    )
                    .child(
                        ui::row()
                            .gap(px(8.))
                            .child(ui::btn("save-test-url").label("保存").on_click(cx.listener(
                                |this, _, window, cx| this.save_latency_url(false, window, cx),
                            )))
                            .child(ui::btn("reset-test-url").label("恢复默认").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.save_latency_url(true, window, cx)
                                }),
                            )),
                    ),
            )
            .child(number_setting(
                "超时",
                "单次节点测速的最大等待时间。",
                "毫秒",
                &self.diagnostics.timeout,
                100,
                60_000,
                LATENCY_TIMEOUT,
                cx,
            ))
            .child(number_setting(
                "同时测速数量",
                "批量测速时并行请求的数量。",
                "",
                &self.diagnostics.concurrency,
                1,
                64,
                LATENCY_CONCURRENCY,
                cx,
            ))
            .child(setting(
                "检测 IPv6 出口",
                "测速时检查节点的 IPv6 可用性。",
                ui::switch(
                    "test-ipv6",
                    cfg.ipv6_test_enabled,
                    |enabled, _, cx| appcfg::update(cx, |cfg| cfg.ipv6_test_enabled = enabled),
                    cx,
                ),
                cx,
            ))
            .child(
                line(cx)
                    .child(copy_block(
                        "代理组自定义测速地址",
                        Some("该组测速时优先使用这里的地址。".into()),
                        cx,
                    ))
                    .child(
                        ui::btn("settings-load-groups")
                            .label(if self.diagnostics.loading_groups {
                                "读取中…"
                            } else {
                                "读取代理组"
                            })
                            .disabled(self.diagnostics.loading_groups)
                            .on_click(cx.listener(|this, _, _, cx| this.fetch_groups(cx))),
                    ),
            );
        if !self.diagnostics.group_options.is_empty() {
            body = body.child(
                ui::row().mt(px(10.)).gap(px(6.)).flex_wrap().children(
                    self.diagnostics
                        .group_options
                        .iter()
                        .enumerate()
                        .map(|(i, group)| {
                            let name = group.clone();
                            let entity = entity.clone();
                            ui::btn(("settings-known-group", i))
                                .small()
                                .label(group.clone())
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        set_text(&this.diagnostics.group, name.clone(), window, cx)
                                    });
                                })
                        }),
                ),
            );
        }
        let mappings = cfg
            .group_test_urls
            .iter()
            .enumerate()
            .map(|(i, (group, url))| {
                let edit = (group.clone(), url.clone());
                let removed = group.clone();
                line(cx)
                    .child(copy_block(group.clone(), Some(url.clone().into()), cx))
                    .child(
                        ui::row()
                            .gap(px(8.))
                            .flex_wrap()
                            .child(
                                ui::btn(("settings-edit-group", i))
                                    .small()
                                    .label("编辑")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.diagnostics.editing_group = Some(edit.0.clone());
                                        this.diagnostics.group_error = None;
                                        set_text(
                                            &this.diagnostics.group,
                                            edit.0.clone(),
                                            window,
                                            cx,
                                        );
                                        set_text(
                                            &this.diagnostics.group_url,
                                            edit.1.clone(),
                                            window,
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(
                                ui::btn(("settings-remove-group", i))
                                    .small()
                                    .ghost()
                                    .label("删除")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if this.diagnostics.editing_group.as_deref()
                                            == Some(removed.as_str())
                                        {
                                            this.clear_group(window, cx);
                                        }
                                        this.remove_group(&removed, cx);
                                    })),
                            ),
                    )
            });
        body.children(mappings)
            .when_some(self.diagnostics.removed.as_ref(), |d, (group, _)| {
                d.child(
                    line(cx)
                        .child(copy_block(format!("已删除「{group}」的测速地址"), None, cx))
                        .child(
                            ui::btn("settings-undo-group")
                                .small()
                                .label("撤销删除")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some((group, url)) = this.diagnostics.removed.take() {
                                        appcfg::update(cx, |cfg| {
                                            cfg.group_test_urls.entry(group).or_insert(url);
                                        });
                                        cx.notify();
                                    }
                                })),
                        ),
                )
            })
            .child(
                ui::row()
                    .mt(px(14.))
                    .gap(px(8.))
                    .flex_wrap()
                    .items_end()
                    .child(
                        field("代理组", &self.diagnostics.group, false, cx)
                            .min_w(px(120.))
                            .flex_1(),
                    )
                    .child(
                        field("测速地址", &self.diagnostics.group_url, false, cx)
                            .min_w(px(160.))
                            .flex_1(),
                    )
                    .when(self.diagnostics.editing_group.is_some(), |d| {
                        d.child(ui::btn("settings-cancel-group").label("取消").on_click(
                            cx.listener(|this, _, window, cx| this.clear_group(window, cx)),
                        ))
                    })
                    .child(
                        ui::btn("settings-save-group")
                            .label(if self.diagnostics.editing_group.is_some() {
                                "保存"
                            } else {
                                "添加"
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_group(window, cx)),
                            ),
                    ),
            )
            .when_some(self.diagnostics.group_error.as_ref(), |d, error| {
                d.child(div().mt(px(8.)).text_color(t.err).child(error.clone()))
            })
    }

    fn query_dns(&mut self, cx: &mut Context<Self>) {
        if self.diagnostics.dns_busy {
            return;
        }
        let domain = text(&self.diagnostics.domain, cx).trim().to_owned();
        if domain.is_empty() {
            self.diagnostics.dns_error = Some("请输入要查询的域名".into());
            cx.notify();
            return;
        }
        let server = match self.diagnostics.selected_server {
            "" => None,
            "custom" => Some(text(&self.diagnostics.custom_server, cx).trim().to_owned()),
            server => Some(server.to_owned()),
        };
        if server.as_deref() == Some("") {
            self.diagnostics.dns_error = Some("请输入 DNS 服务器 IP 或 IP:端口".into());
            cx.notify();
            return;
        }
        let mut history = dns_history(cx);
        history.retain(|item| !item.eq_ignore_ascii_case(&domain));
        history.insert(0, domain.clone());
        history.truncate(HISTORY_LIMIT);
        prefs::set_ui(cx, DNS_HISTORY, history);
        let record = self.diagnostics.dns_type.to_owned();
        self.diagnostics.dns_busy = true;
        self.diagnostics.dns_error = None;
        self.diagnostics.result = None;
        self.diagnostics.geo_busy = false;
        self.diagnostics.geo_generation += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result =
                runtime::io(backend::core::network::dns_query(domain, record, server)).await;
            let _ = this.update(cx, |this, cx| {
                this.diagnostics.dns_busy = false;
                match result {
                    Ok(result) => {
                        this.diagnostics.result = Some(result);
                        if dns_geo(cx) {
                            this.enrich_dns(cx);
                        }
                    }
                    Err(error) => this.diagnostics.dns_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn enrich_dns(&mut self, cx: &mut Context<Self>) {
        let Some(result) = self.diagnostics.result.as_ref() else {
            return;
        };
        let mut ips: Vec<IpAddr> = result
            .records
            .iter()
            .filter_map(|record| record.ip.as_deref()?.parse().ok())
            .collect();
        ips.retain(|ip| !self.diagnostics.geo.contains_key(ip));
        ips.sort_unstable();
        ips.dedup();
        if ips.is_empty() || self.diagnostics.geo_busy {
            return;
        }
        self.diagnostics.geo_busy = true;
        let generation = self.diagnostics.geo_generation;
        cx.spawn(async move |this, cx| {
            let mut lookups = stream::iter(
                ips.into_iter()
                    .map(|ip| async move { (ip, lookup_geo(ip).await) }),
            )
            .buffer_unordered(4);
            while let Some((ip, location)) = lookups.next().await {
                let active = this
                    .update(cx, |this, cx| {
                        if this.diagnostics.geo_generation != generation {
                            return false;
                        }
                        this.diagnostics.geo.insert(ip, location);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !active {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.diagnostics.geo_generation == generation {
                    this.diagnostics.geo_busy = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_dns(&self, cx: &mut Context<Self>) -> Div {
        let data = &self.diagnostics;
        let tokens = ui::tk(cx);
        let history = dns_history(cx);
        let enabled = dns_geo(cx);
        let entity = cx.entity();
        let active_type = data.dns_type;
        let types = DNS_TYPES
            .into_iter()
            .map(|kind| (kind, SharedString::from(kind)))
            .collect();
        ui::col()
            .gap(px(10.))
            .child(
                ui::row()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(input(&data.domain, data.dns_busy).h(px(36.))),
                    )
                    .child(
                        ui::btn("settings-dns-query")
                            .label(if data.dns_busy { "查询中…" } else { "查询" })
                            .primary()
                            .disabled(data.dns_busy)
                            .on_click(cx.listener(|this, _, _, cx| this.query_dns(cx))),
                    ),
            )
            .child(
                ui::row()
                    .gap(px(8.))
                    .items_center()
                    .flex_wrap()
                    .child(ui::pills(
                        "settings-dns-type",
                        types,
                        &active_type,
                        move |kind, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.diagnostics.dns_type = kind;
                                cx.notify();
                            });
                        },
                        cx,
                    ))
                    .child(
                        super::select_input(&data.dns_server, "解析服务器").disabled(data.dns_busy),
                    ),
            )
            .when(data.selected_server == "custom", |d| {
                d.child(field("自定义 DNS", &data.custom_server, data.dns_busy, cx))
            })
            .when(!history.is_empty(), |d| {
                d.child(
                    ui::row()
                        .items_center()
                        .gap(px(6.))
                        .flex_wrap()
                        .child(description_text("最近查询", cx))
                        .children(history.into_iter().enumerate().map(|(i, domain)| {
                            let picked = domain.clone();
                            ui::row()
                                .items_center()
                                .child(
                                    ui::btn(("settings-dns-history", i))
                                        .small()
                                        .label(domain.clone())
                                        .disabled(data.dns_busy)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            set_text(
                                                &this.diagnostics.domain,
                                                picked.clone(),
                                                window,
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    ui::btn(("settings-dns-delete-history", i))
                                        .small()
                                        .ghost()
                                        .label("×")
                                        .tooltip("删除此历史记录")
                                        .on_click(move |_, _, cx| {
                                            let mut history = dns_history(cx);
                                            history.retain(|value| value != &domain);
                                            prefs::set_ui(cx, DNS_HISTORY, history);
                                        }),
                                )
                        })),
                )
            })
            .child(setting(
                "查询 IP 归属地",
                "启用后会使用 IP.SB 查询结果中的 IP。",
                ui::switch(
                    "settings-dns-geo",
                    enabled,
                    {
                        let entity = cx.entity();
                        move |enabled, _, cx| {
                            prefs::set_ui(cx, DNS_GEO, enabled);
                            if enabled {
                                entity.update(cx, |this, cx| this.enrich_dns(cx));
                            }
                        }
                    },
                    cx,
                ),
                cx,
            ))
            .when_some(data.dns_error.as_ref(), |d, error| {
                d.child(div().text_color(tokens.err).child(error.clone()))
            })
            .when_some(data.result.as_ref(), |d, result| {
                let source = result.server.as_deref().unwrap_or("系统 DNS");
                let count = result.records.len();
                d.child(description_text(format!("{source} · {count} 条记录"), cx))
                    .child(
                        ui::panel(cx)
                            .overflow_hidden()
                            .child(dns_row(
                                ["结果", "类型", "TTL", "归属"].map(SharedString::from),
                                true,
                                cx,
                            ))
                            .children(result.records.iter().map(|record| {
                                let geo = if enabled {
                                    record
                                        .ip
                                        .as_deref()
                                        .and_then(|ip| ip.parse::<IpAddr>().ok())
                                        .map(|ip| {
                                            data.geo.get(&ip).map(String::as_str).unwrap_or(
                                                if data.geo_busy { "查询中…" } else { "—" },
                                            )
                                        })
                                        .unwrap_or("—")
                                } else {
                                    "—"
                                };
                                dns_row(
                                    [
                                        record.value.clone().into(),
                                        record.record_type.clone().into(),
                                        record.ttl.to_string().into(),
                                        geo.to_owned().into(),
                                    ],
                                    false,
                                    cx,
                                )
                            }))
                            .when(count == 0, |d| {
                                d.child(description_text("没有匹配的 DNS 记录", cx).p(px(12.)))
                            }),
                    )
            })
    }
}

fn number_setting(
    title: &'static str,
    description: &'static str,
    unit: &'static str,
    state: &Entity<InputState>,
    min: u32,
    max: u32,
    key: &'static str,
    cx: &App,
) -> Div {
    let draft = state.clone();
    setting(
        title,
        description,
        ui::row()
            .gap(px(8.))
            .items_center()
            .child(div().w(px(70.)).child(input(state, false)))
            .when(!unit.is_empty(), |d| d.child(description_text(unit, cx)))
            .child(ui::btn(key).label("保存").on_click(move |_, window, cx| {
                match text(&draft, cx).trim().parse::<u32>() {
                    Ok(value) if (min..=max).contains(&value) => {
                        prefs::set_ui(cx, key, value);
                        set_text(&draft, value.to_string(), window, cx);
                        toast::info(cx, "测速参数已保存");
                    }
                    _ => toast::error(cx, format!("请填写 {min}–{max} 之间的整数")),
                }
            })),
        cx,
    )
}

fn dns_history(cx: &App) -> Vec<String> {
    prefs::prefs(cx)
        .read(cx)
        .ui_get(DNS_HISTORY)
        .unwrap_or_default()
}
fn dns_geo(cx: &App) -> bool {
    prefs::prefs(cx).read(cx).ui_get(DNS_GEO).unwrap_or(false)
}

fn dns_row(values: [SharedString; 4], header: bool, cx: &App) -> Div {
    let t = ui::tk(cx);
    let [value, kind, ttl, geo] = values;
    let cells = ui::row()
        .items_start()
        .gap(px(12.))
        .px(px(16.))
        .py(px(if header { 9. } else { 10. }))
        .border_b_1()
        .border_color(t.line)
        .text_size(px(if header { 12. } else { 13. }))
        .when(header, |d| {
            d.text_color(t.faint).font_weight(FontWeight::MEDIUM)
        });
    cells
        .child(
            div()
                .min_w_0()
                .flex_1()
                .when(!header, ui::mono)
                .child(value),
        )
        .child(div().w(px(50.)).when(!header, ui::mono).child(kind))
        .child(div().w(px(48.)).when(!header, ui::mono).child(ttl))
        .child(div().min_w_0().flex_1().text_color(t.muted).child(geo))
}

async fn lookup_geo(ip: IpAddr) -> String {
    #[derive(Deserialize)]
    struct Location {
        country: Option<String>,
        region: Option<String>,
        city: Option<String>,
        organization: Option<String>,
    }
    let result = backend::fetch_url(format!("https://api.ip.sb/geoip/{ip}"), None).await;
    let location = result
        .ok()
        .and_then(|body| serde_json::from_str::<Location>(&body).ok());
    let Some(location) = location else {
        return "查询失败".into();
    };
    let parts: Vec<_> = [
        location.country,
        location.region,
        location.city,
        location.organization,
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .collect();
    if parts.is_empty() {
        "—".into()
    } else {
        parts.join(" · ")
    }
}
