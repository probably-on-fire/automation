//! The five commands, sent as their example files send them, at the moment of the examples:
//! the same answers; what each changes in the status, what aired and the log; request ids
//! (the same id answers the same, a refusal included, for 10 minutes); and the item named
//! that is no longer on air.

mod common;

use common::{T, TOKEN, example, example_body, same_json};
use serde_json::{Value, json};

const STATUS: &str = "/api/v1/stations/wxyz-fm/status";
const COMMANDS: &str = "/api/v1/stations/wxyz-fm/commands";

/// Sends example `name`; its answer is the example's, but for the fields in `moving`.
fn as_example(t: &T, name: &str, moving: &[&str]) -> Value {
    let a = t.send_example(name);
    let want = example(name);
    assert_eq!(Some(u64::from(a.status)), want["response"]["status"].as_u64(), "{name}: {a:?}");
    let got = a.json();
    same_json(&got, &want["response"]["body"], moving);
    got
}

fn command(t: &T, body: Value) -> (u16, Value) {
    let a = t.api("POST", COMMANDS, Some(&body));
    (a.status, a.json())
}

fn status(t: &T) -> Value {
    t.api("GET", STATUS, None).json()
}

#[test]
fn skip_cuts_the_item_and_the_next_follows() {
    let t = T::at_example();
    as_example(&t, "commands.skip", &[]);
    // Heard 0.4 s later (statuses are made every quarter second): then the Station ID is on air, and the rest of the hour comes forward
    // with fill before the timed item at 4 pm.
    t.advance_ms(500);
    let s = status(&t);
    assert_eq!(s["now"]["item_id"], "i0413");
    assert_eq!(s["now"]["started"], "2026-12-11T15:14:07.65-05:00");
    let log = t.api("GET", "/api/v1/stations/wxyz-fm/log?date=2026-12-11", None).json();
    let s0412 = log["items"].as_array().and_then(|i| i.iter().find(|i| i["item_id"] == "s0412")).cloned().unwrap_or_default();
    assert_eq!(s0412["planned_end"], "2026-12-11T15:14:07.65-05:00");
    let fill = log["fill"].as_array().cloned().unwrap_or_default();
    let before_news = fill.iter().find(|f| f["planned_end"] == "2026-12-11T16:00:00-05:00").expect("fill before 4 pm");
    assert_eq!(before_news["planned_start"], "2026-12-11T15:57:24.65-05:00", "{fill:?}");
    // What aired: the song, cut short.
    let aired = t.api("GET", "/api/v1/stations/wxyz-fm/aired?date=2026-12-11", None).json();
    let row = aired["rows"].as_array().and_then(|r| r.iter().find(|r| r["item_id"] == "s0412")).cloned().expect("a row for the song");
    assert_eq!(row["ended"], "cut");
    assert_eq!(row["aired"], true);
    assert_eq!(row["end"], "2026-12-11T20:14:07.65Z");
}

#[test]
fn skip_with_no_item_named() {
    let t = T::at_example();
    as_example(&t, "commands.skip.unnamed", &[]);
}

/// The same request id again: the first answer, marked duplicate, and nothing done twice.
#[test]
fn the_same_request_id_answers_the_same() {
    let t = T::at_example();
    as_example(&t, "commands.skip", &[]);
    t.advance_ms(3_000);
    as_example(&t, "commands.skip.duplicate", &[]);
    t.advance_ms(500);
    assert_eq!(status(&t)["now"]["item_id"], "i0413", "skipped once only");
    let audit = t.api("GET", "/api/v1/stations/wxyz-fm/audit", None).json();
    let results: Vec<&str> = audit["audit"].as_array().into_iter().flatten().filter_map(|l| l["result"].as_str()).collect();
    assert_eq!(results, ["done", "duplicate"]);
    // A refusal is answered again for its id, even once the station has changed.
    let resume = json!({"command": "resume", "reason": "all clear", "request_id": "h6Tq3iR9d7"});
    assert_eq!(command(&t, resume.clone()), (409, json!({"error": "the station is not stopped"})));
    assert_eq!(command(&t, json!({"command": "stop", "reason": "test"})).0, 200);
    assert_eq!(command(&t, resume.clone()), (409, json!({"error": "the station is not stopped"})));
    let audit = t.api("GET", "/api/v1/stations/wxyz-fm/audit", None).json();
    let last = audit["audit"].as_array().and_then(|a| a.last()).cloned().unwrap_or_default();
    assert_eq!(last["result"], "refused");
    assert_eq!(last["error"], "duplicate of an earlier request: the station is not stopped");
    // Ten minutes on, the id is forgotten: it is carried out.
    t.advance_ms(10 * 60 * 1000 + 1);
    assert_eq!(command(&t, resume).0, 200);
}

