//! The live status (`GET …/events`), as `aired-station` serves it: checked like any request,
//! answered 101, then the station's status sent as JSON text four times a second, and at once
//! when its alarms change; a ping every second; a client that leaves a ping unanswered for 5
//! seconds, or sends a message over 4 KB, is dropped. At most 8 connections per station and 32
//! in all. tungstenite does the framing only.
//!
//! What a scenario does here: with a delay, each message is the status as it was that long
//! before (its `age_ms` says how old); a dropped connection is ended with no close frame.
//! One thread per connection (a mock has few).

use crate::clock::floor_ms;
use crate::http::{HttpRequest, Reply, Shared, host_name_allowed, lock};
use serde_json::json;
use std::collections::VecDeque;
use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tungstenite::protocol::{Role, WebSocket, WebSocketConfig};
use tungstenite::{Bytes, Error as WsError, Message};

pub const MAX_PER_STATION: usize = 8;
pub const MAX_TOTAL: usize = 32;
pub const SEND_EVERY: Duration = Duration::from_millis(250);
pub const PING_EVERY: Duration = Duration::from_secs(1);
pub const NOT_READING_LIMIT: Duration = Duration::from_secs(5);
pub const IN_MESSAGE_MAX: usize = 4 * 1024;

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(IN_MESSAGE_MAX)
        .write_buffer_size(0)
        .max_write_buffer_size(1024 * 1024)
        .max_message_size(Some(IN_MESSAGE_MAX))
        .max_frame_size(Some(IN_MESSAGE_MAX))
        .accept_unmasked_frames(false)
}

/// A live status request, checked (the key was already): to be upgraded.
pub fn events_reply(req: &HttpRequest, shared: &Shared, id: &str) -> Reply {
    if !query_only_token(req) {
        return Reply::error(400, "the only query parameter here is token=<the API token>");
    }
    if let Some(origin) = req.header("Origin") {
        let origin = origin.to_ascii_lowercase();
        let host = origin.strip_prefix("http://").unwrap_or("");
        let same = req.header("Host").is_none_or(|h| h.eq_ignore_ascii_case(host));
        if host.is_empty() || !same || !host_name_allowed(host, shared.port) {
            return Reply::error(403, "the live status opens only from the status page of this PC (the Origin header)");
        }
    }
    let has = |name: &str, word: &str| {
        req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).flat_map(|(_, v)| v.split(',')).any(|w| w.trim().eq_ignore_ascii_case(word))
    };
    if !has("Upgrade", "websocket") || !has("Connection", "upgrade") || req.header("Sec-WebSocket-Version") != Some("13") {
        return Reply::Json {
            status: 426,
            body: json!({"error": "this route is the live status: open it as a WebSocket (version 13)"}),
            extra: vec![("Upgrade", "websocket".to_owned()), ("Sec-WebSocket-Version", "13".to_owned())],
            length: true,
        };
    }
    let key = req.header("Sec-WebSocket-Key").unwrap_or("");
    let key_ok = key.len() == 24 && key.ends_with("==") && key[..22].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    if !key_ok {
        return Reply::error(400, "the Sec-WebSocket-Key is missing or not 16 bytes in base64");
    }
    Reply::Upgrade { station: id.to_owned(), accept: tungstenite::handshake::derive_accept_key(key.as_bytes()) }
}

fn query_only_token(req: &HttpRequest) -> bool {
    let Some(q) = req.query.as_deref().filter(|q| !q.is_empty()) else { return true };
    let mut seen = false;
    for pair in q.split('&') {
        let k = pair.split_once('=').map_or(pair, |(k, _)| k);
        if k != "token" || seen {
            return false;
        }
        seen = true;
    }
    true
}

/// A place for a live status connection, given back when dropped.
pub struct Ticket {
    shared: Arc<Shared>,
    station: String,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut c = lock(&self.shared.ws_counts);
        c.0 = c.0.saturating_sub(1);
        if let Some(n) = c.1.get_mut(&self.station) {
            *n = n.saturating_sub(1);
        }
    }
}

/// Takes a place for a connection to `station` (None: none left).
pub fn reserve(shared: &Arc<Shared>, station: &str) -> Option<Ticket> {
    let mut c = lock(&shared.ws_counts);
    let here = c.1.get(station).copied().unwrap_or(0);
    if here >= MAX_PER_STATION || c.0 >= MAX_TOTAL {
        return None;
    }
    c.0 += 1;
    c.1.insert(station.to_owned(), here + 1);
    Some(Ticket { shared: shared.clone(), station: station.to_owned() })
}

