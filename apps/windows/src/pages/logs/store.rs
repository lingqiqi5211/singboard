use std::{collections::VecDeque, rc::Rc, time::Duration};

use gpui::{App, AppContext, Context, Entity, Global, SharedString, Task};

use crate::state::{
    clash::{self, ClashConfigs, Endpoint},
    lifecycle::{self, CoreEvent},
    service::CoreState,
};

use super::stream::{self, Event};

pub(super) const HISTORY_LIMIT: usize = 5_000;
const UNDO_INTERVAL: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
    Panic,
}

impl Level {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "trace" => Self::Trace,
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warn" | "warning" => Self::Warn,
            "error" => Self::Error,
            "fatal" => Self::Fatal,
            "panic" => Self::Panic,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Fatal => "fatal",
            Self::Panic => "panic",
        }
    }
}

pub(super) struct Line {
    pub seq: u64,
    pub level: Option<Level>,
    pub label: SharedString,
    pub time: SharedString,
    pub message: SharedString,
}

impl Line {
    pub fn is_marker(&self) -> bool {
        self.label.is_empty()
    }
}

type History = VecDeque<Rc<Line>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Connection {
    Idle,
    Connecting,
    Open,
    Reconnecting,
    InvalidEndpoint,
}

struct LogStore(Entity<Logs>);
impl Global for LogStore {}

pub(super) fn init(cx: &mut App) {
    if cx.has_global::<LogStore>() {
        return;
    }
    let entity = cx.new(|cx| {
        cx.subscribe(&lifecycle::entity(cx), |this: &mut Logs, _, event, cx| {
            this.on_lifecycle(event, cx);
        })
        .detach();
        let mut logs = Logs::default();
        logs.connect(true, cx);
        logs
    });
    cx.set_global(LogStore(entity));
}

pub(super) fn entity(cx: &App) -> Entity<Logs> {
    cx.global::<LogStore>().0.clone()
}

pub(super) struct Logs {
    history: History,
    paused: Option<History>,
    cleared: Option<History>,
    next_seq: u64,
    pub revision: u64,
    pub received_while_paused: usize,
    pub core_level: Level,
    pub choice: Option<Level>,
    pub connection: Connection,
    pub failures: usize,
    gap: Option<(&'static str, String)>,
    subscription: Option<Task<()>>,
    socket: Option<stream::Socket>,
    refresh_level: Option<Task<()>>,
    undo_expiry: Option<Task<()>>,
}

impl Default for Logs {
    fn default() -> Self {
        Self {
            history: History::new(),
            paused: None,
            cleared: None,
            next_seq: 1,
            revision: 0,
            received_while_paused: 0,
            core_level: Level::Info,
            choice: None,
            connection: Connection::Idle,
            failures: 0,
            gap: None,
            subscription: None,
            socket: None,
            refresh_level: None,
            undo_expiry: None,
        }
    }
}

impl Logs {
    pub fn display_history(&self) -> &History {
        self.paused.as_ref().unwrap_or(&self.history)
    }

    pub fn paused(&self) -> bool {
        self.paused.is_some()
    }

    pub fn can_clear(&self) -> bool {
        self.paused() || !self.history.is_empty()
    }

    pub fn cleared_count(&self) -> Option<usize> {
        self.cleared
            .as_ref()
            .map(|history| history.iter().filter(|line| !line.is_marker()).count())
    }

    pub fn threshold(&self) -> Level {
        self.choice.unwrap_or(self.core_level)
    }

