//! The mock against the real thing: one table of requests sent to the mock and to
//! `aired-station`'s own control API server (`api::serve`, on 127.0.0.1 port 0), and the
//! answers compared: status codes, the headers that matter, error sentences word for word,
//! and the JSON's shape (its keys, each value's type).
//!
//! Behind the real server is a `Backend` that answers from a pretend station of the mock's
//! own (`aired_mock::world::World`, started at the same moment as the mock's): so what is
//! compared is everything the mock copies from aired-station (the key, `Host` and `Origin`
//! rules, the limits, reading and checking a command, the refusals and their words, the
//! JSON written for a status, a command's answer, an audit line), not the pretend log. The
//! request-id memory behind the real server is aired-station's own `RecentIds`, used as its
//! supervisor uses it (`commands::handle`); audit lines are written by its `write_audit`.
//!
//! The clocks are real here (the real server reads the computer's clock), so values that
//! move with time are compared by type only.

mod common;

use aired_mock::clock::Clock;
use aired_mock::world::World;
use aired_mock::{Mock, Options};
use aired_station::alarms::{Alarm, Severity};
use aired_station::api::{self, Backend, ServeOptions};
use aired_station::commands::{self, AuditEntry, AuditResult, CommandError, Done, RecentIds, Request};
use aired_station::status::{EngineState, NowItem, OutputStatus, Status};
use common::{TOKEN, kind};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};
use tungstenite::client::IntoClientRequest;
use tungstenite::Message;

/// The real server's backend: the mock's pretend stations, as the supervisor would serve them.
struct Pretend {
    world: Mutex<World>,
    recent: Mutex<BTreeMap<String, RecentIds>>,
    dir: PathBuf,
}

fn time(v: &Value) -> OffsetDateTime {
    v.as_str().and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok()).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

