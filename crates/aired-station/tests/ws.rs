//! Live status over WebSocket, over a real socket (127.0.0.1, a port the system chooses), in
//! front of a stand-in for the supervisor whose alarms are a real alarm set: the token rule,
//! the pace of the status, the at-once push of an alarm, slow and surplus clients; and the
//! status page as served (self-contained, no HTML sinks) with the API calls it makes.

use aired_station::alarms::{Alarm, Alarms, Bell, Severity};
use aired_station::api::{self, Backend, ServeOptions};
use aired_station::commands::{CommandError, Done, Request};
use aired_station::status::{EngineState, NowItem, OutputStatus, Status};
use serde_json::{Value, json};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const STATIONS: [&str; 5] = ["wtst", "wtwo", "wthr", "wfor", "wfiv"];

/// Five stations; `wtst` has a real alarm set; `wfiv` has no status yet.
struct Fake {
    dir: PathBuf,
    alarms: Mutex<Alarms>,
    commands: Mutex<Vec<(String, Request)>>,
}

impl Backend for Fake {
    fn station_ids(&self) -> Vec<String> {
        STATIONS.iter().map(|s| (*s).to_owned()).collect()
    }

    fn state_dir(&self, station: &str) -> Option<PathBuf> {
        STATIONS.contains(&station).then(|| self.dir.join(station).join("state"))
    }

    fn status(&self, station: &str) -> Option<Arc<Status>> {
        // `wfiv` has just started: no status yet.
        if station == "wfiv" {
            return None;
        }
        // `wfor` is connected but its status is stuck 6 s old (its maker has stopped).
        let now = OffsetDateTime::now_utc() - if station == "wfor" { Duration::from_secs(6) } else { Duration::ZERO };
        Some(Arc::new(Status {
            station: station.into(),
            time: now,
            playhead_block: Some(1),
            stopped: false,
            now: Some(NowItem {
                item_id: "i001".into(),
                log_date: now.date(),
                kind: "song".into(),
                title: Some("<img src=x onerror=alert(1)>".into()),
                artist: Some("Artist".into()),
                started: now - Duration::from_secs(30),
                ends: now + Duration::from_secs(150),
                progress_ms: 30_000,
            }),
            next: (1..=3)
                .map(|i| NowItem {
                    item_id: format!("i00{}", i + 1),
                    log_date: now.date(),
                    kind: if i == 2 { "spot".into() } else { "song".into() },
                    title: Some(format!("Next title {i}")),
                    artist: Some(format!("Next artist {i}")),
                    started: now + Duration::from_secs(150 + 180 * (i - 1)),
                    ends: now + Duration::from_secs(150 + 180 * i),
                    progress_ms: 0,
                })
                .collect(),
            next_hard: Some((now + Duration::from_secs(754), 754_000)),
            outputs: vec![OutputStatus {
                playing: true,
                name: "main".into(),
                device: "null".into(),
                running: true,
                source: Some("a"),
                peak_l: Some(-12.0),
                peak_r: Some(-14.5),
                offset_ms: 0.0,
                ppm: 0.0,
            }],
            engines: vec![
                EngineState { role: "a", running: true, pid: Some(100), restarts: 0 },
                EngineState { role: "b", running: false, pid: None, restarts: 2 },
            ],
            fallback_ready: true,
            alarms: Vec::new(),
            disk_free_bytes: None,
            assistant_on_air: false,
            waiting: Vec::new(),
        }))
    }

    fn alarms(&self, station: &str) -> Option<Vec<Alarm>> {
        Some(if station == "wtst" { self.alarms.lock().unwrap().active() } else { Vec::new() })
    }

    fn command(&self, station: &str, req: Request) -> Result<Done, CommandError> {
        let mut seen = self.commands.lock().unwrap();
        let duplicate = req.request_id.is_some() && seen.iter().any(|(_, r)| r.request_id == req.request_id);
        // The reason "hang" (only the browser walk-through gives it): carried out, but the
        // answer comes 14 s later, after the page has given up waiting.
        let hang = req.reason == "hang" && !duplicate;
        seen.push((station.to_owned(), req));
        drop(seen);
        if hang {
            std::thread::sleep(Duration::from_secs(14));
        }
        Ok(Done { from_block: 42, heard_at: OffsetDateTime::UNIX_EPOCH, detail: "done".into(), duplicate, unchanged: false, date: None })
    }

    fn log(&self, _station: &str, _date: time::Date) -> Result<Value, (u16, String)> {
        Err((404, "no log".into()))
    }

