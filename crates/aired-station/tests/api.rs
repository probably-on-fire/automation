//! The control API over a real socket (127.0.0.1, a port the system chooses), in front of a
//! stand-in for the supervisor: malformed, oversized and hostile requests get a 4xx answer,
//! nothing is written for them but their audit line, and the server goes on answering.

use aired_station::api::{self, Backend, ServeOptions};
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
            time: OffsetDateTime::now_utc(),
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
        }))
    }

    fn alarms(&self, _station: &str) -> Option<Vec<Alarm>> {
        Some(Vec::new())
    }

    fn command(&self, station: &str, req: Request) -> Result<Done, CommandError> {
        self.commands.lock().unwrap().push((station.to_owned(), req));
        Ok(Done { from_block: 42, heard_at: OffsetDateTime::UNIX_EPOCH, detail: "done".into() })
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
    let tmp = tempfile::tempdir().unwrap();
    for s in ["wtst", "boom"] {
        std::fs::create_dir_all(tmp.path().join(s).join("state")).unwrap();
    }
    let fake = Arc::new(Fake { dir: tmp.path().to_path_buf(), commands: Mutex::new(Vec::new()) });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // Never set: the server lives until the test process ends.
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let options = ServeOptions { read_timeout, ..ServeOptions::default() };
    api::serve(listener, TOKEN.to_owned(), fake.clone(), options, stop).unwrap();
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
    send(api, format!("GET {path} HTTP/1.1\r\nHost: x\r\n{auth}\r\n").as_bytes())
}

fn post(api: &Api, path: &str, body: &str) -> Answer {
    let head = format!("POST {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len());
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
    let a = send(&api, format!("GET /api/v1/stations HTTP/1.1\r\nAuthorization: bearer {TOKEN}\r\n\r\n").as_bytes());
    assert_eq!(a.status, 401, "the scheme is case-sensitive here: {a:?}");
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
    for q in ["date=2026-6-1", "date=2026-02-30", "date=", "", "date=2026-06-01&date=2026-06-02", "date=2026-06-01%00"] {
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

/// A client that stops part-way through its request is answered 408 after the read timeout,
/// and 16 such clients at once leave the 17th a 503, never a wait.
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
    let a = get(&api, "/api/v1/stations", Some(TOKEN));
    assert_eq!(a.status, 503, "{a:?}");
    assert_plain(&a);
    for s in &mut stalled {
        assert_eq!(read_answer(s).status, 408);
    }
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    still_answers(&api);
    // A slow body is cut off the same way.
    let mut s = TcpStream::connect(api.addr).unwrap();
    s.write_all(format!("POST /api/v1/stations/wtst/commands HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 100\r\n\r\n{{").as_bytes()).unwrap();
    assert_eq!(read_answer(&mut s).status, 408);
    assert!(api.fake.commands.lock().unwrap().is_empty());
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
