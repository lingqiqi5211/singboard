//! Shared connection snapshots for the connections table and overview.

use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    rc::Rc,
    time::Instant,
};

use futures::StreamExt;
use gpui::{App, AppContext, Context, Entity, Global, Task};

use crate::state::{
    appcfg::now_ms,
    clash::{self, Connection, ConnectionsMsg, Endpoint, WsEvent, WsGuard},
    lifecycle::{self, CoreEvent},
    traffic::{self, SocketState},
};

const CLOSED_LIMIT: usize = 500;

#[derive(Clone)]
pub(in crate::pages) struct Row {
    pub conn: Connection,
    pub started: Option<i64>,
    pub closed: Option<i64>,
    pub between_samples: bool,
    pub down_speed: f64,
    pub up_speed: f64,
}

impl Row {
    pub fn seconds(&self, now: i64) -> Option<u64> {
        self.started
            .map(|start| self.closed.unwrap_or(now).saturating_sub(start).max(0) as u64 / 1000)
    }
}

#[derive(Clone, Default)]
pub(in crate::pages) struct Snapshot {
    pub active: Rc<Vec<Rc<Row>>>,
    pub closed: Rc<Vec<Rc<Row>>>,
    pub down: f64,
    pub up: f64,
}

pub(in crate::pages) struct Feed {
    pub snapshot: Snapshot,
    pub status: SocketState,
    pub failures: u32,
    pub epoch: u64,
    closed: VecDeque<Rc<Row>>,
    last_sample: Option<Instant>,
    interrupted_at: Option<i64>,
    socket: Option<(WsGuard, Task<()>)>,
}

impl Feed {
    fn new() -> Self {
        Self {
            snapshot: Snapshot::default(),
            status: SocketState::Idle,
            failures: 0,
            epoch: 0,
            closed: VecDeque::new(),
            last_sample: None,
            interrupted_at: None,
            socket: None,
        }
    }

    fn on_core_event(&mut self, event: &CoreEvent, cx: &mut Context<Self>) {
        match event {
            CoreEvent::Down { .. } => self.reset(),
            CoreEvent::Restarted | CoreEvent::EndpointChanged { .. } => {
                self.reset();
                self.start_if_visible(cx);
            }
            CoreEvent::Up { .. } | CoreEvent::Visibility(true) => self.start_if_visible(cx),
            CoreEvent::Visibility(false) => self.stop(),
        }
        cx.notify();
    }

    fn stop(&mut self) {
        self.socket = None;
        if self.interrupted_at.is_none() && !self.snapshot.active.is_empty() {
            self.interrupted_at = Some(now_ms());
        }
        self.status = SocketState::Idle;
        self.failures = 0;
        self.last_sample = None;
    }

    fn reset(&mut self) {
        self.stop();
        self.snapshot = Snapshot::default();
        self.closed.clear();
        self.interrupted_at = None;
        self.epoch = self.epoch.wrapping_add(1);
    }