fn date(v: &Value) -> Date {
    v.as_str().and_then(aired_mock::command::parse_date).unwrap_or(Date::MIN)
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

fn item(v: &Value) -> NowItem {
    NowItem {
        item_id: v["item_id"].as_str().unwrap_or_default().to_owned(),
        log_date: date(&v["log_date"]),
        kind: v["kind"].as_str().unwrap_or_default().to_owned(),
        title: text(&v["title"]),
        artist: text(&v["artist"]),
        started: time(&v["started"]),
        ends: time(&v["ends"]),
        progress_ms: v["progress_ms"].as_i64().unwrap_or(0),
    }
}

/// The mock's status JSON as aired-station's `Status`.
fn status_of(v: &Value) -> Status {
    let source = |s: &Value| match s.as_str() {
        Some("a") => Some("a"),
        Some("b") => Some("b"),
        Some("fallback") => Some("fallback"),
        Some("silence") => Some("silence"),
        _ => None,
    };
    Status {
        station: v["station"].as_str().unwrap_or_default().to_owned(),
        time: OffsetDateTime::now_utc(),
        playhead_block: v["playhead_block"].as_u64(),
        stopped: v["stopped"].as_bool().unwrap_or(false),
        now: v["now"].is_object().then(|| item(&v["now"])),
        next: v["next"].as_array().into_iter().flatten().map(item).collect(),
        next_hard: v["next_hard"].is_object().then(|| (time(&v["next_hard"]["time"]), v["next_hard"]["in_ms"].as_i64().unwrap_or(0))),
        outputs: v["outputs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| OutputStatus {
                name: o["name"].as_str().unwrap_or_default().to_owned(),
                device: o["device"].as_str().unwrap_or_default().to_owned(),
                running: o["running"].as_bool().unwrap_or(false),
                playing: o["playing"].as_bool().unwrap_or(false),
                source: source(&o["source"]),
                peak_l: o["peak_l"].as_f64().map(|x| x as f32),
                peak_r: o["peak_r"].as_f64().map(|x| x as f32),
                offset_ms: o["offset_ms"].as_f64().unwrap_or(0.0),
                ppm: o["ppm"].as_f64().unwrap_or(0.0) as f32,
            })
            .collect(),
        engines: v["engines"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| EngineState {
                role: if e["role"] == "b" { "b" } else { "a" },
                running: e["running"].as_bool().unwrap_or(false),
                pid: e["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
                restarts: e["restarts"].as_u64().and_then(|r| u32::try_from(r).ok()).unwrap_or(0),
            })
            .collect(),
        fallback_ready: v["fallback_ready"].as_bool().unwrap_or(false),
        alarms: v["alarms"].as_array().into_iter().flatten().map(alarm).collect(),
        disk_free_bytes: v["disk_free_bytes"].as_u64(),
    }
}

fn alarm(a: &Value) -> Alarm {
    Alarm {
        key: a["key"].as_str().unwrap_or_default().to_owned(),
        station: None,
        severity: match a["severity"].as_str() {
            Some("critical") => Severity::Critical,
            Some("warning") => Severity::Warning,
            _ => Severity::Info,
        },
        text: a["text"].as_str().unwrap_or_default().to_owned(),
        raised: time(&a["raised"]),
        cleared: None,
        count: a["count"].as_u64().and_then(|c| u32::try_from(c).ok()).unwrap_or(1),
    }
}

/// aired-station's command as the mock's.
fn mock_command(c: &commands::Command) -> aired_mock::station::Command {
    use aired_mock::station::Command as M;
    match c {
        commands::Command::Skip => M::Skip,
        commands::Command::SkipItem { item_id, log_date } => M::SkipItem { item_id: item_id.clone(), log_date: *log_date },
        commands::Command::Stop => M::Stop,
        commands::Command::Resume => M::Resume,
        commands::Command::PlayNow { item_id, log_date } => M::PlayNow { item_id: item_id.clone(), log_date: *log_date },
        commands::Command::ReloadLog { date } => M::ReloadLog { date: *date },
    }
}

/// The mock's refusal as aired-station's error (by its status and words).
fn command_error((status, why): (u16, String)) -> CommandError {
    match (status, why.as_str()) {
        (409, "the station is already stopped") => CommandError::AlreadyStopped,
        (409, "the station is not stopped") => CommandError::NotStopped,
        (409, w) if w.starts_with("nothing is playing") => CommandError::NothingPlaying,
        (409, _) => CommandError::NotOnAir(why),
        (404, "there is no such log file in the log folder") => CommandError::NoSuchLog,
        (404, _) => CommandError::UnknownItem(why),
        (400, _) => CommandError::BadRequest(why),
        _ => CommandError::Io(why),
    }
}

impl Pretend {
    fn state_dir_of(&self, station: &str) -> PathBuf {
        self.dir.join(station).join("state")
    }

    fn audit(&self, station: &str, req: &Request, result: AuditResult<'_>) {
        let entry = AuditEntry {
            station,
            command: Some(req.command.name()),
            args: req.command.args(),
            who: &req.who,
            source: &req.source,
            reason: &req.reason,
            request_id: req.request_id.as_deref(),
            result,
        };
        commands::write_audit(&self.state_dir_of(station), &entry).expect("audit written");
    }

    /// What the mock's station `station` has written of `date` (as aired-station keeps it, one
    /// JSON line each), so that the real server's `aired` route reads it.
    fn write_aired(&self, station: &str, date: Date) {
        let mut w = self.world.lock().expect("world");
        w.advance(OffsetDateTime::now_utc());
        let rows = w.station(station).and_then(|s| s.aired_rows(date).cloned()).unwrap_or_default();
        let dir = self.state_dir_of(station).join("aired");
        std::fs::create_dir_all(&dir).expect("aired dir");
        let lines: String = rows.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(dir.join(format!("{}.jsonl", aired_mock::station::date_text(date))), lines).expect("aired file");
    }
}

impl Backend for Pretend {
    fn station_ids(&self) -> Vec<String> {
        self.world.lock().expect("world").station_ids()
    }

    fn state_dir(&self, station: &str) -> Option<PathBuf> {
        self.station_ids().iter().any(|s| s == station).then(|| self.state_dir_of(station))
    }

    fn status(&self, station: &str) -> Option<Arc<Status>> {
        let now = OffsetDateTime::now_utc();
        let mut w = self.world.lock().expect("world");
        w.advance(now);
        w.station(station).map(|s| Arc::new(status_of(&s.status_json(now, 0))))
    }

    fn alarms(&self, station: &str) -> Option<Vec<Alarm>> {
        let mut w = self.world.lock().expect("world");
        w.station(station).map(|s| s.alarms().iter().map(alarm).collect())
    }

    /// As the supervisor's main loop does (`commands::handle`): a request id seen in the last
    /// 10 minutes answers its first result, marked duplicate; else carried out and remembered.
    fn command(&self, station: &str, req: Request) -> Result<Done, CommandError> {
        let now_i = Instant::now();
        let mut recent = self.recent.lock().expect("recent");
        let ids = recent.entry(station.to_owned()).or_default();
        if let Some(first) = req.request_id.as_deref().and_then(|id| ids.get(id, now_i)) {
            let again = first.map(|d| Done { duplicate: true, ..d });
            match &again {
                Ok(done) => self.audit(station, &req, AuditResult::Duplicate(done)),
                Err(e) => self.audit(station, &req, AuditResult::Refused(format!("duplicate of an earlier request: {e}"))),
            }
            return again;
        }
        let now = OffsetDateTime::now_utc();
        let result = {
            let mut w = self.world.lock().expect("world");
            w.advance(now);
            let s = w.station(station).ok_or_else(|| CommandError::BadRequest("no such station".into()))?;
            s.carry_out(&mock_command(&req.command), now)
                .map(|d| Done { from_block: d.from_block, heard_at: d.heard_at, detail: d.detail, duplicate: false, unchanged: d.unchanged, date: d.date })
                .map_err(command_error)
        };
        match &result {
            Ok(done) => self.audit(station, &req, AuditResult::Done(done)),
            Err(e) => self.audit(station, &req, AuditResult::Refused(e.to_string())),
        }
        if let Some(id) = &req.request_id {
            ids.insert(id, now_i, result.clone());
        }
        result
    }

    fn log(&self, station: &str, date: Date) -> Result<Value, (u16, String)> {
        let now = OffsetDateTime::now_utc();
        let mut w = self.world.lock().expect("world");
        w.advance(now);
        w.station(station).ok_or((404, "no such station".to_owned()))?.log_json(date, now)
    }
}

/// One answer, raw.
#[derive(Debug)]
struct Answer {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
        })
    }

    fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// Reads an answer to its end, de-chunking a chunked one.
