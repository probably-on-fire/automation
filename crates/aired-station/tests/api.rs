//! The control API over a real socket (127.0.0.1, a port the system chooses), in front of a
//! stand-in for the supervisor: malformed, oversized and hostile requests get a 4xx answer,
//! nothing is written for them but their audit line, and the server goes on answering.

use aired_station::api::{self, Backend, Keys, ServeOptions};
use aired_station::alarms::Alarm;
use aired_station::commands::{AUDIT_FILE, CommandError, Done, Request};
use aired_station::status::Status;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use time::OffsetDateTime;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// One station `wtst` (and `boom`, whose status panics), commands answered at once.
struct Fake {
    dir: PathBuf,
    commands: Mutex<Vec<(String, Request)>>,
    /// How old the status is.
    status_age: Mutex<Duration>,
}

impl Backend for Fake {
    fn station_ids(&self) -> Vec<String> {
        vec!["wtst".into(), "boom".into()]
    }

    fn state_dir(&self, station: &str) -> Option<PathBuf> {
        self.station_ids().contains(&station.to_owned()).then(|| self.dir.join(station).join("state"))
    }

    fn status(&self, station: &str) -> Option<Arc<Status>> {
        assert_ne!(station, "boom", "a handler that panics");
        Some(Arc::new(Status {
            station: station.into(),
            time: OffsetDateTime::now_utc() - *self.status_age.lock().unwrap(),
            playhead_block: Some(1),
            stopped: false,
            now: None,
            next: Vec::new(),
            next_hard: None,
            outputs: Vec::new(),
            engines: Vec::new(),
            fallback_ready: true,
            alarms: Vec::new(),
            disk_free_bytes: None,
            assistant_on_air: false,
            waiting: Vec::new(),
        }))
    }

    fn alarms(&self, _station: &str) -> Option<Vec<Alarm>> {
        Some(Vec::new())
    }

    fn command(&self, station: &str, req: Request) -> Result<Done, CommandError> {
        let long = req.reason == "a long error";
        let gone = req.reason == "it has gone";
        self.commands.lock().unwrap().push((station.to_owned(), req));
        if long {
            return Err(CommandError::Io("x".repeat(5000)));
        }
        if gone {
            return Err(CommandError::NotOnAir("item i001 (One) is no longer the item on air (it is now item i002 (Two)), so nothing was skipped".into()));
        }
        Ok(Done { from_block: 42, heard_at: OffsetDateTime::UNIX_EPOCH, detail: "done".into(), duplicate: false, unchanged: false, date: None })
    }

    fn log(&self, _station: &str, _date: time::Date) -> Result<Value, (u16, String)> {
        Err((404, "no log".into()))
    }
}

struct Api {
    addr: SocketAddr,
    fake: Arc<Fake>,
    _tmp: tempfile::TempDir,
}

fn serve(read_timeout: Duration) -> Api {
    serve_with(ServeOptions { read_timeout, ..ServeOptions::default() })
}

fn serve_with(options: ServeOptions) -> Api {
    serve_routes(options, Vec::new())
}

fn serve_routes(options: ServeOptions, extra: Vec<Box<dyn api::RouteSet>>) -> Api {
    serve_keys(options, Keys::operator_only(TOKEN.to_owned()), extra)
}

fn serve_keys(options: ServeOptions, keys: Keys, extra: Vec<Box<dyn api::RouteSet>>) -> Api {
    let tmp = tempfile::tempdir().unwrap();
    for s in ["wtst", "boom"] {
        std::fs::create_dir_all(tmp.path().join(s).join("state")).unwrap();
    }
    let fake = Arc::new(Fake { dir: tmp.path().to_path_buf(), commands: Mutex::new(Vec::new()), status_age: Mutex::new(Duration::ZERO) });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // Never set: the server lives until the test process ends.
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    api::serve_with_routes(listener, keys, fake.clone(), extra, options, stop).unwrap();
    Api { addr, fake, _tmp: tmp }
}

/// The parts of an answer.
#[derive(Debug)]
struct Answer {
    status: u16,
    head: String,
    body: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }

    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
        })
    }
}

fn read_answer(s: &mut TcpStream) -> Answer {
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut bytes = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(e) if bytes.is_empty() => panic!("no answer: {e}"),
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    Answer { status, head: head.to_owned(), body: body.to_owned() }
}

/// Sends `raw` and reads the whole answer (the server closes every connection).
fn send(api: &Api, raw: &[u8]) -> Answer {
    let mut s = TcpStream::connect(api.addr).unwrap();
    s.write_all(raw).unwrap();
    read_answer(&mut s)
}

fn get(api: &Api, path: &str, token: Option<&str>) -> Answer {
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    send(api, format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n").as_bytes())
}

fn post(api: &Api, path: &str, body: &str) -> Answer {
    let head = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len());
    send(api, format!("{head}{body}").as_bytes())
}

fn audit(api: &Api) -> Vec<Value> {
    let text = std::fs::read_to_string(api.fake.dir.join("wtst/state").join(AUDIT_FILE)).unwrap_or_default();
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Every answer is JSON (but the page), never cached, never shared with other sites, and the
/// server still answers.
fn assert_plain(a: &Answer) {
    assert_eq!(a.header("Cache-Control").as_deref(), Some("no-store"), "{a:?}");
    assert_eq!(a.header("Content-Type").as_deref(), Some("application/json"), "{a:?}");
    assert!(a.header("Access-Control-Allow-Origin").is_none(), "{a:?}");
    assert!(!a.body.contains(TOKEN));
    assert!(a.json()["error"].is_string() || a.status == 200, "{a:?}");
}

fn still_answers(api: &Api) {
    let a = get(api, "/api/v1/stations", Some(TOKEN));
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["stations"], serde_json::json!(["wtst", "boom"]));
}

#[test]
fn no_token_401() {
    let api = serve(Duration::from_secs(5));
    for path in ["/api/v1/stations", "/api/v1/stations/wtst/status", "/api/v1/stations/nope/status", "/no/such/route"] {
        let a = get(&api, path, None);
        assert_eq!(a.status, 401, "{path}: {a:?}");
        assert_eq!(a.header("WWW-Authenticate").as_deref(), Some("Bearer"));
        assert_plain(&a);
    }
    let a = send(&api, b"GET /api/v1/stations HTTP/1.1\r\nAuthorization: Basic dXNlcjpwYXNz\r\n\r\n");
    assert_eq!(a.status, 401);
    // The token in the query is not a way in.
    assert_eq!(get(&api, &format!("/api/v1/stations?token={TOKEN}"), None).status, 401);
    // The page needs none.
    let page = get(&api, "/", None);
    assert_eq!(page.status, 200);
    assert!(page.header("Content-Type").unwrap().starts_with("text/html"));
    assert_eq!(page.header("Cache-Control").as_deref(), Some("no-store"));
    still_answers(&api);
}