    fn start_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.socket.is_some() || !lifecycle::visible(cx) || !lifecycle::core_running(cx) {
            return;
        }
        let endpoint = Endpoint::current(cx);
        let valid = reqwest::Url::parse(&endpoint.url).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https" | "ws" | "wss") && url.has_host()
        });
        if !valid {
            self.status = SocketState::Failed;
            return;
        }
        self.status = SocketState::Connecting;
        let (mut events, guard) = clash::subscribe(&endpoint, "/connections", &[], true);
        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this
                    .update(cx, |feed, cx| feed.on_socket(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        self.socket = Some((guard, task));
    }

    fn on_socket(&mut self, event: WsEvent, cx: &mut Context<Self>) {
        match event {
            // Wait for a snapshot before exposing retained rows as live.
            WsEvent::Open => self.status = SocketState::Connecting,
            WsEvent::Message(value) => {
                let Ok(snapshot) = serde_json::from_value::<ConnectionsMsg>(value) else {
                    return;
                };
                self.receive(snapshot, now_ms(), Instant::now());
                let count = self.snapshot.active.len();
                traffic::entity(cx)
                    .update(cx, |traffic, cx| traffic.push_connection_count(count, cx));
            }
            WsEvent::Closed => {
                self.status = SocketState::Reconnecting;
                self.failures = self.failures.saturating_add(1);
                if self.interrupted_at.is_none() && !self.snapshot.active.is_empty() {
                    self.interrupted_at = Some(now_ms());
                }
                self.last_sample = None;
            }
        }
        cx.notify();
    }

    fn receive(&mut self, snapshot: ConnectionsMsg, now: i64, sampled_at: Instant) {
        let interval = self
            .last_sample
            .replace(sampled_at)
            .map(|previous| sampled_at.saturating_duration_since(previous).as_secs_f64())
            .filter(|&seconds| seconds > 0.);
        let mut previous: HashMap<_, _> = self
            .snapshot
            .active
            .iter()
            .map(|row| (row.conn.id.as_str(), row))
            .collect();
        let active = snapshot
            .connections
            .unwrap_or_default()
            .into_iter()
            .map(|conn| {
                let old = previous.remove(conn.id.as_str());
                let started = old
                    .filter(|old| old.conn.start == conn.start)
                    .map_or_else(|| parse_timestamp(&conn.start), |row| row.started);
                let (down_speed, up_speed) =
                    old.zip(interval).map_or((0., 0.), |(old, seconds)| {
                        (
                            (conn.download - old.conn.download).max(0.) / seconds,
                            (conn.upload - old.conn.upload).max(0.) / seconds,
                        )
                    });
                Rc::new(Row {
                    conn,
                    started,
                    closed: None,
                    between_samples: false,
                    down_speed,
                    up_speed,
                })
            })
            .collect();
        let interrupted = self.interrupted_at.take();
        let before = self.closed.len();
        for row in self
            .snapshot
            .active
            .iter()
            .filter(|row| previous.contains_key(row.conn.id.as_str()))
            .rev()
        {
            self.closed.push_front(Rc::new(Row {
                closed: Some(interrupted.unwrap_or(now)),
                between_samples: interrupted.is_some(),
                down_speed: 0.,
                up_speed: 0.,
                ..(**row).clone()
            }));
        }
        let recorded = self.closed.len() != before;
        self.closed.truncate(CLOSED_LIMIT);
        self.snapshot.active = Rc::new(active);
        if recorded {
            self.snapshot.closed = Rc::new(self.closed.iter().cloned().collect());
        }
        self.snapshot.down = snapshot.download_total;
        self.snapshot.up = snapshot.upload_total;
        self.status = SocketState::Open;
        self.failures = 0;
    }
}

struct Store(Entity<Feed>);
impl Global for Store {}

pub(in crate::pages) fn init(cx: &mut App) {
    if cx.try_global::<Store>().is_some() {
        return;
    }
    let feed = cx.new(|cx: &mut Context<Feed>| {
        cx.subscribe(&lifecycle::entity(cx), |feed, _, event, cx| {
            feed.on_core_event(event, cx)
        })
        .detach();
        let mut feed = Feed::new();
        feed.start_if_visible(cx);
        feed
    });
    cx.set_global(Store(feed));
}

pub(in crate::pages) fn entity(cx: &App) -> Entity<Feed> {
    cx.global::<Store>().0.clone()
}

pub(in crate::pages) fn known(value: &str) -> &str {
    if value.is_empty() { "—" } else { value }
}

pub(in crate::pages) fn host(conn: &Connection) -> &str {
    let m = &conn.metadata;
    if !m.host.is_empty() && m.host.trim_matches(['[', ']']).parse::<IpAddr>().is_err() {
        return &m.host;
    }
    [&m.sniff_host, &m.host, &m.destination_ip]
        .into_iter()
        .find(|s| !s.is_empty())
        .map_or("—", String::as_str)
}

pub(in crate::pages) fn process(conn: &Connection) -> &str {
    let m = &conn.metadata;
    if m.process.is_empty() {
        m.process_path
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(known(&m.process_path))
    } else {
        &m.process
    }
}

pub(in crate::pages) fn rule(conn: &Connection) -> &str {
    if conn.rule.is_empty() {
        "final"
    } else {
        &conn.rule
    }
}

pub(in crate::pages) fn with_port(host: &str, port: &serde_json::Value) -> String {
    let port = clash::ConnMetadata::port_str(port);
    if port.is_empty() {
        return known(host).into();
    }
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{}:{port}", known(host))
    }
}

