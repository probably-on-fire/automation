//! The mock against the real thing: tables of requests sent to the mock and to
//! `aired-station`'s own control API server (`api::serve`, on 127.0.0.1 port 0), and the
//! answers compared: status codes, the headers that matter, error sentences word for word,
//! and the JSON's shape (its keys, each value's type).
//!
//! What is held to aired-station's own code here, and what is not:
//!
//! - **Guarded (the real code answers):** the key, `Host` and `Origin` rules; the request
//!   limits (413, 411, 431, 505, 400, 408 is in limits.rs); routing, 404 and 405 and their
//!   order; query rules; reading and checking a command body (every 400); the JSON of a
//!   status, a command's answer, an audit line, an error; and, with nothing playing, the
//!   command handling itself: aired-station's `commands::handle` (request ids remembered and
//!   answered again, a refusal answered again, the audit line of each, `duplicate`), its
//!   `run` and `carry_out` up to "nothing is playing" and "no such log file"
//!   (`commands_are_answered_as_aired_station_answers_them`).
//! - **Not guarded (the mock's own code on both sides):** what a command does and the words
//!   of its refusals while something plays (skip, play_now, stop, resume, reload of a file
//!   that is there). aired-station carries those out against a real log and library
//!   (`carry_out` plans with aired-render's planner over the station's folder), which a
//!   pretend station cannot stand in for; those rows compare the answer's shape only. The
//!   sentences are copied in station.rs from aired-station's src/commands.rs (see README).
//! - **Mock only until the station has it:** `me`, `overview`, `system`, `alarms/seen`,
//!   `log/versions`, `log?version=` and the status's `name` and `local_time`: aired-station
//!   must still refuse each (and send no such field); the day it answers one, this fails.
//! - **Routes:** every route the mock answers (`aired_mock::http::ROUTES`) is checked: a
//!   route built today must have a row in the table; a route the mock answers "not built"
//!   (501) or carries out before any station (mock only) must be unknown to aired-station
//!   (404 or 405), so the day aired-station gains one this test fails and the mock is
//!   brought into line. Every route of the contract's section 5 tables "Built today" and
//!   "New for the app" must be one of the mock's routes.
//!
//! Behind the real server is a `Backend` that answers from a pretend station of the mock's
//! own (`aired_mock::world::World`), started at the same moment as the mock's. The clocks are
//! real here (the real server reads the computer's clock), so values that move with time are
//! compared by type only.

mod common;

use aired_mock::clock::Clock;
use aired_mock::world::World;
use aired_mock::{Mock, Options};
use aired_station::alarms::{Alarm, Severity};
use aired_station::api::{self, Backend, ServeOptions};
use aired_station::commands::{self, AuditEntry, AuditResult, CommandError, CommandMsg, Done, OnAir, PENDING, RecentIds, Request};
use aired_station::settings::StationSettings;
use aired_mock::http::{ROUTES, RouteKind, routes_at};
use aired_station::status::{EngineState, NowItem, OutputStatus, Status};
use common::{TOKEN, kind};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::atomic::AtomicU8;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};
use tungstenite::client::IntoClientRequest;
use tungstenite::Message;

/// The real server's backend: the mock's pretend stations, as the supervisor would serve them.
struct Pretend {
    world: Mutex<World>,
    /// aired-station's own request-id memory, one per station, as its supervisor keeps it.
    recent: Mutex<BTreeMap<String, RecentIds>>,
    dir: PathBuf,
    /// Commands go to aired-station's own `commands::handle` (nothing plays behind it);
    /// else to the mock's station (what a command does while something plays).
    real_commands: bool,
    /// Each station's floor for commands (`OnAir::last_from_block`).
    floors: Mutex<BTreeMap<String, u64>>,
}

/// A station as aired-station's command handling sees it, with no output playing: the real
/// `commands::handle`, `run` and `carry_out` run against it up to their first look at what
/// plays.
struct NothingPlays<'a> {
    settings: StationSettings,
    floor: &'a mut u64,
}