#[test]
fn wrong_token_401() {
    let api = serve(Duration::from_secs(5));
    let mut wrong = TOKEN.to_owned();
    wrong.replace_range(63.., "0");
    for t in [wrong.as_str(), &TOKEN[..63], &format!("{TOKEN}0"), "", "bearer"] {
        let a = get(&api, "/api/v1/stations", Some(t));
        assert_eq!(a.status, 401, "{t:?}: {a:?}");
        assert_plain(&a);
    }
    // The scheme in any case, then one or more spaces (RFC 7235).
    for auth in [format!("bearer {TOKEN}"), format!("BEARER   {TOKEN}"), format!("Bearer {TOKEN}")] {
        let a = send(&api, format!("GET /api/v1/stations HTTP/1.1\r\nAuthorization: {auth}\r\n\r\n").as_bytes());
        assert_eq!(a.status, 200, "{auth}: {a:?}");
    }
    for auth in [format!("Bearer{TOKEN}"), format!("Bearer {TOKEN} x"), format!("Basic {TOKEN}")] {
        let a = send(&api, format!("GET /api/v1/stations HTTP/1.1\r\nAuthorization: {auth}\r\n\r\n").as_bytes());
        assert_eq!(a.status, 401, "{auth}: {a:?}");
    }
    still_answers(&api);
}

#[test]
fn unknown_station_404() {
    let api = serve(Duration::from_secs(5));
    for path in [
        "/api/v1/stations/nope/status",
        "/api/v1/stations/WTST/status",
        "/api/v1/stations/..%2Fwtst/status",
        "/api/v1/stations/../stations/wtst/status",
        "/api/v1/stations/wtst/nothing",
        "/api/v1/stations/wtst/status/extra",
        "/api/v2/stations",
        "/api/v1/stations/",
    ] {
        let a = get(&api, path, Some(TOKEN));
        assert_eq!(a.status, 404, "{path}: {a:?}");
        assert_plain(&a);
    }
    // A known route with the wrong method.
    let a = send(&api, format!("DELETE /api/v1/stations HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n").as_bytes());
    assert_eq!(a.status, 405, "{a:?}");
    assert_eq!(get(&api, "/api/v1/stations/wtst/commands", Some(TOKEN)).status, 405);
    // A bad date is the request's fault.
    for q in ["date=2026-6-1", "date=2026-02-30", "date=", "day=2026-06-01", "date=2026-06-01&date=2026-06-02", "date=2026-06-01%00"] {
        let a = get(&api, &format!("/api/v1/stations/wtst/aired?{q}"), Some(TOKEN));
        assert_eq!(a.status, 400, "{q}: {a:?}");
    }
    assert_eq!(get(&api, "/api/v1/stations/wtst/aired?date=2026-06-01", Some(TOKEN)).status, 404);
    still_answers(&api);
}

