use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::{sync::mpsc, task::JoinHandle, time};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

use crate::{
    runtime,
    state::clash::{Endpoint, LogMsg},
};

const BATCH_SIZE: usize = 128;
const FLUSH_INTERVAL: Duration = Duration::from_millis(100);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
// Bound both the transport's reassembly buffer and each retained log record.
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_PAYLOAD_BYTES: usize = 4096;

pub(super) enum Event {
    Open,
    Batch(Vec<Record>),
    Closed,
}

pub(super) struct Record {
    pub kind: String,
    pub payload: String,
    pub time: String,
}

impl Record {
    fn parse(text: &str) -> Option<Self> {
        let LogMsg {
            mut kind,
            mut payload,
        } = serde_json::from_str(text).ok()?;
        if kind.is_empty() || kind.len() > 64 {
            return None;
        }
        kind.make_ascii_lowercase();
        if payload.len() > MAX_PAYLOAD_BYTES {
            let mut end = MAX_PAYLOAD_BYTES - '…'.len_utf8();
            while !payload.is_char_boundary(end) {
                end -= 1;
            }
            payload.truncate(end);
            payload.push('…');
            payload.shrink_to_fit();
        }
        Some(Self {
            kind,
            payload,
            time: clock(),
        })
    }
}

pub(super) fn url(endpoint: &Endpoint, level: &str) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(&endpoint.url).ok()?;
    let scheme = match url.scheme() {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        _ => return None,
    };
    if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    url.set_scheme(scheme).ok()?;
    url.set_path(&format!("{}/logs", url.path().trim_end_matches('/')));
    url.set_fragment(None);
    url.set_query(None);
    {
        let mut query = url.query_pairs_mut();
        if !endpoint.secret.is_empty() {
            query.append_pair("token", &endpoint.secret);
        }
        query.append_pair("level", level);
    }
    Some(url)
}

// The shared Clash subscriptions use an unbounded channel. Log streams keep
// every accepted record and use bounded batches to backpressure the socket.
pub(super) struct Socket(JoinHandle<()>);

impl Drop for Socket {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) fn subscribe(url: reqwest::Url) -> (mpsc::Receiver<Event>, Socket) {
    let (send, receive) = mpsc::channel(4);
    let task = runtime::rt().spawn(async move {
        let config = WebSocketConfig {
            max_message_size: Some(MAX_FRAME_BYTES),
            max_frame_size: Some(MAX_FRAME_BYTES),
            ..Default::default()
        };
        let mut delay = 1_000;
        loop {
            if let Ok(Ok((mut socket, _))) = time::timeout(
                CONNECT_TIMEOUT,
                connect_async_with_config(url.as_str(), Some(config), true),
            )
            .await
            {
                delay = 1_000;
                if send.send(Event::Open).await.is_err() {
                    return;
                }
                let mut batch = Vec::with_capacity(BATCH_SIZE);
                let mut flush = time::interval(FLUSH_INTERVAL);
                flush.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        _ = send.closed() => return,
                        _ = flush.tick() => {},
                        message = socket.next() => {
                            match message {
                                Some(Ok(Message::Text(text))) => {
                                    if let Some(record) = Record::parse(&text) {
                                        batch.push(record);
                                    }
                                    if batch.len() < BATCH_SIZE {
                                        continue;
                                    }
                                }
                                // Tungstenite queues the pong automatically.
                                Some(Ok(Message::Ping(_))) => {
                                    if socket.flush().await.is_err() {
                                        break;
                                    }
                                    continue;
                                }
                                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                                Some(Ok(_)) => continue,
                            }
                        }
                    }
                    if !batch.is_empty()
                        && send
                            .send(Event::Batch(std::mem::take(&mut batch)))
                            .await
                            .is_err()
                    {
                        return;
                    }
                }
                if !batch.is_empty() && send.send(Event::Batch(batch)).await.is_err() {
                    return;
                }
            }
            if send.send(Event::Closed).await.is_err() {
                return;
            }
            time::sleep(Duration::from_millis(delay)).await;
            delay = (delay * 3 / 2).min(10_000);
        }
    });
    (receive, Socket(task))
}

pub(super) fn clock() -> String {
    #[cfg(windows)]
    {
        // SYSTEMTIME is eight consecutive WORD fields. GetLocalTime fills all
        // of them and uses the user's current Windows time zone.
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(time: *mut [u16; 8]);
        }
        let mut time = [0u16; 8];
        unsafe { GetLocalTime(&mut time) };
        let [_, _, _, _, h, m, s, ms] = time;
        format!("{h:02}:{m:02}:{s:02}.{ms:03}")
    }
    #[cfg(not(windows))]
    {
        let elapsed = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
        let s = elapsed.as_secs();
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            s / 3600 % 24,
            s / 60 % 60,
            s % 60,
            elapsed.subsec_millis()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(url: &str, secret: &str) -> Endpoint {
        Endpoint { url: url.into(), secret: secret.into() }
    }

    #[test]
    fn builds_ws_url_with_token_and_level() {
        let u = url(&endpoint("http://127.0.0.1:9090", "s e"), "warn").unwrap();
        assert_eq!(u.as_str(), "ws://127.0.0.1:9090/logs?token=s+e&level=warn");
        let u = url(&endpoint("https://h.example/api/", ""), "info").unwrap();
        assert_eq!(u.as_str(), "wss://h.example/api/logs?level=info");
    }

    #[test]
    fn rejects_invalid_endpoints() {
        assert!(url(&endpoint("ftp://h", ""), "info").is_none());
        assert!(url(&endpoint("not a url", ""), "info").is_none());
        assert!(url(&endpoint("http://u:p@h", ""), "info").is_none());
    }

    #[test]
    fn parses_and_bounds_records() {
        let r = Record::parse(r#"{"type":"WARNING","payload":"x"}"#).unwrap();
        assert_eq!((r.kind.as_str(), r.payload.as_str()), ("warning", "x"));
        assert!(Record::parse("not json").is_none());
        assert!(Record::parse(r#"{"payload":"x"}"#).is_none());
        let long = "é".repeat(MAX_PAYLOAD_BYTES);
        let r = Record::parse(&format!(r#"{{"type":"info","payload":"{long}"}}"#)).unwrap();
        assert!(r.payload.len() <= MAX_PAYLOAD_BYTES);
        assert!(r.payload.ends_with('…'));
    }
}
