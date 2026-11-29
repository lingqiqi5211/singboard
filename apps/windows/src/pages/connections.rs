//! Connections table; a selected connection opens in a detail dialog.

mod detail;
pub(super) mod feed;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use futures::{StreamExt, stream};
use gpui::{
    AnyView, App, AppContext, Context, Div, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px, uniform_list,
};
use gpui_kit::component::{
    IndexPath,
    input::{Input, InputEvent, InputState},
    select::{SearchableVec, Select, SelectEvent, SelectState},
};

use crate::{
    state::{
        appcfg::now_ms,
        clash::{self, Endpoint},
        modal,
        nav::{self, Page},
        service, toast,
        traffic::SocketState,
    },
    ui,
};

use self::feed::{Row, Snapshot, host, matches, process, rule, with_port};

/// Attach the shared read-only collector after the app's state stores are initialized.
pub fn init(cx: &mut App) {
    feed::init(cx);
}

pub fn create(window: &mut Window, cx: &mut App) -> AnyView {
    init(cx);
    cx.new(|cx| Connections::new(window, cx)).into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Active,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Sort {
    #[default]
    Recent,
    Oldest,
    Longest,
    DownSpeed,
    UpSpeed,
    DownTotal,
    UpTotal,
    Host,
}

impl Sort {
    const OPTIONS: [(Self, &'static str); 8] = [
        (Self::Recent, "最新"),
        (Self::Oldest, "最早"),
        (Self::Longest, "时长最长"),
        (Self::DownSpeed, "下载速度"),
        (Self::UpSpeed, "上传速度"),
        (Self::DownTotal, "下载总量"),
        (Self::UpTotal, "上传总量"),
        (Self::Host, "主机名"),
    ];

    fn supports(self, tab: Tab) -> bool {
        tab == Tab::Active || !matches!(self, Self::DownSpeed | Self::UpSpeed)
    }

    fn label(self) -> &'static str {
        Self::OPTIONS.iter().find(|(sort, _)| *sort == self).map_or("", |(_, label)| label)
    }

    /// Preference key holding the sort picked for `tab`.
    fn key(tab: Tab) -> &'static str {
        if tab == Tab::Active { "connections.sort.active" } else { "connections.sort.closed" }
    }
}

type SortSelect = SelectState<SearchableVec<&'static str>>;

struct Connections {
    tab: Tab,
    active_sort: Entity<SortSelect>,
    closed_sort: Entity<SortSelect>,
    input: Entity<InputState>,
    scroll: crate::motion::SmoothScroll,
    list_focus: FocusHandle,
    paused: Option<(Snapshot, i64)>,
    hovered_rows: Option<Rc<Vec<Rc<Row>>>>,
    shown_rows: Rc<Vec<Rc<Row>>>,
    selected: Option<Rc<Row>>,
    geo: detail::Geo,
    /// Modal id of the open detail dialog.
    detail_modal: Option<u64>,
    epoch: u64,
    closing: HashSet<String>,
    closing_request: bool,
}

