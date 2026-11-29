//! Detail dialog for a selected connection.

use std::{net::IpAddr, rc::Rc};

use gpui::{
    App, ClipboardItem, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use serde::Deserialize;

use crate::{
    backend,
    state::{clash::Connection, toast},
    ui,
};

use super::{
    Connections, Disconnect, dim, duration,
    feed::{Row, host, known, process, rule, with_port},
};

/// Modal body that follows the page's selection, live stats and geo lookup.
pub(super) struct Dialog {
    page: Entity<Connections>,
    scroll: crate::motion::SmoothScroll,
}

impl Dialog {
    pub(super) fn new(page: Entity<Connections>, cx: &mut Context<Self>) -> Self {
        cx.observe(&page, |_, _, cx| cx.notify()).detach();
        Self {
            page,
            scroll: crate::motion::SmoothScroll::new(),
        }
    }
}

impl Render for Dialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.page.clone();
        page.read(cx).detail_body(&page, &self.scroll, cx).unwrap_or_else(div)
    }
}

#[derive(Default)]
pub(super) struct Geo {
    ip: Option<IpAddr>,
    task: Option<gpui::Task<()>>,
    result: Option<Result<Location, String>>,
}

#[derive(Deserialize)]
struct Location {
    #[serde(default)]
    city: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    organization: String,
    #[serde(default)]
    asn_organization: String,
    asn: Option<u32>,
}

impl Geo {
    pub(super) fn select(&mut self, ip: Option<IpAddr>, cx: &mut Context<Connections>) {
        if self.ip == ip {
            return;
        }
        *self = Self::default();
        if let Some(ip) = ip {
            self.ip = Some(ip);
            self.lookup(ip, cx);
        }
    }