    fn bell(&self, station: &str) -> Option<Arc<Bell>> {
        (station == "wtst").then(|| self.alarms.lock().unwrap().bell())
    }
}

struct Api {
    addr: SocketAddr,
    fake: Arc<Fake>,
    _tmp: tempfile::TempDir,
}

fn serve() -> Api {
    let tmp = tempfile::tempdir().unwrap();
    for s in STATIONS {
        std::fs::create_dir_all(tmp.path().join(s).join("state")).unwrap();
    }
    let alarms = Alarms::open(&tmp.path().join("wtst/state"), Some("wtst"));
    let fake = Arc::new(Fake { dir: tmp.path().to_path_buf(), alarms: Mutex::new(alarms), commands: Mutex::new(Vec::new()) });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // Never set: the server lives until the test process ends.
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    api::serve(listener, TOKEN.to_owned(), fake.clone(), ServeOptions::default(), stop).unwrap();
    Api { addr, fake, _tmp: tmp }
}

/// The parts of a plain answer.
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

fn send(api: &Api, raw: &[u8]) -> Answer {
    let mut s = TcpStream::connect(api.addr).unwrap();
    s.write_all(raw).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut bytes = Vec::new();
    let _ = s.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    Answer { status, head: head.to_owned(), body: body.to_owned() }
}

/// A request as the page sends it: same-origin, with the token header.
fn page_request(api: &Api, method: &str, path: &str, body: Option<&str>) -> Answer {
    let host = format!("127.0.0.1:{}", api.addr.port());
    let body_head = body.map(|b| format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len())).unwrap_or_default();
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nAuthorization: Bearer {TOKEN}\r\nAccept: application/json\r\n{body_head}\r\n{}",
        body.unwrap_or("")
    );
    send(api, raw.as_bytes())
}

/// The upgrade request a browser sends, with `extra` header lines.
fn upgrade_raw(api: &Api, path: &str, extra: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n{extra}\r\n",
        api.addr.port()
    )
}