    pub fn set_level(&mut self, choice: Option<Level>, cx: &mut Context<Self>) {
        let previous = self.threshold();
        self.choice = choice;
        if self.threshold() != previous {
            self.marker(format!(
                "日志级别切换为 {}，之后的日志按新级别接收",
                self.threshold().name()
            ));
            self.restart(false, cx);
        }
        self.revision += 1;
        cx.notify();
    }

    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.paused = if self.paused() {
            None
        } else {
            Some(self.history.clone())
        };
        self.received_while_paused = 0;
        self.revision += 1;
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.paused = None;
        self.received_while_paused = 0;
        self.undo_expiry = None;
        let removed = std::mem::take(&mut self.history);
        self.cleared = (!removed.is_empty()).then_some(removed);
        if self.cleared.is_some() {
            self.undo_expiry = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(UNDO_INTERVAL).await;
                let _ = this.update(cx, |logs, cx| {
                    logs.cleared = None;
                    cx.notify();
                });
            }));
        }
        self.revision += 1;
        cx.notify();
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        self.undo_expiry = None;
        if let Some(mut older) = self.cleared.take() {
            let trim = (older.len() + self.history.len()).saturating_sub(HISTORY_LIMIT);
            older.drain(..trim);
            older.append(&mut self.history);
            self.history = older;
            if !self.paused() {
                self.revision += 1;
            }
            cx.notify();
        }
    }

    fn push(&mut self, time: String, label: String, message: String) {
        if self.history.len() == HISTORY_LIMIT {
            self.history.pop_front();
        }
        let level = Level::parse(&label);
        self.history.push_back(Rc::new(Line {
            seq: self.next_seq,
            label: label.into(),
            level,
            time: time.into(),
            message: message.into(),
        }));
        self.next_seq += 1;
        if !self.paused() {
            self.revision += 1;
        }
    }

    fn marker(&mut self, text: String) {
        if !self.history.is_empty() {
            self.push(stream::clock(), String::new(), text);
        }
    }

    fn open_gap(&mut self, reason: &'static str) {
        if self.gap.is_none() && self.connection == Connection::Open {
            self.gap = Some((reason, stream::clock()));
        }
    }

    fn close_gap(&mut self) {
        if let Some((reason, since)) = self.gap.take() {
            self.marker(format!("{reason}（{since}–{}）", stream::clock()));
        }
    }

    fn on_lifecycle(&mut self, event: &CoreEvent, cx: &mut Context<Self>) {
        match *event {
            CoreEvent::Up { restarted_before } => {
                if restarted_before {
                    self.marker(format!("核心已启动（{}）", stream::clock()));
                    self.restart(true, cx);
                } else {
                    self.connect(true, cx);
                }
            }
            CoreEvent::Down { .. } => {
                if self.subscription.is_some() || self.gap.is_some() {
                    self.marker(format!("核心已停止（{}）", stream::clock()));
                }
                self.gap = None;
                self.disconnect();
            }
            CoreEvent::Restarted => {
                self.gap = None;
                self.marker(format!("核心已重启（{}）", stream::clock()));
                self.restart(true, cx);
            }
            CoreEvent::EndpointChanged { id_changed } => {
                self.gap = None;
                if id_changed {
                    self.history.clear();
                    self.paused = None;
                    self.cleared = None;
                    self.undo_expiry = None;
                    self.received_while_paused = 0;
                    self.core_level = Level::Info;
                    self.choice = None;
                    self.revision += 1;
                } else {
                    self.marker(format!(
                        "Clash API 配置已更新，重新连接（{}）",
                        stream::clock()
                    ));
                }
                self.restart(true, cx);
            }
            CoreEvent::Visibility(true) => self.connect(true, cx),
            CoreEvent::Visibility(false) => {
                self.open_gap("窗口隐藏期间未接收日志");
                self.disconnect();
            }
        }
        cx.notify();
    }

    fn disconnect(&mut self) {
        self.socket = None;
        self.subscription = None;
        self.refresh_level = None;
        self.connection = Connection::Idle;
        self.failures = 0;
    }

    fn restart(&mut self, refresh_level: bool, cx: &mut Context<Self>) {
        self.disconnect();
        self.connect(refresh_level, cx);
    }

    fn connect(&mut self, refresh_level: bool, cx: &mut Context<Self>) {
        let state = crate::state::service::status(cx).state;
        if self.subscription.is_some()
            || !lifecycle::visible(cx)
            || state.is_down()
            || state == CoreState::NotInstalled
        {
            return;
        }
        let endpoint = Endpoint::current(cx);
        if stream::url(&endpoint, self.threshold().name()).is_none() {
            self.connection = Connection::InvalidEndpoint;
            return;
        }
        self.connection = Connection::Connecting;
        self.subscription = Some(cx.spawn(async move |this, cx| {
            let core_level = if refresh_level {
                load_level(endpoint.clone()).await
            } else {
                None
            };
            let Ok(Some(mut events)) = this.update(cx, |logs, cx| {
                if let Some(level) = core_level {
                    logs.core_level = level;
                    logs.revision += 1;
                }
                let url = stream::url(&endpoint, logs.threshold().name())?;
                let (events, socket) = stream::subscribe(url);
                logs.socket = Some(socket);
                cx.notify();
                Some(events)
            }) else {
                return;
            };
            while let Some(event) = events.recv().await {
                if this
                    .update(cx, |logs, cx| logs.on_socket(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn on_socket(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Open => {
                let reconnect = self.connection == Connection::Reconnecting;
                self.connection = Connection::Open;
                self.failures = 0;
                self.close_gap();
                if reconnect {
                    let endpoint = Endpoint::current(cx);
                    self.refresh_level = Some(cx.spawn(async move |this, cx| {
                        if let Some(level) = load_level(endpoint).await {
                            let _ = this.update(cx, |logs, cx| {
                                if level != logs.core_level {
                                    logs.core_level = level;
                                    logs.revision += 1;
                                    if logs.choice.is_none() {
                                        logs.restart(false, cx);
                                    }
                                    cx.notify();
                                }
                            });
                        }
                    }));
                }
            }
            Event::Batch(records) => {
                if self.paused() {
                    self.received_while_paused =
                        self.received_while_paused.saturating_add(records.len());
                }
                for record in records {
                    self.push(record.time, record.kind, record.payload);
                }
            }
            Event::Closed => {
                self.refresh_level = None;
                self.open_gap("与核心的连接中断，期间的日志未收到");
                self.connection = Connection::Reconnecting;
                self.failures = self.failures.saturating_add(1);
            }
        }
        cx.notify();
    }
}

async fn load_level(endpoint: Endpoint) -> Option<Level> {
    let config: ClashConfigs = clash::request(
        endpoint,
        reqwest::Method::GET,
        "/configs",
        None,
        Duration::from_secs(3),
    )
    .await
    .ok()?;
    Some(
        config
            .log_level
            .as_deref()
            .and_then(Level::parse)
            .unwrap_or(Level::Info),
    )
}

#[cfg(test)]
mod tests {
    use super::Level;

    #[test]
    fn level_parse_matches_vue_rank() {
        assert_eq!(Level::parse("WARNING"), Some(Level::Warn));
        assert_eq!(Level::parse("warn").map(Level::name), Some("warn"));
        assert_eq!(Level::parse("bogus"), None);
        assert!(Level::Trace < Level::Debug && Level::Error < Level::Fatal && Level::Fatal < Level::Panic);
    }
}
