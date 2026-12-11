//! Overview dashboard backed by the application's traffic and connection stores.

mod charts;
mod exit_ip;
mod probes;

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Div, Entity, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder, px,
};
use gpui_kit::component::tooltip::Tooltip;

use crate::{
    motion, shell,
    state::{
        appcfg,
        clash::{self, Endpoint, Proxy},
        configops,
        lifecycle::{self, CoreEvent},
        mode,
        nav::{self, Page},
        service,
        traffic::{self, Point, SocketState},
    },
    ui,
};

use self::probes::{Probe, Probes, SITES};
use super::connections::{
    self,
    feed::{self, Snapshot},
};

pub fn create(_: &mut Window, cx: &mut App) -> AnyView {
    connections::init(cx);
    cx.new(Overview::new).into()
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum GroupBy {
    #[default]
    Rule,
    Outbound,
}

#[derive(Clone)]
struct Dashboard {
    down: Option<f64>,
    up: Option<f64>,
    memory: Option<f64>,
    limit: Option<f64>,
    down_history: Vec<Point>,
    up_history: Vec<Point>,
    memory_history: Vec<Point>,
    connection_history: Vec<Point>,
    connections: Option<Snapshot>,
}

impl Dashboard {
    fn current(cx: &App) -> Self {
        let store = traffic::entity(cx);
        let traffic = store.read(cx);
        let feed = feed::entity(cx);
        let feed = feed.read(cx);
        let running = lifecycle::core_running(cx);
        let live = running && traffic.state == SocketState::Open;
        Self {
            down: traffic.down.filter(|_| live),
            up: traffic.up.filter(|_| live),
            memory: traffic.mem_inuse.filter(|_| live),
            limit: traffic.mem_limit.filter(|value| live && *value > 0.),
            down_history: traffic.down_hist.clone(),
            up_history: traffic.up_hist.clone(),
            memory_history: traffic.mem_hist.clone(),
            connection_history: traffic.conn_hist.clone(),
            connections: (running && feed.status == SocketState::Open)
                .then(|| feed.snapshot.clone()),
        }
    }
}

struct Overview {
    paused: Option<Dashboard>,
    group: GroupBy,
    show_ip: bool,
    probes: Probes,
    proxies: Option<Result<HashMap<String, Proxy>, String>>,
    proxy_task: Option<Task<()>>,
    /// Proxy mode last seen, to refresh the exit as soon as it changes.
    seen_mode: String,
    /// sing-box version, fetched by the sidebar.
    version: Entity<Option<String>>,
    /// Staggered entrance on first show; cleared once it has played.
    intro: bool,
    intro_task: Option<Task<()>>,
    /// Eased wheel scrolling for the page.
    scroll: motion::SmoothScroll,
    /// Retained continuous-motion chart views (self-animated at display refresh rate).
    traffic_chart: Entity<charts::TrafficChart>,
    sparks: [Entity<charts::SparkChart>; 4],
}

/// Stagger step between intro items and the time after which the wrappers are dropped.
const INTRO_STEP_MS: u64 = 45;
const INTRO_TOTAL_MS: u64 = 8 * INTRO_STEP_MS + motion::CARD_MS + 120;
/// How often the exit route is re-read while the overview is on screen.
const PROXY_POLL: Duration = Duration::from_secs(3);

impl Overview {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.observe(&traffic::entity(cx), |_, _, cx| cx.notify())
            .detach();
        cx.observe(&feed::entity(cx), |_, _, cx| cx.notify())
            .detach();
        cx.observe(&service::entity(cx), |_, _, cx| cx.notify())
            .detach();
        cx.observe(&mode::entity(cx), |page, mode, cx| {
            let current = mode.read(cx).mode.clone();
            if current != page.seen_mode {
                page.seen_mode = current;
                page.restart_proxy_refresh(cx);
            }
            cx.notify();
        })
        .detach();
        cx.observe(&nav::entity(cx), |page, _, cx| {
            if nav::current(cx) == Page::Overview {
                page.start_proxy_refresh(cx);
            } else {
                page.proxy_task = None;
            }
        })
        .detach();
        cx.observe(&appcfg::entity(cx), |_, _, cx| cx.notify())
            .detach();
        cx.observe(&configops::entity(cx), |_, _, cx| cx.notify())
            .detach();
        let version = shell::core_version(cx);
        cx.observe(&version, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&lifecycle::entity(cx), |page, _, event: &CoreEvent, cx| {
            match event {
                CoreEvent::Visibility(false) => page.proxy_task = None,
                CoreEvent::Visibility(true) => page.start_proxy_refresh(cx),
                CoreEvent::Down { .. }
                | CoreEvent::Restarted
                | CoreEvent::EndpointChanged { .. }
                | CoreEvent::Up { .. } => {
                    page.paused = None;
                    page.sync_charts_pause(cx);
                    page.proxies = None;
                    page.proxy_task = None;
                    page.probes.reset();
                    page.start_proxy_refresh(cx);
                    page.start_probes(cx);
                }
            }
            cx.notify();
        })
        .detach();
        let traffic_chart = cx.new(charts::TrafficChart::new);
        let sparks = [
            cx.new(|cx| charts::SparkChart::new(charts::SparkMetric::Down, cx)),
            cx.new(|cx| charts::SparkChart::new(charts::SparkMetric::Up, cx)),
            cx.new(|cx| charts::SparkChart::new(charts::SparkMetric::Connections, cx)),
            cx.new(|cx| charts::SparkChart::new(charts::SparkMetric::Memory, cx)),
        ];
        let mut page = Self {
            paused: None,
            group: GroupBy::Rule,
            show_ip: false,
            probes: Probes::new(),
            proxies: None,
            proxy_task: None,
            seen_mode: mode::entity(cx).read(cx).mode.clone(),
            version,
            intro: true,
            intro_task: None,
            scroll: motion::SmoothScroll::new(),
            traffic_chart,
            sparks,
        };
        page.start_proxy_refresh(cx);
        page.start_probes(cx);
        page
    }

    fn start_probes(&mut self, cx: &mut Context<Self>) {
        if lifecycle::core_running(cx) {
            let fingerprint = self.exit_fingerprint(cx);
            self.probes.restore_ips(fingerprint, cx);
            self.probes.check_sites(cx);
        }
    }

    /// The route traffic to ip.sb is expected to take: the mode, the resolved
    /// default exit chain and every selector's choice. `None` until known.
    fn exit_fingerprint(&self, cx: &App) -> Option<String> {
        let mode = mode::entity(cx).read(cx).mode.to_ascii_lowercase();
        if mode == "direct" {
            return Some(mode);
        }
        let proxies = self.proxies.as_ref()?.as_ref().ok()?;
        if mode.is_empty() {
            return None;
        }
        let chain = resolve_exit(proxies, &mode).unwrap_or_default().join(">");
        // Only manual choices: url-test groups re-pick on their own and would
        // keep asking ip.sb again.
        let mut selections: Vec<_> = proxies
            .iter()
            .filter(|(_, p)| p.kind.eq_ignore_ascii_case("selector"))
            .filter_map(|(name, p)| Some(format!("{name}={}", p.now.as_deref()?)))
            .collect();
        selections.sort_unstable();
        Some(format!("{mode}|{chain}|{}", selections.join(";")))
    }

    fn restart_proxy_refresh(&mut self, cx: &mut Context<Self>) {
        self.proxy_task = None;
        self.start_proxy_refresh(cx);
    }

    /// Re-reads the proxy list every few seconds while the overview is the shown
    /// page, so the default exit follows node and mode changes made elsewhere.
    fn start_proxy_refresh(&mut self, cx: &mut Context<Self>) {
        if self.proxy_task.is_some()
            || !lifecycle::core_running(cx)
            || !lifecycle::visible(cx)
            || nav::current(cx) != Page::Overview
        {
            return;
        }
        let endpoint = Endpoint::current(cx);
        self.proxy_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let result = clash::proxies(endpoint.clone())
                    .await
                    .map_err(|error| error.reason());
                if this
                    .update(cx, |page, cx| {
                        page.proxies = Some(result);
                        if let Some(fingerprint) = page.exit_fingerprint(cx) {
                            page.probes.exit_route(fingerprint, cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor().timer(PROXY_POLL).await;
            }
        }));
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if self.paused.take().is_none() {
            self.paused = Some(Dashboard::current(cx));
        }
        self.sync_charts_pause(cx);
        cx.notify();
    }

    fn sync_charts_pause(&self, cx: &mut Context<Self>) {
        if let Some(snap) = &self.paused {
            let frozen_end = self.traffic_chart.read(cx).current_display_end();
            self.traffic_chart.update(cx, |chart, cx| {
                chart.set_paused(
                    Some((snap.down_history.clone(), snap.up_history.clone(), frozen_end)),
                    cx,
                );
            });
            let histories = [
                &snap.down_history,
                &snap.up_history,
                &snap.connection_history,
                &snap.memory_history,
            ];
            for (spark, history) in self.sparks.iter().zip(histories) {
                spark.update(cx, |chart, cx| {
                    chart.set_paused(Some((history.clone(), frozen_end)), cx);
                });
            }
        } else {
            self.traffic_chart
                .update(cx, |chart, cx| chart.set_paused(None, cx));
            for spark in &self.sparks {
                spark.update(cx, |chart, cx| chart.set_paused(None, cx));
            }
        }
    }

    fn exit_panel(&self, running: bool, mode: &str, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = ui::tk(cx);
        let direct = mode.eq_ignore_ascii_case("direct");
        let (title, hint) = if direct {
            ("当前出口", "直连模式下所有流量都不经过代理")
        } else if mode.eq_ignore_ascii_case("rule") {
            ("默认代理", "规则模式下按规则分流，这里是第一个代理组当前选中的节点，具体连接可能走别的出口")
        } else {
            ("当前出口", "全局模式下所有流量都走这个节点")
        };
        let proxies = self.proxies.as_ref().and_then(|result| result.as_ref().ok());
        let path = if running && !direct {
            proxies.and_then(|proxies| resolve_exit(proxies, mode))
        } else {
            None
        };
        // Headline: node name, protocol and delay. The whole block opens the proxies page.
        let headline: Option<(String, String, Option<i64>)> = if running && direct {
            Some(("直连".into(), "不经过代理".into(), None))
        } else {
            path.as_ref().and_then(|path| path.last()).map(|node| {
                let proxy = proxies.and_then(|proxies| proxies.get(node));
                let kind = proxy.map(|p| p.kind.clone()).unwrap_or_default();
                let delay = proxy
                    .and_then(|p| p.history.last())
                    .map(|h| h.delay)
                    .filter(|delay| *delay > 0);
                (node.clone(), kind, delay)
            })
        };
        let placeholder = if !running {
            "sing-box 运行后显示出口".to_owned()
        } else {
            match &self.proxies {
                None => "正在获取出口…".into(),
                Some(Ok(_)) => "核心未报告可用的代理组".into(),
                Some(Err(reason)) => format!("获取出口失败：{reason}"),
            }
        };
        let top = div()
            .id("overview-exit-main")
            .flex()
            .flex_col()
            .gap(px(6.))
            .mx(px(-8.))
            .mt(px(-4.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(10.))
            .cursor_pointer()
            .on_click(|_, _, cx| nav::go(cx, Page::Proxies))
            .child(
                ui::row()
                    .gap(px(6.))
                    .child(heading(title))
                    .child(
                        div()
                            .id("overview-exit-hint")
                            .child(ui::icon("info", 13., t.faint))
                            .tooltip(move |window, cx| Tooltip::new(hint).build(window, cx)),
                    )
                    .child(div().flex_1())
                    .child(ui::icon("chevron-right", 14., t.faint)),
            )
            .child(match headline {
                Some((node, kind, delay)) => ui::row()
                    .gap(px(8.))
                    .child(
                        ui::col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(node),
                            )
                            .when(!kind.is_empty(), |d| d.child(subtle(kind, cx))),
                    )
                    .when_some(delay, |d, delay| {
                        d.child(ui::tag(format!("{delay} ms"), delay_color(delay as f64, cx), cx))
                    }),
                None => subtle(placeholder, cx),
            });
        let rest = crate::theme::with_alpha(t.hover, 0.);
        let hot = ui::surface_color(t.hover, cx);
        let mut card = card(cx).gap(px(10.)).child(motion::hover(
            top,
            "overview-exit-main-hover",
            window,
            cx,
            move |d, ph| d.bg(motion::mix(ph, rest, hot)),
        ));
        if let Some(path) = path.filter(|path| path.len() > 1) {
            let length = path.len();
            let mut chain = ui::row().gap(px(4.)).flex_wrap().pb(px(2.));
            for (i, name) in path.into_iter().enumerate() {
                if i > 0 {
                    chain = chain.child(subtle("›", cx));
                }
                let color = if i + 1 == length { t.accent } else { t.muted };
                chain = chain.child(
                    div()
                        .id(("overview-chain", i))
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.75))
                        .on_click(|_, _, cx| nav::go(cx, Page::Proxies))
                        .child(ui::tag(name, color, cx)),
                );
            }
            card = card.child(chain);
        }
        let toggle = cx.entity();
        let refresh = cx.entity();
        card.child(div().w_full().h(px(1.)).mt(px(6.)).bg(t.line))
            .child(
                ui::row()
                    .gap(px(4.))
                    .flex_wrap()
                    .child(ui::label("出口 IP", cx).flex_1())
                    .child(
                        ui::btn("overview-toggle-ip")
                            .small()
                            .ghost()
                            .icon(if self.show_ip { "eye-off" } else { "eye" })
                            .label(if self.show_ip {
                                "隐藏 IP"
                            } else {
                                "显示 IP"
                            })
                            .on_click(move |_, _, cx| {
                                toggle.update(cx, |page, cx| {
                                    page.show_ip = !page.show_ip;
                                    cx.notify();
                                })
                            }),
                    )
                    .child(
                        ui::btn("overview-refresh-ip")
                            .small()
                            .ghost()
                            .icon("refresh-cw")
                            .tooltip("重新检测出口 IP")
                            .disabled(!running || self.probes.ip_busy())
                            .on_click(move |_, _, cx| {
                                refresh.update(cx, |page, cx| {
                                    let fingerprint = page.exit_fingerprint(cx);
                                    page.probes.check_ips([true; 2], fingerprint, cx);
                                })
                            }),
                    ),
            )
            .children(
                [("直连出口", "ipip.net"), ("代理出口", "ip.sb")]
                    .into_iter()
                    .zip(&self.probes.ips)
                    .map(|((label, source), probe)| {
                        let value = match probe {
                            Probe::Idle => subtle(if running { "待检测" } else { "—" }, cx),
                            Probe::Pending => subtle("检测中…", cx),
                            Probe::Failed(reason) => subtle(format!("检测失败：{reason}"), cx),
                            // The location pins the user down as much as the address does,
                            // so both stay hidden until asked for.
                            Probe::Done(_) if !self.show_ip => subtle("已隐藏", cx),
                            Probe::Done(ip) => ui::col()
                                .gap(px(2.))
                                .child(subtle(
                                    if ip.location.is_empty() {
                                        "位置未知".to_owned()
                                    } else {
                                        ip.location.clone()
                                    },
                                    cx,
                                ))
                                .child(ui::mono(subtle(ip.ip.clone(), cx))),
                        };
                        ui::row()
                            .items_start()
                            .gap(px(12.))
                            .child(
                                ui::col()
                                    .w(px(64.))
                                    .flex_none()
                                    .child(subtle(label, cx))
                                    .child(
                                        div().text_size(px(10.)).text_color(t.faint).child(source),
                                    ),
                            )
                            .child(value.flex_1().min_w_0())
                    }),
            )
    }

    fn sites_panel(&self, running: bool, view: &Entity<Self>, cx: &App) -> Div {
        let refresh = view.clone();
        let t = ui::tk(cx);
        let busy = self.probes.site_busy();
        card(cx)
            .gap(px(8.))
            .child(
                ui::row()
                    .gap(px(6.))
                    .child(heading("站点延迟").flex_1())
                    .child(
                        ui::btn("overview-retest-sites")
                            .small()
                            .ghost()
                            .label(if busy { "测试中…" } else { "重新测试" })
                            .disabled(!running || busy)
                            .on_click(move |_, _, cx| {
                                refresh.update(cx, |page, cx| page.probes.check_sites(cx))
                            }),
                    ),
            )
            .children(
                SITES
                    .iter()
                    .zip(&self.probes.sites)
                    .map(|((name, domain, _), probe)| {
                        let (label, color) = match probe {
                            Probe::Idle => ("—".into(), t.faint),
                            Probe::Pending => ("测试中…".into(), t.faint),
                            Probe::Done(delay) => {
                                (format!("{delay:.0} ms"), delay_color(*delay, cx))
                            }
                            Probe::Failed(_) => ("失败".into(), t.err),
                        };
                        ui::row()
                            .gap(px(10.))
                            .h(px(36.))
                            .flex_none()
                            .child(ui::dot(color, 6.))
                            .child(
                                ui::col()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_row().items_baseline().gap(px(8.)).child(div().text_size(px(13.)).child(*name))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(t.faint)
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(match probe {
                                                Probe::Failed(reason) => reason.clone(),
                                                _ => (*domain).to_owned(),
                                            }),
                                    ),
                            )
                            .child(ui::mono(
                                div().text_size(px(12.)).text_color(color).child(label),
                            ))
                    }),
            )
    }
}

