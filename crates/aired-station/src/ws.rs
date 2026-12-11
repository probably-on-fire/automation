//! Live status over WebSocket: `GET /api/v1/stations/{id}/events` (see [`crate::api`] for the
//! upgrade and its token rule, `docs/engine/station.md` for the reference).
//!
//! **What is sent.** Each station's status as JSON text messages: the latest [`Status`]
//! ([`crate::status`]) with the active alarms read at that moment and `age_ms` (how old the
//! status is; the page treats one over 3 s as stale), four times a second, and at once when an
//! alarm is raised or cleared (the station's alarm [`Bell`]) or a client joins. Before the
//! first status: `{"station":…,"time":null,"age_ms":null,"alarms":[…]}`.
//!
//! **Threads and bounds.** One sender thread per station, started with its first client, holds
//! that station's clients (at most [`MAX_PER_STATION`], [`MAX_TOTAL`] over every station; a
//! reservation is taken before the upgrade is answered, so the one over is answered 503). It
//! serialises each status once and writes it to every client without blocking. Clients send
//! nothing that matters: a ping is answered with a pong, a close honoured, anything else
//! ignored; a message (or frame) over [`IN_MESSAGE_MAX`] drops the client, and at most
//! [`READS_PER_PASS`] messages are read from one client per pass. A client that does not
//! read is dropped: the server pings every [`PING_EVERY`], and when its oldest unanswered ping
//! is older than [`NOT_READING_LIMIT`] (browsers answer pings by themselves; a pong to any
//! outstanding ping answers it and every older one, so a slow link is not dropped), or writes
//! cannot go through for that long, the connection ends.
//!
//! tungstenite does the framing only; the request is read and answered by our own server.
//! Its limits are all set here ([`config`]): incoming messages and frames at most 4 KB, a read
//! buffer of 4 KB, writes passed straight to the socket, at most 1 MB waiting to be written
//! (a status, a ping and a pong: it never holds more than one status, since nothing more is
//! written to a client whose writes are blocked).

use crate::alarms::Bell;
use crate::api::Backend;
use crate::status::alarm_json;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Shutdown, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use tungstenite::protocol::{Role, WebSocket, WebSocketConfig};
use tungstenite::{Bytes, Error as WsError, Message};

/// Live status clients per station.
pub const MAX_PER_STATION: usize = 8;
/// Live status clients over every station.
pub const MAX_TOTAL: usize = 32;
/// How often the status is sent.
pub const SEND_EVERY: Duration = Duration::from_millis(250);
/// How often each client is pinged.
pub const PING_EVERY: Duration = Duration::from_secs(1);
/// A client that leaves a ping unanswered, or whose writes are blocked, this long is dropped.
pub const NOT_READING_LIMIT: Duration = Duration::from_secs(5);
/// The largest message (and frame) taken from a client; a larger one drops it.
pub const IN_MESSAGE_MAX: usize = 4 * 1024;
/// The most messages read from one client in one pass (the rest wait in the socket).
pub const READS_PER_PASS: usize = 32;
/// The most waiting to be written to one client.
const WRITE_BUFFER_MAX: usize = 1024 * 1024;

/// Every limit of the framing, set explicitly (see the module docs).
pub fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(IN_MESSAGE_MAX)
        .write_buffer_size(0)
        .max_write_buffer_size(WRITE_BUFFER_MAX)
        .max_message_size(Some(IN_MESSAGE_MAX))
        .max_frame_size(Some(IN_MESSAGE_MAX))
        .accept_unmasked_frames(false)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why a client was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// The station has [`MAX_PER_STATION`] clients.
    Station,
    /// There are [`MAX_TOTAL`] clients.
    All,
}

impl Full {
    /// Why, in plain words.
    pub fn why(self) -> &'static str {
        match self {
            Full::Station => "this station already has 8 live status connections; close a status page and try again",
            Full::All => "there are already 32 live status connections; close a status page and try again",
        }
    }
}

#[derive(Default)]
struct Counts {
    total: usize,
    per_station: HashMap<String, usize>,
}