/// A body over 64 KB is refused without being read: a claimed 100 MB (with a megabyte of it
/// sent), an absurd length, and an honest 64 KB + 1. Nothing reaches the supervisor.
#[test]
fn huge_body_413() {
    let api = serve(Duration::from_secs(5));
    for claimed in ["100000000", "9000000000000", "18446744073709551616", "65537"] {
        let mut s = TcpStream::connect(api.addr).unwrap();
        let head = format!("POST /api/v1/stations/wtst/commands HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {claimed}\r\n\r\n");
        s.write_all(head.as_bytes()).unwrap();
        let mut w = s.try_clone().unwrap();
        let sender = std::thread::spawn(move || {
            let chunk = vec![b'x'; 64 * 1024];
            for _ in 0..16 {
                if w.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
        let a = read_answer(&mut s);
        let _ = sender.join();
        assert_eq!(a.status, if claimed.len() > 19 { 400 } else { 413 }, "{claimed}: {a:?}");
        assert_plain(&a);
    }
    assert!(api.fake.commands.lock().unwrap().is_empty());
    // Chunked bodies are not taken (the length must be known before reading).
    let a = send(&api, format!("POST /api/v1/stations/wtst/commands HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n").as_bytes());
    assert_eq!(a.status, 411, "{a:?}");
    // Headers without end are cut off too.
    let mut s = TcpStream::connect(api.addr).unwrap();
    let _ = s.write_all(format!("GET / HTTP/1.1\r\nX-Long: {}\r\n", "y".repeat(64 * 1024)).as_bytes());
    assert_eq!(read_answer(&mut s).status, 431);
    still_answers(&api);
}

/// A reload with no date is passed on as "the station's current date" (decided when it is
/// carried out); the answer carries `unchanged`.
#[test]
fn reload_without_a_date_is_the_current_log() {
    let api = serve(Duration::from_secs(5));
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command": "reload_log", "reason": "fixed"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["unchanged"], false);
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command": "reload_log", "reason": "fixed", "date": "2026-12-11"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    let seen = api.fake.commands.lock().unwrap();
    assert_eq!(seen[0].1.command, aired_station::commands::Command::ReloadLog { date: None });
    assert_eq!(seen[1].1.command, aired_station::commands::Command::ReloadLog { date: aired_station::commands::parse_date("2026-12-11") });
}

/// What aired with no date is the station's current log date, by the same rule as a reload
/// without one (decided by the server, not by the browser's clock): 404 with no log published.
#[test]
fn aired_without_a_date_is_the_current_log() {
    use aired_log::{Item, Kind, Log, Segue, Timing};
    let api = serve(Duration::from_secs(5));
    let state = api.fake.dir.join("wtst").join("state");
    for path in ["/api/v1/stations/wtst/aired", "/api/v1/stations/wtst/aired?"] {
        let a = get(&api, path, Some(TOKEN));
        assert_eq!(a.status, 404, "{path}: {a:?}");
    }
    // A log whose items started an hour ago, in a -05:00 offset, dated by its local day.
    let started = (OffsetDateTime::now_utc() - Duration::from_secs(3600)).to_offset(time::macros::offset!(-5));
    let item = |n: usize| Item {
        id: format!("i{n:03}"),
        kind: Kind::Song,
        audio: Some("music/one.wav".into()),
        time: started,
        timing: if n == 0 { Timing::Hard } else { Timing::None },
        segue: Segue::Cue,
        droppable: false,
        hour: None,
        break_id: None,
        title: None,
        artist: None,
        command: None,
    };
    let log = Log { station: "wtst".into(), date: started.date(), items: vec![item(0), item(1)] };
    aired_log::publish(&state, &log, 0).unwrap();
    let date = started.date().to_string();
    std::fs::create_dir_all(state.join("aired")).unwrap();
    std::fs::write(state.join("aired").join(format!("{date}.jsonl")), "{\"item\":\"i000\"}\n").unwrap();
    let a = get(&api, "/api/v1/stations/wtst/aired", Some(TOKEN));
    assert_eq!(a.status, 200, "{a:?}");
    let v: Value = serde_json::from_str(&a.body).unwrap();
    assert_eq!(v["date"], date.as_str(), "{v}");
    assert_eq!(v["rows"].as_array().map(Vec::len), Some(1), "{v}");
}

#[test]
fn bad_json_400() {
    let api = serve(Duration::from_secs(5));
    let path = "/api/v1/stations/wtst/commands";
    for body in [
        "{not json",
        "",
        "[]",
        r#"{"command": "explode", "reason": "x"}"#,
        r#"{"command": "skip"}"#,
        r#"{"command": "skip", "reason": "x", "extra": 1}"#,
        r#"{"command": "skip", "reason": 7}"#,
        r#"{"command": "reload_log", "reason": "x", "date": "tomorrow"}"#,
        r#"{"command": "play_now", "reason": "x", "item_id": "i001"}"#,
        r#"{"command": "skip", "reason": "line\nbreak"}"#,
    ] {
        let a = post(&api, path, body);
        assert_eq!(a.status, 400, "{body}: {a:?}");
        assert_plain(&a);
    }
    // Every one was audited as refused; none reached the supervisor.
    let lines = audit(&api);
    assert_eq!(lines.len(), 10, "{lines:#?}");
    assert!(lines.iter().all(|l| l["result"] == "refused" && l["source"] == "api"), "{lines:#?}");
    assert!(api.fake.commands.lock().unwrap().is_empty());
    // A good one goes through.
    let a = post(&api, path, r#"{"command": "skip", "reason": "wrong song", "who": "Sam"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["from_block"], 42);
    let sent = api.fake.commands.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].1.who.as_str(), sent[0].1.reason.as_str(), sent[0].1.source.as_str()), ("wtst", "Sam", "wrong song", "api"));
    still_answers(&api);
}

#[test]
fn item_id_with_slash_400() {
    let api = serve(Duration::from_secs(5));
    for id in ["../../etc/passwd", "a/b", "a\\b", "a b", "", &"x".repeat(97)] {
        let body = serde_json::json!({"command": "play_now", "item_id": id, "log_date": "2026-06-01", "reason": "x"}).to_string();
        let a = post(&api, "/api/v1/stations/wtst/commands", &body);
        assert_eq!(a.status, 400, "{id}: {a:?}");
        assert!(a.json()["error"].as_str().unwrap().contains("item_id"), "{a:?}");
    }
    assert!(api.fake.commands.lock().unwrap().is_empty());
    assert_eq!(audit(&api).len(), 6);
    still_answers(&api);
}

#[test]
fn status_route_answers_the_latest_status() {
    let api = serve(Duration::from_secs(5));
    let a = get(&api, "/api/v1/stations/wtst/status", Some(TOKEN));
    assert_eq!(a.status, 200, "{a:?}");
    assert_plain(&a);
    assert_eq!(a.json()["station"], "wtst");
    assert_eq!(a.json()["fallback_ready"], true);
}

#[test]
fn server_survives_a_handler_panic() {
    let api = serve(Duration::from_secs(5));
    for _ in 0..3 {
        let a = get(&api, "/api/v1/stations/boom/status", Some(TOKEN));
        assert_eq!(a.status, 500, "{a:?}");
        assert_plain(&a);
        still_answers(&api);
    }
}

/// A client that stops part-way through its head is answered 408 after the head timeout. At
/// most 8 connections that have not shown the token are in service at once (the next get 503
/// at once), so a client with the token is still served; 16 in service in all leave the 17th
/// a 503, never a wait.
#[test]
fn stalled_clients_cannot_hold_the_server() {
    let api = serve(Duration::from_millis(800));
    let began = Instant::now();
    let mut stalled: Vec<TcpStream> = (0..16)
        .map(|_| {
            let mut s = TcpStream::connect(api.addr).unwrap();
            s.write_all(b"GET /api/v1/stations HTTP/1.1\r\nHost:").unwrap();
            s
        })
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    // Eight are in service, eight were turned away; a client with the token is served.
    still_answers(&api);
    let statuses: Vec<u16> = stalled.iter_mut().map(|s| read_answer(s).status).collect();
    assert_eq!(statuses.iter().filter(|&&c| c == 408).count(), 8, "{statuses:?}");
    assert_eq!(statuses.iter().filter(|&&c| c == 503).count(), 8, "{statuses:?}");
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    still_answers(&api);
    // Sixteen with the token whose bodies do not come: the 17th is told the server is busy.
    let mut slow: Vec<TcpStream> = (0..16)
        .map(|_| {
            let mut s = TcpStream::connect(api.addr).unwrap();
            s.write_all(format!("POST /api/v1/stations/wtst/commands HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 100\r\n\r\n{{").as_bytes()).unwrap();
            s
        })
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    let a = get(&api, "/api/v1/stations", Some(TOKEN));
    assert_eq!(a.status, 503, "{a:?}");
    assert_plain(&a);
    for s in &mut slow {
        assert_eq!(read_answer(s).status, 408);
    }
    assert!(api.fake.commands.lock().unwrap().is_empty());
    still_answers(&api);
}

/// Connections that send nothing (16 stalled part-way plus 300 that only connect) cannot keep
/// an operator out: a status request with the token is answered within 3 s, and a command
/// within its 2 s.
#[test]
fn a_flood_cannot_starve_an_operator() {
    let api = serve(Duration::from_secs(5));
    let mut idle: Vec<TcpStream> = (0..16)
        .map(|_| {
            let mut s = TcpStream::connect(api.addr).unwrap();
            s.write_all(b"GET /api/v1/stations HTTP/1.1\r\nHost:").unwrap();
            s
        })
        .collect();
    idle.extend((0..300).map(|_| TcpStream::connect(api.addr).unwrap()));
    let began = Instant::now();
    let a = get(&api, "/api/v1/stations/wtst/status", Some(TOKEN));
    assert_eq!(a.status, 200, "{a:?}");
    assert!(began.elapsed() < Duration::from_secs(3), "status after {:?}", began.elapsed());
    let began = Instant::now();
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command": "skip", "reason": "flood"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    assert!(began.elapsed() < Duration::from_secs(2), "command after {:?}", began.elapsed());
    drop(idle);
}

/// Only this PC's names (with no port or the API's own) are answered: a page that reached
/// the API through a name of its own is refused 421.
#[test]
fn other_hosts_are_refused() {
    let api = serve(Duration::from_secs(5));
    let port = api.addr.port();
    let ask = |host: &str| send(&api, format!("GET /api/v1/stations HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n").as_bytes());
    for host in ["127.0.0.1".to_owned(), format!("127.0.0.1:{port}"), "localhost".into(), format!("LOCALHOST:{port}"), "[::1]".into(), format!("[::1]:{port}")] {
        assert_eq!(ask(&host).status, 200, "{host}");
    }
    for host in ["evil.example".to_owned(), format!("evil.example:{port}"), format!("localhost:{}", port.wrapping_add(1)), "127.0.0.2".into(), "localhost.".into(), "[::1".into(), String::new()] {
        let a = ask(&host);
        assert_eq!(a.status, 421, "{host:?}: {a:?}");
        assert_plain(&a);
    }
    // The page too, and before the token is looked at.
    assert_eq!(send(&api, b"GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n").status, 421);
    // No Host at all (HTTP/1.0, scripts) is taken.
    assert_eq!(send(&api, format!("GET /api/v1/stations HTTP/1.0\r\nAuthorization: Bearer {TOKEN}\r\n\r\n").as_bytes()).status, 200);
}

/// A status over 3 s old is not served as current; a fresh one says its age.
#[test]
fn a_stale_status_is_503() {
    let api = serve(Duration::from_secs(5));
    let a = get(&api, "/api/v1/stations/wtst/status", Some(TOKEN));
    assert_eq!(a.status, 200);
    assert!(a.json()["age_ms"].as_i64().is_some_and(|ms| (0..1000).contains(&ms)), "{a:?}");
    *api.fake.status_age.lock().unwrap() = Duration::from_secs(10);
    let a = get(&api, "/api/v1/stations/wtst/status", Some(TOKEN));
    assert_eq!(a.status, 503, "{a:?}");
    assert!(a.json()["error"].as_str().unwrap().contains("status not available"), "{a:?}");
}

/// Error texts are cut to 300 characters; a request id is passed on, a bad one refused.
#[test]
fn long_errors_are_cut_and_request_ids_pass() {
    let api = serve(Duration::from_secs(5));
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command": "skip", "reason": "a long error"}"#);
    assert_eq!(a.status, 500, "{a:?}");
    assert_eq!(a.json()["error"].as_str().unwrap().chars().count(), 300);
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command": "skip", "reason": "x", "request_id": "op-7+a_1"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["duplicate"], false);
    let sent = api.fake.commands.lock().unwrap().clone();
    assert_eq!(sent.last().unwrap().1.request_id.as_deref(), Some("op-7+a_1"));
    for id in ["a/b", "", "a b", &"x".repeat(65)] {
        let body = serde_json::json!({"command": "skip", "reason": "x", "request_id": id}).to_string();
        let a = post(&api, "/api/v1/stations/wtst/commands", &body);
        assert_eq!(a.status, 400, "{id:?}: {a:?}");
        assert!(a.json()["error"].as_str().unwrap().contains("request_id"), "{a:?}");
    }
    assert_eq!(api.fake.commands.lock().unwrap().len(), 2);
    // Refused for the request id: audited with it cut to 64 characters.
    let lines = audit(&api);
    assert_eq!(lines.len(), 4, "{lines:#?}");
    assert!(lines.iter().all(|l| l["result"] == "refused"));
}

/// The token file: 64 hex characters, made once, readable by its user only, read again as is.
#[test]
fn token_is_made_once_and_kept_private() {
    let tmp = tempfile::tempdir().unwrap();
    let t1 = api::load_or_create_token(tmp.path()).unwrap();
    assert_eq!(t1.len(), 64);
    assert!(t1.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert_eq!(api::load_or_create_token(tmp.path()).unwrap(), t1);
    let other = tempfile::tempdir().unwrap();
    assert_ne!(api::load_or_create_token(other.path()).unwrap(), t1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(tmp.path().join(api::TOKEN_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

/// Eight connections without the token hold every place they may have. An authorized client
/// whose request arrives a moment after its connection (1 ms later, or in two writes) is
/// still served: it waits up to 150 ms for its head instead of being turned away at once.
#[test]
fn a_late_head_with_the_token_is_still_served() {
    let long = Duration::from_secs(60);
    let api = serve_with(ServeOptions { head_timeout: long, read_timeout: long, ..ServeOptions::default() });
    let mut stalled: Vec<TcpStream> = (0..8)
        .map(|_| {
            let mut s = TcpStream::connect(api.addr).unwrap();
            s.write_all(b"GET /api/v1/stations HTTP/1.1\r\nHost:").unwrap();
            s
        })
        .collect();
    std::thread::sleep(Duration::from_millis(100));
    let request = format!("GET /api/v1/stations HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n");
    let (first, second) = request.split_at(30);
    let mut statuses = Vec::new();
    for i in 0..400 {
        let mut s = TcpStream::connect(api.addr).unwrap();
        std::thread::sleep(Duration::from_millis(1));
        if i % 2 == 0 {
            s.write_all(request.as_bytes()).unwrap();
        } else {
            s.write_all(first.as_bytes()).unwrap();
            std::thread::sleep(Duration::from_millis(1));
            s.write_all(second.as_bytes()).unwrap();
        }
        statuses.push(read_answer(&mut s).status);
    }
    let late = statuses.iter().step_by(2).filter(|&&c| c == 200).count();
    let split = statuses.iter().skip(1).step_by(2).filter(|&&c| c == 200).count();
    assert_eq!((late, split), (200, 200), "{statuses:?}");
    // The eight still hold their places (not answered).
    for s in &mut stalled {
        s.set_nonblocking(true).unwrap();
        let mut b = [0u8; 16];
        assert!(matches!(s.read(&mut b), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    }
    // One more without the token waits its 150 ms and is turned away.
    let began = Instant::now();
    let a = send(&api, b"GET /api/v1/stations HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(a.status, 503, "{a:?}");
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
}

/// A skip may name the item it means (both `item_id` and `log_date`, or neither); when that
/// item is no longer the one on air the answer is 409 with a sentence that says what is.
#[test]
fn a_skip_can_name_its_item() {
    use aired_station::commands::Command;
    let api = serve(Duration::from_secs(5));
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command": "skip", "reason": "x", "item_id": "i001", "log_date": "2026-06-01"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["date"], Value::Null, "only a reload names a date");
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command": "skip", "reason": "x"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    {
        let seen = api.fake.commands.lock().unwrap();
        assert_eq!(seen[0].1.command, Command::SkipItem { item_id: "i001".into(), log_date: aired_station::commands::parse_date("2026-06-01").unwrap() });
        assert_eq!(seen[1].1.command, Command::Skip);
    }
    for body in [
        r#"{"command": "skip", "reason": "x", "item_id": "i001"}"#,
        r#"{"command": "skip", "reason": "x", "log_date": "2026-06-01"}"#,
        r#"{"command": "skip", "reason": "x", "item_id": "a/b", "log_date": "2026-06-01"}"#,
        r#"{"command": "skip", "reason": "x", "item_id": "i001", "log_date": "yesterday"}"#,
    ] {
        let a = post(&api, "/api/v1/stations/wtst/commands", body);
        assert_eq!(a.status, 400, "{body}: {a:?}");
    }
    assert_eq!(api.fake.commands.lock().unwrap().len(), 2);
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command": "skip", "reason": "it has gone", "item_id": "i001", "log_date": "2026-06-01"}"#);
    assert_eq!(a.status, 409, "{a:?}");
    assert!(a.json()["error"].as_str().unwrap().contains("nothing was skipped"), "{a:?}");
    still_answers(&api);
}

/// A key file that others can read is kept as it is, never removed or remade (an installer may
/// have set it so); who can read the person's key is warned about instead (`--check`, an alarm).
#[cfg(unix)]
#[test]
fn a_key_file_others_can_read_is_kept() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let t1 = api::load_or_create_token(tmp.path()).unwrap();
    let path = tmp.path().join(api::TOKEN_FILE);
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "made private");
    assert!(!api::readable_by_others(&path));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(api::load_or_create_token(tmp.path()).unwrap(), t1);
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
    assert!(api::readable_by_others(&path));
    // A file that does not hold a key is still replaced.
    std::fs::write(&path, "not a key\n").unwrap();
    assert_ne!(api::load_or_create_token(tmp.path()).unwrap(), t1);
}

/// A route set of its own: `GET /api/v1/x` answers who asked and what it saw; any other method
/// there is refused with a code; every other path is not its.
struct Extra;

impl api::RouteSet for Extra {
    fn handle(&self, req: &api::ApiRequest<'_>, who: api::Principal) -> Option<api::Reply> {
        match req.segments[..] {
            ["", "api", "v1", "x"] if req.method == "GET" => Some(api::Reply::ok(serde_json::json!({
                "who": format!("{who:?}"),
                "loopback": req.peer_is_loopback,
                "stations": req.backend.station_ids(),
                "body": req.body.len(),
            }))),
            ["", "api", "v1", "x"] => Some(api::Reply::refused(409, "not_now", "x takes GET only for now")),
            _ => None,
        }
    }
}

fn serve_extra() -> Api {
    serve_routes(ServeOptions::default(), vec![Box::new(Extra)])
}

#[test]
fn extra_route_set_is_asked_after_auth() {
    let api = serve_extra();
    // No token: refused before the route set is asked, as every route but the page.
    let a = get(&api, "/api/v1/x", None);
    assert_eq!(a.status, 401, "{a:?}");
    assert_eq!(a.header("WWW-Authenticate").as_deref(), Some("Bearer"));
    assert_plain(&a);
    // Another name for this PC: refused before the token is even looked at.
    let a = send(&api, format!("GET /api/v1/x HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer {TOKEN}\r\n\r\n").as_bytes());
    assert_eq!(a.status, 421, "{a:?}");
    // With the token: the route set's own answer.
    let a = get(&api, "/api/v1/x", Some(TOKEN));
    assert_eq!(a.status, 200, "{a:?}");
    assert_plain(&a);
    let v = a.json();
    assert_eq!(v["who"], "Operator");
    assert_eq!(v["loopback"], true);
    assert_eq!(v["stations"], serde_json::json!(["wtst", "boom"]));
    // A refusal carries its code beside the plain words.
    let a = post(&api, "/api/v1/x", "{}");
    assert_eq!(a.status, 409, "{a:?}");
    assert_plain(&a);
    assert_eq!(a.json(), serde_json::json!({"error": "x takes GET only for now", "code": "not_now"}));
    // The station routes are still answered as before.
    still_answers(&api);
    assert!(api.fake.commands.lock().unwrap().is_empty());
}

#[test]
fn extra_route_set_none_falls_through_to_404() {
    let api = serve_extra();
    for path in ["/api/v1/y", "/api/v1/x/more", "/api/v1/stations/wtst/nothing"] {
        let a = get(&api, path, Some(TOKEN));
        assert_eq!(a.status, 404, "{path}: {a:?}");
        assert_plain(&a);
        assert_eq!(a.json(), serde_json::json!({"error": "no such route"}), "{path}");
    }
    // The page is still the page.
    let page = get(&api, "/", None);
    assert_eq!(page.status, 200);
    assert!(page.header("Content-Type").unwrap().starts_with("text/html"));
    still_answers(&api);
}

/// Claims the station routes, `/api/v1/z` and `/api/v1/boom` (which panics).
struct Greedy;

impl api::RouteSet for Greedy {
    fn handle(&self, req: &api::ApiRequest<'_>, _who: api::Principal) -> Option<api::Reply> {
        match req.segments[..] {
            ["", "api", "v1", "stations", ..] | ["", "api", "v1", "z"] => Some(api::Reply::refused(418, "greedy", "the first route set")),
            ["", "api", "v1", "boom"] => panic!("a route set that panics"),
            _ => None,
        }
    }
}

/// Claims `/api/v1/z` too: never reached, the first set answers it.
struct Second;

impl api::RouteSet for Second {
    fn handle(&self, req: &api::ApiRequest<'_>, _who: api::Principal) -> Option<api::Reply> {
        matches!(req.segments[..], ["", "api", "v1", "z"]).then(|| api::Reply::ok(serde_json::json!({"set": "second"})))
    }
}

#[test]
fn route_sets_cannot_shadow_station_routes() {
    let api = serve_routes(ServeOptions::default(), vec![Box::new(Greedy), Box::new(Second)]);
    // The station routes answer first, with their own 200, 405 and 404.
    still_answers(&api);
    let a = get(&api, "/api/v1/stations/wtst/status", Some(TOKEN));
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["station"], "wtst");
    let a = post(&api, "/api/v1/stations/wtst/status", "{}");
    assert_eq!(a.status, 405, "{a:?}");
    let a = get(&api, "/api/v1/stations/nope/status", Some(TOKEN));
    assert_eq!(a.status, 404, "{a:?}");
    assert_eq!(a.json()["error"], "no such station");
    let a = post(&api, "/api/v1/stations/wtst/commands", r#"{"command":"skip","who":"t","reason":"test"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(api.fake.commands.lock().unwrap().len(), 1);
    // A path no station route answers goes to the route sets: the first that answers wins.
    let a = get(&api, "/api/v1/stations/wtst/other", Some(TOKEN));
    assert_eq!(a.status, 418, "{a:?}");
    let a = get(&api, "/api/v1/z", Some(TOKEN));
    assert_eq!(a.status, 418, "{a:?}");
    assert_eq!(a.json(), serde_json::json!({"error": "the first route set", "code": "greedy"}));
    // The page is answered before the token and the route sets.
    let a = send(&api, b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(a.status, 405, "{a:?}");
    // A route set that panics is answered 500, and the server goes on answering.
    let a = get(&api, "/api/v1/boom", Some(TOKEN));
    assert_eq!(a.status, 500, "{a:?}");
    assert_plain(&a);
    still_answers(&api);
}

const ASSISTANT: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

/// Answers `/api/v1/who` with whose key it was and what it saw.
struct Who;

impl api::RouteSet for Who {
    fn handle(&self, req: &api::ApiRequest<'_>, who: api::Principal) -> Option<api::Reply> {
        matches!(req.segments[..], ["", "api", "v1", "who"]).then(|| {
            api::Reply::ok(serde_json::json!({
                "who": format!("{who:?}"),
                "segments": req.segments,
                "query": req.query.iter().map(|(k, v)| [k.as_str(), v.as_str()]).collect::<Vec<_>>(),
                "q": req.param("q"),
            }))
        })
    }
}

fn get_with(api: &Api, path: &str, key: &str) -> Answer {
    get(api, path, Some(key))
}

#[test]
fn assistant_key_is_assistant() {
    let api = serve_keys(ServeOptions::default(), Keys { operator: TOKEN.into(), assistant: Some(ASSISTANT.into()) }, vec![Box::new(Who)]);
    assert_eq!(get_with(&api, "/api/v1/who", ASSISTANT).json()["who"], "Assistant");
    assert_eq!(get_with(&api, "/api/v1/who", TOKEN).json()["who"], "Operator");
    // Either key reads the station routes; a wrong key is still 401.
    assert_eq!(get_with(&api, "/api/v1/stations", ASSISTANT).status, 200);
    let wrong = format!("{}1", &ASSISTANT[..63]);
    assert_eq!(get_with(&api, "/api/v1/stations", &wrong).status, 401);
    // A command carries whose key sent it; the body cannot say who confirmed it.
    let send_as = |key: &str, body: &str| {
        let head = format!("POST /api/v1/stations/wtst/commands HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\n\r\n", body.len());
        send(&api, format!("{head}{body}").as_bytes())
    };
    let a = send_as(TOKEN, r#"{"command":"resume","who":"Sam","reason":"back","source":"cli"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    {
        let seen = api.fake.commands.lock().unwrap();
        assert_eq!((seen[0].1.principal, seen[0].1.source.as_str(), &seen[0].1.confirmed_by), (api::Principal::Operator, "cli", &None));
    }
    let a = send_as(ASSISTANT, r#"{"command":"skip","who":"x","reason":"y","confirmed_by":"Sam"}"#);
    assert_eq!(a.status, 400, "{a:?}");
    let refused = audit(&api);
    assert_eq!(refused.last().unwrap()["principal"], "assistant", "{refused:#?}");
    assert_eq!(api.fake.commands.lock().unwrap().len(), 1);
}

#[test]
fn old_single_key_still_works_without_keys_dir() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("wtst/state")).unwrap();
    let start = |keys_dir: &str| {
        let text = format!(r#"{{"runtime_dir": "run{keys_dir}", {} "api": {{"port": 0}}}}"#, if keys_dir.is_empty() { String::new() } else { format!(r#""keys_dir": "{keys_dir}","#) });
        let settings = aired_station::settings::parse(&text, tmp.path()).unwrap();
        let fake = Arc::new(Fake { dir: tmp.path().to_path_buf(), commands: Mutex::new(Vec::new()), status_age: Mutex::new(Duration::ZERO) });
        let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let addr = api::start(&settings, fake.clone(), Vec::new(), stop).unwrap();
        (Api { addr, fake, _tmp: tempfile::tempdir().unwrap() }, settings)
    };
    // No keys folder: one key in <runtime dir>/api-token, the person's.
    let (old, s) = start("");
    let token = std::fs::read_to_string(s.runtime_dir.join(api::TOKEN_FILE)).unwrap();
    assert_eq!(get(&old, "/api/v1/stations", Some(token.trim())).status, 200);
    assert_eq!(get(&old, "/api/v1/stations", None).status, 401);
    // A keys folder: both its keys are taken, and no api-token is made.
    let (new, s) = start("keys");
    let keys = s.keys_dir.clone().unwrap();
    let key = |f: &str| std::fs::read_to_string(keys.join(f)).unwrap().trim().to_owned();
    assert_eq!(get(&new, "/api/v1/stations", Some(&key(aired_station::access::OPERATOR_KEY_FILE))).status, 200);
    assert_eq!(get(&new, "/api/v1/stations", Some(&key(aired_station::access::ASSISTANT_KEY_FILE))).status, 200);
    assert_eq!(get(&new, "/api/v1/stations", Some(token.trim())).status, 401);
    assert!(!s.runtime_dir.join(api::TOKEN_FILE).exists());
}

/// No stations: the supervisor waits for setup.
struct Empty;

impl Backend for Empty {
    fn station_ids(&self) -> Vec<String> {
        Vec::new()
    }
    fn state_dir(&self, _: &str) -> Option<PathBuf> {
        None
    }
    fn status(&self, _: &str) -> Option<Arc<Status>> {
        None
    }
    fn alarms(&self, _: &str) -> Option<Vec<Alarm>> {
        None
    }
    fn command(&self, _: &str, _: Request) -> Result<Done, CommandError> {
        Err(CommandError::BadRequest("no such station".into()))
    }
    fn log(&self, _: &str, _: time::Date) -> Result<Value, (u16, String)> {
        Err((404, "no such station".into()))
    }
    fn system(&self) -> api::SystemInfo {
        api::SystemInfo { data_dir: Some(PathBuf::from("/srv/aired")), run_mode: api::RunMode::Background }
    }
}

#[test]
fn system_reports_setup_needed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let keys = Keys { operator: TOKEN.into(), assistant: Some(ASSISTANT.into()) };
    api::serve_with_routes(listener, keys, Arc::new(Empty), Vec::new(), ServeOptions::default(), stop).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake { dir: tmp.path().to_path_buf(), commands: Mutex::new(Vec::new()), status_age: Mutex::new(Duration::ZERO) });
    let empty = Api { addr, fake, _tmp: tmp };
    let a = get(&empty, "/api/v1/system", Some(ASSISTANT));
    assert_eq!(a.status, 200, "{a:?}");
    assert_plain(&a);
    let v = a.json();
    assert_eq!(v["setup_needed"], true);
    assert_eq!(v["stations"], serde_json::json!([]));
    assert_eq!(v["run_mode"], "background");
    assert_eq!(v["data_dir"], "/srv/aired");
    assert_eq!(v["os"], std::env::consts::OS);
    assert!(v["version"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(get(&empty, "/api/v1/system", None).status, 401);
    // With stations: not needed; a backend that says nothing else runs by hand.
    let api = serve(Duration::from_secs(5));
    let v = get(&api, "/api/v1/system", Some(TOKEN)).json();
    assert_eq!((v["setup_needed"].as_bool(), v["run_mode"].as_str(), &v["data_dir"]), (Some(false), Some("by-hand"), &Value::Null));
    assert_eq!(v["stations"], serde_json::json!(["wtst", "boom"]));
    assert_eq!(post(&api, "/api/v1/system", "{}").status, 405);
    // The setup page is served like the status page: no key, no outside resources.
    let page = get(&api, "/setup", None);
    assert_eq!(page.status, 200);
    assert!(page.header("Content-Type").unwrap().starts_with("text/html"));
    assert!(page.header("Content-Security-Policy").unwrap().contains("default-src 'none'"));
    assert_eq!(page.body, api::SETUP_PAGE);
}

#[test]
fn route_sets_get_the_query_decoded() {
    let api = serve_routes(ServeOptions::default(), vec![Box::new(Who)]);
    let v = get(&api, "/api/v1/who?q=blue+monday&cat=Old%20Hits&flag", Some(TOKEN)).json();
    assert_eq!(v["segments"], serde_json::json!(["", "api", "v1", "who"]));
    assert_eq!(v["query"], serde_json::json!([["q", "blue monday"], ["cat", "Old Hits"], ["flag", ""]]));
    assert_eq!(v["q"], "blue monday");
    for bad in ["q=%", "q=%zz", "q=%FF", "q=a%0Ab"] {
        let a = get(&api, &format!("/api/v1/who?{bad}"), Some(TOKEN));
        assert_eq!(a.status, 400, "{bad}: {a:?}");
        assert_plain(&a);
    }
    let many = (0..=api::QUERY_PAIRS_MAX).map(|i| format!("k{i}=1")).collect::<Vec<_>>().join("&");
    assert_eq!(get(&api, &format!("/api/v1/who?{many}"), Some(TOKEN)).status, 400);
    // The key is checked before the query is looked at.
    assert_eq!(get(&api, "/api/v1/who?q=%", None).status, 401);
    still_answers(&api);
}

/// A supervisor with no station runs the control API and nothing else: the system route says
/// setup is needed, and `aired-station service …` answers in plain words without starting.
#[test]
fn a_supervisor_with_no_station_waits_for_setup() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("aired.json");
    std::fs::write(&file, r#"{"runtime_dir": "run", "keys_dir": "keys", "api": {"port": 0}}"#).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_aired-station"))
        .arg("--settings")
        .arg(&file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let port_file = tmp.path().join("run").join(api::PORT_FILE);
    let end = Instant::now() + Duration::from_secs(20);
    let port: u16 = loop {
        if let Some(p) = std::fs::read_to_string(&port_file).ok().and_then(|t| t.trim().parse().ok()) {
            break p;
        }
        assert!(Instant::now() < end, "the API did not start");
        std::thread::sleep(Duration::from_millis(50));
    };
    let key = std::fs::read_to_string(tmp.path().join("keys").join(aired_station::access::ASSISTANT_KEY_FILE)).unwrap();
    let fake = Arc::new(Fake { dir: tmp.path().to_path_buf(), commands: Mutex::new(Vec::new()), status_age: Mutex::new(Duration::ZERO) });
    let at = Api { addr: SocketAddr::from(([127, 0, 0, 1], port)), fake, _tmp: tempfile::tempdir().unwrap() };
    let v = get(&at, "/api/v1/system", Some(key.trim())).json();
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(v["setup_needed"], true, "{v}");
    assert_eq!(v["stations"], serde_json::json!([]));
    assert_eq!(v["run_mode"], "by-hand");
    assert_eq!(v["data_dir"].as_str().map(std::path::PathBuf::from), Some(std::path::absolute(tmp.path()).unwrap()));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_aired-station")).args(["service", "status"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not built yet"));
}

/// Until track A decides what the assistant may do, its key may send no command at all: each
/// is refused 403 with a code, audited as the assistant's, and never reaches the station. The
/// person's key is unaffected, and the assistant can still read.
#[test]
fn assistant_key_cannot_send_any_command() {
    let api = serve_keys(ServeOptions::default(), Keys { operator: TOKEN.into(), assistant: Some(ASSISTANT.into()) }, Vec::new());
    let send_as = |key: &str, body: &str| {
        let head = format!("POST /api/v1/stations/wtst/commands HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\n\r\n", body.len());
        send(&api, format!("{head}{body}").as_bytes())
    };
    let bodies = [
        ("stop", r#"{"command":"stop","who":"the assistant","reason":"quiet","source":"mcp"}"#, "never_for_assistant"),
        ("skip", r#"{"command":"skip","who":"the assistant","reason":"r"}"#, "not_for_assistant"),
        ("skip", r#"{"command":"skip","who":"the assistant","reason":"r","item_id":"i001","log_date":"2026-06-01"}"#, "not_for_assistant"),
        ("resume", r#"{"command":"resume","who":"the assistant","reason":"r","source":"page"}"#, "not_for_assistant"),
        ("play_now", r#"{"command":"play_now","who":"the assistant","reason":"r","item_id":"i002","log_date":"2026-06-01"}"#, "not_for_assistant"),
        ("reload_log", r#"{"command":"reload_log","who":"the assistant","reason":"r"}"#, "not_for_assistant"),
    ];
    for (name, body, code) in bodies {
        let a = send_as(ASSISTANT, body);
        assert_eq!(a.status, 403, "{name}: {a:?}");
        assert_plain(&a);
        let v = a.json();
        assert_eq!(v["code"], code, "{name}: {v}");
        let words = v["error"].as_str().unwrap();
        let start = if code == "never_for_assistant" { "An assistant can never stop a station." } else { "Not done." };
        assert!(words.starts_with(start) && !words.contains("token"), "{name}: {words}");
    }
    assert!(api.fake.commands.lock().unwrap().is_empty(), "nothing reached the station");
    let lines = audit(&api);
    assert_eq!(lines.len(), bodies.len(), "{lines:#?}");
    for (l, (name, _, code)) in lines.iter().zip(bodies) {
        assert_eq!((l["result"].as_str(), l["principal"].as_str(), l["code"].as_str()), (Some("refused"), Some("assistant"), Some(code)), "{l}");
        assert_eq!(l["command"], name);
    }
    // The assistant still reads.
    for path in ["/api/v1/stations", "/api/v1/stations/wtst/status", "/api/v1/stations/wtst/audit", "/api/v1/system"] {
        assert_eq!(get(&api, path, Some(ASSISTANT)).status, 200, "{path}");
    }
    // The person's key is unaffected.
    let a = send_as(TOKEN, r#"{"command":"stop","who":"Sam","reason":"news"}"#);
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(api.fake.commands.lock().unwrap().len(), 1);
}

/// The 401 says where the person's key is: the keys folder's operator.key when there is one.
#[test]
fn the_401_names_the_key_file() {
    let tmp = tempfile::tempdir().unwrap();
    for (keys, file) in [("", "api-token"), (r#""keys_dir": "keys","#, "operator.key")] {
        let text = format!(r#"{{"runtime_dir": "run{}", {keys} "api": {{"port": 0}}}}"#, file.len());
        let settings = aired_station::settings::parse(&text, tmp.path()).unwrap();
        let fake = Arc::new(Fake { dir: tmp.path().to_path_buf(), commands: Mutex::new(Vec::new()), status_age: Mutex::new(Duration::ZERO) });
        let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let addr = api::start(&settings, fake.clone(), Vec::new(), stop).unwrap();
        let at = Api { addr, fake, _tmp: tempfile::tempdir().unwrap() };
        let a = get(&at, "/api/v1/stations", None);
        assert_eq!(a.status, 401);
        let why = a.json()["error"].as_str().unwrap().to_owned();
        assert!(why.contains(file), "{why}");
        if file == "operator.key" {
            assert!(!why.contains("api-token"), "{why}");
        }
    }
}

/// A parameter named twice is refused (the API and a client could read different ones), and
/// `token` is never handed to a route set.
#[test]
fn duplicate_and_token_query_parameters() {
    let api = serve_routes(ServeOptions::default(), vec![Box::new(Who)]);
    let a = get(&api, "/api/v1/who?q=a&q=b", Some(TOKEN));
    assert_eq!(a.status, 400, "{a:?}");
    assert!(a.json()["error"].as_str().unwrap().contains("twice"));
    let v = get(&api, &format!("/api/v1/who?token={TOKEN}&q=1"), Some(TOKEN)).json();
    assert_eq!(v["query"], serde_json::json!([["q", "1"]]), "{v}");
    assert!(!v.to_string().contains(TOKEN));
}

/// `api-port` names a port only while Aired's API listens on it: an old one goes before the
/// API starts, so a start that fails leaves none, and a new one is written once the listener
/// is ours. (The supervisor removes it when it stops: `a_stopped_supervisor_leaves_no_port_file`.)
#[test]
fn the_port_file_is_there_only_while_the_api_listens() {
    let tmp = tempfile::tempdir().unwrap();
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let fake = || Arc::new(Fake { dir: tmp.path().to_path_buf(), commands: Mutex::new(Vec::new()), status_age: Mutex::new(Duration::ZERO) });
    let port_file = tmp.path().join("run").join(api::PORT_FILE);
    let stale = || {
        std::fs::create_dir_all(tmp.path().join("run")).unwrap();
        std::fs::write(&port_file, "1234\n").unwrap();
    };
    // The port is taken by someone else: refused, and no port file is left naming anything.
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let text = format!(r#"{{"runtime_dir": "run", "api": {{"port": {}}}}}"#, taken.local_addr().unwrap().port());
    let settings = aired_station::settings::parse(&text, tmp.path()).unwrap();
    stale();
    assert!(api::start(&settings, fake(), Vec::new(), stop).is_err());
    assert!(!port_file.exists(), "a failed start left the old port file");
    // An address other computers can reach, not allowed by the settings: refused before
    // anything else, and the old port file still goes.
    let settings = aired_station::settings::parse(r#"{"runtime_dir": "run", "api": {"listen": "192.0.2.7", "port": 0}}"#, tmp.path()).unwrap();
    stale();
    assert!(api::start(&settings, fake(), Vec::new(), stop).unwrap_err().contains("other computers"));
    assert!(!port_file.exists(), "a start refused for its address left the old port file");
    // The keys cannot be used: the same.
    let text = r#"{"runtime_dir": "run", "keys_dir": "keys", "api": {"port": 0}}"#;
    let settings = aired_station::settings::parse(text, tmp.path()).unwrap();
    std::fs::create_dir_all(tmp.path().join("keys")).unwrap();
    std::fs::write(tmp.path().join("keys").join("operator.key"), "not a key").unwrap();
    stale();
    assert!(api::start(&settings, fake(), Vec::new(), stop).is_err());
    assert!(!port_file.exists(), "a failed start left the old port file");
    // A start that works writes the port it listens on.
    std::fs::remove_file(tmp.path().join("keys").join("operator.key")).unwrap();
    stale();
    let addr = api::start(&settings, fake(), Vec::new(), stop).unwrap();
    assert_eq!(std::fs::read_to_string(&port_file).unwrap().trim(), addr.port().to_string());
    api::remove_port_file(&tmp.path().join("run"));
    assert!(!port_file.exists());
}

/// A supervisor that stops normally removes its port file.
#[cfg(unix)]
#[test]
fn a_stopped_supervisor_leaves_no_port_file() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("aired.json");
    std::fs::write(&file, r#"{"runtime_dir": "run", "keys_dir": "keys", "api": {"port": 0}}"#).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_aired-station"))
        .arg("--settings")
        .arg(&file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let port_file = tmp.path().join("run").join(api::PORT_FILE);
    let end = Instant::now() + Duration::from_secs(20);
    while !port_file.exists() {
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the API did not start");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: a plain signal to our own child.
    assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) }, 0);
    let end = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the supervisor did not stop");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{status:?}");
    assert!(!port_file.exists(), "the port file outlived the supervisor");
}

/// Until tracks A and D build them, the person-only routes fail closed: the assistant's key is
/// refused 403 `person_only` on every setup route, the switch and Allow / Don't allow; a
/// person on this computer falls through (404). (A person on another computer gets 403
/// `this_pc_only` on setup: a unit test in routes_setup.rs, as tests bind 127.0.0.1 only.)
#[test]
fn person_only_routes_fail_closed() {
    let extra: Vec<Box<dyn api::RouteSet>> = vec![Box::new(api::AccessRoutes), Box::new(api::SetupRoutes), Box::new(api::LibraryRoutes)];
    let api = serve_keys(ServeOptions::default(), Keys { operator: TOKEN.into(), assistant: Some(ASSISTANT.into()) }, extra);
    let ask = |method: &str, path: &str, key: &str| {
        send(&api, format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {key}\r\nContent-Length: 2\r\n\r\n{{}}").as_bytes())
    };
    for (method, path) in [
        ("POST", "/api/v1/setup/folders"),
        ("POST", "/api/v1/setup/apply"),
        ("GET", "/api/v1/setup/current"),
        ("PUT", "/api/v1/stations/wtst/access"),
        ("POST", "/api/v1/stations/wtst/waiting/w1"),
    ] {
        let a = ask(method, path, ASSISTANT);
        assert_eq!(a.status, 403, "{method} {path}: {a:?}");
        assert_eq!(a.json()["code"], "person_only", "{method} {path}");
        assert!(a.json()["error"].as_str().unwrap().starts_with("Only a person can do this"), "{a:?}");
        assert_eq!(ask(method, path, TOKEN).status, 404, "{method} {path}: the person falls through");
    }
    // What either key may read is not refused by the stub.
    assert_eq!(ask("GET", "/api/v1/stations/wtst/access", ASSISTANT).status, 404);
    assert_eq!(ask("GET", "/api/v1/stations/wtst/library", ASSISTANT).status, 404);
}

/// A port file that cannot be written is a start that failed, said plainly: without it no
/// program on this computer could find the API.
#[cfg(unix)]
#[test]
fn a_port_file_that_cannot_be_written_is_a_failed_start() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return; // root writes anywhere
    }
    let tmp = tempfile::tempdir().unwrap();
    let run = tmp.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let text = r#"{"runtime_dir": "run", "keys_dir": "keys", "api": {"port": 0}}"#;
    let settings = aired_station::settings::parse(text, tmp.path()).unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o555)).unwrap();
    let warning = api::port_file_warning(&run);
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let fake = Arc::new(Fake { dir: tmp.path().to_path_buf(), commands: Mutex::new(Vec::new()), status_age: Mutex::new(Duration::ZERO) });
    let e = api::start(&settings, fake, Vec::new(), stop).unwrap_err();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(e.contains("could not write") && e.contains("api-port") && e.contains("has not started"), "{e}");
    assert!(warning.is_some_and(|w| w.contains("cannot write")), "--check says nothing");
    assert!(api::port_file_warning(&run).is_none());
    assert!(!run.join(api::PORT_FILE).exists());
}