fn send(addr: SocketAddr, raw: &[u8]) -> Answer {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(15))).expect("timeout");
    let _ = s.write_all(raw);
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let end = out.windows(4).position(|w| w == b"\r\n\r\n").map_or(out.len(), |i| i + 4);
    let head = String::from_utf8_lossy(&out[..end]).into_owned();
    let status = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let mut body = out[end..].to_vec();
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        body = dechunk(&body);
    }
    Answer { status, head, body }
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = b.windows(2).position(|w| w == b"\r\n") {
        let n = usize::from_str_radix(String::from_utf8_lossy(&b[..i]).trim(), 16).unwrap_or(0);
        if n == 0 {
            break;
        }
        let start = i + 2;
        out.extend_from_slice(&b[start..(start + n).min(b.len())]);
        b = &b[(start + n + 2).min(b.len())..];
    }
    out
}

/// One request of the table: `{host}` is the server's own `Host`, `{key}` the key.
struct Row {
    what: &'static str,
    raw: String,
    /// Keys whose values move with time or differ by design: compared by type only.
    moving: &'static [&'static str],
}

fn row(what: &'static str, raw: impl Into<String>) -> Row {
    Row { what, raw: raw.into(), moving: &[] }
}

fn get(what: &'static str, path: &str) -> Row {
    row(what, format!("GET {path} HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\n\r\n"))
}