impl Connections {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder("主机、IP、端口、进程、规则或节点"));
        cx.subscribe(&input, |page, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                page.reset_order();
                cx.notify();
            }
        })
        .detach();
        let mut make_sort = |tab| {
            let key = Sort::key(tab);
            let items: Vec<_> = Sort::OPTIONS
                .iter()
                .filter(|(sort, _)| sort.supports(tab))
                .map(|(_, label)| *label)
                .collect();
            let stored: Option<String> = crate::prefs::prefs(cx).read(cx).ui_get(key);
            let index = items.iter().position(|label| Some(*label) == stored.as_deref()).unwrap_or(0);
            let control = cx.new(|cx| {
                SelectState::new(
                    SearchableVec::new(items),
                    Some(IndexPath::new(index)),
                    window,
                    cx,
                )
            });
            cx.subscribe(&control, move |page, control, _: &SelectEvent<SearchableVec<&'static str>>, cx| {
                if let Some(label) = control.read(cx).selected_value().copied() { crate::prefs::set_ui(cx, key, label); }
                page.reset_order();
                cx.notify();
            })
            .detach();
            control
        };
        let active_sort = make_sort(Tab::Active);
        let closed_sort = make_sort(Tab::Closed);
        let store = feed::entity(cx);
        cx.observe(&store, |page, store, cx| {
            let feed = store.read(cx);
            if page.epoch != feed.epoch {
                page.epoch = feed.epoch;
                page.clear_selection(cx);
                page.paused = None;
                page.closing.clear();
                page.closing_request = false;
                page.reset_order();
            } else if page.selected.is_some() || !page.closing.is_empty() {
                let selected = page.selected.as_ref().and_then(|selected| {
                    feed.snapshot
                        .active
                        .iter()
                        .chain(feed.snapshot.closed.iter())
                        .find(|row| row.conn.id == selected.conn.id)
                        .cloned()
                });
                if page.paused.is_none() {
                    if let Some(row) = selected {
                        page.selected = Some(row);
                    }
                }
                if !page.closing.is_empty() {
                    let alive: HashSet<_> = feed
                        .snapshot
                        .active
                        .iter()
                        .map(|row| &row.conn.id)
                        .collect();
                    page.closing.retain(|id| alive.contains(id));
                }
            }
            cx.notify();
        })
        .detach();
        cx.observe(&service::entity(cx), |_, _, cx| cx.notify()).detach();
        let search = input.downgrade();
        crate::shell::register_search(cx, Page::Connections, move |window, cx| {
            if let Some(search) = search.upgrade() {
                search.update(cx, |search, cx| {
                    search.focus(window, cx);
                    search.select_all(window, cx);
                });
            }
        });
        Self {
            tab: Tab::Active,
            active_sort,
            closed_sort,
            input,
            scroll: crate::motion::SmoothScroll::new(),
            list_focus: cx.focus_handle(),
            paused: None,
            hovered_rows: None,
            shown_rows: Rc::default(),
            selected: None,
            geo: detail::Geo::default(),
            detail_modal: None,
            epoch: store.read(cx).epoch,
            closing: HashSet::new(),
            closing_request: false,
        }
    }

    fn reset_order(&mut self) {
        self.hovered_rows = None;
        self.scroll.list().scroll_to_item_strict(0, ScrollStrategy::Top);
    }

    fn pick_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.clear_selection(cx);
            self.reset_order();
            cx.notify();
        }
    }

    fn sort_control(&self) -> &Entity<SortSelect> {
        match self.tab {
            Tab::Active => &self.active_sort,
            Tab::Closed => &self.closed_sort,
        }
    }

    fn current_sort(&self, cx: &App) -> Sort {
        self.sort_control()
            .read(cx)
            .selected_value()
            .and_then(|selected| Sort::OPTIONS.iter().find(|(_, label)| label == selected))
            .map(|(sort, _)| *sort)
            .unwrap_or_default()
    }

    /// Column header click: sort by that column, or back to newest first if it already is.
    fn sort_by_column(&mut self, sort: Sort, window: &mut Window, cx: &mut Context<Self>) {
        let next = if self.current_sort(cx) == sort { Sort::Recent } else { sort };
        let label = next.label();
        self.sort_control()
            .update(cx, |select, cx| select.set_selected_value(&label, window, cx));
        crate::prefs::set_ui(cx, Sort::key(self.tab), label);
        self.reset_order();
        cx.notify();
    }

    /// Highlight `row`; `open` also shows it in the detail dialog (click or Enter).
    fn select_row(&mut self, row: Rc<Row>, open: bool, cx: &mut Context<Self>) {
        self.selected = Some(row);
        if open {
            self.open_detail(cx);
        }
        cx.notify();
    }

    fn open_detail(&mut self, cx: &mut Context<Self>) {
        let Some(row) = &self.selected else { return };
        self.geo.select(detail::public_ip(&row.conn), cx);
        if self.detail_modal.is_none() {
            let page = cx.entity();
            let weak = page.downgrade();
            let dialog = cx.new(|cx| detail::Dialog::new(page, cx));
            let dismiss: modal::Action = Rc::new(move |window, cx| {
                let _ = weak.update(cx, |page, cx| page.close_detail(window, cx));
            });
            self.detail_modal = Some(modal::open(cx, dialog.into(), 620., Some(dismiss)));
        }
    }

    fn close_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.detail_modal.take() {
            modal::close(cx, id);
        }
        self.geo = detail::Geo::default();
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.geo = detail::Geo::default();
        if let Some(id) = self.detail_modal.take() {
            modal::close(cx, id);
        }
    }

    /// Detail dialog body for the selected connection, as of the current (or paused) snapshot.
    fn detail_body(
        &self,
        view: &Entity<Self>,
        scroll: &crate::motion::SmoothScroll,
        cx: &App,
    ) -> Option<Div> {
        let row = self.selected.as_ref()?;
        let feed = feed::entity(cx).read(cx);
        let live = service::entity(cx).read(cx).running() && feed.status == SocketState::Open;
        let open = live && feed.snapshot.active.iter().any(|r| r.conn.id == row.conn.id);
        let now = self.paused.as_ref().map_or_else(now_ms, |(_, at)| *at);
        Some(detail::panel(
            row,
            &self.geo,
            now,
            open,
            self.closing_request || self.closing.contains(&row.conn.id),
            view,
            scroll,
            cx,
        ))
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if self.paused.take().is_none() {
            self.paused = Some((feed::entity(cx).read(cx).snapshot.clone(), now_ms()));
        } else if let Some(selected) = &self.selected {
            let feed = feed::entity(cx);
            let snapshot = &feed.read(cx).snapshot;
            if let Some(row) = snapshot
                .active
                .iter()
                .chain(snapshot.closed.iter())
                .find(|row| row.conn.id == selected.conn.id)
            {
                self.selected = Some(row.clone());
            }
        }
        self.hovered_rows = None;
        cx.notify();
    }

    fn rows(&self, snapshot: &Snapshot, query: &str, now: i64, cx: &App) -> Vec<Rc<Row>> {
        let source = match self.tab {
            Tab::Active => &snapshot.active,
            Tab::Closed => &snapshot.closed,
        };
        let sort = self.current_sort(cx);
        let mut rows: Vec<_> = source
            .iter()
            .filter(|row| matches(&row.conn, query))
            .cloned()
            .collect();
        rows.sort_by(|a, b| {
            let time = |r: &Row| r.closed.or(r.started);
            let order = match sort {
                Sort::Recent => time(b).cmp(&time(a)),
                Sort::Oldest => time(a).cmp(&time(b)),
                Sort::Longest => b.seconds(now).cmp(&a.seconds(now)),
                Sort::DownSpeed => b.down_speed.total_cmp(&a.down_speed),
                Sort::UpSpeed => b.up_speed.total_cmp(&a.up_speed),
                Sort::DownTotal => b.conn.download.total_cmp(&a.conn.download),
                Sort::UpTotal => b.conn.upload.total_cmp(&a.conn.upload),
                Sort::Host => host(&a.conn)
                    .to_lowercase()
                    .cmp(&host(&b.conn).to_lowercase()),
            };
            order
                .then_with(|| time(b).cmp(&time(a)))
                .then_with(|| a.conn.id.cmp(&b.conn.id))
        });
        if let Some(order) = &self.hovered_rows {
            let mut current: HashMap<_, _> =
                rows.iter().map(|row| (row.conn.id.as_str(), row)).collect();
            let mut stable: Vec<_> = order
                .iter()
                .map(|old| {
                    current
                        .remove(old.conn.id.as_str())
                        .cloned()
                        .unwrap_or_else(|| old.clone())
                })
                .collect();
            stable.extend(
                rows.iter()
                    .filter(|row| current.contains_key(row.conn.id.as_str()))
                    .cloned(),
            );
            stable
        } else {
            rows
        }
    }

    fn ask_disconnect(&mut self, target: Disconnect, cx: &mut Context<Self>) {
        let feed = feed::entity(cx);
        let current = feed.read(cx);
        if self.closing_request
            || modal::is_open(cx)
            || current.status != SocketState::Open
            || !service::entity(cx).read(cx).running()
        {
            return;
        }
        let ids: Vec<_> = current
            .snapshot
            .active
            .iter()
            .filter(|row| {
                !self.closing.contains(&row.conn.id)
                    && match &target {
                        Disconnect::One(id) => row.conn.id == *id,
                        Disconnect::Filtered(query) => matches(&row.conn, query),
                        Disconnect::All => true,
                    }
            })
            .map(|row| row.conn.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let count = ids.len();
        let opts = match &target {
            Disconnect::One(id) => {
                let row = current
                    .snapshot
                    .active
                    .iter()
                    .find(|row| row.conn.id == *id)
                    .unwrap();
                modal::ConfirmOpts::new("断开此连接？")
                    .detail("主机", host(&row.conn).to_owned(), true)
                    .confirm_label("断开连接")
            }
            Disconnect::Filtered(query) => {
                modal::ConfirmOpts::new(format!("断开筛选出的 {count} 条连接？"))
                    .detail("筛选", query.clone(), false)
                    .confirm_label(format!("断开 {count} 条"))
            }
            Disconnect::All => modal::ConfirmOpts::new(format!("断开全部 {count} 条连接？"))
                .confirm_label("全部断开"),
        }
        .danger()
        .message("正在进行的下载和通话会中断，应用通常会自动重连。");
        let epoch = current.epoch;
        let endpoint = Endpoint::current(cx);
        let confirmed = modal::confirm(cx, opts);
        cx.spawn(async move |this, cx| {
            if !confirmed.await {
                return;
            }
            let ids = this
                .update(cx, |page, cx| {
                    let store = feed::entity(cx);
                    let feed = store.read(cx);
                    if feed.epoch != epoch
                        || Endpoint::current(cx) != endpoint
                        || feed.status != SocketState::Open
                        || !service::entity(cx).read(cx).running()
                    {
                        toast::error(cx, "核心或连接来源已变化，请重新确认");
                        return Vec::new();
                    }
                    let alive: HashSet<_> = feed
                        .snapshot
                        .active
                        .iter()
                        .map(|row| &row.conn.id)
                        .collect();
                    let ids: Vec<_> = ids.into_iter().filter(|id| alive.contains(id)).collect();
                    if !ids.is_empty() {
                        page.closing.extend(ids.iter().cloned());
                        page.closing_request = true;
                        cx.notify();
                    }
                    ids
                })
                .unwrap_or_default();
            if ids.is_empty() {
                return;
            }
            // Send the confirmed snapshot of IDs so later arrivals are left alone.
            let failed: Vec<_> = stream::iter(ids.iter().cloned().map(|id| {
                let endpoint = endpoint.clone();
                async move {
                    (
                        id.clone(),
                        clash::close_connection(endpoint, &clash::encode(&id)).await,
                    )
                }
            }))
            .buffer_unordered(12)
            .filter_map(|(id, result)| async move { result.err().map(|err| (id, err)) })
            .collect()
            .await;
            let _ = this.update(cx, |page, cx| {
                if page.epoch != epoch {
                    return;
                }
                page.closing_request = false;
                for (id, _) in &failed {
                    page.closing.remove(id);
                }
                if let Some((_, error)) = failed.first() {
                    toast::error(
                        cx,
                        format!("{} 条连接断开失败：{}", failed.len(), error.reason()),
                    );
                } else {
                    toast::info(cx, format!("已请求断开 {} 条连接", ids.len()));
                }
                cx.notify();
            });
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = this.update(cx, |page, cx| {
                if page.epoch == epoch {
                    for id in ids {
                        page.closing.remove(&id);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn row_key(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<Self>) {
        if modal::is_open(cx) || self.shown_rows.is_empty() {
            return;
        }
        let index = self.selected.as_ref().and_then(|sel| {
            self.shown_rows
                .iter()
                .position(|row| row.conn.id == sel.conn.id)
        });
        let last = self.shown_rows.len() - 1;
        let next = match event.keystroke.key.as_str() {
            "up" => index.unwrap_or(0).saturating_sub(1),
            "down" => index.map_or(0, |i| (i + 1).min(last)),
            "pageup" => index.unwrap_or(0).saturating_sub(10),
            "pagedown" => (index.unwrap_or(0) + 10).min(last),
            "home" => 0,
            "end" => last,
            "enter" if !event.is_held => {
                self.open_detail(cx);
                return;
            }
            "delete" if self.tab == Tab::Active && !event.is_held => {
                if let Some(row) = &self.selected {
                    self.ask_disconnect(Disconnect::One(row.conn.id.clone()), cx);
                }
                return;
            }
            _ => return,
        };
        self.scroll.list().scroll_to_item(next, ScrollStrategy::Nearest);
        self.select_row(self.shown_rows[next].clone(), false, cx);
    }
}

enum Disconnect {
    One(String),
    Filtered(String),
    All,
}

impl Render for Connections {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::tk(cx);
        let view = cx.entity();
        let store = feed::entity(cx);
        let feed = store.read(cx);
        let svc = service::entity(cx).read(cx);
        let (running, settled) = (svc.running(), svc.settled);
        if !running && self.paused.is_none() {
            return ui::col()
                .size_full()
                .px(px(28.))
                .pt(px(18.))
                .pb(px(20.))
                .gap(px(12.))
                .child(ui::page_header("连接", None, vec![], cx))
                .child(ui::panel(cx).flex_1().child(crate::notice::service_notice(
                    "connections-notice",
                    "活跃连接",
                    settled,
                    cx,
                )))
                .into_any_element();
        }
        let status = feed.status;
        let failures = feed.failures;
        let live = running && status == SocketState::Open;
        let (snapshot, now) = self
            .paused
            .clone()
            .unwrap_or_else(|| (feed.snapshot.clone(), now_ms()));
        let active: Rc<HashSet<_>> = Rc::new(if live {
            feed.snapshot
                .active
                .iter()
                .map(|r| r.conn.id.clone())
                .collect()
        } else {
            HashSet::new()
        });
        let query = self.input.read(cx).value().trim().to_lowercase();
        let rows = Rc::new(self.rows(&snapshot, &query, now, cx));
        self.shown_rows = rows.clone();
        let is_active = self.tab == Tab::Active;
        let selected = self.selected.as_ref().map(|row| row.conn.id.clone());
        let closable = is_active && !self.closing_request && !active.is_empty();
        let can_filter = closable
            && !query.is_empty()
            && feed
                .snapshot
                .active
                .iter()
                .any(|row| !self.closing.contains(&row.conn.id) && matches(&row.conn, &query));
        let count = rows.len();
        let shown = if !query.is_empty() {
            format!("筛选出 {count} 条")
        } else if is_active {
            format!("{count} 条")
        } else {
            "保留最近 500 条".into()
        };
        let tab_view = view.clone();
        let pause = view.clone();
        let filtered_view = view.clone();
        let filter = query.clone();
        let all = view.clone();
        let by_tab = |tab, label, count| (tab, SharedString::from(format!("{label} {count}")));
        let top = ui::row()
            .gap(px(16.))
            .flex_wrap()
            .px(px(28.))
            .pt(px(18.))
            .pb(px(12.))
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("连接"),
            )
            .child(ui::pills(
                "connection-tabs",
                vec![
                    by_tab(Tab::Active, "活跃", snapshot.active.len()),
                    by_tab(Tab::Closed, "已关闭", snapshot.closed.len()),
                ],
                &self.tab,
                move |tab, _, cx| tab_view.update(cx, |page, cx| page.pick_tab(tab, cx)),
                cx,
            ));
        let toolbar = ui::row()
            .gap(px(8.))
            .flex_wrap()
            .px(px(28.))
            .py(px(12.))
            .child(
                Input::new(&self.input)
                    .w(px(300.))
                    .cleanable(true)
                    .aria_label("筛选连接")
                    .prefix(ui::icon("search", 14., t.faint))
                    .suffix(ui::kbd("Ctrl F", cx)),
            )
            .child(
                ui::row().gap(px(6.)).child(dim("排序", cx)).child(
                    Select::new(self.sort_control())
                        .w(px(116.))
                        .accessibility_label("连接排序"),
                ),
            )
            .child(div().flex_1())
            .child(dim(shown, cx))
            .child(
                ui::btn("connection-pause")
                    .label(if self.paused.is_some() {
                        "继续"
                    } else {
                        "暂停"
                    })
                    .on_click(move |_, _, cx| pause.update(cx, |page, cx| page.toggle_pause(cx))),
            )
            .when(is_active, |d| {
                d.child(
                    ui::btn("connection-disconnect-filtered")
                        .danger()
                        .label("断开筛选结果")
                        .disabled(!can_filter)
                        .on_click(move |_, _, cx| {
                            filtered_view.update(cx, |page, cx| {
                                page.ask_disconnect(Disconnect::Filtered(filter.clone()), cx)
                            })
                        }),
                )
                .child(
                    ui::btn("connection-disconnect-all")
                        .danger()
                        .label("全部断开")
                        .disabled(!closable)
                        .on_click(move |_, _, cx| {
                            all.update(cx, |page, cx| page.ask_disconnect(Disconnect::All, cx))
                        }),
                )
            });

        let notice: Option<(String, String)> = if running && (status == SocketState::Failed || failures >= 3) {
            let address = Endpoint::current(cx).address();
            let description = if status == SocketState::Failed {
                format!("Clash API 地址无效 · {address}")
            } else {
                format!("已连续 {failures} 次连接失败，正在自动重试 · {address}")
            };
            Some(("无法连接 Clash API".into(), description))
        } else {
            None
        };
        let live_ids = active.clone();
        let closing = Rc::new(self.closing.clone());
        let focus = self.list_focus.clone();
        let list_view = view.clone();
        let row_list = rows.clone();
        let list = uniform_list("connection-rows", count, move |range, _, cx| {
            range
                .filter_map(|i| row_list.get(i))
                .map(|row| {
                    let id = &row.conn.id;
                    let sel = selected.as_ref() == Some(id);
                    let age = if closing.contains(id) {
                        "正在断开…".into()
                    } else if is_active && live && !live_ids.contains(id) {
                        "已结束".into()
                    } else {
                        duration(row, now)
                    };
                    let row = row.clone();
                    let on_press = list_view.clone();
                    let focus = focus.clone();
                    let current = live && live_ids.contains(id);
                    let ended = !is_active || (live && !current);
                    render_row(&row, age, sel, ended, current || (!live && is_active), cx).on_click(
                        move |_, window, cx| {
                            window.focus(&focus, cx);
                            on_press.update(cx, |page, cx| page.select_row(row.clone(), true, cx));
                        },
                    )
                })
                .collect()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(self.scroll.list());

        let hover_view = view.clone();
        let body = div()
            .id("connections-table-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_x_scroll()
            .overflow_y_hidden()
            .child(
                ui::col()
                    .w_full()
                    .min_w(px(1018.))
                    .h_full()
                    .child(table_header(is_active, self.current_sort(cx), cx))
                    .child(
                        ui::col()
                            .id("connection-table-body")
                            .track_focus(&self.list_focus)
                            .tab_stop(true)
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .on_key_down(cx.listener(|page, event, _, cx| page.row_key(event, cx)))
                            .on_hover(move |hovered, _, cx| {
                                hover_view.update(cx, |page, cx| {
                                    page.hovered_rows = (*hovered).then(|| page.shown_rows.clone());
                                    cx.notify();
                                })
                            })
                            .when(count > 0, |d| d.child(self.scroll.driver()).child(list))
                            .when(count == 0, |d| {
                                let (title, note) = if !query.is_empty() {
                                    ("没有匹配的连接", None)
                                } else if !is_active {
                                    (
                                        "还没有已关闭的连接",
                                        Some("连接结束后会保留在这里，最多 500 条。".into()),
                                    )
                                } else if live {
                                    ("当前没有活跃连接", None)
                                } else if running {
                                    ("正在连接核心…", None)
                                } else {
                                    ("没有活跃连接", None)
                                };
                                d.child(ui::empty_state("network", title, note, cx))
                            }),
                    ),
            );
        ui::col()
            .size_full()
            .min_h_0()
            .child(top)
            .child(toolbar)
            .when_some(notice, |d, (title, note)| {
                d.child(
                    ui::panel(cx)
                        .mx(px(28.))
                        .mb(px(10.))
                        .px(px(12.))
                        .py(px(8.))
                        .child(
                            ui::row()
                                .gap(px(8.))
                                .child(ui::icon("info", 16., t.faint))
                                .child(ui::col().flex_1().child(title).child(dim(note, cx)))
                                .child(
                                    ui::btn("connections-api-settings")
                                        .small()
                                        .label("检查 API 配置")
                                        .on_click(|_, _, cx| {
                                            nav::go_anchor(cx, Page::Settings, Some("clash-api"))
                                        }),
                                ),
                        ),
                )
            })
            .child(
                ui::row()
                    .items_start()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .border_t_1()
                    .border_color(t.line)
                    .child(body),
            )
            .when(live || self.paused.is_some(), |d| {
                d.child(
                    ui::row()
                        .gap(px(12.))
                        .px(px(20.))
                        .h(px(26.))
                        .border_t_1()
                        .border_color(t.line)
                        .child(dim(format!("下载 {}", ui::fmt_bytes(snapshot.down)), cx))
                        .child(dim(format!("上传 {}", ui::fmt_bytes(snapshot.up)), cx)),
                )
            })
            .into_any_element()
    }
}

fn dim(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .text_color(ui::tk(cx).muted)
        .child(text.into())
}

fn duration(row: &Row, now: i64) -> String {
    row.seconds(now).map_or_else(
        || "—".into(),
        |secs| {
            format!(
                "{}{}",
                if row.between_samples { "≥ " } else { "" },
                ui::fmt_clock(secs)
            )
        },
    )
}

fn columns() -> Div {
    ui::row().gap(px(12.)).px(px(16.)).mx(px(12.))
}

fn slots(mut row: Div, cells: [Div; 8]) -> Div {
    let [host, process, rule, chain, down, up, total, age] = cells;
    row = row
        .child(host.flex_grow(2.).flex_basis(px(200.)).min_w(px(200.)))
        .child(process.w(px(110.)).flex_none())
        .child(rule.flex_grow(1.1).flex_basis(px(130.)).min_w(px(130.)))
        .child(chain.flex_grow(1.3).flex_basis(px(150.)).min_w(px(150.)))
        .child(down.w(px(78.)).flex_none().text_right())
        .child(up.w(px(78.)).flex_none().text_right())
        .child(total.w(px(72.)).flex_none().text_right())
        .child(age.w(px(60.)).flex_none().text_right());
    row
}

/// Column titles; the sortable ones pick that sort on click (again: back to newest first).
fn table_header(active: bool, sort: Sort, cx: &Context<Connections>) -> Div {
    let t = ui::tk(cx);
    let fields = [
        ("主机", Some(Sort::Host)),
        ("进程", None),
        ("规则", None),
        ("出站链", None),
        ("↓ 速度", active.then_some(Sort::DownSpeed)),
        ("↑ 速度", active.then_some(Sort::UpSpeed)),
        ("下载", Some(Sort::DownTotal)),
        (if active { "时长" } else { "持续时长" }, Some(Sort::Longest)),
    ];
    let cells = fields.map(|(name, by)| {
        let Some(by) = by else {
            return div().child(name);
        };
        let on = by == sort;
        div().child(
            div()
                .id(("connection-sort", by as usize))
                .w_full()
                .cursor_pointer()
                .when(on, |d| d.text_color(t.accent).font_weight(FontWeight::MEDIUM))
                .hover(move |d| d.text_color(if on { t.accent } else { t.text }))
                .child(name)
                .on_click(cx.listener(move |page, _, window, cx| {
                    page.sort_by_column(by, window, cx)
                })),
        )
    });
    div()
        .h(px(34.))
        .flex_none()
        .border_b_1()
        .border_color(t.line)
        .child(slots(
            columns().h_full().text_size(px(12.)).text_color(t.faint),
            cells,
        ))
}

fn render_row(
    row: &Row,
    age: String,
    selected: bool,
    ended: bool,
    show_speed: bool,
    cx: &App,
) -> gpui::Stateful<Div> {
    let t = ui::tk(cx);
    let c = &row.conn;
    let field = |value: String| {
        div()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .child(value)
    };
    let down = if show_speed {
        ui::fmt_speed(row.down_speed)
    } else {
        "—".into()
    };
    let up = if show_speed {
        ui::fmt_speed(row.up_speed)
    } else {
        "—".into()
    };
    let chain = if c.chains.is_empty() {
        "—".into()
    } else {
        c.chains
            .iter()
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join(" › ")
    };
    div()
        .id(SharedString::from(format!("connection-row-{}", c.id)))
        .w_full()
        .h(px(38.))
        .cursor_pointer()
        .child(
            slots(
                columns()
                    .h_full()
                    .rounded(px(ui::R_SM))
                    .bg(if selected {
                        t.accent_weak
                    } else {
                        gpui::transparent_black()
                    })
                    .when(ended && row.closed.is_none(), |d| d.opacity(0.55)),
                [
                    field(with_port(host(c), &c.metadata.destination_port)),
                    field(process(c).into()).text_color(t.muted),
                    ui::mono(
                        field(rule(c).replace("rule_set=", ""))
                            .text_size(px(12.))
                            .text_color(t.muted),
                    ),
                    field(chain),
                    ui::mono(field(down).text_size(px(12.)).text_color(t.down)),
                    ui::mono(field(up).text_size(px(12.)).text_color(t.up)),
                    ui::mono(field(ui::fmt_bytes(c.download)).text_size(px(12.))),
                    ui::mono(field(age).text_size(px(12.)).text_color(t.muted)),
                ],
            )
            .id("content")
            .hover(move |d| d.bg(if selected { t.accent_weak } else { t.hover })),
        )
}
