//! The pretend troubles of the `/mock` page, each switched on by its route and followed on the
//! mock's clock: the API answers as the scenario's example file says at each step.

mod common;

use common::{T, example, next_status, same_json};
use serde_json::{Value, json};
use std::io::{ErrorKind, Read};
use std::net::TcpStream;
use std::time::{Duration, Instant};
use tungstenite::{Error as WsError, Message};

const STATUS: &str = "/api/v1/stations/wxyz-fm/status";

fn status(t: &T) -> Value {
    t.api("GET", STATUS, None).json()
}

fn start(t: &T, name: &str) -> Value {
    let a = t.request("POST", &format!("/mock/scenario/{name}"), &[], Some(b""));
    assert_eq!(a.status, 200, "{name}: {a:?}");
    a.json()
}

/// The step of scenario `name` at `at_ms`.
fn step(name: &str, at_ms: u64) -> Value {
    example(name)["steps"].as_array().and_then(|s| s.iter().find(|s| s["at_ms"] == at_ms).cloned()).expect("the step")
}

#[test]
fn silent() {
    let t = T::at_example();
    let mut ws = t.connect("wxyz-fm");
    next_status(&mut ws);
    let state = start(&t, "silent");
    assert_eq!(state["scenario"], "silent");
    t.advance_ms(1_000);
    let s = status(&t);
    assert_eq!(s["outputs"][0]["peak_l"], -120.0, "the level drops to nothing");
    assert_eq!(s["outputs"][0]["source"], "a");
    assert_eq!(s["alarms"], json!([]));
    t.advance_ms(20_000);
    // The alarm, in three parts, as the example writes it (raised at this moment).
    let want = step("scenario.silent", 21_000)["ws_message"].clone();
    let s = status(&t);
    same_json(&s["alarms"], &want["alarms"], &[]);
    same_json(&s["outputs"], &want["outputs"], &[]);
    assert_eq!(s["now"]["title"], "Blue Sky Morning", "the log is still there");
    let alarms = t.api("GET", "/api/v1/stations/wxyz-fm/alarms", None).json();
    assert_eq!(alarms["alarms"], want["alarms"]);
    // The live status carries it too, at once.
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let m = next_status(&mut ws);
        if m["alarms"] == want["alarms"] {
            break;
        }
        assert!(Instant::now() < until, "the alarm reached the live status");
    }
    // When the next item has sound, back to normal and the alarm clears.
    t.advance_ms(106_000);
    let s = status(&t);
    assert_eq!(s["alarms"], json!([]));
    assert_eq!(s["outputs"][0]["source"], "a");
    assert_eq!(s["now"]["title"], "Station ID");
    let history = t.api("GET", "/api/v1/stations/wxyz-fm/alarms?history=1", None).json();
    let events: Vec<(&str, &str)> = history["history"].as_array().into_iter().flatten().filter_map(|l| Some((l["event"].as_str()?, l["key"].as_str()?))).collect();
    assert_eq!(events, [("raised", "silence"), ("cleared", "silence")]);
    // The song did not air: most of it was the fallback.
    let aired = t.api("GET", "/api/v1/stations/wxyz-fm/aired", None).json();
    let row = aired["rows"].as_array().and_then(|r| r.iter().find(|r| r["item_id"] == "s0412")).cloned().expect("a row");
    assert_eq!(row["aired"], false);
    assert_eq!(row["faults"], json!(["fallback 105750 ms"]));
    ws.close(None).ok();
}

/// The alarm names the item on air in the mock, not the example's.
#[test]
fn silent_names_the_item_on_air() {
    let t = T::at_example();
    t.advance_ms(128_000);
    start(&t, "silent");
    t.advance_ms(21_000);
    let s = status(&t);
    let title = s["now"]["title"].as_str().expect("a title").to_owned();
    assert_eq!(title, "Take It Slow");
    assert_eq!(s["alarms"][0]["todo"], format!("Check the item that was on air (\"{title}\"): its file may be silent."));
    assert!(!s["alarms"][0]["text"].as_str().unwrap_or("").contains("Blue Sky Morning"));
}

#[test]
fn engines_stopped() {
    let t = T::at_example();
    start(&t, "engines-stopped");
    t.advance_ms(500);
    let s = status(&t);
    let want = step("scenario.engines-stopped", 500)["ws_message"].clone();
    same_json(&s["outputs"], &want["outputs"], &[]);
    same_json(&s["engines"], &want["engines"], &[]);
    assert_eq!(s["alarms"], json!([]));
    t.advance_ms(1_500);
    let want = step("scenario.engines-stopped", 2_000)["ws_message"].clone();
    let s = status(&t);
    same_json(&s["alarms"], &want["alarms"], &[]);
    t.advance_ms(4_000);
    let want = step("scenario.engines-stopped", 6_000)["ws_message"].clone();
    let s = status(&t);
    same_json(&s["engines"], &want["engines"], &[]);
    assert_eq!(s["alarms"], json!([]));
    assert_eq!(s["outputs"][0]["source"], "a");
    // The as-built words: one sentence each, no parts.
    let t = T::at_example();
    start(&t, "engines-stopped.as-built");
    t.advance_ms(2_000);
    let s = status(&t);
    let want = step("scenario.engines-stopped.as-built", 2_000)["ws_message"].clone();
    same_json(&s["alarms"], &want["alarms"], &[]);
    assert!(s["alarms"][0].get("happened").is_none());
}

