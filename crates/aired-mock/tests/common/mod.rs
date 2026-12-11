//! Shared by the mock's tests: a mock started at the moment of the example files (its clock
//! frozen there, moved on by hand), a raw HTTP client, a WebSocket client, the example files
//! read from the folder (not the copies built into the mock), and the JSON comparisons.
#![allow(dead_code)]

use aired_mock::clock::Clock;
use aired_mock::{Mock, Options};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use time::macros::datetime;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

pub const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A running mock and its clock.
pub struct T {
    pub mock: Mock,
    pub clock: Arc<Clock>,
}

impl T {
    /// A mock whose clock reads the moment of the examples (2026-12-11T20:14:07.25Z) and stands
    /// still until moved.
    pub fn at_example() -> T {
        T::with_app(None)
    }

    pub fn with_app(app_dir: Option<PathBuf>) -> T {
        let clock = Arc::new(Clock::starting_at(datetime!(2026-12-11 20:14:07.25 UTC), true));
        let mock = Mock::start(Options { port: 0, token: Some(TOKEN.into()), app_dir, clock: Some(clock.clone()) }).expect("the mock starts");
        assert!(mock.addr().ip().is_loopback());
        T { mock, clock }
    }

    pub fn port(&self) -> u16 {
        self.mock.addr().port()
    }

    /// Moves the clock on by `ms`.
    pub fn advance_ms(&self, ms: u64) {
        self.clock.advance(Duration::from_millis(ms));
    }

    /// Sends `raw` as it is; the answer.
    pub fn send(&self, raw: &[u8]) -> Answer {
        let mut s = TcpStream::connect(self.mock.addr()).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(15))).expect("timeout");
        s.write_all(raw).expect("write");
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        Answer::parse(&out)
    }

    /// One request with the key, a JSON body if given.
    pub fn api(&self, method: &str, path: &str, body: Option<&Value>) -> Answer {
        self.request(method, path, &[("Authorization", &format!("Bearer {TOKEN}"))], body.map(|b| b.to_string().into_bytes()).as_deref())
    }

    pub fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Answer {
        let mut raw = format!("{method} {path} HTTP/1.1\r\n");
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Host")) {
            raw.push_str(&format!("Host: 127.0.0.1:{}\r\n", self.port()));
        }
        for (k, v) in headers {
            raw.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(b) = body {
            raw.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
        raw.push_str("\r\n");
        let mut bytes = raw.into_bytes();
        bytes.extend_from_slice(body.unwrap_or_default());
        self.send(&bytes)
    }

    /// The request of an example file, sent as it is written (`<token>` replaced by the key).
    pub fn send_example(&self, name: &str) -> Answer {
        let ex = example(name);
        let req = &ex["request"];
        let mut headers: Vec<(String, String)> = Vec::new();
        for (k, v) in req["headers"].as_object().into_iter().flatten() {
            let mut v = v.as_str().unwrap_or("").replace("<token>", TOKEN);
            // The examples' own address is this mock's (another host stays another host).
            if ["127.0.0.1:8787", "localhost:8787"].iter().any(|h| v.contains(h)) {
                v = v.replace(":8787", &format!(":{}", self.port()));
            }
            headers.push((k.clone(), v));
        }
        let path = req["path"].as_str().unwrap_or("/").replace("<token>", TOKEN);
        let body = req.get("body").map(|b| spaced(b).into_bytes());
        let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        self.request(req["method"].as_str().unwrap_or("GET"), &path, &h, body.as_deref())
    }

    /// A WebSocket client as a browser on a page of this mock opens it.
    pub fn connect(&self, station: &str) -> WebSocket<TcpStream> {
        let host = format!("127.0.0.1:{}", self.port());
        let mut req = format!("ws://{host}/api/v1/stations/{station}/events?token={TOKEN}").into_client_request().expect("request");
        req.headers_mut().insert("Origin", format!("http://{host}").parse().expect("origin"));
        let stream = TcpStream::connect(self.mock.addr()).expect("connect");
        stream.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
        let (ws, answer) = tungstenite::client::client(req, stream).expect("upgrade");
        assert_eq!(answer.status(), 101);
        ws
    }
}