fn post(what: &'static str, path: &str, body: &Value) -> Row {
    let b = body.to_string();
    row(what, format!("POST {path} HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}", b.len()))
}

/// Values that move with time (the clocks are real) or name a moment.
const MOVING: &[&str] = &[
    "age_ms", "time", "playhead_block", "progress_ms", "started", "ends", "in_ms", "peak_l", "peak_r", "from_block", "heard_at", "raised",
];

fn same_shape(mock: &Value, real: &Value, moving: &[&str], at: &str, problems: &mut Vec<String>) {
    match (mock, real) {
        (Value::Object(m), Value::Object(r)) => {
            let mk: Vec<&String> = m.keys().collect();
            let rk: Vec<&String> = r.keys().collect();
            let mut mk_sorted = mk.clone();
            let mut rk_sorted = rk.clone();
            mk_sorted.sort();
            rk_sorted.sort();
            if mk_sorted != rk_sorted {
                problems.push(format!("{at}: keys differ: mock {mk_sorted:?}, aired-station {rk_sorted:?}"));
                return;
            }
            for (k, rv) in r {
                let here = format!("{at}.{k}");
                if moving.contains(&k.as_str()) || MOVING.contains(&k.as_str()) {
                    // A moment may be null on one side only when nothing is scheduled.
                    if kind(&m[k]) != kind(rv) {
                        problems.push(format!("{here}: type differs: mock {}, aired-station {}", m[k], rv));
                    }
                } else {
                    same_shape(&m[k], rv, moving, &here, problems);
                }
            }
        }
        (Value::Array(m), Value::Array(r)) => {
            if m.len() != r.len() {
                problems.push(format!("{at}: length differs: mock {}, aired-station {}", m.len(), r.len()));
                return;
            }
            for (i, (x, y)) in m.iter().zip(r).enumerate() {
                same_shape(x, y, moving, &format!("{at}[{i}]"), problems);
            }
        }
        (Value::Number(_), Value::Number(_)) => {
            // Levels and offsets: the real server writes f32 values, so only the type is held.
        }
        _ => {
            if mock != real {
                problems.push(format!("{at}: mock {mock}, aired-station {real}"));
            }
        }
    }
}

struct Pair {
    mock: Mock,
    real: SocketAddr,
    pretend: Arc<Pretend>,
    stop: &'static AtomicBool,
    accept: Option<std::thread::JoinHandle<()>>,
    _tmp: tempfile::TempDir,
}

impl Pair {
    fn start() -> Pair {
        let now = OffsetDateTime::now_utc();
        let mock = Mock::start(Options { port: 0, token: Some(TOKEN.into()), app_dir: None, clock: Some(Arc::new(Clock::real())) }).expect("mock");
        let tmp = tempfile::tempdir().expect("temp dir");
        let world = World::new(now);
        for s in world.station_ids() {
            std::fs::create_dir_all(tmp.path().join(&s).join("state")).expect("state dir");
        }
        let pretend = Arc::new(Pretend { world: Mutex::new(world), recent: Mutex::new(BTreeMap::new()), dir: tmp.path().to_path_buf() });
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let real = listener.local_addr().expect("addr");
        let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let accept = api::serve(listener, TOKEN.to_owned(), pretend.clone(), ServeOptions::default(), stop).expect("serve");
        Pair { mock, real, pretend, stop, accept: Some(accept), _tmp: tmp }
    }

    fn both(&self, raw: &str) -> (Answer, Answer) {
        let fill = |addr: SocketAddr| raw.replace("{host}", &format!("127.0.0.1:{}", addr.port())).replace("{key}", TOKEN);
        let m = send(self.mock.addr(), fill(self.mock.addr()).as_bytes());
        let r = send(self.real, fill(self.real).as_bytes());
        (m, r)
    }