/// A client's place, taken before its upgrade is answered; given back when dropped.
pub struct Ticket {
    counts: Arc<Mutex<Counts>>,
    station: String,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut c = lock(&self.counts);
        c.total = c.total.saturating_sub(1);
        if let Some(n) = c.per_station.get_mut(&self.station) {
            *n = n.saturating_sub(1);
        }
    }
}

/// One station's clients, served by its sender thread.
struct Feed {
    station: String,
    bell: Arc<Bell>,
    clients: Mutex<Vec<Client>>,
}

/// Every station's live status clients.
pub struct Hub {
    backend: Arc<dyn Backend>,
    stop: &'static AtomicBool,
    counts: Arc<Mutex<Counts>>,
    feeds: Mutex<HashMap<String, Arc<Feed>>>,
}

impl Hub {
    pub fn new(backend: Arc<dyn Backend>, stop: &'static AtomicBool) -> Hub {
        Hub { backend, stop, counts: Arc::default(), feeds: Mutex::default() }
    }

    /// Takes a place for a client of `station`, or says why there is none.
    pub fn reserve(&self, station: &str) -> Result<Ticket, Full> {
        let mut c = lock(&self.counts);
        let here = c.per_station.get(station).copied().unwrap_or(0);
        if here >= MAX_PER_STATION {
            return Err(Full::Station);
        }
        if c.total >= MAX_TOTAL {
            return Err(Full::All);
        }
        c.total += 1;
        c.per_station.insert(station.to_owned(), here + 1);
        Ok(Ticket { counts: self.counts.clone(), station: station.to_owned() })
    }

    /// Hands a connection whose upgrade was answered (101) to its station's sender, which sends
    /// it the status at once. The sender is started with the station's first client.
    pub fn join(&self, ticket: Ticket, stream: TcpStream) {
        // Stopping: the connection (and its place) is let go.
        if self.stop.load(Ordering::SeqCst) || stream.set_nonblocking(true).is_err() {
            return;
        }
        let _ = stream.set_read_timeout(None);
        let _ = stream.set_write_timeout(None);
        let client = Client {
            ws: WebSocket::from_raw_socket(stream, Role::Server, Some(config())),
            _ticket: ticket,
            blocked_since: None,
            last_ping: None,
            outstanding: VecDeque::new(),
            pings: 0,
        };
        let feed = {
            let mut feeds = lock(&self.feeds);
            if let Some(f) = feeds.get(&client._ticket.station) {
                f.clone()
            } else {
                let station = client._ticket.station.clone();
                let bell = self.backend.bell(&station).unwrap_or_default();
                let feed = Arc::new(Feed { station: station.clone(), bell, clients: Mutex::default() });
                let (f, backend, stop) = (feed.clone(), self.backend.clone(), self.stop);
                let started = std::thread::Builder::new().name(format!("ws-{station}")).spawn(move || run(&f, &*backend, stop));
                if started.is_err() {
                    // The client is dropped (and its place given back).
                    return;
                }
                feeds.insert(station, feed.clone());
                feed
            }
        };
        lock(&feed.clients).push(client);
        feed.bell.ring();
    }
}

/// One live status client.
struct Client {
    ws: WebSocket<TcpStream>,
    _ticket: Ticket,
    /// Since when its writes have not gone through.
    blocked_since: Option<Instant>,
    last_ping: Option<Instant>,
    /// Our pings not answered yet (number, when sent), oldest first; a pong to any of them
    /// answers it and every older one (the client has read up to there).
    outstanding: VecDeque<(u64, Instant)>,
    /// Pings sent (each ping's payload is its number).
    pings: u64,
}

/// What became of a client after a pass.
#[derive(Debug, PartialEq, Eq)]
enum Kept {
    Yes,
    No,
}