/// The item named is no longer on air: nothing is skipped, and the answer says what is.
#[test]
fn an_item_no_longer_on_air_is_not_skipped() {
    let t = T::at_example();
    // 15:16:15.25 local: the Station ID is on air.
    t.advance_ms(128_000);
    as_example(&t, "commands.skip.409-not-on-air", &[]);
    assert_eq!(status(&t)["now"]["item_id"], "i0413");
    // Two screens skip the same item at once: the first is carried out, the second told.
    let t = T::at_example();
    let skip = |id: &str| json!({"command": "skip", "item_id": "s0412", "log_date": "2026-12-11", "reason": "Skip pressed", "request_id": id});
    assert_eq!(command(&t, skip("screen1press")).0, 200);
    let (code, body) = command(&t, skip("screen2press"));
    assert_eq!(code, 409);
    assert_eq!(body["error"], "item s0412 (Blue Sky Morning) is no longer the item on air (it is now item i0413 (Station ID)), so nothing was skipped");
}

#[test]
fn stop_and_back_to_log() {
    let t = T::at_example();
    as_example(&t, "commands.resume.409-not-stopped", &[]);
    as_example(&t, "commands.stop", &[]);
    as_example(&t, "commands.stop.409-already-stopped", &[]);
    t.advance_ms(500);
    let s = status(&t);
    assert_eq!(s["stopped"], true);
    assert_eq!(s["outputs"][0]["peak_l"], -120.0);
    assert_eq!(s["now"]["item_id"], "s0412", "the log moves on underneath");
    t.advance_ms(59_500);
    as_example(&t, "commands.resume", &[]);
    t.advance_ms(500);
    assert_eq!(status(&t)["stopped"], false);
    // The song's row says it was stopped.
    t.advance_ms(70_000);
    let aired = t.api("GET", "/api/v1/stations/wxyz-fm/aired", None).json();
    let row = aired["rows"].as_array().and_then(|r| r.iter().find(|r| r["item_id"] == "s0412")).cloned().expect("a row");
    assert_eq!(row["faults"], json!(["stopped"]));
    assert_eq!(row["aired"], false);
    assert_eq!(row["ended"], "not_aired");
}

#[test]
fn play_now() {
    let t = T::at_example();
    as_example(&t, "commands.play-now.404-already-started", &[]);
    as_example(&t, "commands.play-now.404-another-part", &[]);
    as_example(&t, "commands.play-now", &[]);
    t.advance_ms(500);
    assert_eq!(status(&t)["now"]["item_id"], "p0415");
    let log = t.api("GET", "/api/v1/stations/wxyz-fm/log?date=2026-12-11", None).json();
    for skipped in ["i0413", "s0414"] {
        let i = log["items"].as_array().and_then(|i| i.iter().find(|i| i["item_id"] == skipped)).cloned().unwrap_or_default();
        assert_eq!(i["dropped"], "skipped", "{i}");
        assert_eq!(i["planned_start"], Value::Null);
    }
    let aired = t.api("GET", "/api/v1/stations/wxyz-fm/aired", None).json();
    let ended: Vec<(&str, &str)> = aired["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r["item_id"].as_str()?, r["ended"].as_str()?)))
        .filter(|(id, _)| ["s0412", "i0413", "s0414"].contains(id))
        .collect();
    assert_eq!(ended, [("i0413", "skipped"), ("s0414", "skipped"), ("s0412", "cut")]);
}

#[test]
fn reload_log() {
    let t = T::at_example();
    let got = as_example(&t, "commands.reload-log", &["from_block", "heard_at"]);
    assert_eq!(got["from_block"], 179_702_004_765u64);
    as_example(&t, "commands.reload-log.404-no-file", &[]);
    let log = t.api("GET", "/api/v1/stations/wxyz-fm/log?date=2026-12-11", None).json();
    assert_eq!(log["version"], 4);
    // Tomorrow's file is in the folder too.
    let (code, body) = command(&t, json!({"command": "reload_log", "date": "2026-12-12", "reason": "load tomorrow"}));
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["date"], "2026-12-12");
}

/// Every refusal of a body is audited, with what could be read of it.
#[test]
fn refused_bodies_are_audited() {
    let t = T::at_example();
    assert_eq!(command(&t, json!({"command": "stop", "reason": "x", "source": "phone"})).0, 400);
    assert_eq!(command(&t, json!({"command": "stop", "reason": "a\nb"})).0, 400);
    assert_eq!(command(&t, json!({"command": "skip", "reason": "x", "request_id": "no spaces"})).0, 400);
    let a = t.request("POST", COMMANDS, &[("Authorization", &format!("Bearer {TOKEN}"))], None);
    assert_eq!(a.status, 411);
    let audit = t.api("GET", "/api/v1/stations/wxyz-fm/audit", None).json();
    let errors: Vec<&str> = audit["audit"].as_array().into_iter().flatten().filter_map(|l| l["error"].as_str()).collect();
    assert_eq!(
        errors,
        [
            "source must be page or api, not \"phone\"",
            "reason must not contain control characters (such as a line break)",
            "request_id must be 1 to 64 letters, digits, '_', '-' or '+'",
        ]
    );
    let unknown = example_body("commands.400-unknown-command");
    assert_eq!(command(&t, json!({"command": "pause", "reason": "Pause pressed"})).1, unknown);
}
