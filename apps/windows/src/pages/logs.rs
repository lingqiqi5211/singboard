//! Live Clash logs and their Windows page.

mod store;
mod stream;

use std::{collections::HashSet, ops::Range, rc::Rc};

use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    HighlightStyle, InteractiveElement, IntoElement, KeyDownEvent, ListAlignment, ListOffset,
    ListState, ParentElement, Render, StatefulInteractiveElement, Styled, StyledText,
    Window, div, list, prelude::FluentBuilder, px,
};
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};

use crate::{
    state::{
        modal,
        nav::{self, Page},
        service::{self, CoreState},
    },
    theme::with_alpha,
    ui::{self, R_LG, R_SM, tk},
};

use self::store::{Connection, HISTORY_LIMIT, Level, Line, Logs};

const LEVELS: [(Level, &str); 5] = [
    (Level::Trace, "全部"),
    (Level::Debug, "调试+"),
    (Level::Info, "信息+"),
    (Level::Warn, "警告+"),
    (Level::Error, "错误"),
];

/// Starts collecting at app startup, including before the first visit to Logs.
pub fn init(cx: &mut App) {
    store::init(cx);
}

pub fn create(window: &mut Window, cx: &mut App) -> AnyView {
    init(cx);
    cx.new(|cx| LogsPage::new(window, cx)).into()
}

struct LogsPage {
    store: Entity<Logs>,
    search: Entity<InputState>,
    query: String,
    filtered_query: Rc<str>,
    revision: Option<u64>,
    threshold: Level,
    total: usize,
    matching: usize,
    counts: [usize; LEVELS.len()],
    filtered: Rc<Vec<Rc<Line>>>,
    list: ListState,
    list_focus: FocusHandle,
    auto_scroll: bool,
    active: Option<u64>,
    collapsed: HashSet<u64>,
}