/// The status message for `station` now (see the module docs).
fn status_message(backend: &dyn Backend, station: &str) -> String {
    let alarms: Vec<Value> = backend.alarms(station).unwrap_or_default().iter().map(alarm_json).collect();
    match backend.status(station) {
        Some(s) => {
            let age_ms = i64::try_from((OffsetDateTime::now_utc() - s.time).whole_milliseconds()).unwrap_or(i64::MAX);
            let mut v = s.to_json();
            v["alarms"] = json!(alarms);
            v["age_ms"] = json!(age_ms.max(0));
            v.to_string()
        }
        None => json!({"station": station, "time": null, "age_ms": null, "alarms": alarms}).to_string(),
    }
}

/// The sender: a pass every [`SEND_EVERY`], or at once when the bell rings, until `stop`.
fn run(feed: &Feed, backend: &dyn Backend, stop: &AtomicBool) {
    let mut seen = feed.bell.rung();
    let mut next = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let wait = next.saturating_duration_since(Instant::now());
        // Woken at least every 100 ms to see the stop.
        let rung = feed.bell.wait(seen, wait.min(Duration::from_millis(100)));
        let now = Instant::now();
        if rung == seen && now < next {
            continue;
        }
        seen = rung;
        next = now + SEND_EVERY;
        let mut clients = lock(&feed.clients);
        if clients.is_empty() {
            continue;
        }
        let text = catch_unwind(AssertUnwindSafe(|| status_message(backend, &feed.station))).ok();
        let message = text.map(Message::text);
        clients.retain_mut(|c| {
            let kept = catch_unwind(AssertUnwindSafe(|| serve(c, message.as_ref(), now))).unwrap_or(Kept::No);
            if kept == Kept::No {
                let _ = c.ws.get_mut().shutdown(Shutdown::Both);
            }
            kept == Kept::Yes
        });
    }
    for c in lock(&feed.clients).drain(..) {
        let _ = c.ws.get_ref().shutdown(Shutdown::Both);
    }
}

fn would_block(e: &WsError) -> bool {
    matches!(e, WsError::Io(e) if e.kind() == io::ErrorKind::WouldBlock)
}

/// One pass for one client: what it sent is read (pings answered, a close honoured), then a
/// ping when due and `message` (None: the status could not be made this time) are written,
/// none of it blocking.
fn serve(c: &mut Client, message: Option<&Message>, now: Instant) -> Kept {
    for _ in 0..READS_PER_PASS {
        match c.ws.read() {
            Ok(Message::Pong(p)) => {
                let answered = <[u8; 8]>::try_from(p.as_ref()).ok().map(u64::from_be_bytes);
                if let Some(n) = answered.filter(|n| c.outstanding.iter().any(|(m, _)| m == n)) {
                    c.outstanding.retain(|(m, _)| *m > n);
                }
            }
            // Its answer is queued and written below.
            Ok(Message::Close(_)) => {
                let _ = c.ws.flush();
                return Kept::No;
            }
            // A ping's pong is queued by tungstenite; anything else is of no use here.
            Ok(_) => {}
            Err(e) if would_block(&e) => break,
            Err(_) => return Kept::No,
        }
    }
    let late = |since: Option<Instant>| since.is_some_and(|t| now.saturating_duration_since(t) > NOT_READING_LIMIT);
    if late(c.outstanding.front().map(|(_, t)| *t)) || late(c.blocked_since) {
        return Kept::No;
    }
    if c.blocked_since.is_none() {
        if c.last_ping.is_none_or(|t| now.saturating_duration_since(t) >= PING_EVERY) {
            c.pings += 1;
            c.last_ping = Some(now);
            c.outstanding.push_back((c.pings, now));
            match c.ws.write(Message::Ping(Bytes::copy_from_slice(&c.pings.to_be_bytes()))) {
                Ok(()) => {}
                Err(e) if would_block(&e) => {}
                Err(_) => return Kept::No,
            }
        }
        if let Some(m) = message {
            match c.ws.write(m.clone()) {
                Ok(()) => {}
                Err(e) if would_block(&e) => {}
                Err(_) => return Kept::No,
            }
        }
    }
    match c.ws.flush() {
        Ok(()) => c.blocked_since = None,
        Err(e) if would_block(&e) => {
            c.blocked_since.get_or_insert(now);
        }
        Err(_) => return Kept::No,
    }
    Kept::Yes
}