impl Render for Overview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::tk(cx);
        let view = cx.entity();
        let pause = view.clone();
        if self.intro && self.intro_task.is_none() {
            self.intro_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(INTRO_TOTAL_MS))
                    .await;
                let _ = this.update(cx, |page, cx| {
                    page.intro = false;
                    cx.notify();
                });
            }));
        }
        let intro = self.intro;
        let service = service::entity(cx);
        let svc = service.read(cx);
        let running = svc.running();
        let uptime = svc.status.uptime_seconds;
        let settled = svc.settled;
        let service_text = svc.settled.text();
        let mode = mode::entity(cx).read(cx).mode.clone();
        let version = self.version.read(cx).clone().filter(|_| running);
        let profile = shell::profile_status(cx);
        let current = self
            .paused
            .clone()
            .unwrap_or_else(|| Dashboard::current(cx));
        let feed = feed::entity(cx);
        let feed = feed.read(cx);
        let traffic = traffic::entity(cx);
        let traffic = traffic.read(cx);
        let status = if !running {
            match svc.busy {
                Some(service::Busy::Starting) => ("正在启动".into(), t.warn),
                Some(service::Busy::Restarting) => ("正在重启".into(), t.warn),
                Some(service::Busy::Stopping) => ("正在停止".into(), t.warn),
                None => (format!("sing-box {service_text}"), t.faint),
            }
        } else if traffic.state == SocketState::Failed || feed.status == SocketState::Failed {
            ("Clash API 地址无效".into(), t.err)
        } else if traffic.failures.max(feed.failures) >= 3 {
            ("Clash API 重连中".into(), t.warn)
        } else if self.paused.is_some() {
            ("已暂停".into(), t.warn)
        } else if traffic.state == SocketState::Open && feed.status == SocketState::Open {
            ("实时".into(), t.ok)
        } else {
            ("正在连接".into(), t.warn)
        };
        let endpoint_issue = running
            && (traffic.state == SocketState::Failed
                || feed.status == SocketState::Failed
                || traffic.failures.max(feed.failures) >= 3);
        // "默认配置 · 更新于 3 小时前 · sing-box 1.14.3 · 已运行 22 小时"
        let sep = || subtle("·", cx).text_color(t.faint);
        let meta = ui::row()
            .gap(px(6.))
            .flex_wrap()
            .text_size(px(12.))
            .text_color(t.muted)
            .child(
                div()
                    .id("overview-profile")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.text))
                    .on_click(|_, _, cx| nav::go(cx, Page::Config))
                    .tooltip(|window, cx| Tooltip::new("前往配置").build(window, cx))
                    .child(profile.name)
                    .child(div().text_color(t.faint).child("·"))
                    .child(
                        div()
                            .when(profile.failed, |d| d.text_color(t.err))
                            .child(profile.detail),
                    ),
            )
            .when_some(version, |d, full| {
                let tip: SharedString =
                    format!("sing-box {}", full.trim_start_matches("sing-box").trim()).into();
                d.child(sep()).child(
                    div()
                        .id("overview-version")
                        .flex()
                        .flex_row()
                        .gap(px(4.))
                        .child("sing-box")
                        .child(ui::mono(div().child(shell::short_version(&full))))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                )
            })
            .when_some(uptime.filter(|_| running), |d, uptime| {
                d.child(sep())
                    .child(format!("已运行 {}", ui::fmt_duration_zh(uptime)))
            });
        let header = ui::row()
            .gap(px(12.))
            .flex_wrap()
            .child(
                ui::col()
                    .flex_1()
                    .min_w(px(240.))
                    .gap(px(4.))
                    .child(
                        ui::row()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("概览"),
                            )
                            .child(
                                ui::row()
                                    .gap(px(6.))
                                    .child(ui::dot(status.1, 6.))
                                    .child(subtle(status.0, cx)),
                            ),
                    )
                    .child(meta),
            )
            .child(
                ui::row()
                    .gap(px(8.))
                    .flex_wrap()
                    .when(endpoint_issue, |d| {
                        d.child(
                            ui::btn("overview-service-settings")
                                .small()
                                .label("检查 API 配置")
                                .on_click(|_, _, cx| {
                                    nav::go_anchor(cx, Page::Settings, Some("clash-api"))
                                }),
                        )
                    })
                    .child(
                        ui::btn("overview-pause")
                            .icon(if self.paused.is_some() { "play" } else { "pause" })
                            .label(if self.paused.is_some() { "继续" } else { "暂停" })
                            .disabled(!running)
                            .on_click(move |_, _, cx| {
                                pause.update(cx, |page, cx| page.toggle_pause(cx))
                            }),
                    ),
            );
        let notice = (!running).then(|| {
            card(cx).child(crate::notice::service_notice("overview-notice", "概览数据", settled, cx))
        });
        let summary = kpis(&current, &self.sparks, intro, cx);
        // A flex column, so the plot can grow into the height the neighbouring panel sets.
        let plot = card(cx)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                ui::row()
                    .gap(px(12.))
                    .flex_wrap()
                    .child(heading("流量").flex_1())
                    .child(legend("下载", t.down, cx))
                    .child(legend("上传", t.up, cx)),
            )
            .child(self.traffic_chart.clone())
            .when(
                current.down_history.iter().all(|p| p.1.is_none())
                    && current.up_history.iter().all(|p| p.1.is_none()),
                |d| d.child(subtle("等待流量采样", cx)),
            );
        let exit = self.exit_panel(running, &mode, window, cx);
        let destinations = destinations(current.connections.as_ref(), self.group, &view, cx);
        let sites = self.sites_panel(running, &view, cx);
        let scroller = ui::col()
            .id("overview-scroll")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .child(
                ui::col()
                    .w_full()
                    .flex_none()
                    .gap(px(16.))
                    .px(px(28.))
                    .pt(px(22.))
                    .pb(px(28.))
                    .child(reveal(header, intro, "ov-intro-header", 0))
                    .when_some(notice, |d, n| d.child(reveal(n, intro, "ov-intro-notice", 1)))
                    .child(summary)
                    .child(reveal(pair(plot, exit), intro, "ov-intro-pair1", 5))
                    .child(reveal(pair(destinations, sites), intro, "ov-intro-pair2", 7)),
            );
        ui::col()
            .size_full()
            .min_h_0()
            .child(self.scroll.driver())
            .child(scroller)
    }
}