impl LogsPage {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store::entity(cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索日志"));
        let list_focus = cx.focus_handle().tab_stop(true);
        let list = ListState::new(0, ListAlignment::Top, px(240.));
        cx.on_focus(&list_focus, window, Self::focus_list).detach();
        cx.observe(&store, |_: &mut Self, _, cx| {
            if nav::current(cx) == Page::Logs {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&nav::entity(cx), |_: &mut Self, _, cx| {
            if nav::current(cx) == Page::Logs {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&service::entity(cx), |_: &mut Self, _, cx| {
            if nav::current(cx) == Page::Logs {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&search, |page: &mut Self, search, event, cx| {
            if matches!(event, InputEvent::Change) {
                page.query = search.read(cx).value().trim().to_lowercase();
                cx.notify();
            }
        })
        .detach();

        let weak = cx.weak_entity();
        let focus_target = weak.clone();
        crate::shell::register_search(cx, Page::Logs, move |window, cx| {
            if service::entity(cx).read(cx).settled != CoreState::Running {
                return;
            }
            if let Some(page) = focus_target.upgrade() {
                let search = page.read(cx).search.clone();
                search.update(cx, |search, cx| {
                    search.focus(window, cx);
                    search.select_all(window, cx);
                });
            }
        });
        let window_id = window.window_handle();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != window_id
                || nav::current(cx) != Page::Logs
                || service::entity(cx).read(cx).settled != CoreState::Running
                || modal::is_open(cx)
                || crate::palette::is_open(cx)
            {
                return;
            }
            let key = &event.keystroke;
            if key.key == "escape" {
                if let Some(page) = weak.upgrade() {
                    if page
                        .read(cx)
                        .search
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                    {
                        page.update(cx, |page, cx| {
                            if page.search.read(cx).value().is_empty() {
                                crate::shell::refocus(window, cx);
                            } else {
                                page.clear_search(window, cx);
                            }
                        });
                        cx.stop_propagation();
                    }
                }
            }
        })
        .detach();

        let weak = cx.weak_entity();
        list.set_scroll_handler(move |_, window, cx| {
            let weak = weak.clone();
            // The list holds its internal scroll state borrowed during the callback.
            window.defer(cx, move |_, cx| {
                let _ = weak.update(cx, |page, cx| {
                    let offset = page.list.scroll_px_offset_for_scrollbar();
                    let max = page.list.max_offset_for_scrollbar();
                    let following = max.y + offset.y < px(50.);
                    if following != page.auto_scroll {
                        page.auto_scroll = following;
                        cx.notify();
                    }
                });
            });
        });
        Self {
            store,
            search,
            query: String::new(),
            filtered_query: "".into(),
            revision: None,
            threshold: Level::Info,
            total: 0,
            matching: 0,
            counts: [0; LEVELS.len()],
            filtered: Rc::new(Vec::new()),
            list,
            list_focus,
            auto_scroll: true,
            active: None,
            collapsed: HashSet::new(),
        }
    }

    fn clear_search(&self, window: &mut Window, cx: &mut App) {
        self.search.update(cx, |input, cx| {
            input.replace_all("", window, cx);
            input.focus(window, cx);
        });
    }

    fn refresh(&mut self, window: &Window, cx: &App) {
        let store = self.store.read(cx);
        let level = store.threshold();
        let filter_changed = level != self.threshold || self.query != self.filtered_query.as_ref();
        if self.revision == Some(store.revision) && !filter_changed {
            return;
        }
        self.revision = Some(store.revision);
        self.threshold = level;
        self.filtered_query = Rc::from(self.query.as_str());
        let mut filtered = Vec::new();
        self.counts = [0; LEVELS.len()];
        self.total = 0;
        self.matching = 0;
        for line in store.display_history() {
            if line.is_marker() {
                if self.query.is_empty() {
                    filtered.push(line.clone());
                }
                continue;
            }
            self.total += 1;
            for (count, (threshold, _)) in self.counts.iter_mut().zip(LEVELS) {
                if line.level.is_none_or(|level| level >= threshold) {
                    *count += 1;
                }
            }
            if line.level.is_none_or(|entry_level| entry_level >= level)
                && (self.query.is_empty() || line.message.to_lowercase().contains(&self.query))
            {
                self.matching += 1;
                filtered.push(line.clone());
            }
        }
        if self.matching == 0 {
            filtered.clear();
        }

        let following = self.auto_scroll && !self.list_focus.is_focused(window);
        if filter_changed {
            let previous = self.list.logical_scroll_top();
            let anchor = self.filtered.get(previous.item_ix).map(|line| line.seq);
            self.list.reset(filtered.len());
            if !following && let Some(seq) = anchor {
                let item_ix = filtered.partition_point(|line| line.seq < seq);
                if item_ix < filtered.len() {
                    let offset_in_item = if filtered[item_ix].seq == seq {
                        previous.offset_in_item
                    } else {
                        px(0.)
                    };
                    self.list.scroll_to(ListOffset {
                        item_ix,
                        offset_in_item,
                    });
                }
            }
        } else {
            self.update_list(&filtered);
        }
        if following && !filtered.is_empty() {
            self.list.scroll_to_end();
        }
        self.collapsed
            .retain(|seq| filtered.binary_search_by_key(seq, |line| line.seq).is_ok());
        self.active = self
            .active
            .filter(|seq| filtered.binary_search_by_key(seq, |line| line.seq).is_ok());
        self.filtered = Rc::new(filtered);
    }

    fn update_list(&self, next: &[Rc<Line>]) {
        let old = &self.filtered;
        let (Some(old_first), Some(old_last), Some(new_first), Some(new_last)) =
            (old.first(), old.last(), next.first(), next.last())
        else {
            if old.len() != next.len() {
                self.list.reset(next.len());
            }
            return;
        };
        if old_last.seq < new_first.seq || new_last.seq < old_first.seq {
            self.list.reset(next.len());
            return;
        }
        // Keep the measurements and scroll anchor for the overlapping history.
        let first = old_first.seq.max(new_first.seq);
        let last = old_last.seq.min(new_last.seq);
        let old_start = old.partition_point(|line| line.seq < first);
        let old_end = old.partition_point(|line| line.seq <= last);
        let new_start = next.partition_point(|line| line.seq < first);
        let new_end = next.partition_point(|line| line.seq <= last);
        if old_end < old.len() || new_end < next.len() {
            self.list.splice(old_end..old.len(), next.len() - new_end);
        }
        if old_start > 0 || new_start > 0 {
            self.list.splice(0..old_start, new_start);
        }
    }

    fn set_auto_scroll(&mut self, value: bool, cx: &mut Context<Self>) {
        self.auto_scroll = value;
        if value {
            self.list.scroll_to_end();
        }
        cx.notify();
    }

    fn activate(&mut self, seq: u64, index: usize, cx: &mut Context<Self>) {
        self.active = Some(seq);
        if !self.collapsed.remove(&seq) {
            self.collapsed.insert(seq);
        }
        self.list.remeasure_items(index..index + 1);
        cx.notify();
    }

    fn focus_list(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.active.is_some() || self.matching == 0 {
            return;
        }
        let first = self.list.logical_scroll_top().item_ix;
        let bottom = self.list.viewport_bounds().bottom();
        let visible = (first..self.filtered.len()).take_while(|&i| {
            self.list
                .bounds_for_item(i)
                .is_some_and(|bounds| bounds.top() < bottom)
        });
        let pick = visible
            .filter(|&i| !self.filtered[i].is_marker())
            .last()
            .or_else(|| self.filtered.iter().position(|line| !line.is_marker()));
        if let Some(index) = pick {
            self.active = Some(self.filtered[index].seq);
            cx.notify();
        }
    }

    fn list_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.matching == 0 {
            return;
        }
        let key = event.keystroke.key.as_str();
        let current = self.active.and_then(|seq| {
            self.filtered
                .binary_search_by_key(&seq, |line| line.seq)
                .ok()
        });
        if matches!(key, "enter" | "space") {
            if let Some(index) = current {
                let seq = self.filtered[index].seq;
                self.activate(seq, index, cx);
                cx.stop_propagation();
            }
            return;
        }
        let last = self.filtered.len() - 1;
        let (start, backwards, skip) = match key {
            "home" => (0, false, 0),
            "end" => (last, true, 0),
            "up" => (
                current
                    .unwrap_or(last)
                    .saturating_sub(usize::from(current.is_some())),
                true,
                0,
            ),
            "down" => ((current.map_or(last, |i| i + 1)).min(last), false, 0),
            "pageup" => (current.unwrap_or(last).saturating_sub(1), true, 9),
            "pagedown" => ((current.unwrap_or(last) + 1).min(last), false, 9),
            _ => return,
        };
        let selectable = |&i: &usize| !self.filtered[i].is_marker();
        let index = if backwards {
            let mut lines = (0..=start).rev().filter(selectable);
            lines.by_ref().take(skip + 1).last().or(current)
        } else {
            let mut lines = (start..=last).filter(selectable);
            lines.by_ref().take(skip + 1).last().or(current)
        };
        if let Some(index) =
            index.or_else(|| self.filtered.iter().rposition(|line| !line.is_marker()))
        {
            self.active = Some(self.filtered[index].seq);
            self.list.scroll_to_reveal_item(index);
        }
        self.auto_scroll = key == "end";
        if self.auto_scroll {
            self.list.scroll_to_end();
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = tk(cx);
        let state = self.store.read(cx);
        let following_core = state.choice.is_none();
        let paused = state.paused();
        ui::row()
            .flex_none()
            .flex_wrap()
            .gap(px(10.))
            .pt(px(18.))
            .pb(px(12.))
            .px(px(28.))
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .mr(px(8.))
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("日志"),
            )
            .child(
                ui::row()
                    .flex_none()
                    .gap(px(2.))
                    .p(px(3.))
                    .rounded_full()
                    .border_1()
                    .border_color(t.line)
                    .bg(ui::surface_color(t.raised, cx))
                    .children(LEVELS.into_iter().zip(self.counts).map(
                        |((level, label), count)| {
                            let selected = match state.threshold() {
                                Level::Fatal | Level::Panic => level == Level::Error,
                                actual => level == actual,
                            };
                            ui::row()
                                .id(("log-level", level as usize))
                                .h(px(26.))
                                .px(px(10.))
                                .gap(px(4.))
                                .rounded_full()
                                .cursor_pointer()
                                .text_size(px(13.))
                                .text_color(if selected { t.text } else { t.muted })
                                .when(selected, |d| d.bg(t.hover).shadow_sm())
                                .hover(move |d| d.bg(t.hover).text_color(t.text))
                                .child(label)
                                .child(
                                    ui::mono(div())
                                        .text_size(px(11.))
                                        .text_color(t.faint)
                                        .child(format_count(count)),
                                )
                                .on_click(cx.listener(move |page, _, _, cx| {
                                    page.store
                                        .update(cx, |logs, cx| logs.set_level(Some(level), cx));
                                }))
                        },
                    )),
            )
            .child(
                Checkbox::new("logs-follow-core")
                    .label("跟随内核级别")
                    .checked(following_core)
                    .on_change(cx.listener(|page, checked: &bool, _, cx| {
                        page.store.update(cx, |logs, cx| {
                            logs.set_level((!*checked).then_some(logs.threshold()), cx);
                        });
                    })),
            )
            .child(div().flex_1())
            .child(
                div().flex_none().w(px(220.)).h(px(32.)).child(
                    Input::new(&self.search)
                        .size_full()
                        .text_size(px(13.))
                        .aria_label("搜索日志")
                        .cleanable(true)
                        .prefix(ui::icon("search", 14., t.faint))
                        .suffix(ui::kbd("Ctrl F", cx))
                        .bg(t.bg)
                        .rounded(px(R_SM))
                        .border_color(t.line2),
                ),
            )
            .child(
                ui::btn("logs-pause")
                    .label(if paused { "继续" } else { "暂停" })
                    .selected(paused)
                    .icon(if paused { "play" } else { "pause" })
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.store.update(cx, |logs, cx| logs.toggle_pause(cx));
                    })),
            )
            .child(
                ui::btn("logs-clear")
                    .label("清空")
                    .disabled(!state.can_clear())
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.store.update(cx, |logs, cx| logs.clear(cx));
                    })),
            )
    }

    fn status(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let t = tk(cx);
        let state = self.store.read(cx);
        let row = ui::row()
            .flex_none()
            .gap(px(10.))
            .px(px(28.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.line)
            .bg(ui::surface_color(t.raised, cx))
            .text_size(px(13.));
        if state.paused() {
            return Some(
                row.child(ui::dot(t.warn, 7.))
                    .child(format!(
                        "已暂停，期间新增 {} 行",
                        format_count(state.received_while_paused)
                    ))
                    .child(
                        ui::btn("logs-resume-latest")
                            .label("继续并跳到最新")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.store.update(cx, |logs, cx| logs.toggle_pause(cx));
                                page.set_auto_scroll(true, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        if self.total == 0
            || !matches!(
                state.connection,
                Connection::Reconnecting | Connection::InvalidEndpoint
            )
        {
            return None;
        }
        let unreachable = state.failures >= 3 || state.connection == Connection::InvalidEndpoint;
        let message = if state.connection == Connection::InvalidEndpoint {
            "Clash API 地址无效。下面是中断前的日志。"
        } else if unreachable {
            "无法连接 Clash API，正在重试。下面是中断前的日志。"
        } else {
            "与核心的连接中断，正在重连。下面是中断前的日志。"
        };
        Some(
            row.child(ui::dot(t.warn, 7.))
                .child(message)
                .when(unreachable, |row| row.child(api_settings()))
                .into_any_element(),
        )
    }

    fn empty(&self, cx: &Context<Self>) -> impl IntoElement {
        let state = self.store.read(cx);
        let mut buttons = ui::row().justify_center().gap(px(8.));
        let message = if self.total > 0 {
            if !self.query.is_empty() {
                buttons = buttons.child(
                    ui::btn("logs-clear-search")
                        .label("清除搜索")
                        .small()
                        .on_click(cx.listener(|page, _, window, cx| page.clear_search(window, cx))),
                );
            }
            if state.choice.is_some() {
                buttons = buttons.child(
                    ui::btn("logs-reset-level")
                        .label("跟随内核级别")
                        .small()
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.store.update(cx, |logs, cx| logs.set_level(None, cx));
                        })),
                );
            }
            "没有符合条件的日志".to_string()
        } else if state.connection == Connection::InvalidEndpoint || state.failures >= 3 {
            buttons = buttons.child(api_settings());
            if state.connection == Connection::InvalidEndpoint {
                "Clash API 地址无效，无法建立连接".to_string()
            } else {
                format!(
                    "无法连接 Clash API，已连续 {} 次失败，仍在自动重试",
                    state.failures
                )
            }
        } else if state.paused() {
            "暂停前没有日志".to_string()
        } else if state.connection != Connection::Open {
            "正在连接核心…".to_string()
        } else if state.cleared_count().is_some() {
            "日志已清空，新日志会继续显示在这里".to_string()
        } else {
            "已连接，暂时没有日志".to_string()
        };
        ui::col()
            .w_full()
            .items_center()
            .gap(px(10.))
            .pt(px(64.))
            .px(px(28.))
            .text_color(tk(cx).muted)
            .child(message)
            .child(buttons)
    }

    fn rows(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let t = tk(cx);
        let page = cx.weak_entity();
        let lines = self.filtered.clone();
        let query = self.filtered_query.clone();
        let active = self.active.filter(|_| self.list_focus.is_focused(window));
        let collapsed = self.collapsed.clone();
        list(self.list.clone(), move |index, _, _| {
            let line = &lines[index];
            if line.is_marker() {
                return ui::row()
                    .gap(px(12.))
                    .px(px(28.))
                    .py(px(2.))
                    .text_color(t.faint)
                    .child(div().h(px(1.)).flex_1().bg(t.line))
                    .child(div().text_center().child(line.message.clone()))
                    .child(div().h(px(1.)).flex_1().bg(t.line))
                    .into_any_element();
            }
            let seq = line.seq;
            let level_color = match line.level {
                Some(Level::Info) => t.accent,
                Some(Level::Warn) => t.warn,
                Some(Level::Error | Level::Fatal | Level::Panic) => t.err,
                _ => t.faint,
            };
            let highlight = HighlightStyle {
                background_color: Some(with_alpha(t.warn, if t.light { 0.24 } else { 0.28 })),
                ..Default::default()
            };
            let text = StyledText::new(line.message.clone()).with_highlights(
                match_ranges(&line.message, &query)
                    .into_iter()
                    .map(|range| (range, highlight)),
            );
            let weak = page.clone();
            ui::row()
                .id(("log-line", seq as usize))
                .items_start()
                .gap(px(12.))
                .px(px(28.))
                .py(px(2.))
                .when(active == Some(seq), |d| d.bg(t.accent_weak))
                .hover(move |d| d.bg(t.hover))
                .child(
                    div()
                        .w(px(96.))
                        .flex_none()
                        .text_color(t.faint)
                        .child(line.time.clone()),
                )
                .child(
                    div()
                        .w(px(52.))
                        .flex_none()
                        .truncate()
                        .text_color(level_color)
                        .font_weight(FontWeight::MEDIUM)
                        .child(line.label.to_ascii_uppercase()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(collapsed.contains(&seq), |d| {
                            d.line_clamp(1).text_ellipsis()
                        })
                        .child(text),
                )
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |page, cx| {
                        page.list_focus.focus(window, cx);
                        page.activate(seq, index, cx);
                    });
                })
                .into_any_element()
        })
        .size_full()
        .py(px(6.))
    }

    fn footer(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = tk(cx);
        let core = self.store.read(cx).core_level.name();
        let total = format!(
            "{} / {} 行",
            format_count(self.total),
            format_count(HISTORY_LIMIT)
        );
        let shown = if self.matching == self.total && self.query.is_empty() {
            total
        } else {
            format!("匹配 {} 行 · {total}", format_count(self.matching))
        };
        ui::row()
            .flex_none()
            .h(px(32.))
            .gap(px(16.))
            .px(px(28.))
            .border_t_1()
            .border_color(t.line)
            .bg(ui::surface_color(t.panel, cx))
            .text_color(t.muted)
            .text_size(px(12.))
            .child(ui::mono(div()).child(shown))
            .child(
                ui::row()
                    .gap(px(4.))
                    .child("内核级别")
                    .child(ui::mono(div()).child(core)),
            )
            .child(div().flex_1())
            .child(
                Checkbox::new("logs-auto-scroll")
                    .label("自动滚动到最新")
                    .checked(self.auto_scroll)
                    .on_change(cx.listener(|page, checked: &bool, _, cx| {
                        page.set_auto_scroll(*checked, cx)
                    })),
            )
    }
}

