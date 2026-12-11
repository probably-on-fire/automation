//! The safety rules the tables of examples do not reach: the pretend troubles and the mock's
//! state only from the mock's own page (a refused switch changes nothing), the request head
//! that never ends, and the live status's own limits (a frame too long, a ping not answered).

mod common;

use common::{T, TOKEN};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
use tungstenite::Message;

#[test]
fn pretend_troubles_only_from_the_mocks_own_page() {
    let t = T::at_example();
    let p = t.port();
    let state = || t.request("GET", "/mock/state", &[], None).json();
    let before = state();
    for (what, headers) in [
        ("another site", vec![("Origin", "http://evil.example".to_owned())]),
        ("a sandboxed page", vec![("Origin", "null".to_owned())]),
        ("https", vec![("Origin", format!("https://127.0.0.1:{p}"))]),
        ("another name of this PC", vec![("Origin", format!("http://localhost:{p}"))]),
    ] {
        let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let a = t.request("POST", "/mock/scenario/silent", &h, Some(b""));
        assert_eq!(a.status, 403, "{what}");
        assert_eq!(a.json()["error"], "The pretend troubles can be switched only from this mock's own page.");
        let s = t.request("GET", "/mock/state", &h, None);
        assert_eq!(s.status, 403, "{what}: the state");
    }
    // With no Host, an Origin cannot be this mock's.
    let raw = "POST /mock/scenario/silent HTTP/1.1\r\nOrigin: http://127.0.0.1\r\nContent-Length: 0\r\n\r\n";
    assert_eq!(t.send(raw.as_bytes()).status, 403);
    assert_eq!(state(), before, "nothing changed");
    t.advance_ms(30_000);
    assert_eq!(t.api("GET", "/api/v1/stations/wxyz-fm/alarms", None).json()["alarms"], serde_json::json!([]));
    // A program (no Origin) may.
    assert_eq!(t.request("POST", "/mock/scenario/silent", &[], Some(b"")).status, 200);
}

/// A request head that never ends is answered 408 after 2 seconds.
#[test]
fn a_head_that_never_ends() {
    let t = T::at_example();
    let mut s = TcpStream::connect(t.mock.addr()).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    s.write_all(b"GET /api/v1/stations HTTP/1.1\r\nHost: 127.0.0.1\r\n").expect("write");
    let began = Instant::now();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    assert!(out.starts_with("HTTP/1.1 408 "), "{out}");
    assert!(began.elapsed() >= Duration::from_millis(1_900) && began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
}

/// A frame over 4 KB ends the live status connection.
#[test]
fn a_frame_too_long_ends_the_live_status() {
    let t = T::at_example();
    let mut ws = t.connect("wxyz-fm");
    common::next_status(&mut ws);
    ws.send(Message::text("x".repeat(5_000))).expect("sent");
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match ws.read() {
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(_) => assert!(Instant::now() < until, "still open"),
        }
    }
}

/// A client that never answers the pings is dropped after 5 seconds.
#[test]
fn a_ping_not_answered_ends_the_live_status() {
    let t = T::at_example();
    let mut s = TcpStream::connect(t.mock.addr()).expect("connect");
    let p = t.port();
    let head = format!(
        "GET /api/v1/stations/wxyz-fm/events?token={TOKEN} HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nOrigin: http://127.0.0.1:{p}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    s.write_all(head.as_bytes()).expect("write");
    s.set_read_timeout(Some(Duration::from_secs(15))).expect("timeout");
    // Read everything (statuses, pings) and answer nothing: the server ends the connection.
    let began = Instant::now();
    let mut buf = [0u8; 4096];
    let mut got = 0usize;
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
        assert!(began.elapsed() < Duration::from_secs(14), "never ended");
    }
    assert!(got > 0);
    let took = began.elapsed();
    assert!(took >= Duration::from_secs(5) && took < Duration::from_secs(9), "{took:?}");
}
