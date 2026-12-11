//! Starting and stopping: the mock listens on 127.0.0.1 only; stopped, it ends every
//! connection and every thread; the program says where it is and its key, and answers.

mod common;

use common::{T, TOKEN};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn stopping_ends_every_connection_and_thread() {
    let t = T::at_example();
    let addr = t.mock.addr();
    assert_eq!(addr.ip().to_string(), "127.0.0.1");
    let mut ws = t.connect("wxyz-fm");
    common::next_status(&mut ws);
    // A connection that sends nothing, and one held back by a slow answer.
    let idle = TcpStream::connect(addr).expect("connect");
    assert_eq!(t.request("POST", "/mock/scenario/slow", &[], Some(b"")).status, 200);
    t.advance_ms(1_000);
    let slow = std::thread::spawn(move || {
        let mut s = TcpStream::connect(addr).expect("connect");
        s.write_all(format!("GET /api/v1/stations HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n").as_bytes()).expect("write");
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(t.mock.live_threads() >= 3, "{}", t.mock.live_threads());
    let began = Instant::now();
    let T { mock, .. } = t;
    assert!(mock.stop(), "every thread ended");
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    // Nothing answers any more.
    let gone = TcpStream::connect_timeout(&addr, Duration::from_secs(1));
    if let Ok(mut s) = gone {
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = s.write_all(b"GET / HTTP/1.1\r\n\r\n");
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        assert!(out.is_empty());
    }
    slow.join().expect("the slow client ends");
    drop(idle);
}

#[test]
fn the_program_says_where_it_is_and_answers() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_aired-mock"))
        .args(["--port", "0", "--token", TOKEN])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the program starts");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let first = lines.next().and_then(Result::ok).unwrap_or_default();
    let second = lines.next().and_then(Result::ok).unwrap_or_default();
    let url = first.split_whitespace().find(|w| w.starts_with("http://127.0.0.1:")).expect("the address").to_owned();
    assert!(second.starts_with(&format!("Key for the app: {TOKEN}")), "{second}");
    assert!(second.contains("/app/#key="), "{second}");
    let hostport = url.trim_start_matches("http://").trim_end_matches('/');
    let mut s = TcpStream::connect(hostport).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    s.write_all(format!("GET /api/v1/stations HTTP/1.1\r\nHost: {hostport}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n").as_bytes()).expect("write");
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    assert!(out.starts_with("HTTP/1.1 200 "), "{out}");
    assert!(out.ends_with(r#"{"stations":["wxyz-fm","kabc-am"]}"#), "{out}");
    child.kill().expect("stopped");
    child.wait().expect("ended");
}

#[test]
fn a_bad_key_or_a_port_in_use_is_said_plainly() {
    let out = Command::new(env!("CARGO_BIN_EXE_aired-mock")).args(["--port", "0", "--token", "nope"]).output().expect("runs");
    assert!(!out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "The key must be 64 characters, each 0 to 9 or a to f.");
    let t = T::at_example();
    let port = t.port().to_string();
    let out = Command::new(env!("CARGO_BIN_EXE_aired-mock")).args(["--port", &port]).output().expect("runs");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).starts_with(&format!("Port {port} is already in use")), "{out:?}");
}