    fn lookup(&mut self, ip: IpAddr, cx: &mut Context<Connections>) {
        self.result = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = backend::fetch_url(format!("https://api.ip.sb/geoip/{ip}"), None)
                .await
                .and_then(|body| {
                    serde_json::from_str::<Location>(&body).map_err(|_| "无法读取归属地信息".into())
                });
            let _ = this.update(cx, |page, cx| {
                if page.geo.ip == Some(ip) {
                    page.geo.result = Some(result);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}

pub(super) fn public_ip(c: &Connection) -> Option<IpAddr> {
    let ip = [&c.metadata.destination_ip, &c.metadata.host]
        .into_iter()
        .find_map(|value| value.trim_matches(['[', ']']).parse::<IpAddr>().ok())?;
    let ip = ip.to_canonical();
    let public = match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || a == 0
                || a >= 240
                || (a == 100 && (64..=127).contains(&b))
                || (a == 198 && (18..=19).contains(&b)))
        }
        IpAddr::V6(v6) => {
            v6.segments()[0] & 0xe000 == 0x2000 && v6.segments()[..2] != [0x2001, 0x0db8]
        }
    };
    public.then_some(ip)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn panel(
    row: &Rc<Row>,
    geo: &Geo,
    now: i64,
    live: bool,
    closing: bool,
    view: &Entity<Connections>,
    scroll: &crate::motion::SmoothScroll,
    cx: &App,
) -> Div {
    let t = ui::tk(cx);
    let c = &row.conn;
    let meta = &c.metadata;
    let name = host(c).to_owned();
    let copy = name.clone();
    let id = c.id.clone();
    let close = view.clone();
    let disconnect = view.clone();
    let retry = view.clone();
    let ip = geo.ip;
    let (place, isp, asn, failed) = match &geo.result {
        Some(Ok(location)) => {
            let mut parts = Vec::new();
            for part in [&location.country, &location.region, &location.city] {
                if !part.is_empty() && !parts.contains(&part) {
                    parts.push(part);
                }
            }
            let place = parts
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" · ");
            let isp = if location.asn_organization.is_empty() {
                &location.organization
            } else {
                &location.asn_organization
            };
            (
                known(&place).to_owned(),
                known(isp).to_owned(),
                location.asn.map(|asn| format!("AS{asn}")),
                false,
            )
        }
        Some(Err(error)) => (format!("查询失败：{error}"), "—".into(), None, true),
        None if ip.is_some() => ("查询中…".into(), "—".into(), None, false),
        None => ("—".into(), "—".into(), None, false),
    };
    let mut chain = ui::row().gap(px(4.)).flex_wrap();
    if c.chains.is_empty() {
        chain = chain.child(dim("—", cx));
    }
    for (i, name) in c.chains.iter().rev().enumerate() {
        if i > 0 {
            chain = chain.child(dim("›", cx));
        }
        chain = chain.child(ui::tag(
            name.clone(),
            if i + 1 == c.chains.len() {
                t.accent
            } else {
                t.muted
            },
            cx,
        ));
    }
    let left = [
        ("规则", rule(c).to_owned(), true),
        ("入站", known(&meta.kind).into(), true),
        ("来源", with_port(&meta.source_ip, &meta.source_port), true),
        ("DNS 模式", known(&meta.dns_mode).into(), true),
        ("嗅探域名", known(&meta.sniff_host).into(), true),
    ];
    let right = [
        ("位置", place, false),
        ("运营商", isp, false),
        ("进程", process(c).into(), false),
        ("开始于", known(&c.start).into(), true),
        ("时长", duration(row, now), true),
    ];
    let wide = [
        ("规则内容", known(&c.rule_payload).into(), true),
        ("路径", known(&meta.process_path).into(), true),
    ];
    let column = |items: [(&'static str, String, bool); 5]| {
        ui::col()
            .flex_1()
            .min_w_0()
            .gap(px(8.))
            .children(items.into_iter().map(|(label, value, mono)| field(label, value, mono, cx)))
    };
    ui::col()
        .min_h_0()
        .child(
            ui::row()
                .flex_none()
                .items_start()
                .gap(px(8.))
                .px(px(20.))
                .pt(px(18.))
                .pb(px(14.))
                .child(
                    ui::col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(name),
                        )
                        .child(ui::mono(dim(
                            format!(
                                "{} · {}",
                                with_port(&meta.destination_ip, &meta.destination_port),
                                known(&meta.network).to_uppercase()
                            ),
                            cx,
                        ))),
                )
                .child(
                    ui::btn("connection-detail-close")
                        .small()
                        .ghost()
                        .icon("x")
                        .tooltip("关闭（Esc）")
                        .on_click(move |_, window, cx| {
                            close.update(cx, |page, cx| page.close_detail(window, cx))
                        }),
                ),
        )
        .child(scroll.driver())
        .child(
            ui::col()
                .id("connection-detail")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(scroll.handle())
                .px(px(20.))
                .pb(px(18.))
                .gap(px(16.))
                .child(
                    ui::row()
                        .gap(px(10.))
                        .flex_none()
                        .child(metric(
                            "下载",
                            c.download,
                            row.down_speed,
                            row.closed.is_none() && live,
                            t.down,
                            cx,
                        ))
                        .child(metric(
                            "上传",
                            c.upload,
                            row.up_speed,
                            row.closed.is_none() && live,
                            t.up,
                            cx,
                        )),
                )
                .child(
                    ui::col()
                        .flex_none()
                        .gap(px(6.))
                        .child(ui::label("出站链", cx))
                        .child(chain),
                )
                .child(
                    ui::row()
                        .flex_none()
                        .items_start()
                        .gap(px(24.))
                        .child(column(left))
                        .child(
                            column(right)
                                .when_some(asn, |d, value| d.child(field("ASN", value, true, cx))),
                        ),
                )
                .child(
                    ui::col()
                        .flex_none()
                        .gap(px(8.))
                        .children(
                            wide.into_iter()
                                .map(|(label, value, mono)| field(label, value, mono, cx)),
                        )
                        .when(failed, |d| {
                            d.child(
                                div().child(
                                    ui::btn("connection-geo-retry")
                                        .small()
                                        .label("重试位置查询")
                                        .on_click(move |_, _, cx| {
                                            if let Some(ip) = ip {
                                                retry.update(cx, |page, cx| {
                                                    page.geo.lookup(ip, cx)
                                                });
                                            }
                                        }),
                                ),
                            )
                        }),
                ),
        )
        .child(
            ui::row()
                .flex_none()
                .justify_end()
                .gap(px(8.))
                .px(px(20.))
                .py(px(14.))
                .border_t_1()
                .border_color(t.line)
                .child(
                    ui::btn("connection-copy-host")
                        .label("复制主机")
                        .disabled(copy == "—")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            toast::info(cx, "已复制主机");
                        }),
                )
                .when(row.closed.is_none(), |d| {
                    d.child(
                        ui::btn("connection-detail-disconnect")
                            .danger()
                            .label(if closing { "正在断开…" } else { "断开连接" })
                            .disabled(!live || closing)
                            .on_click(move |_, _, cx| {
                                disconnect.update(cx, |page, cx| {
                                    page.ask_disconnect(Disconnect::One(id.clone()), cx)
                                })
                            }),
                    )
                }),
        )
}

fn field(label: &'static str, value: String, mono: bool, cx: &App) -> Div {
    ui::row()
        .items_start()
        .gap(px(12.))
        .text_size(px(13.))
        .child(
            div()
                .flex_none()
                .w(px(64.))
                .text_color(ui::tk(cx).faint)
                .child(label),
        )
        .child(div().flex_1().min_w_0().when(mono, ui::mono).child(value))
}

fn metric(
    label: &'static str,
    bytes: f64,
    rate: f64,
    live: bool,
    color: gpui::Hsla,
    cx: &App,
) -> Div {
    ui::col()
        .flex_1()
        .min_w_0()
        .p(px(10.))
        .gap(px(2.))
        .rounded(px(ui::R_SM))
        .bg(ui::tk(cx).raised)
        .child(ui::label(label, cx))
        .child(ui::mono(
            div().text_size(px(15.)).child(ui::fmt_bytes(bytes)),
        ))
        .child(ui::mono(div().text_size(px(12.)).text_color(color).child(
            if live {
                ui::fmt_speed(rate)
            } else {
                "—".into()
            },
        )))
}