pub(in crate::pages) fn matches(conn: &Connection, query: &str) -> bool {
    let m = &conn.metadata;
    query.is_empty()
        || [
            m.host.as_str(),
            &m.sniff_host,
            &m.destination_ip,
            &m.source_ip,
            &m.network,
            &m.kind,
            &m.process,
            &m.process_path,
            rule(conn),
            &conn.rule_payload,
        ]
        .into_iter()
        .any(|s| s.to_lowercase().contains(query))
        || clash::ConnMetadata::port_str(&m.destination_port).contains(query)
        || clash::ConnMetadata::port_str(&m.source_port).contains(query)
        || conn.chains.join(" ").to_lowercase().contains(query)
}

// Clash reports connection starts as RFC 3339 timestamps.
fn parse_timestamp(text: &str) -> Option<i64> {
    let (date, time) = text.split_once(['T', 't', ' '])?;
    let mut date = date.split('-').map(str::parse::<i64>);
    let year = date.next()?.ok()?;
    let month = date.next()?.ok()?;
    let day = date.next()?.ok()?;
    if date.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(1..=9999).contains(&year)
    {
        return None;
    }
    let zone = time.find(['Z', 'z', '+', '-'])?;
    let (time, zone) = time.split_at(zone);
    let offset = match zone {
        "Z" | "z" => 0,
        _ => {
            let (hours, minutes) = zone.get(1..)?.split_once(':')?;
            let offset = hours
                .parse::<i64>()
                .ok()?
                .checked_mul(60)?
                .checked_add(minutes.parse().ok()?)?;
            if !(0..1440).contains(&offset) {
                return None;
            }
            if zone.starts_with('-') {
                -offset
            } else {
                offset
            }
        }
    };
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let mut clock = clock.split(':').map(str::parse::<i64>);
    let hour = clock.next()?.ok()?;
    let minute = clock.next()?.ok()?;
    let second = clock.next()?.ok()?;
    if clock.next().is_some()
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let millis = fraction
        .bytes()
        .take(3)
        .chain(std::iter::repeat(b'0'))
        .take(3)
        .try_fold(0i64, |n, b| {
            b.is_ascii_digit().then(|| n * 10 + i64::from(b - b'0'))
        })?;
    // Convert the civil date using a March-based Gregorian 400-year cycle.
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month + 2) / 5 + day - 1;
    let days = era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100
        + day_of_year
        - 719_468;
    Some((((days * 24 + hour) * 60 + minute - offset) * 60 + second) * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn timestamps_normalize_offsets_and_subseconds() {
        assert_eq!(
            parse_timestamp("1970-01-01T08:00:00.123456789+08:00"),
            Some(123)
        );
        assert_eq!(parse_timestamp("1969-12-31T20:00:00-04:00"), Some(0));
        assert_eq!(
            parse_timestamp("2024-02-29T00:00:00Z"),
            Some(1_709_164_800_000)
        );
        assert_eq!(parse_timestamp("bad"), None);
    }

    #[test]
    fn snapshots_measure_speed_and_bound_retained_connections() {
        let mut feed = Feed::new();
        let first = Instant::now();
        let connection = |id: String, download| Connection {
            id,
            download,
            ..Default::default()
        };
        let snapshot = |connections| ConnectionsMsg {
            connections: Some(connections),
            ..Default::default()
        };
        feed.receive(snapshot(vec![connection("same".into(), 50.)]), 1000, first);
        feed.receive(
            snapshot(vec![connection("same".into(), 250.)]),
            3000,
            first + Duration::from_secs(2),
        );
        assert_eq!(feed.snapshot.active[0].down_speed, 100.);
        let many = (0..510).map(|i| connection(i.to_string(), 0.)).collect();
        feed.receive(snapshot(many), 4000, first + Duration::from_secs(3));
        feed.interrupted_at = Some(4500);
        feed.receive(snapshot(Vec::new()), 5000, first + Duration::from_secs(4));
        assert_eq!(feed.snapshot.closed.len(), 500);
        assert_eq!(feed.snapshot.closed[0].closed, Some(4500));
        assert!(feed.snapshot.closed[0].between_samples);
        feed.reset();
        assert!(feed.snapshot.closed.is_empty());
    }
}