impl OnAir for NothingPlays<'_> {
    fn station_settings(&self) -> &StationSettings {
        &self.settings
    }

    fn last_from_block(&mut self) -> &mut u64 {
        self.floor
    }

    fn playhead(&mut self) -> Option<u64> {
        None
    }

    fn restart_engines(&mut self) {}

    fn clock_moved_back(&mut self) {}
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

    /// With `real_commands`: aired-station's own `commands::handle`, as its supervisor's main
    /// loop calls it, against a station where nothing plays. Else the mock's station carries
    /// it out (no request-id memory: those rows are in the real-commands test), audited by
    /// aired-station's `write_audit`.
    fn command(&self, station: &str, req: Request) -> Result<Done, CommandError> {
        if self.real_commands {
            let settings: StationSettings =
                serde_json::from_value(json!({"id": station, "dir": self.dir.join(station)})).expect("station settings");
            let mut floors = self.floors.lock().expect("floors");
            let floor = floors.entry(station.to_owned()).or_insert(0);
            let mut recent = self.recent.lock().expect("recent");
            let ids = recent.entry(station.to_owned()).or_default();
            let (reply, answer) = std::sync::mpsc::channel();
            let msg = CommandMsg { station: 0, request: req, state: Arc::new(AtomicU8::new(PENDING)), reply };
            commands::handle(&mut NothingPlays { settings, floor }, ids, msg);
            return answer.recv().unwrap_or(Err(CommandError::NoAnswer));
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
    fn start(real_commands: bool) -> Pair {
        let now = OffsetDateTime::now_utc();
        let mock = Mock::start(Options { port: 0, token: Some(TOKEN.into()), app_dir: None, clock: Some(Arc::new(Clock::real())) }).expect("mock");
        let tmp = tempfile::tempdir().expect("temp dir");
        let world = World::new(now);
        for s in world.station_ids() {
            std::fs::create_dir_all(tmp.path().join(&s).join("state")).expect("state dir");
        }
        let pretend = Arc::new(Pretend {
            world: Mutex::new(world),
            recent: Mutex::new(BTreeMap::new()),
            dir: tmp.path().to_path_buf(),
            real_commands,
            floors: Mutex::new(BTreeMap::new()),
        });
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
            match (m.json().map(without_mock_only_fields), a.json()) {
                (Some(mj), Some(aj)) => same_shape(&mj, &aj, r.moving, at, problems),
                (None, None) => {
                    if m.body != a.body {
                        problems.push(format!("{at}: the bodies differ (not JSON)"));
                    }
                }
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
/// The requests of the table (the commands while something plays).
fn table(st: &str, d: &str, far: &str) -> Vec<Row> {
    vec![
        // The station page (the same file on both sides).
        row("the station page", "GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"),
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
        // The commands, in order, with their refusals, while something plays: the answers'
        // shape only (see the top of this file); request ids are in the real-commands test.
        post("resume, not stopped", &format!("{st}/commands"), &json!({"command": "resume", "reason": "r", "request_id": "r1"})),
        post("stop", &format!("{st}/commands"), &json!({"command": "stop", "reason": "r", "who": "Sam", "source": "page", "request_id": "s1"})),
        post("stop again", &format!("{st}/commands"), &json!({"command": "stop", "reason": "r"})),
        post("resume", &format!("{st}/commands"), &json!({"command": "resume", "reason": "r"})),
        Row { moving: &["detail"], ..post("skip", &format!("{st}/commands"), &json!({"command": "skip", "reason": "r", "request_id": "k1"})) },
        post("skip a named item not on air", &format!("{st}/commands"), &json!({"command": "skip", "item_id": "zzz", "log_date": d, "reason": "r"})),
        post("play_now, no such item", &format!("{st}/commands"), &json!({"command": "play_now", "item_id": "zzz", "log_date": d, "reason": "r"})),
        Row { moving: &["detail"], ..post("reload today", &format!("{st}/commands"), &json!({"command": "reload_log", "reason": "r"})) },
        Row { moving: &["detail"], ..post("reload a date", &format!("{st}/commands"), &json!({"command": "reload_log", "date": d, "reason": "r"})) },
        post("reload, no such file", &format!("{st}/commands"), &json!({"command": "reload_log", "date": far, "reason": "r"})),
        Row { moving: &["detail", "args"], ..get("audit", &format!("{st}/audit")) },
    ]
}

#[test]
fn the_mock_answers_as_aired_station_does() {
    let pair = Pair::start(false);
    let st = "/api/v1/stations/wxyz-fm";
    let today = OffsetDateTime::now_utc().to_offset(time::macros::offset!(-5)).date();
    let d = aired_mock::station::date_text(today);
    let far = aired_mock::station::date_text(today.saturating_add(time::Duration::days(30)));
    let mut rows = table(st, &d, &far);
    let mut problems = Vec::new();
    pair.compare(&rows.drain(..).collect::<Vec<_>>(), &mut problems);
    // The record of what aired: the same rows, read the mock's way and aired-station's way.
    pair.pretend.write_aired("wxyz-fm", today);
    pair.compare(&[Row { moving: &["rows"], ..get("aired", &format!("{st}/aired?date={d}")) }], &mut problems);
    // The live status: its first message, once the last command has been heard on both sides
    // (a command is heard 0.4 s after it is taken).
    std::thread::sleep(Duration::from_millis(800));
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
    same_shape(&without_mock_only_fields(first[0].clone()), &first[1], &["title", "artist", "item_id", "kind"], "live status", &mut problems);
    // The one deliberate difference: a route the contract adds for the app answers "not built"
    // (501) in the mock, as the contract asks, where aired-station knows no such route.
    let (m, a) = pair.both(&format!("PUT {st}/log?date={d} HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\nContent-Length: 2\r\n\r\n{{}}"));
    assert_eq!(m.status, 501, "{m:?}");
    assert!(matches!(a.status, 404 | 405), "{a:?}");
    assert!(problems.is_empty(), "the mock differs from aired-station:\n{}", problems.join("\n"));
}

/// Commands with nothing playing, answered behind the real server by aired-station's own
/// `commands::handle` (with its `RecentIds`, `run`, `carry_out` and `write_audit`), and by the
/// mock with its station's output not running: the same statuses, the same words, the same
/// request-id answers, and audit lines that are equal but for their time.
#[test]
fn commands_are_answered_as_aired_station_answers_them() {
    let pair = Pair::start(true);
    {
        let mut w = pair.mock.world();
        let st = w.station("wxyz-fm").expect("the station");
        let mut outputs = st.status_json(OffsetDateTime::now_utc(), 0)["outputs"].clone();
        outputs[0]["running"] = json!(false);
        outputs[0]["playing"] = json!(false);
        st.over.outputs = Some(outputs);
    }
    let st = "/api/v1/stations/wxyz-fm";
    let c = format!("{st}/commands");
    let today = OffsetDateTime::now_utc().to_offset(time::macros::offset!(-5)).date();
    let d = aired_mock::station::date_text(today);
    let far = aired_mock::station::date_text(today.saturating_add(time::Duration::days(30)));
    let rows = vec![
        post("stop", &c, &json!({"command": "stop", "reason": "r", "who": "Sam", "source": "page", "request_id": "s1"})),
        post("stop, the same id", &c, &json!({"command": "stop", "reason": "r", "who": "Sam", "source": "page", "request_id": "s1"})),
        post("the same id, another body", &c, &json!({"command": "resume", "reason": "other", "request_id": "s1"})),
        post("resume", &c, &json!({"command": "resume", "reason": "r", "request_id": "r1"})),
        post("skip", &c, &json!({"command": "skip", "reason": "r", "request_id": "k1"})),
        post("skip, the same id", &c, &json!({"command": "skip", "reason": "r", "request_id": "k1"})),
        post("skip a named item", &c, &json!({"command": "skip", "item_id": "s0412", "log_date": d, "reason": "r"})),
        post("play_now", &c, &json!({"command": "play_now", "item_id": "s0414", "log_date": d, "reason": "r", "who": "Ann"})),
        post("reload, no such file", &c, &json!({"command": "reload_log", "date": far, "reason": "r", "request_id": "l1"})),
        post("reload, no such file, the same id", &c, &json!({"command": "reload_log", "date": far, "reason": "r", "request_id": "l1"})),
        post("a body refused", &c, &json!({"command": "stop", "reason": "a\nb"})),
    ];
    let mut problems = Vec::new();
    pair.compare(&rows, &mut problems);
    // The audit: line by line, every value but the time.
    let (m, a) = pair.both(&format!("GET {st}/audit HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\n\r\n"));
    let (mj, aj) = (m.json().unwrap_or_default(), a.json().unwrap_or_default());
    let lines = |v: &Value| v["audit"].as_array().cloned().unwrap_or_default();
    let (ml, al) = (lines(&mj), lines(&aj));
    if ml.len() != al.len() || al.len() != rows.len() {
        problems.push(format!("audit: {} lines from the mock, {} from aired-station, {} requests", ml.len(), al.len(), rows.len()));
    }
    for (i, (x, y)) in ml.iter().zip(&al).enumerate() {
        let strip = |v: &Value| {
            let mut v = v.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("time");
            }
            v
        };
        if strip(x) != strip(y) {
            problems.push(format!("audit line {i}: mock {x}, aired-station {y}"));
        }
    }
    assert!(problems.is_empty(), "the mock differs from aired-station's own command handling:\n{}", problems.join("\n"));
}

/// Fields of the status the contract adds for the app (6.4, capability `overview`) that the mock
/// sends and an Aired built today does not: taken out of the mock's status before comparing.
/// Mock only until the station has them; the day aired-station sends one, its side has a key
/// the mock's (stripped) side does not, and the comparison fails.
const MOCK_ONLY_STATUS_FIELDS: [&str; 2] = ["name", "local_time"];

fn without_mock_only_fields(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut().filter(|o| o.contains_key("playhead_block") || o.contains_key("age_ms")) {
        for k in MOCK_ONLY_STATUS_FIELDS {
            o.remove(k);
        }
    }
    v
}

/// Requests the mock answers (mock only until the station has them) that an Aired as built
/// today refuses: the station's status, and the mock's.
fn mock_only_requests(st: &str, d: &str) -> Vec<(&'static str, String, u16)> {
    let get = |p: String| format!("GET {p} HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\n\r\n");
    let post = |p: String, body: &str| format!("POST {p} HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    vec![
        ("me", get("/api/v1/me".into()), 200),
        ("system", get("/api/v1/system".into()), 200),
        ("overview", get("/api/v1/overview".into()), 200),
        ("log, a version", get(format!("{st}/log?date={d}&version=2")), 200),
        ("log versions", get(format!("{st}/log/versions?date={d}")), 200),
        ("alarm seen, none active", post(format!("{st}/alarms/seen"), r#"{"key": "silence"}"#), 404),
    ]
}

/// The method and a path of `def`, and a body when it takes one.
fn request_for(def: &aired_mock::http::RouteDef) -> String {
    let method = def.methods.first().copied().unwrap_or("GET");
    let path = def.example_path();
    if method == "GET" || method == "DELETE" {
        format!("{method} {path} HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\n\r\n")
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: {{host}}\r\nAuthorization: Bearer {{key}}\r\nContent-Length: 2\r\n\r\n{{}}")
    }
}

/// The path of a request of the table.
fn path_of(raw: &str) -> String {
    let target = raw.split(' ').nth(1).unwrap_or("/");
    target.split('?').next().unwrap_or("/").to_owned()
}

/// Every route the mock answers is compared. A route built today must have a row in the table;
/// every other route of the mock, "not built" (501) or carried out by the mock only, must be
/// unknown to aired-station (404 or 405): the day aired-station gains it, this fails, and the
/// mock's route is changed to match (or its "not built" stub replaced by the real thing).
#[test]
fn every_route_of_the_mock_is_compared() {
    let st = "/api/v1/stations/wxyz-fm";
    let covered: BTreeSet<&str> = table(st, "2026-12-11", "2027-01-10")
        .iter()
        .flat_map(|r| {
            let method = r.raw.split(' ').next().unwrap_or("").to_owned();
            routes_at(&path_of(&r.raw)).into_iter().filter(move |d| d.methods.contains(&method.as_str())).map(|d| d.name)
        })
        .collect();
    let uncovered: Vec<&str> = ROUTES.iter().filter(|d| d.kind == RouteKind::Built && !covered.contains(d.name)).map(|d| d.name).collect();
    assert!(uncovered.is_empty(), "routes built today with no row in the table: {uncovered:?}");
    let pair = Pair::start(false);
    let mut problems = Vec::new();
    for def in ROUTES.iter().filter(|d| d.kind != RouteKind::Built && !covered.contains(d.name)) {
        let (m, a) = pair.both(&request_for(def));
        let label = match def.kind {
            RouteKind::NotBuilt => "not built: mock 501",
            RouteKind::MockOnly => "mock only until the station has it",
            _ => "a page of the mock only",
        };
        if !matches!(a.status, 404 | 405) {
            problems.push(format!(
                "{} ({}, {label}): aired-station now answers {} ({}); bring the mock into line",
                def.name,
                def.example_path(),
                a.status,
                String::from_utf8_lossy(&a.body)
            ));
        }
        let mock_ok = match def.kind {
            RouteKind::NotBuilt => m.status == 501 && m.json() == Some(json!({"error": "This Aired cannot do that yet.", "code": "not_built"})),
            RouteKind::MockOnly => !matches!(m.status, 401 | 404 | 405 | 501),
            // A page answers whatever it answers (`/app/` without a folder: its own 404
            // page), but never "no such route" or a missing key.
            _ => m.status != 401 && m.json() != Some(json!({"error": "no such route"})),
        };
        if !mock_ok {
            problems.push(format!("{} ({label}): the mock answers {} ({})", def.name, m.status, String::from_utf8_lossy(&m.body)));
        }
    }
    // The requests the mock answers and an Aired built today does not.
    let today = OffsetDateTime::now_utc().to_offset(time::macros::offset!(-5)).date();
    for (what, raw, want) in mock_only_requests(st, &aired_mock::station::date_text(today)) {
        let (m, a) = pair.both(&raw);
        if !matches!(a.status, 400 | 404 | 405) || a.json().is_some_and(|j| j.get("code").is_some()) {
            problems.push(format!("{what} (mock only until the station has it): aired-station now answers {} ({}); bring the mock into line", a.status, String::from_utf8_lossy(&a.body)));
        }
        if m.status != want {
            problems.push(format!("{what} (mock only): the mock answers {} ({}), not {want}", m.status, String::from_utf8_lossy(&m.body)));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Every route of the contract's section 5 tables "Built today" and "New for the app" is one of
/// the mock's routes (with its method).
#[test]
fn the_contracts_routes_are_the_mocks() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/api/control-api-v2.md");
    let doc = std::fs::read_to_string(&path).expect("the contract");
    let mut missing = Vec::new();
    let mut seen = 0;
    for section in ["### Built today", "### New for the app"] {
        let start = doc.find(section).expect("the section");
        let rest = &doc[start + section.len()..];
        let end = rest.find("\n### ").unwrap_or(rest.len());
        for line in rest[..end].lines().filter(|l| l.starts_with("| `")) {
            let cell = line.split('|').nth(1).unwrap_or("");
            let mut method_of_prev = "GET";
            for route in cell.split('`').skip(1).step_by(2) {
                let mut words = route.split_whitespace();
                let (method, p) = match (words.next(), words.next()) {
                    (Some(m), Some(p)) => (m, p),
                    (Some(p), None) => (method_of_prev, p),
                    _ => continue,
                };
                method_of_prev = method;
                let p = if p.starts_with("/app/") { "/app/index.html".to_owned() } else { p.replace('…', "/api/v1/stations/wxyz-fm").replace("<id>", "x1") };
                let p = p.split(['?', '[']).next().unwrap_or("").to_owned();
                seen += 1;
                if !routes_at(&p).iter().any(|d| d.methods.contains(&method)) {
                    missing.push(format!("{method} {p}"));
                }
            }
        }
    }
    assert!(seen > 25, "the tables were read ({seen} routes)");
    assert!(missing.is_empty(), "routes of the contract the mock does not have: {missing:?}");
}