/// Why there is no place for `station`.
pub fn full_why(shared: &Shared, station: &str) -> &'static str {
    let c = lock(&shared.ws_counts);
    if c.1.get(station).copied().unwrap_or(0) >= MAX_PER_STATION {
        "this station already has 8 live status connections; close a status page and try again"
    } else {
        "there are already 32 live status connections; close a status page and try again"
    }
}

fn would_block(e: &WsError) -> bool {
    matches!(e, WsError::Io(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut))
}

/// The status message for `station` now, with the scenario's delay.
fn message(shared: &Shared, station: &str) -> Option<String> {
    let now = shared.clock.now();
    let world = shared.world_now();
    let delay = time::Duration::milliseconds(i64::try_from(world.net.ws_delay_ms).unwrap_or(0));
    let t = floor_ms(now - delay, 250);
    let age = i64::try_from((now - t).whole_milliseconds()).unwrap_or(0);
    world.stations.iter().find(|s| s.id == station).map(|s| s.status_json(t, age).to_string())
}

/// Serves one live status connection until it ends, is dropped by a scenario, or the mock
/// stops.
pub fn serve(stream: TcpStream, shared: &Arc<Shared>, station: &str, ticket: Ticket) {
    let _ticket = ticket;
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let mut ws = WebSocket::from_raw_socket(stream, Role::Server, Some(config()));
    let drops = lock(&shared.world).net.drop_count;
    let mut seen = shared.bell.rung();
    let mut next_send = Instant::now();
    let mut last_ping: Option<Instant> = None;
    let mut outstanding: VecDeque<(u64, Instant)> = VecDeque::new();
    let mut pings = 0u64;
    let mut blocked_since: Option<Instant> = None;
    let end = |ws: &WebSocket<TcpStream>| {
        let _ = ws.get_ref().shutdown(Shutdown::Both);
    };
    loop {
        if shared.stop.load(Ordering::SeqCst) || lock(&shared.world).net.drop_count != drops {
            // No close frame: the connection simply ends.
            end(&ws);
            return;
        }
        for _ in 0..32 {
            match ws.read() {
                Ok(Message::Pong(p)) => {
                    let answered = <[u8; 8]>::try_from(p.as_ref()).ok().map(u64::from_be_bytes);
                    if let Some(n) = answered.filter(|n| outstanding.iter().any(|(m, _)| m == n)) {
                        outstanding.retain(|(m, _)| *m > n);
                    }
                }
                Ok(Message::Close(_)) => {
                    let _ = ws.flush();
                    end(&ws);
                    return;
                }
                Ok(_) => {}
                Err(e) if would_block(&e) => break,
                Err(_) => {
                    end(&ws);
                    return;
                }
            }
        }
        let now = Instant::now();
        let late = |since: Option<Instant>| since.is_some_and(|t| now.saturating_duration_since(t) > NOT_READING_LIMIT);
        if late(outstanding.front().map(|(_, t)| *t)) || late(blocked_since) {
            end(&ws);
            return;
        }
        let rung = shared.bell.rung();
        if blocked_since.is_none() {
            if last_ping.is_none_or(|t| now.saturating_duration_since(t) >= PING_EVERY) {
                pings += 1;
                last_ping = Some(now);
                outstanding.push_back((pings, now));
                match ws.write(Message::Ping(Bytes::copy_from_slice(&pings.to_be_bytes()))) {
                    Ok(()) => {}
                    Err(e) if would_block(&e) => {}
                    Err(_) => {
                        end(&ws);
                        return;
                    }
                }
            }
            if now >= next_send || rung != seen {
                seen = rung;
                next_send = now + SEND_EVERY;
                if let Some(text) = message(shared, station) {
                    match ws.write(Message::text(text)) {
                        Ok(()) => {}
                        Err(e) if would_block(&e) => {}
                        Err(_) => {
                            end(&ws);
                            return;
                        }
                    }
                }
            }
        }
        match ws.flush() {
            Ok(()) => blocked_since = None,
            Err(e) if would_block(&e) => {
                blocked_since.get_or_insert(now);
            }
            Err(_) => {
                end(&ws);
                return;
            }
        }
        let wait = next_send.saturating_duration_since(Instant::now()).min(Duration::from_millis(50));
        shared.bell.wait(seen, wait);
    }
}