/// Sends an upgrade request and reads the answer's head (and, when it is not 101, its body):
/// (status, head, the stream, still open after a 101).
fn upgrade(api: &Api, path: &str, extra: &str) -> (u16, String, TcpStream) {
    let mut s = TcpStream::connect(api.addr).unwrap();
    s.write_all(upgrade_raw(api, path, extra).as_bytes()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match s.read(&mut b) {
            Ok(1) => head.push(b[0]),
            _ => break,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let status = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    (status, head, s)
}

fn events_path(station: &str) -> String {
    format!("/api/v1/stations/{station}/events?token={TOKEN}")
}

/// A WebSocket client as a browser on the status page opens it.
fn connect(api: &Api, station: &str) -> WebSocket<TcpStream> {
    let host = format!("127.0.0.1:{}", api.addr.port());
    let mut req = format!("ws://{host}{}", events_path(station)).into_client_request().unwrap();
    req.headers_mut().insert("Origin", format!("http://{host}").parse().unwrap());
    let stream = TcpStream::connect(api.addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let (ws, answer) = tungstenite::client::client(req, stream).unwrap();
    assert_eq!(answer.status(), 101);
    ws
}

/// The next status message (pings are answered by reading on).
fn next_status(ws: &mut WebSocket<TcpStream>) -> Value {
    loop {
        match ws.read().unwrap() {
            Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
            Message::Close(c) => panic!("closed: {c:?}"),
            _ => {}
        }
    }
}

fn still_answers(api: &Api) {
    let a = page_request(api, "GET", "/api/v1/stations", None);
    assert_eq!(a.status, 200, "{a:?}");
}

/// The live status needs the token, in the `token` query parameter (browsers cannot set a
/// header there) or the header; only this route takes it in the query. A page of another site
/// (another `Origin`) and another `Host` are refused.
#[test]
fn ws_needs_token() {
    let api = serve();
    let path = "/api/v1/stations/wtst/events";
    assert_eq!(upgrade(&api, path, "").0, 401);
    assert_eq!(upgrade(&api, &format!("{path}?token={}", &TOKEN[1..]), "").0, 401);
    assert_eq!(upgrade(&api, &format!("{path}?token={TOKEN}x"), "").0, 401);
    assert_eq!(upgrade(&api, &format!("{path}?token=&token={TOKEN}"), "").0, 401);
    // Only this route takes the token in the query.
    let a = send(&api, format!("GET /api/v1/stations/wtst/status?token={TOKEN} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes());
    assert_eq!(a.status, 401, "{a:?}");
    assert!(!a.body.contains(TOKEN));
    let full = events_path("wtst");
    let port = api.addr.port();
    assert_eq!(upgrade(&api, &full, "Origin: http://evil.example\r\n").0, 403);
    assert_eq!(upgrade(&api, &full, &format!("Origin: http://localhost:{port}\r\n")).0, 403, "Origin not the Host");
    assert_eq!(upgrade(&api, &full, &format!("Origin: https://127.0.0.1:{port}\r\n")).0, 403);
    assert_eq!(upgrade(&api, &full, "Origin: null\r\n").0, 403);
    let evil = format!("GET {full} HTTP/1.1\r\nHost: evil.example\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
    assert_eq!(send(&api, evil.as_bytes()).status, 421);
    assert_eq!(upgrade(&api, "/api/v1/stations/nope/events", &format!("Authorization: Bearer {TOKEN}\r\n")).0, 404);
    // A plain GET with the token is told to open a WebSocket.
    let a = send(&api, format!("GET {full} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes());
    assert_eq!(a.status, 426, "{a:?}");
    assert!(!a.body.contains(TOKEN) && !a.head.contains(TOKEN));
    // With the token: in the query and the same origin, or in the header.
    let (status, head, _s) = upgrade(&api, &full, &format!("Origin: http://127.0.0.1:{port}\r\n"));
    assert_eq!(status, 101, "{head}");
    assert!(head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
    assert!(!head.contains(TOKEN));
    assert_eq!(upgrade(&api, path, &format!("Authorization: Bearer {TOKEN}\r\n")).0, 101);
    still_answers(&api);
}

/// Four status messages a second (and one at once on joining), each the station's status with
/// its age and the alarms.
#[test]
fn ws_pushes_status_4_times_a_second() {
    let api = serve();
    let mut ws = connect(&api, "wtst");
    let first = next_status(&mut ws);
    let began = Instant::now();
    assert_eq!(first["station"], "wtst");
    assert_eq!(first["now"]["title"], "<img src=x onerror=alert(1)>");
    assert!(first["age_ms"].as_i64().is_some_and(|a| (0..3000).contains(&a)), "{first}");
    assert!(first["alarms"].is_array());
    let mut n = 0;
    while began.elapsed() < Duration::from_secs(3) {
        let s = next_status(&mut ws);
        assert_eq!(s["station"], "wtst");
        n += 1;
    }
    assert!((10..=14).contains(&n), "{n} messages in 3 s");
}

/// A raised or cleared alarm is sent at once, not at the next quarter second: six changes at
/// odd moments, each seen within 80 ms.
#[test]
fn ws_pushes_at_once_on_alarm() {
    let api = serve();
    let mut ws = connect(&api, "wtst");
    next_status(&mut ws);
    for i in 0..6u64 {
        std::thread::sleep(Duration::from_millis(90 + 47 * i));
        let raise = i % 2 == 0;
        let at = Instant::now();
        {
            let mut a = api.fake.alarms.lock().unwrap();
            if raise {
                a.raise("engine-down:a", Severity::Critical, "Engine A has stopped");
            } else {
                a.clear("engine-down:a");
            }
        }
        loop {
            let s = next_status(&mut ws);
            let shown = s["alarms"].as_array().unwrap().iter().any(|a| a["key"] == "engine-down:a");
            if shown == raise {
                break;
            }
        }
        let took = at.elapsed();
        assert!(took < Duration::from_millis(80), "change {i} seen after {took:?}");
    }
}

/// A client that does not read (it answers no ping, and its socket fills) is dropped after
/// 5 s; a client that reads stays.
#[test]
fn slow_client_is_dropped() {
    let api = serve();
    let (status, _, mut idle) = upgrade(&api, &events_path("wtst"), "");
    assert_eq!(status, 101);
    let mut reader = connect(&api, "wtst");
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(7) {
        next_status(&mut reader);
    }
    // Everything sent to it, then the end: the server closed it.
    idle.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut buf = [0u8; 65536];
    let draining = Instant::now();
    let closed = loop {
        match idle.read(&mut buf) {
            Ok(0) => break true,
            // Still being sent to.
            Ok(_) if draining.elapsed() > Duration::from_secs(5) => break false,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) => break true,
            Err(e) => {
                eprintln!("still open: {e}");
                break false;
            }
        }
    };
    assert!(closed, "a client that does not read is still served after 7 s");
    // The one that reads is still served.
    assert_eq!(next_status(&mut reader)["station"], "wtst");
}

/// A slow link is not a client that does not read: one that answers every ping 2.5 s late
/// (so its pong always answers an older ping than the newest) is kept.
#[test]
fn slow_link_is_kept() {
    let api = serve();
    let (status, _, stream) = upgrade(&api, &events_path("wtst"), "");
    assert_eq!(status, 101);
    let mut reader = stream.try_clone().unwrap();
    let mut writer = stream;
    let pings: Arc<Mutex<Vec<(Vec<u8>, Instant)>>> = Arc::default();
    let texts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (seen, count) = (pings.clone(), texts.clone());
    // Reads every frame the server sends (they are not masked): notes pings and status texts.
    std::thread::spawn(move || {
        let mut head = [0u8; 2];
        while reader.read_exact(&mut head).is_ok() {
            let mut len = u64::from(head[1] & 0x7f);
            if len == 126 {
                let mut b = [0u8; 2];
                reader.read_exact(&mut b).unwrap();
                len = u64::from(u16::from_be_bytes(b));
            } else if len == 127 {
                let mut b = [0u8; 8];
                reader.read_exact(&mut b).unwrap();
                len = u64::from_be_bytes(b);
            }
            let mut payload = vec![0u8; len as usize];
            if reader.read_exact(&mut payload).is_err() {
                return;
            }
            match head[0] & 0x0f {
                0x9 => seen.lock().unwrap().push((payload, Instant::now())),
                0x1 => {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                _ => {}
            }
        }
    });
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(10) {
        let due: Vec<Vec<u8>> = {
            let mut p = pings.lock().unwrap();
            let (late, keep): (Vec<_>, Vec<_>) = p.drain(..).partition(|(_, at)| at.elapsed() >= Duration::from_millis(2500));
            *p = keep;
            late.into_iter().map(|(payload, _)| payload).collect()
        };
        for payload in due {
            // A masked pong (mask 0: the payload as it is).
            let mut frame = vec![0x8a, 0x80 | payload.len() as u8, 0, 0, 0, 0];
            frame.extend_from_slice(&payload);
            writer.write_all(&frame).unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let before = texts.load(std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1000));
    let after = texts.load(std::sync::atomic::Ordering::SeqCst);
    assert!(after > before, "a client answering pings 2.5 s late was dropped ({before} status messages, none after 10 s)");
}

/// At most 8 live status clients per station (the 9th is answered 503 before the upgrade) and
/// 32 in all; they hold none of the 16 places of the HTTP service; a place comes back when a
/// client leaves.
#[test]
fn ninth_client_is_refused() {
    let api = serve();
    let mut held: Vec<WebSocket<TcpStream>> = (0..8).map(|_| connect(&api, "wtst")).collect();
    let (status, head, mut s) = upgrade(&api, &events_path("wtst"), "");
    assert_eq!(status, 503, "{head}");
    let mut body = String::new();
    let _ = s.read_to_string(&mut body);
    let why: Value = serde_json::from_str(&body).unwrap();
    assert!(why["error"].as_str().unwrap().contains('8'), "{why}");
    still_answers(&api);
    // Other stations still take theirs, up to 32 in all.
    for station in &STATIONS[1..4] {
        held.extend((0..8).map(|_| connect(&api, station)));
    }
    let (status, _, _) = upgrade(&api, &events_path("wfiv"), "");
    assert_eq!(status, 503);
    still_answers(&api);
    // One leaves: its place comes back.
    let mut gone = held.remove(0);
    gone.close(None).unwrap();
    let _ = gone.flush();
    drop(gone);
    let began = Instant::now();
    loop {
        let (status, _, _s) = upgrade(&api, &events_path("wtst"), "");
        if status == 101 {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(2), "no place back after a client left");
        std::thread::sleep(Duration::from_millis(50));
    }
    for ws in &mut held {
        assert_eq!(next_status(ws)["alarms"], json!([]));
    }
}

/// What a client sends: a ping is answered, a close honoured, a message over 4 KB drops it.
#[test]
fn client_messages_are_bounded() {
    let api = serve();
    let mut ws = connect(&api, "wtst");
    ws.send(Message::Ping(tungstenite::Bytes::from_static(b"hello"))).unwrap();
    let began = Instant::now();
    loop {
        if let Message::Pong(p) = ws.read().unwrap() {
            if p.as_ref() == b"hello" {
                break;
            }
        }
        assert!(began.elapsed() < Duration::from_secs(2));
    }
    ws.send(Message::text("small and ignored")).unwrap();
    next_status(&mut ws);
    ws.send(Message::text("x".repeat(5000))).unwrap();
    let began = Instant::now();
    let dropped = loop {
        match ws.read() {
            Ok(_) if began.elapsed() < Duration::from_secs(3) => {}
            Ok(_) => break false,
            Err(_) => break true,
        }
    };
    assert!(dropped, "a client that sent 5000 bytes is still served");
    let mut ws = connect(&api, "wtst");
    ws.close(None).unwrap();
    let began = Instant::now();
    loop {
        match ws.read() {
            Err(tungstenite::Error::ConnectionClosed) => break,
            Err(e) => panic!("{e}"),
            Ok(_) => assert!(began.elapsed() < Duration::from_secs(2), "the close is not answered"),
        }
    }
}

/// The calls the page makes, as it makes them: the stations, a status, a day of what aired,
/// a command with a request id (twice: the second is a duplicate), then the live status.
#[test]
fn page_api_calls_work() {
    let api = serve();
    let a = page_request(&api, "GET", "/api/v1/stations", None);
    assert_eq!(a.json()["stations"][0], "wtst");
    let a = page_request(&api, "GET", "/api/v1/stations/wtst/status", None);
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["outputs"][0]["source"], "a");
    let date = OffsetDateTime::now_utc().date();
    let day = format!("{:04}-{:02}-{:02}", date.year(), u8::from(date.month()), date.day());
    let aired = api.fake.dir.join("wtst/state/aired");
    std::fs::create_dir_all(&aired).unwrap();
    std::fs::write(aired.join(format!("{day}.jsonl")), "{\"item_id\":\"i001\",\"title\":\"One\",\"ended\":\"complete\",\"aired\":true}\n").unwrap();
    let a = page_request(&api, "GET", &format!("/api/v1/stations/wtst/aired?date={day}"), None);
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["rows"][0]["title"], "One");
    let body = r#"{"command":"skip","reason":"wrong song","who":"Sam","source":"page","request_id":"r0123456789abcdef"}"#;
    let a = page_request(&api, "POST", "/api/v1/stations/wtst/commands", Some(body));
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.json()["duplicate"], false);
    let a = page_request(&api, "POST", "/api/v1/stations/wtst/commands", Some(body));
    assert_eq!(a.json()["duplicate"], true);
    {
        let seen = api.fake.commands.lock().unwrap();
        assert_eq!(seen[0].1.source, "page");
        assert_eq!(seen[0].1.who, "Sam");
    }
    // A source the API does not know is taken as "api" (page, api, cli and mcp are known).
    let body = r#"{"command":"stop","reason":"x","source":"elsewhere"}"#;
    assert_eq!(page_request(&api, "POST", "/api/v1/stations/wtst/commands", Some(body)).status, 200);
    assert_eq!(api.fake.commands.lock().unwrap().last().unwrap().1.source, "api");
    // Skip, as the page sends it: with the item that was on air when the button was pressed.
    let body = r#"{"command":"skip","reason":"wrong song","source":"page","request_id":"r1123456789abcdef","item_id":"i001","log_date":"2026-06-01"}"#;
    let a = page_request(&api, "POST", "/api/v1/stations/wtst/commands", Some(body));
    assert_eq!(a.status, 200, "{a:?}");
    assert!(matches!(api.fake.commands.lock().unwrap().last().unwrap().1.command, aired_station::commands::Command::SkipItem { .. }));
    // The status says whether the main output is playing: the page's headline goes by it.
    let a = page_request(&api, "GET", "/api/v1/stations/wtst/status", None);
    assert_eq!(a.json()["outputs"][0]["playing"], true);
    let mut ws = connect(&api, "wtst");
    assert_eq!(next_status(&mut ws)["outputs"][0]["peak_l"], -12.0);
    // A station with no status yet says so.
    let mut ws = connect(&api, "wfiv");
    let first = next_status(&mut ws);
    assert_eq!((first["station"].as_str(), first["time"].is_null(), first["age_ms"].is_null()), (Some("wfiv"), true, true), "{first}");
}

/// The page: one file that loads nothing from anywhere (no `http://`, `https://` or `//` at
/// all), served without the token with headers that forbid outside resources, framing and
/// sniffing; it holds no token and keeps the one it is given for the browser session only.
#[test]
fn page_is_self_contained() {
    let api = serve();
    let a = send(&api, b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(a.header("Content-Type").as_deref(), Some("text/html; charset=utf-8"));
    assert_eq!(
        a.header("Content-Security-Policy").as_deref(),
        Some("default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")
    );
    assert_eq!(a.header("X-Content-Type-Options").as_deref(), Some("nosniff"));
    assert_eq!(a.header("Referrer-Policy").as_deref(), Some("no-referrer"));
    assert_eq!(a.header("Cache-Control").as_deref(), Some("no-store"));
    let page = &a.body;
    assert_eq!(page, api::PAGE);
    // Like every route, the page answers only this PC's names.
    let a = send(&api, b"GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert_eq!(a.status, 421, "{a:?}");
    assert!(!a.body.contains("<html"));
    for bad in ["http://", "https://", "//", "<link", "@import", "url(", " src=", "<iframe", "<object", "<embed", "localStorage"] {
        assert!(!page.contains(bad), "the page contains {bad:?}");
    }
    assert!(!page.contains(TOKEN));
    assert!(page.contains("sessionStorage"));
    assert!(page.contains("api-token"), "the page says where the token is");
    // Plain words only (as whole words, anywhere in the file).
    let lower = page.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphabetic()).collect();
    for word in ["segment", "segments", "ring", "block", "blocks", "playhead", "lease"] {
        assert!(!words.contains(&word), "the page says {word:?}");
    }
    for label in [
        "Skip", "Stop", "Back to log", "Reload today", "ON AIR", "Not connected to Aired", "Fallback audio", "Forget token",
        // The headline never calls the log's item "on air" when something else is heard.
        "NOT PLAYING", "FALLBACK", "SILENCE", "STOPPED", "The log is at: ", "Nothing is on air to skip", "The token has changed",
    ] {
        assert!(page.contains(label), "the page lacks {label:?}");
    }
}

/// Text from the API (titles come from audio files and logs) never becomes HTML: the page has
/// no HTML sinks and no eval.
#[test]
fn page_has_no_html_sinks() {
    for sink in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "eval(", "Function(", "setTimeout(\"", "setTimeout('"] {
        assert!(!api::PAGE.contains(sink), "the page uses {sink}");
    }
}

/// The page's script is valid JavaScript, when `node` is installed on this machine (it is not
/// installed for this).
#[test]
fn page_script_parses() {
    let has_node = std::process::Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success());
    if !has_node {
        eprintln!("page_script_parses: SKIPPED, node is not installed here; the script is checked by the other page tests only");
        return;
    }
    let page = api::PAGE;
    let start = page.find("<script>").expect("an inline script") + "<script>".len();
    let end = page[start..].find("</script>").unwrap() + start;
    assert_eq!(page.matches("<script").count(), 1, "one inline script");
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("page.js");
    std::fs::write(&file, &page[start..end]).unwrap();
    let out = std::process::Command::new("node").arg("--check").arg(&file).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// Not a check: serves the stand-in stations on 127.0.0.1 for a browser to open by hand (the
/// token is this file's `TOKEN`), with an alarm raised and a day of what aired, for
/// `AIRED_SERVE_SECONDS` seconds (60 when not set). Run with `--ignored --nocapture`.
#[test]
#[ignore = "serves the status page for a browser; run by hand"]
fn serve_for_a_browser() {
    let api = serve();
    api.fake.alarms.lock().unwrap().raise("engine-down:b", Severity::Critical, "Engine B has stopped; <b>Engine A</b> plays on");
    let date = OffsetDateTime::now_utc().date();
    let day = format!("{:04}-{:02}-{:02}", date.year(), u8::from(date.month()), date.day());
    let aired = api.fake.dir.join("wtst/state/aired");
    std::fs::create_dir_all(&aired).unwrap();
    let mut rows = String::new();
    for i in 0..24 {
        let (ended, ok) = match i % 6 { 4 => ("skipped", true), 5 => ("dropped", false), _ => ("complete", true) };
        rows.push_str(&json!({"item_id": format!("h{i:02}"), "title": format!("Song {i} <script>x</script>"), "artist": "Someone",
            "start": format!("{day}T{:02}:{:02}:00+01:00", 6 + i / 12, (i * 5) % 60), "played_as": "scheduled", "ended": ended, "aired": ok}).to_string());
        rows.push('\n');
    }
    std::fs::write(aired.join(format!("{day}.jsonl")), rows).unwrap();
    let secs = std::env::var("AIRED_SERVE_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    println!("status page: http://127.0.0.1:{}/  token: {TOKEN}  for {secs} s", api.addr.port());
    std::thread::sleep(Duration::from_secs(secs));
}