impl Render for LogsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = service::entity(cx).read(cx).settled;
        let t = tk(cx);
        if state != CoreState::Running {
            return ui::col()
                .size_full()
                .px(px(28.))
                .pt(px(18.))
                .gap(px(12.))
                .child(ui::page_header("日志", None, vec![], cx))
                .child(ui::panel(cx).flex_1().child(crate::notice::service_notice("logs-notice", "实时日志", state, cx)))
                .into_any_element();
        }
        self.refresh(window, cx);
        ui::col()
            .size_full()
            .relative()
            .overflow_hidden()
            .child(self.toolbar(cx))
            .children(self.status(cx))
            .child(
                ui::mono(div())
                    .id("logs-list")
                    .when(self.matching > 0, |d| d.track_focus(&self.list_focus))
                    .on_key_down(cx.listener(Self::list_key))
                    .text_size(px(12.5))
                    .line_height(px(20.))
                    .min_h_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(if self.filtered.is_empty() {
                        div()
                            .font_family("Microsoft YaHei UI")
                            .child(self.empty(cx))
                            .into_any_element()
                    } else {
                        self.rows(window, cx).into_any_element()
                    }),
            )
            .child(self.footer(cx))
            .when_some(self.store.read(cx).cleared_count(), |root, count| {
                root.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(52.))
                        .flex()
                        .justify_center()
                        .child(
                            ui::row()
                                .gap(px(14.))
                                .py(px(8.))
                                .pl(px(14.))
                                .pr(px(8.))
                                .rounded(px(R_LG))
                                .border_1()
                                .border_color(t.line2)
                                .bg(t.raised)
                                .shadow_lg()
                                .child(format!("已清空 {} 行", format_count(count)))
                                .child(ui::btn("logs-undo-clear").label("撤销").small().on_click(
                                    cx.listener(|page, _, _, cx| {
                                        page.store.update(cx, |logs, cx| logs.undo(cx));
                                    }),
                                )),
                        ),
                )
            })
            .into_any_element()
    }
}