    /// Sends `rows` to both; every difference, in plain words.
    fn compare(&self, rows: &[Row], problems: &mut Vec<String>) {
        for r in rows {
            let (m, a) = self.both(&r.raw);
            let at = r.what;
            if m.status != a.status {
                problems.push(format!("{at}: status: mock {}, aired-station {} ({})", m.status, a.status, String::from_utf8_lossy(&a.body)));
                continue;
            }
            for h in ["WWW-Authenticate", "Allow", "Content-Type", "Cache-Control", "X-Content-Type-Options", "Upgrade", "Content-Security-Policy"] {
                if m.header(h) != a.header(h) {
                    problems.push(format!("{at}: header {h}: mock {:?}, aired-station {:?}", m.header(h), a.header(h)));
                }
            }
            match (m.json(), a.json()) {
                (Some(mj), Some(aj)) => same_shape(&mj, &aj, r.moving, at, problems),
                (None, None) => {}
                (mj, aj) => problems.push(format!("{at}: body: mock {mj:?}, aired-station {aj:?}")),
            }
        }
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The real server's accept is woken by a connection of our own.
        let _ = TcpStream::connect_timeout(&self.real, Duration::from_secs(1));
        if let Some(h) = self.accept.take() {
            let _ = h.join();
        }
    }
}