/// First-show stagger: item `step` fades and rises in `step × INTRO_STEP_MS` after the page.
fn reveal(el: Div, intro: bool, id: &'static str, step: u64) -> AnyElement {
    if intro {
        motion::enter_after(el, id, step * INTRO_STEP_MS, 10.).into_any_element()
    } else {
        el.into_any_element()
    }
}

fn pair(left: Div, right: Div) -> Div {
    ui::row()
        .items_stretch()
        .flex_wrap()
        .gap(px(10.))
        .w_full()
        .child(left.flex_basis(px(480.)).flex_grow(2.).min_w_0())
        .child(right.flex_basis(px(280.)).flex_grow_1().min_w_0())
}

fn card(cx: &App) -> Div {
    ui::panel(cx).px(px(14.)).py(px(12.))
}

/// Width of the KPI trend line. KPI cards can be as narrow as 200px, so it stays small enough
/// to leave the secondary text room.
const SPARK_W: f32 = 64.;

/// Distance between the baselines of 22px and 12px mono text when their boxes share a bottom
/// edge, measured from a render.
const UNIT_LIFT: f32 = 4.33;

fn subtle(value: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .text_color(ui::tk(cx).muted)
        .child(value.into())
}

fn heading(value: &'static str) -> Div {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(value)
}