fn api_settings() -> ui::Btn {
    ui::btn("logs-api-settings")
        .label("检查 API 配置")
        .ghost()
        .small()
        .on_click(|_, _, cx| nav::go_anchor(cx, Page::Settings, Some("clash-api")))
}

fn format_count(count: usize) -> String {
    if count < 1_000 {
        count.to_string()
    } else {
        format!("{},{:03}", format_count(count / 1_000), count % 1_000)
    }
}

fn match_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let lowercase = text.to_lowercase();
    if text.is_ascii() {
        return lowercase
            .match_indices(query)
            .map(|(start, matched)| start..start + matched.len())
            .collect();
    }
    // Lowercase can change the UTF-8 length of a character (e.g. İ). Track
    // those lengths to map matches back to complete characters in the source.
    let mut chars = text
        .char_indices()
        .scan(0, |lower_start, (start, ch)| {
            let len = ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            let bounds = (
                *lower_start..*lower_start + len,
                start..start + ch.len_utf8(),
            );
            *lower_start += len;
            Some(bounds)
        })
        .peekable();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (start, matched) in lowercase.match_indices(query) {
        while chars.next_if(|(lower, _)| lower.end <= start).is_some() {}
        let Some((_, span)) = chars.peek() else { break };
        let mut range = span.clone();
        let end = start + matched.len();
        while let Some((_, span)) = chars.next_if(|(lower, _)| lower.end < end) {
            range.end = span.end;
        }
        if let Some((_, span)) = chars.peek() {
            range.end = span.end;
        }
        if let Some(previous) = ranges.last_mut()
            && previous.end > range.start
        {
            previous.end = range.end;
        } else {
            ranges.push(range);
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_use_thousands_separators() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(1_284), "1,284");
        assert_eq!(format_count(1_000_005), "1,000,005");
    }

    #[test]
    fn match_ranges_ascii_and_unicode() {
        assert_eq!(match_ranges("Dial TCP dial", "dial"), vec![0..4, 9..13]);
        assert!(match_ranges("abc", "").is_empty());
        let text = "连接 HK 03 超时";
        let ranges = match_ranges(text, "hk 03");
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].clone()], "HK 03");
        // Characters whose lowercase form changes length still map to char bounds.
        let text = "İstanbul x";
        let ranges = match_ranges(text, "x");
        assert_eq!(&text[ranges[0].clone()], "x");
    }
}
