//! The routes contract v2 adds for the app's first screens, which the mock answers before any
//! station does: `GET /api/v1/me`, `GET /api/v1/overview`, `GET /api/v1/system`, an alarm
//! marked seen, the log's versions and a version of the log. Each against its example, with
//! the mock's clock at the moment of the examples.

mod common;

use common::{T, example_body, has_shape_of, same_json};
use serde_json::{Value, json};

const ST: &str = "/api/v1/stations/wxyz-fm";

#[test]
fn me_is_the_example_with_the_mocks_capabilities() {
    let t = T::at_example();
    let a = t.send_example("me.person-key");
    assert_eq!(a.status, 200, "{a:?}");
    let mut got = a.json();
    let mut want = example_body("me.person-key");
    // The mock lists only what it has built; without an app folder, not `app_served`.
    assert_eq!(got["capabilities"], json!(["overview", "alarm_seen", "log_versions"]));
    got["capabilities"] = json!([]);
    want["capabilities"] = json!([]);
    same_json(&got, &want, &[]);
    // With the app's files, `app_served` too.
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("index.html"), "page").expect("write");
    let t = T::with_app(Some(dir.path().to_path_buf()));
    assert_eq!(t.api("GET", "/api/v1/me", None).json()["capabilities"], json!(["overview", "alarm_seen", "log_versions", "app_served"]));
    // Without the key: 401, as every route with a key.
    assert_eq!(t.request("GET", "/api/v1/me", &[], None).status, 401);
}

#[test]
fn system_has_the_shape_of_the_example() {
    let t = T::at_example();
    let a = t.send_example("system.get");
    assert_eq!(a.status, 200, "{a:?}");
    let got = a.json();
    has_shape_of(&got, &[&example_body("system.get")], "the system");
    assert_eq!(got["stations"], json!(["wxyz-fm", "kabc-am"]));
    assert_eq!(got["setup_needed"], false);
}