fn delay_color(delay: f64, cx: &App) -> Hsla {
    let t = ui::tk(cx);
    if delay < 200. {
        t.ok
    } else if delay < 500. {
        t.warn
    } else {
        t.err
    }
}

fn legend(label: &'static str, color: Hsla, cx: &App) -> Div {
    ui::row()
        .gap(px(6.))
        .child(div().w(px(10.)).h(px(2.)).bg(color))
        .child(subtle(label, cx))
}

fn kpis(data: &Dashboard, sparks: &[Entity<charts::SparkChart>; 4], intro: bool, cx: &App) -> Div {
    let t = ui::tk(cx);
    let no_value = || "—".to_owned();
    let total = |value| format!("累计 {}", ui::fmt_bytes(value));
    let protocols = data.connections.as_ref().map(|s| {
        let mut tcp = 0;
        let mut udp = 0;
        for row in s.active.iter() {
            let net = &row.conn.metadata.network;
            tcp += usize::from(net.eq_ignore_ascii_case("tcp"));
            udp += usize::from(net.eq_ignore_ascii_case("udp"));
        }
        format!("TCP {tcp} · UDP {udp}")
    });
    let metrics = [
        (
            "下载",
            data.down.map_or_else(no_value, ui::fmt_speed),
            data.connections.as_ref().map(|s| total(s.down)),
            sparks[0].clone(),
            t.down,
        ),
        (
            "上传",
            data.up.map_or_else(no_value, ui::fmt_speed),
            data.connections.as_ref().map(|s| total(s.up)),
            sparks[1].clone(),
            t.up,
        ),
        (
            "活跃连接",
            data.connections
                .as_ref()
                .map_or_else(no_value, |s| s.active.len().to_string()),
            protocols,
            sparks[2].clone(),
            t.accent,
        ),
        (
            "核心内存",
            data.memory.map_or_else(no_value, ui::fmt_bytes),
            data.limit
                .map(|v| format!("上限 {}", ui::fmt_bytes(v)))
                .or_else(|| {
                    let peak = charts::peak(&data.memory_history);
                    (peak > 0.).then(|| format!("峰值 {}", ui::fmt_bytes(peak)))
                }),
            sparks[3].clone(),
            t.ok,
        ),
    ];
    ui::row()
        .w_full()
        .flex_wrap()
        .items_stretch()
        .gap(px(10.))
        .children(
            metrics
                .into_iter()
                .enumerate()
                .map(|(i, (label, value, secondary, spark, color))| {
                    let (number, unit) = value.rsplit_once(' ').unwrap_or((&value, ""));
                    let card = card(cx)
                        .pb(px(10.))
                        .flex_basis(px(200.))
                        .flex_grow_1()
                        .min_w(px(200.))
                        .gap(px(2.))
                        .child(
                            ui::row()
                                .gap(px(6.))
                                .child(div().size(px(6.)).rounded(px(2.)).bg(color))
                                .child(ui::label(label, cx)),
                        )
                        // Value and its note form one block; the trend line is centred on it.
                        // Absolute, with the block padded to clear it.
                        .child(
                            ui::col()
                                .relative()
                                .gap(px(2.))
                                .pr(px(SPARK_W + 8.))
                                .child(
                                    // gpui has no text baselines, so `items_baseline` lines up the
                                    // bottom edges; lift the smaller unit onto the number's baseline.
                                    ui::row()
                                        .gap(px(4.))
                                        .items_end()
                                        .child(ui::mono(
                                            div()
                                                .text_size(px(22.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(number.to_owned()),
                                        ))
                                        .when(!unit.is_empty(), |d| {
                                            d.child(ui::mono(subtle(unit.to_owned(), cx)).mb(px(UNIT_LIFT)))
                                        }),
                                )
                                .child(
                                    subtle(secondary.unwrap_or_else(no_value), cx)
                                        .whitespace_nowrap()
                                        .truncate(),
                                )
                                .child(
                                    ui::row()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .right_0()
                                        .items_center()
                                        .child(spark),
                                ),
                        );
                    if intro {
                        let delay = (1 + i as u64) * INTRO_STEP_MS;
                        motion::enter_after(card, ("ov-intro-kpi", i), delay, 10.).into_any_element()
                    } else {
                        card.into_any_element()
                    }
                }),
        )
}

fn resolve_exit(proxies: &HashMap<String, Proxy>, mode: &str) -> Option<Vec<String>> {
    if mode.is_empty() {
        return None;
    }
    let global = proxies.get("GLOBAL");
    let start = if mode.eq_ignore_ascii_case("global") && global.is_some() {
        "GLOBAL"
    } else {
        let names = global.and_then(|p| p.all.as_ref());
        let selector = |name: &str| {
            name != "GLOBAL"
                && proxies.get(name).is_some_and(|p| {
                    p.kind.eq_ignore_ascii_case("selector")
                        && p.all.as_ref().is_some_and(|all| !all.is_empty())
                })
        };
        match names {
            Some(names) => names.iter().map(String::as_str).find(|name| selector(name)),
            None => proxies
                .keys()
                .map(String::as_str)
                .filter(|name| selector(name))
                .min(),
        }?
    };
    let mut seen = HashSet::new();
    let mut chain = Vec::new();
    let mut node = start;
    loop {
        if !seen.insert(node) {
            return None;
        }
        if node != "GLOBAL" {
            chain.push(node.to_owned());
        }
        let Some(next) = proxies
            .get(node)
            .and_then(|p| p.now.as_deref())
            .filter(|n| !n.is_empty())
        else {
            break;
        };
        node = next;
    }
    if proxies
        .get(node)
        .is_some_and(|p| p.all.as_ref().is_some_and(|all| !all.is_empty()))
    {
        return None;
    }
    (!chain.is_empty()).then_some(chain)
}

#[derive(Default)]
struct Destination {
    count: usize,
    bytes: f64,
}

fn destinations(
    snapshot: Option<&Snapshot>,
    group: GroupBy,
    view: &Entity<Overview>,
    cx: &App,
) -> Div {
    let t = ui::tk(cx);
    let select = view.clone();
    let title = if group == GroupBy::Rule {
        "规则"
    } else {
        "出站"
    };
    let mut groups = HashMap::<_, Destination>::new();
    if let Some(snapshot) = snapshot {
        for row in snapshot.active.iter() {
            let conn = &row.conn;
            let label = match group {
                GroupBy::Rule => {
                    if conn.rule_payload.is_empty() {
                        feed::rule(conn)
                    } else {
                        &conn.rule_payload
                    }
                }
                GroupBy::Outbound => conn
                    .chains
                    .first()
                    .map(String::as_str)
                    .unwrap_or("未知出站"),
            };
            let entry = groups.entry(label.to_owned()).or_default();
            entry.count += 1;
            entry.bytes += conn.download.max(0.) + conn.upload.max(0.);
        }
    }
    let all_bytes: f64 = groups.values().map(|entry| entry.bytes).sum();
    let all_count: usize = groups.values().map(|entry| entry.count).sum();
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|(an, a), (bn, b)| {
        b.bytes
            .total_cmp(&a.bytes)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| an.cmp(bn))
    });
    const LIMIT: usize = 8;
    if groups.len() > LIMIT {
        let remainder = groups.split_off(LIMIT - 1);
        let mut other = Destination::default();
        for (_, item) in remainder {
            other.count += item.count;
            other.bytes += item.bytes;
        }
        groups.push(("其余去向".into(), other));
    }
    let row = || ui::row().gap(px(12.)).px(px(6.));
    let columns = |base: Div, label: Div, count: Div, share: Div, bytes: Div| {
        base.child(
            label
                .flex_basis(px(120.))
                .flex_grow(1.2)
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis(),
        )
        .child(count.w(px(56.)).flex_none().text_right())
        .child(share.flex_basis(px(80.)).flex_grow(2.).min_w(px(30.)))
        .child(bytes.w(px(72.)).flex_none().text_right())
    };
    card(cx)
        .gap(px(8.))
        .child(
            ui::row()
                .gap(px(6.))
                .child(heading("流量去向").flex_1())
                .child(ui::pills(
                    "overview-destination-group",
                    vec![
                        (GroupBy::Rule, "按规则".into()),
                        (GroupBy::Outbound, "按出站".into()),
                    ],
                    &group,
                    move |group, _, cx| {
                        select.update(cx, |page, cx| {
                            page.group = group;
                            cx.notify();
                        })
                    },
                    cx,
                )),
        )
        .when(groups.is_empty(), |d| {
            d.child(subtle(
                if snapshot.is_some() {
                    "当前没有活跃连接"
                } else {
                    "等待连接数据"
                },
                cx,
            ))
        })
        .when(!groups.is_empty(), |d| {
            d.child(columns(
                row().text_size(px(11.)).text_color(t.faint),
                div().child(title),
                div().child("连接"),
                div().child("占比"),
                div().child("流量"),
            ))
        })
        .children(groups.into_iter().enumerate().map(|(i, (name, entry))| {
            let fraction = if all_bytes > 0. {
                entry.bytes / all_bytes
            } else {
                entry.count as f64 / all_count as f64
            };
            let color = [
                t.accent, t.ok, t.up, t.down, t.warn, t.muted, t.faint, t.line2,
            ][i];
            let bar = ui::row()
                .gap(px(6.))
                .child(
                    div().h(px(6.)).flex_1().rounded_full().bg(t.raised).child(
                        div()
                            .h_full()
                            .w(gpui::relative(fraction.clamp(0., 1.) as f32))
                            .rounded_full()
                            .bg(color),
                    ),
                )
                .child(ui::mono(
                    div()
                        .text_size(px(10.))
                        .text_color(t.faint)
                        .child(format!("{:.0}%", fraction * 100.)),
                ));
            columns(
                row().h(px(36.)).flex_none().text_size(px(12.)),
                div().child(name),
                ui::mono(div().child(entry.count.to_string())),
                bar,
                ui::mono(div().child(ui::fmt_bytes(entry.bytes))),
            )
        }))
}