/// The next status message (pings are answered by reading on).
pub fn next_status(ws: &mut WebSocket<TcpStream>) -> Value {
    loop {
        match ws.read().expect("a message") {
            Message::Text(t) => return serde_json::from_str(t.as_str()).expect("json"),
            Message::Close(c) => panic!("closed: {c:?}"),
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}

impl Answer {
    fn parse(raw: &[u8]) -> Answer {
        let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |i| i + 4);
        let head = String::from_utf8_lossy(&raw[..end]).into_owned();
        let status = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        Answer { status, head, body: raw[end..].to_vec() }
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {:?}", String::from_utf8_lossy(&self.body)))
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
        })
    }
}

/// The example file `name`, read from `aired/api-examples/`.
pub fn example(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../api-examples").join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("example JSON")
}

/// The answer body of example `name`.
pub fn example_body(name: &str) -> Value {
    example(name)["response"]["body"].clone()
}

/// `actual` is `expected`, key by key, except the keys named in `moving` (anywhere), which
/// must be present with a value of the same type.
pub fn same_json(actual: &Value, expected: &Value, moving: &[&str]) {
    compare(actual, expected, moving, "$");
}

fn compare(a: &Value, e: &Value, moving: &[&str], at: &str) {
    match (a, e) {
        (Value::Object(a), Value::Object(e)) => {
            let mut ak: Vec<&String> = a.keys().collect();
            let mut ek: Vec<&String> = e.keys().collect();
            ak.sort();
            ek.sort();
            assert_eq!(ak, ek, "the keys at {at}");
            for (k, ev) in e {
                let here = format!("{at}.{k}");
                if moving.contains(&k.as_str()) {
                    assert_eq!(kind(&a[k]), kind(ev), "the type at {here}");
                } else {
                    compare(&a[k], ev, moving, &here);
                }
            }
        }
        (Value::Array(a), Value::Array(e)) => {
            assert_eq!(a.len(), e.len(), "the length at {at}: {a:?}");
            for (i, (x, y)) in a.iter().zip(e).enumerate() {
                compare(x, y, moving, &format!("{at}[{i}]"));
            }
        }
        _ => assert_eq!(a, e, "the value at {at}"),
    }
}

/// The JSON type of `v`, a number being one type.
pub fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `actual` has the shape of one of `examples`: exactly its keys, each value of the same type
/// (null standing for any type where either side is null), recursively for objects; an array
/// element has the shape of one of the example array's elements.
pub fn has_shape_of(actual: &Value, examples: &[&Value], at: &str) {
    let fits = examples.iter().any(|e| shape_fits(actual, e));
    assert!(fits, "{at}: {actual} has the shape of none of {examples:?}");
}

fn shape_fits(a: &Value, e: &Value) -> bool {
    match (a, e) {
        (Value::Null, _) | (_, Value::Null) => true,
        (Value::Object(a), Value::Object(e)) => {
            let mut ak: Vec<&String> = a.keys().collect();
            let mut ek: Vec<&String> = e.keys().collect();
            ak.sort();
            ek.sort();
            ak == ek && e.iter().all(|(k, ev)| shape_fits(&a[k], ev))
        }
        (Value::Array(a), Value::Array(e)) => e.is_empty() || a.iter().all(|x| e.iter().any(|y| shape_fits(x, y))),
        _ => kind(a) == kind(e),
    }
}

/// `v` as the example files' requests are written: a space after each `:` and `,` (the
/// column in a refusal of the body counts them).
pub fn spaced(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let parts: Vec<String> = m.iter().map(|(k, v)| format!("{}: {}", Value::String(k.clone()), spaced(v))).collect();
            format!("{{{}}}", parts.join(", "))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(spaced).collect::<Vec<_>>().join(", ")),
        other => other.to_string(),
    }
}