#[test]
fn overview_is_the_example() {
    let t = T::at_example();
    let a = t.send_example("overview.get");
    assert_eq!(a.status, 200, "{a:?}");
    let got = a.json();
    let want = example_body("overview.get");
    assert_eq!(got["time"], want["time"]);
    let rows = got["stations"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    // The first row is the example's, word for word but its age.
    same_json(&rows[0], &want["stations"][0], &["age_ms"]);
    // The second station: on air too, an hour behind.
    assert_eq!(rows[1]["id"], "kabc-am");
    assert_eq!(rows[1]["name"], "KABC-AM");
    assert_eq!(rows[1]["state"], "on_air");
    has_shape_of(&rows[1], &[&want["stations"][0]], "a row");
}

#[test]
fn overview_follows_the_headline() {
    let t = T::at_example();
    let row = |t: &T| t.api("GET", "/api/v1/overview", None).json()["stations"][0].clone();
    // Stopped: since the stop is heard (0.4 s after it was taken), with no title.
    let a = t.api("POST", &format!("{ST}/commands"), Some(&json!({"command": "stop", "reason": "test"})));
    assert_eq!(a.status, 200, "{a:?}");
    t.advance_ms(1_000);
    let r = row(&t);
    assert_eq!(r["state"], "stopped");
    assert_eq!(r["title"], Value::Null);
    assert_eq!(r["since"], "2026-12-11T15:14:07.65-05:00");
    t.api("POST", &format!("{ST}/commands"), Some(&json!({"command": "resume", "reason": "test"})));
    t.advance_ms(1_000);
    let r = row(&t);
    assert_eq!(r["state"], "on_air");
    // Since the resume was heard (taken at 08.25, heard 0.4 s later).
    assert_eq!(r["since"], "2026-12-11T15:14:08.65-05:00");
    // The silent scenario: silence is heard, then the fallback audio is on air, with an alarm.
    assert_eq!(t.request("POST", "/mock/scenario/silent", &[], Some(b"")).status, 200);
    t.advance_ms(21_000);
    let r = row(&t);
    // Silent: Aired puts the fallback audio on air.
    assert_eq!(r["state"], "fallback", "{r}");
    assert_eq!(r["alarms"], json!({"count": 1, "worst": "critical"}));
}

#[test]
fn an_alarm_is_marked_seen_until_it_clears() {
    let t = T::at_example();
    let seen = |t: &T| t.send_example("alarms.seen");
    // Before the alarm: the example's 404.
    let a = seen(&t);
    assert_eq!(a.status, 404);
    same_json(&a.json(), &example_body("alarms.seen.404"), &[]);
    // The silent scenario raises `silence` at 21 s.
    assert_eq!(t.request("POST", "/mock/scenario/silent", &[], Some(b"")).status, 200);
    t.advance_ms(21_000);
    let a = seen(&t);
    assert_eq!(a.status, 200, "{a:?}");
    let got = a.json();
    same_json(&got, &example_body("alarms.seen"), &["by", "at"]);
    assert_eq!(got["seen"], json!({"by": "Sam", "at": "2026-12-11T20:14:28Z"}));
    // Every screen sees it: the alarms, the status and the live status.
    let alarms = t.api("GET", &format!("{ST}/alarms"), None).json();
    assert_eq!(alarms["alarms"][0]["seen"], got["seen"]);
    let mut ws = t.connect("wxyz-fm");
    assert_eq!(common::next_status(&mut ws)["alarms"][0]["seen"], got["seen"]);
    // It stays while the alarm does, and nobody named is "unnamed".
    t.advance_ms(1_000);
    assert_eq!(t.api("GET", &format!("{ST}/status"), None).json()["alarms"][0]["seen"], got["seen"]);
    let again = t.api("POST", &format!("{ST}/alarms/seen"), Some(&json!({"key": "silence"}))).json();
    assert_eq!(again["seen"]["by"], "unnamed");
    // The audit has no line for it.
    assert_eq!(t.api("GET", &format!("{ST}/audit"), None).json()["audit"], json!([]));
    // Cleared (back to normal), it is gone; marked again, 404.
    assert_eq!(t.request("POST", "/mock/scenario/back-to-normal", &[], Some(b"")).status, 200);
    let a = seen(&t);
    assert_eq!(a.status, 404);
    // Refusals of the body.
    for body in [json!({}), json!({"key": 3}), json!({"key": "silence", "who": 1}), json!({"key": "silence", "extra": 1}), json!([])] {
        assert_eq!(t.api("POST", &format!("{ST}/alarms/seen"), Some(&body)).status, 400, "{body}");
    }
    assert_eq!(t.api("GET", &format!("{ST}/alarms/seen"), None).status, 405);
    assert_eq!(t.api("POST", "/api/v1/stations/kxyz-am/alarms/seen", Some(&json!({"key": "silence"}))).status, 404);
}

#[test]
fn the_versions_of_a_log() {
    let t = T::at_example();
    let a = t.send_example("log.versions");
    assert_eq!(a.status, 200, "{a:?}");
    let got = a.json();
    let want = example_body("log.versions");
    assert_eq!(got["date"], "2026-12-11");
    let versions = got["versions"].as_array().expect("versions");
    let examples: Vec<&Value> = want["versions"].as_array().expect("versions").iter().collect();
    for v in versions {
        has_shape_of(v, &examples, "a version");
    }
    // Newest first: the one in force (3, put right through the API), two from the folder.
    let numbers: Vec<_> = versions.iter().map(|v| (v["version"].clone(), v["in_force"].clone(), v["source"].clone())).collect();
    assert_eq!(numbers, vec![(json!(3), json!(true), json!("api")), (json!(2), json!(false), json!("folder")), (json!(1), json!(false), json!("folder"))]);
    assert_eq!(versions[0]["reason"], "fixed the log");
    assert_eq!(versions[2]["by"], Value::Null);
    // Loading the log again publishes version 4 from the folder, in force at once.
    let r = t.api("POST", &format!("{ST}/commands"), Some(&json!({"command": "reload_log", "reason": "test", "who": "Sam"})));
    assert_eq!(r.status, 200, "{r:?}");
    let v = t.api("GET", &format!("{ST}/log/versions?date=2026-12-11"), None).json();
    assert_eq!(v["versions"][0]["version"], 4);
    assert_eq!(v["versions"][0]["in_force"], true);
    assert_eq!(v["versions"][0]["source"], "folder");
    assert_eq!(v["versions"][1]["in_force"], false);
    assert_eq!(t.api("GET", &format!("{ST}/log?date=2026-12-11"), None).json()["version"], 4);
    // Refusals.
    assert_eq!(t.api("GET", &format!("{ST}/log/versions"), None).status, 400);
    assert_eq!(t.api("GET", &format!("{ST}/log/versions?date=2026-12-11&x=1"), None).status, 400);
    assert_eq!(t.api("GET", &format!("{ST}/log/versions?date=2027-03-01"), None).status, 404);
}

#[test]
fn a_version_of_the_log() {
    let t = T::at_example();
    let a = t.send_example("log.get.v2");
    // The example asks for the log in force without `version=`: that is the log as built.
    assert_eq!(a.status, 200, "{a:?}");
    assert!(a.json().get("newest_version").is_none());
    let want = example_body("log.get.v2");
    let got = t.api("GET", &format!("{ST}/log?date=2026-12-11&version=3"), None).json();
    assert_eq!(got["version"], 3);
    assert_eq!(got["newest_version"], 3);
    // The part on air: the example's hour, with the example's items in order among the
    // mock's own (it fills the hour with more songs than the example has).
    assert_eq!(got["on_air"]["from"], want["on_air"]["from"]);
    assert_eq!(got["on_air"]["to"], want["on_air"]["to"]);
    let ids: Vec<&Value> = got["on_air"]["item_ids"].as_array().expect("ids").iter().filter(|i| want["on_air"]["item_ids"].as_array().is_some_and(|w| w.contains(i))).collect();
    assert_eq!(ids, want["on_air"]["item_ids"].as_array().expect("ids").iter().collect::<Vec<_>>());
    let examples: Vec<&Value> = want["items"].as_array().expect("items").iter().collect();
    let items = got["items"].as_array().expect("items");
    for i in items {
        has_shape_of(i, &examples, "an item");
    }
    // The example's items are the mock's, field for field.
    for w in &examples {
        let g = items.iter().find(|i| i["item_id"] == w["item_id"]).expect("the example's item");
        same_json(g, w, &[]);
    }
    // An older version: the same items, no planned times, nothing on air.
    let old = t.api("GET", &format!("{ST}/log?date=2026-12-11&version=2"), None).json();
    assert_eq!(old["version"], 2);
    assert_eq!(old["newest_version"], 3);
    assert_eq!(old["on_air"], Value::Null);
    assert!(old["items"].as_array().expect("items").iter().all(|i| i["planned_start"].is_null() && i["outcome"].is_null()));
    // Refusals.
    for (q, status) in [("version=9", 404), ("version=0", 400), ("version=x", 400), ("version=02", 400)] {
        assert_eq!(t.api("GET", &format!("{ST}/log?date=2026-12-11&{q}"), None).status, status, "{q}");
    }
    assert_eq!(t.api("GET", &format!("{ST}/log?version=3"), None).status, 400);
}