/// The table: every route built today, with and without the key, from another site, too big,
/// unknown; each command, its refusals and a request id sent twice.
#[test]
fn the_mock_answers_as_aired_station_does() {
    let pair = Pair::start();
    let st = "/api/v1/stations/wxyz-fm";
    let today = OffsetDateTime::now_utc().to_offset(time::macros::offset!(-5)).date();
    let d = aired_mock::station::date_text(today);
    let far = aired_mock::station::date_text(today.saturating_add(time::Duration::days(30)));
    let mut rows = vec![
        // The key and the Host.
        row("no key", format!("GET {st}/status HTTP/1.1\r\nHost: {{host}}\r\n\r\n")),
        row("wrong key", format!("GET {st}/status HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {}\r\n\r\n", &TOKEN[1..])),
        row("key in lowercase bearer", format!("GET /api/v1/stations HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: bearer  {{key}}\r\n\r\n")),
        row("key in the query, not events", format!("GET {st}/status?token={{key}} HTTP/1.1\r\nHost: {{host}}\r\n\r\n")),
        row("another Host", "GET /api/v1/stations HTTP/1.1\r\nHost: studio-pc.local\r\nAuthorization: Bearer {key}\r\n\r\n"),
        row("another port", "GET /api/v1/stations HTTP/1.1\r\nHost: 127.0.0.1:1\r\nAuthorization: Bearer {key}\r\n\r\n"),
        row("localhost without port", "GET /api/v1/stations HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {key}\r\n\r\n"),
        // The routes built today.
        get("stations", "/api/v1/stations"),
        Row { moving: &["title", "artist", "item_id", "kind"], ..get("status", &format!("{st}/status")) },
        get("status of no such station", "/api/v1/stations/nope/status"),
        get("status, bad station id", "/api/v1/stations/NOPE!/status"),
        get("status with a query", &format!("{st}/status?x=1")),
        Row { moving: &["items", "fill", "version"], ..get("log", &format!("{st}/log?date={d}")) },
        get("log, no date", &format!("{st}/log")),
        get("log, bad date", &format!("{st}/log?date=2026-13-01")),
        get("log, far date", &format!("{st}/log?date={far}")),
        get("log, version", &format!("{st}/log?date={d}&version=2")),
        get("log, two dates", &format!("{st}/log?date={d}&date={d}")),
        get("aired, bad date", &format!("{st}/aired?date=x")),
        get("aired, far date", &format!("{st}/aired?date={far}")),
        get("alarms", &format!("{st}/alarms")),
        get("alarm history", &format!("{st}/alarms?history=1")),
        get("alarm history=2", &format!("{st}/alarms?history=2")),
        get("alarms, other query", &format!("{st}/alarms?x=1")),
        get("audit with a query", &format!("{st}/audit?x=1")),
        // Methods, routes.
        row("PUT stations", "PUT /api/v1/stations HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {key}\r\nContent-Length: 0\r\n\r\n"),
        row("DELETE status", format!("DELETE {st}/status HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\n\r\n")),
        row("GET commands", format!("GET {st}/commands HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\n\r\n")),
        get("unknown route", "/api/v1/nothing"),
        get("unknown station route", &format!("{st}/nothing")),
        get("the root of the API", "/api/v1"),
        // The live status, refused.
        row("events, plain GET", format!("GET {st}/events?token={{key}} HTTP/1.1\r\nHost: {{host}}\r\n\r\n")),
        row("events, other origin", format!("GET {st}/events?token={{key}} HTTP/1.1\r\nHost: {{host}}\r\nOrigin: http://evil.example\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")),
        row("events, null origin", format!("GET {st}/events?token={{key}} HTTP/1.1\r\nHost: {{host}}\r\nOrigin: null\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")),
        row("events, unknown query", format!("GET {st}/events?token={{key}}&x=1 HTTP/1.1\r\nHost: {{host}}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")),
        row("events, no key", format!("GET {st}/events HTTP/1.1\r\nHost: {{host}}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")),
        row("events, bad version", format!("GET {st}/events?token={{key}} HTTP/1.1\r\nHost: {{host}}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 8\r\n\r\n")),
        // Requests that are too big or malformed.
        row("body over 64 KB", format!("POST {st}/commands HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\nContent-Length: 70000\r\n\r\n")),
        row("chunked body", format!("POST {st}/commands HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n")),
        row("no length", format!("POST {st}/commands HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\n\r\n")),
        row("two lengths", format!("POST {st}/commands HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\n{{}}")),
        row("headers over 16 KB", format!("GET /api/v1/stations HTTP/1.1\r\nHost: {{host}}\r\nX-Big: {}\r\n\r\n", "x".repeat(17_000))),
        row("HTTP/2", "GET /api/v1/stations HTTP/2.0\r\nHost: {host}\r\n\r\n"),
        row("not HTTP", "HELLO\r\n\r\n"),
        // Bodies that are not commands.
        post("not JSON", &format!("{st}/commands"), &json!("x")),
        post("unknown command", &format!("{st}/commands"), &json!({"command": "pause", "reason": "r"})),
        post("unknown field", &format!("{st}/commands"), &json!({"command": "skip", "fade": "x", "reason": "r"})),
        post("no reason", &format!("{st}/commands"), &json!({"command": "skip"})),
        post("empty reason", &format!("{st}/commands"), &json!({"command": "skip", "reason": ""})),
        post("reason too long", &format!("{st}/commands"), &json!({"command": "skip", "reason": "x".repeat(201)})),
        post("reason with a line break", &format!("{st}/commands"), &json!({"command": "skip", "reason": "a\nb"})),
        post("who too long", &format!("{st}/commands"), &json!({"command": "skip", "reason": "r", "who": "x".repeat(201)})),
        post("bad source", &format!("{st}/commands"), &json!({"command": "skip", "reason": "r", "source": "phone"})),
        post("bad request id", &format!("{st}/commands"), &json!({"command": "skip", "reason": "r", "request_id": "a b"})),
        post("half-named skip", &format!("{st}/commands"), &json!({"command": "skip", "item_id": "s0412", "reason": "r"})),
        post("bad item id", &format!("{st}/commands"), &json!({"command": "play_now", "item_id": "a b", "log_date": d, "reason": "r"})),
        post("play_now with no item", &format!("{st}/commands"), &json!({"command": "play_now", "reason": "r"})),
        post("reload, bad date", &format!("{st}/commands"), &json!({"command": "reload_log", "date": "x", "reason": "r"})),
        post("reload with an item", &format!("{st}/commands"), &json!({"command": "reload_log", "item_id": "x", "reason": "r"})),
        post("stop with a date", &format!("{st}/commands"), &json!({"command": "stop", "date": d, "reason": "r"})),
        post("commands of no station", "/api/v1/stations/nope/commands", &json!({"command": "stop", "reason": "r"})),
        // The commands, in order, with their refusals; a request id twice, a refusal twice.
        post("resume, not stopped", &format!("{st}/commands"), &json!({"command": "resume", "reason": "r", "request_id": "r1"})),
        post("resume, not stopped, again", &format!("{st}/commands"), &json!({"command": "resume", "reason": "r", "request_id": "r1"})),
        post("stop", &format!("{st}/commands"), &json!({"command": "stop", "reason": "r", "who": "Sam", "source": "page", "request_id": "s1"})),
        post("stop, the same id", &format!("{st}/commands"), &json!({"command": "stop", "reason": "r", "who": "Sam", "source": "page", "request_id": "s1"})),
        post("stop, the same id, another body", &format!("{st}/commands"), &json!({"command": "resume", "reason": "other", "request_id": "s1"})),
        post("stop again", &format!("{st}/commands"), &json!({"command": "stop", "reason": "r"})),
        post("resume", &format!("{st}/commands"), &json!({"command": "resume", "reason": "r"})),
        Row { moving: &["detail"], ..post("skip", &format!("{st}/commands"), &json!({"command": "skip", "reason": "r", "request_id": "k1"})) },
        Row { moving: &["detail"], ..post("skip, the same id", &format!("{st}/commands"), &json!({"command": "skip", "reason": "r", "request_id": "k1"})) },
        post("skip a named item not on air", &format!("{st}/commands"), &json!({"command": "skip", "item_id": "zzz", "log_date": d, "reason": "r"})),
        post("play_now, no such item", &format!("{st}/commands"), &json!({"command": "play_now", "item_id": "zzz", "log_date": d, "reason": "r"})),
        Row { moving: &["detail"], ..post("reload today", &format!("{st}/commands"), &json!({"command": "reload_log", "reason": "r"})) },
        Row { moving: &["detail"], ..post("reload a date", &format!("{st}/commands"), &json!({"command": "reload_log", "date": d, "reason": "r"})) },
        post("reload, no such file", &format!("{st}/commands"), &json!({"command": "reload_log", "date": far, "reason": "r"})),
        Row { moving: &["detail", "args"], ..get("audit", &format!("{st}/audit")) },
    ];
    let mut problems = Vec::new();
    pair.compare(&rows.drain(..).collect::<Vec<_>>(), &mut problems);
    // The record of what aired: the same rows, read the mock's way and aired-station's way.
    pair.pretend.write_aired("wxyz-fm", today);
    pair.compare(&[Row { moving: &["rows"], ..get("aired", &format!("{st}/aired?date={d}")) }], &mut problems);
    // The live status: its first message.
    let first: Vec<Value> = [pair.mock.addr(), pair.real]
        .into_iter()
        .map(|addr| {
            let host = format!("127.0.0.1:{}", addr.port());
            let mut req = format!("ws://{host}{st}/events?token={TOKEN}").into_client_request().expect("request");
            req.headers_mut().insert("Origin", format!("http://{host}").parse().expect("origin"));
            let stream = TcpStream::connect(addr).expect("connect");
            stream.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
            let (mut ws, answer) = tungstenite::client::client(req, stream).expect("upgrade");
            assert_eq!(answer.status(), 101);
            let first = loop {
                if let Message::Text(t) = ws.read().expect("a message") {
                    break serde_json::from_str::<Value>(t.as_str()).expect("json");
                }
            };
            ws.close(None).ok();
            first
        })
        .collect();
    same_shape(&first[0], &first[1], &["title", "artist", "item_id", "kind"], "live status", &mut problems);
    // The one deliberate difference: a route the contract adds for the app answers "not built"
    // (501) in the mock, as the contract asks, where aired-station knows no such route.
    let (m, a) = pair.both(&format!("PUT {st}/log?date={d} HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\nContent-Length: 2\r\n\r\n{{}}"));
    assert_eq!(m.status, 501, "{m:?}");
    assert!(matches!(a.status, 404 | 405), "{a:?}");
    assert!(problems.is_empty(), "the mock differs from aired-station:\n{}", problems.join("\n"));
}