/// The live connection ends with no close frame; for 70 seconds no connection is answered
/// (but the `/mock` page's); then everything answers again.
#[test]
fn connection_dropped() {
    let t = T::at_example();
    let mut ws = t.connect("wxyz-fm");
    next_status(&mut ws);
    start(&t, "connection-dropped");
    t.advance_ms(1_000);
    let until = Instant::now() + Duration::from_secs(10);
    let ended_without_close = loop {
        match ws.read() {
            Ok(Message::Close(_)) => break false,
            Ok(_) => assert!(Instant::now() < until, "the connection ends"),
            Err(WsError::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => panic!("not ended: {e}"),
            Err(_) => break true,
        }
    };
    assert!(ended_without_close, "no close frame");
    // A request is read and the connection closed, with no answer.
    let mut s = TcpStream::connect(t.mock.addr()).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    std::io::Write::write_all(&mut s, b"GET /api/v1/stations HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").expect("write");
    let mut got = Vec::new();
    let _ = s.read_to_end(&mut got);
    assert!(got.is_empty(), "no answer: {:?}", String::from_utf8_lossy(&got));
    // The mock's own page still works.
    let state = t.request("GET", "/mock/state", &[], None).json();
    assert_eq!(state["refusing_connections"], true);
    assert_eq!(state["refusing_for_seconds"], 70);
    t.advance_ms(70_000);
    assert_eq!(t.api("GET", "/api/v1/stations", None).status, 200);
    let mut ws = t.connect("wxyz-fm");
    assert_eq!(next_status(&mut ws)["station"], "wxyz-fm");
    ws.close(None).ok();
}

/// Every answer takes 2 seconds and every live status is 1.8 seconds old, then 4; back to
/// normal at once.
#[test]
fn slow() {
    let t = T::at_example();
    let mut ws = t.connect("wxyz-fm");
    start(&t, "slow");
    t.advance_ms(1_000);
    // The /mock page is never slow.
    assert_eq!(t.request("GET", "/mock/state", &[], None).json()["http_delay_ms"], 2_000);
    let began = Instant::now();
    assert_eq!(t.api("GET", STATUS, None).status, 200);
    assert!(began.elapsed() >= Duration::from_millis(1_900), "{:?}", began.elapsed());
    let age = |ws: &mut tungstenite::WebSocket<TcpStream>, at_least: i64| {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let m = next_status(ws);
            if m["age_ms"].as_i64().is_some_and(|a| a >= at_least) {
                return m["age_ms"].as_i64().unwrap_or(0);
            }
            assert!(Instant::now() < until, "statuses arrive {at_least} ms old");
        }
    };
    let a = age(&mut ws, 1_800);
    assert!((1_800..2_050).contains(&a), "{a}");
    t.advance_ms(19_000);
    let a = age(&mut ws, 4_000);
    assert!((4_000..4_250).contains(&a), "{a}");
    start(&t, "back-to-normal");
    let began = Instant::now();
    assert_eq!(t.api("GET", STATUS, None).status, 200);
    assert!(began.elapsed() < Duration::from_millis(1_500));
    let until = Instant::now() + Duration::from_secs(5);
    while next_status(&mut ws)["age_ms"].as_i64().unwrap_or(0) >= 250 {
        assert!(Instant::now() < until);
    }
    ws.close(None).ok();
}

/// Back to normal ends a scenario at once, wherever it is: no alarm, no override.
#[test]
fn back_to_normal() {
    let t = T::at_example();
    start(&t, "engines-stopped");
    t.advance_ms(2_000);
    assert_eq!(status(&t)["alarms"].as_array().map(Vec::len), Some(3));
    let state = start(&t, "back-to-normal");
    assert_eq!(state["scenario"], Value::Null);
    let s = status(&t);
    assert_eq!(s["alarms"], json!([]));
    assert_eq!(s["engines"], example("status.on-air")["response"]["body"]["engines"]);
    assert_eq!(s["outputs"][0]["source"], "a");
    // Nothing more happens later.
    t.advance_ms(10_000);
    assert_eq!(status(&t)["alarms"], json!([]));
}
