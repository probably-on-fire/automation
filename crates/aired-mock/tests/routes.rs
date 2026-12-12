//! Every route built today answers as its example file says, in the normal scenario, with
//! the mock's clock at the moment of the examples: key by key and value by value, except the
//! values that move with time (named in each test). Then the refusals every route can give,
//! the key and `Host` rules, the routes not built in this version, `/app/` and `/mock`.

mod common;

use common::{T, TOKEN, example, example_body, has_shape_of, same_json};
use serde_json::{Value, json};

/// Values that change four times a second.
const MOVING: [&str; 3] = ["age_ms", "peak_l", "peak_r"];

#[test]
fn status_is_the_example() {
    let t = T::at_example();
    let a = t.send_example("status.on-air");
    assert_eq!(a.status, 200, "{a:?}");
    // The fields the contract adds for the app (6.4) are as in `status.v2.everything`; the
    // rest is the status as built.
    let mut got = a.json();
    let v2 = example_body("status.v2.everything");
    for k in ["name", "local_time"] {
        assert_eq!(got[k], v2[k], "{k}");
        got.as_object_mut().map(|o| o.remove(k));
    }
    same_json(&got, &example_body("status.on-air"), &MOVING);
    for h in ["Cache-Control: no-store", "X-Content-Type-Options: nosniff", "Connection: close", "Content-Type: application/json"] {
        assert!(a.head.contains(h), "{}", a.head);
    }
}

#[test]
fn the_status_moves_on_with_the_clock() {
    let t = T::at_example();
    let first = t.api("GET", "/api/v1/stations/wxyz-fm/status", None).json();
    t.advance_ms(1_000);
    let later = t.api("GET", "/api/v1/stations/wxyz-fm/status", None).json();
    assert_eq!(later["now"]["progress_ms"].as_i64(), first["now"]["progress_ms"].as_i64().map(|p| p + 1_000));
    assert_eq!(later["playhead_block"].as_u64(), first["playhead_block"].as_u64().map(|b| b + 100));
    assert_eq!(later["next_hard"]["in_ms"].as_i64(), first["next_hard"]["in_ms"].as_i64().map(|p| p - 1_000));
    // The song ends at 15:16:14 local: the Station ID follows, then Take It Slow.
    t.advance_ms(126_000);
    let s = t.api("GET", "/api/v1/stations/wxyz-fm/status", None).json();
    assert_eq!(s["now"]["item_id"], "i0413");
    assert_eq!(s["now"]["progress_ms"], 250);
    t.advance_ms(6_000);
    assert_eq!(t.api("GET", "/api/v1/stations/wxyz-fm/status", None).json()["now"]["title"], "Take It Slow");
}

#[test]
fn the_level_moves() {
    let t = T::at_example();
    let mut levels = std::collections::BTreeSet::new();
    for _ in 0..8 {
        let s = t.api("GET", "/api/v1/stations/wxyz-fm/status", None).json();
        let l = s["outputs"][0]["peak_l"].as_f64().expect("a level");
        assert!((-25.0..=-1.0).contains(&l), "{l}");
        levels.insert((l * 10.0) as i64);
        t.advance_ms(250);
    }
    assert!(levels.len() > 3, "{levels:?}");
}

#[test]
fn stations_are_the_example() {
    let t = T::at_example();
    let a = t.send_example("stations.list");
    assert_eq!(a.status, 200);
    same_json(&a.json(), &example_body("stations.list"), &[]);
    // The second station answers too, at its own time.
    let s = t.api("GET", "/api/v1/stations/kabc-am/status", None).json();
    assert_eq!(s["station"], "kabc-am");
    assert!(s["now"]["started"].as_str().is_some_and(|t| t.ends_with("-06:00")), "{s}");
}

#[test]
fn the_log_holds_the_example_items() {
    let t = T::at_example();
    let a = t.send_example("log.get");
    assert_eq!(a.status, 200);
    let got = a.json();
    let want = example_body("log.get");
    same_keys(&got, &want);
    assert_eq!(got["date"], want["date"]);
    assert_eq!(got["version"], want["version"]);
    let items = got["items"].as_array().expect("items");
    for w in want["items"].as_array().expect("example items") {
        let g = items.iter().find(|i| i["item_id"] == w["item_id"]).unwrap_or_else(|| panic!("{} is in the log", w["item_id"]));
        same_json(g, w, &[]);
    }
    let examples: Vec<&Value> = want["items"].as_array().expect("items").iter().collect();
    for i in items {
        has_shape_of(i, &examples, "an item");
    }
    let fill = got["fill"].as_array().expect("fill");
    let wf = &want["fill"][0];
    same_json(fill.iter().find(|f| f["item_id"] == wf["item_id"]).expect("the example's fill"), wf, &[]);
    // In log order.
    let times: Vec<&str> = items.iter().filter_map(|i| i["planned_start"].as_str()).collect();
    let mut sorted = times.clone();
    sorted.sort_unstable();
    assert_eq!(times, sorted);
}

fn same_keys(a: &Value, b: &Value) {
    let mut ak: Vec<&String> = a.as_object().expect("object").keys().collect();
    let mut bk: Vec<&String> = b.as_object().expect("object").keys().collect();
    ak.sort();
    bk.sort();
    assert_eq!(ak, bk);
}

#[test]
fn what_aired_has_the_examples_shape() {
    let t = T::at_example();
    let a = t.send_example("aired.get");
    assert_eq!(a.status, 200, "{a:?}");
    assert!(a.header("Content-Length").is_none(), "streamed, as Aired does: {}", a.head);
    let got = a.json();
    let want = example_body("aired.get");
    same_keys(&got, &want);
    assert_eq!(got["date"], "2026-12-11");
    let examples: Vec<&Value> = want["rows"].as_array().expect("rows").iter().collect();
    let rows = got["rows"].as_array().expect("rows");
    assert!(rows.len() > 5, "the last half hour is there: {rows:?}");
    assert_eq!(rows[0]["gap"], true, "the record starts with a gap line");
    for r in rows {
        has_shape_of(r, &examples, "a row");
    }
    // Without a date: the station's current log date.
    assert_eq!(t.api("GET", "/api/v1/stations/wxyz-fm/aired", None).json()["date"], "2026-12-11");
}

#[test]
fn alarms_history_and_audit_have_the_examples_shape() {
    let t = T::at_example();
    let a = t.send_example("alarms.active");
    assert_eq!(a.status, 200);
    same_json(&a.json(), &json!({"alarms": []}), &[]);
    let h = t.send_example("alarms.history");
    assert_eq!(h.status, 200);
    assert_eq!(h.json(), json!({"history": []}));
    let au = t.send_example("audit.get");
    assert_eq!(au.status, 200);
    assert_eq!(au.json(), json!({"audit": []}));
    // With something in them: a scenario raises and clears an alarm; commands are audited.
    assert_eq!(t.request("POST", "/mock/scenario/engines-stopped", &[], Some(b"")).status, 200);
    t.advance_ms(2_000);
    let active = t.api("GET", "/api/v1/stations/wxyz-fm/alarms", None).json();
    let alarm_examples = example_body("alarms.active.three-parts");
    let ex: Vec<&Value> = alarm_examples["alarms"].as_array().expect("alarms").iter().collect();
    for al in active["alarms"].as_array().expect("alarms") {
        has_shape_of(al, &ex, "an alarm");
    }
    t.advance_ms(5_000);
    let history = t.api("GET", "/api/v1/stations/wxyz-fm/alarms?history=1", None).json();
    let hx = example_body("alarms.history");
    let ex: Vec<&Value> = hx["history"].as_array().expect("history").iter().filter(|l| l.get("reason").is_none()).collect();
    let lines = history["history"].as_array().expect("history");
    assert_eq!(lines.len(), 6, "three raised, three cleared: {lines:?}");
    for l in lines {
        has_shape_of(l, &ex, "a history line");
    }
    let skip = json!({"command": "skip", "item_id": "s0412", "log_date": "2026-12-11", "reason": "wrong song", "who": "Sam", "source": "page", "request_id": "k3J9x0Qm"});
    assert_eq!(t.api("POST", "/api/v1/stations/wxyz-fm/commands", Some(&skip)).status, 200);
    assert_eq!(t.api("POST", "/api/v1/stations/wxyz-fm/commands", Some(&skip)).status, 200);
    t.api("POST", "/api/v1/stations/wxyz-fm/commands", Some(&json!({"command": "resume", "reason": "all clear"})));
    t.request("POST", "/api/v1/stations/wxyz-fm/commands", &[("Authorization", &format!("Bearer {TOKEN}"))], Some(b"x"));
    let audit = t.api("GET", "/api/v1/stations/wxyz-fm/audit", None).json();
    let ax = example_body("audit.get");
    let lines = audit["audit"].as_array().expect("audit");
    assert_eq!(lines.len(), 4);
    for (got, want) in lines.iter().zip(ax["audit"].as_array().expect("example audit").iter().take(4)) {
        has_shape_of(got, &[want], "an audit line");
        for k in ["station", "who", "source", "command", "reason", "request_id", "result", "error"] {
            if k == "error" && got.get(k).is_none() {
                continue;
            }
            assert_eq!(got[k], want[k], "{k}: {got}");
        }
    }
    assert_eq!(lines[0]["args"], json!({"item_id": "s0412", "log_date": "2026-12-11"}));
    assert_eq!(lines[0]["detail"], "skipped item s0412 (Blue Sky Morning)");
    assert_eq!(lines[0]["from_block"], lines[1]["from_block"]);
}

#[test]
fn the_live_status_is_the_example() {
    let t = T::at_example();
    let mut ws = t.connect("wxyz-fm");
    let mut first = common::next_status(&mut ws);
    assert_eq!(first["name"], "WXYZ-FM");
    for k in ["name", "local_time"] {
        first.as_object_mut().map(|o| o.remove(k));
    }
    same_json(&first, &example(&"ws.status.on-air".to_string())["message"], &MOVING);
    // Then four times a second, moving on.
    t.advance_ms(500);
    let mut moved = false;
    for _ in 0..8 {
        let m = common::next_status(&mut ws);
        if m["now"]["progress_ms"].as_i64() > first["now"]["progress_ms"].as_i64() {
            moved = true;
            break;
        }
    }
    assert!(moved);
    ws.close(None).ok();
}

/// Every refusal that has an example: the same status and the same words.
#[test]
fn refusals_are_the_examples() {
    let t = T::at_example();
    for name in [
        "error.400.bad-query",
        "error.401.no-token",
        "error.404.no-such-station",
        "error.405.wrong-method",
        "error.421.wrong-host",
        "error.501.not-built",
        "log.get.400",
        "log.get.404",
        "aired.get.404",
        "ws.events.400-unknown-query",
        "ws.events.403-other-origin",
        "ws.events.426-not-a-websocket",
        "commands.400-missing-reason",
        "commands.400-unknown-command",
        "commands.400-unknown-field",
        "commands.skip.400-half-named",
    ] {
        let a = t.send_example(name);
        let want = example(name);
        assert_eq!(a.status, want["response"]["status"].as_u64().map(|s| s as u16).unwrap_or(0), "{name}: {a:?}");
        if name == "commands.400-unknown-field" {
            // The column depends on how the body is spaced; the example's 27 matches neither
            // the compact form (24) nor the one written with ": " and ", " (26).
            let words = |v: &Value| v["error"].as_str().and_then(|e| e.split(" at line ").next()).map(str::to_owned);
            assert_eq!(words(&a.json()), words(&want["response"]["body"]));
            continue;
        }
        same_json(&a.json(), &want["response"]["body"], &[]);
        for (k, v) in want["response"]["headers"].as_object().into_iter().flatten() {
            assert_eq!(a.header(k).as_deref(), v.as_str(), "{name}: the header {k}");
        }
    }
    // A body over 64 KB is refused before it is read.
    let raw = format!("POST /api/v1/stations/wxyz-fm/commands HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 70000\r\n\r\n");
    let a = t.send(raw.as_bytes());
    assert_eq!(a.status, 413);
    same_json(&a.json(), &example_body("error.413.body-too-large"), &[]);
}

#[test]
fn eight_live_connections_per_station() {
    let t = T::at_example();
    let mut open: Vec<_> = (0..8).map(|_| t.connect("wxyz-fm")).collect();
    let a = t.send_example("ws.events.503-full");
    assert_eq!(a.status, 503);
    same_json(&a.json(), &example_body("ws.events.503-full"), &[]);
    // The other station has its own eight.
    open.push(t.connect("kabc-am"));
    for ws in &mut open {
        ws.close(None).ok();
    }
}

/// The key: in the header (`Bearer` in any case), or in `?token=` on the live status route only;
/// never written back. The `Host` is looked at first.
#[test]
fn the_key_and_the_host() {
    let t = T::at_example();
    let p = t.port();
    let path = "/api/v1/stations/wxyz-fm/status";
    assert_eq!(t.request("GET", path, &[("Authorization", &format!("bearer  {TOKEN}"))], None).status, 200);
    let wrong = t.request("GET", path, &[("Authorization", &format!("Bearer {}", &TOKEN[1..]))], None);
    assert_eq!(wrong.status, 401);
    assert_eq!(wrong.header("WWW-Authenticate").as_deref(), Some("Bearer"));
    let in_query = t.request("GET", &format!("{path}?token={TOKEN}"), &[], None);
    assert_eq!(in_query.status, 401, "only the live status takes the key in the address");
    assert!(!in_query.text().contains(TOKEN));
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        let raw = format!("GET {path} HTTP/1.1\r\nHost: {host}:{p}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n");
        assert_eq!(t.send(raw.as_bytes()).status, 200, "{host}");
    }
    for host in ["studio-pc.local", "evil.example", &format!("127.0.0.1:{}", p.wrapping_add(1)), "127.0.0.2"] {
        let raw = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(t.send(raw.as_bytes()).status, 421, "{host}: before the key");
    }
    // The pages need no key; the pretend troubles only from this mock's own page.
    assert_eq!(t.request("GET", "/", &[], None).status, 200);
    assert_eq!(t.request("GET", "/mock", &[], None).status, 200);
    let other = t.request("POST", "/mock/scenario/silent", &[("Origin", "http://evil.example")], Some(b""));
    assert_eq!(other.status, 403);
    let own = format!("http://127.0.0.1:{p}");
    assert_eq!(t.request("POST", "/mock/scenario/back-to-normal", &[("Origin", &own)], Some(b"")).status, 200);
}

/// The routes the contract adds for the app that the mock does not carry out answer "not built"
/// (501); the rest of Plan 4's and Project 6's routes 404.
#[test]
fn routes_not_built_in_this_version() {
    let t = T::at_example();
    let not_built = example_body("error.501.not-built");
    for (method, path) in [
        ("POST", "/api/v1/pairing"),
        ("GET", "/api/v1/screens"),
        ("DELETE", "/api/v1/screens/s1"),
        ("GET", "/api/v1/stations/wxyz-fm/contact"),
        ("POST", "/api/v1/stations/wxyz-fm/log/check?date=2026-12-11"),
        ("PUT", "/api/v1/stations/wxyz-fm/log?date=2026-12-11"),
        ("GET", "/api/v1/stations/wxyz-fm/library/x1/audio"),
        ("GET", "/api/v1/stations/wxyz-fm/settings"),
        ("GET", "/api/v1/stations/wxyz-fm/assistant"),
        ("GET", "/api/v1/stations/wxyz-fm/assistant/messages"),
    ] {
        let body = (method != "GET" && method != "DELETE").then(|| json!({}));
        let a = t.api(method, path, body.as_ref());
        assert_eq!(a.status, 501, "{method} {path}: {a:?}");
        same_json(&a.json(), &not_built, &[]);
    }
    // The one that takes no key.
    assert_eq!(t.request("POST", "/api/v1/pairing/claim", &[], Some(b"{}")).status, 501);
    // A station that does not exist is still 404.
    assert_eq!(t.api("GET", "/api/v1/stations/kxyz-am/settings", None).status, 404);
    for path in ["/api/v1/stations/wxyz-fm/access", "/api/v1/stations/wxyz-fm/library?q=x", "/api/v1/stations/wxyz-fm/live", "/api/v1/stations/wxyz-fm/streams"] {
        let a = t.api("GET", path, None);
        assert_eq!(a.status, 404, "{path}");
        assert_eq!(a.json(), json!({"error": "no such route"}));
    }
}

#[test]
fn app_without_its_files() {
    let t = T::at_example();
    let a = t.request("GET", "/app/", &[], None);
    assert_eq!(a.status, 404);
    assert!(a.header("Content-Type").is_some_and(|c| c.starts_with("text/html")));
    assert!(a.text().contains("The app is not included"), "{}", a.text());
    assert_eq!(t.request("GET", "/app", &[], None).header("Location").as_deref(), Some("/app/"));
}

#[test]
fn app_from_its_folder() {
    let root = tempfile::tempdir().expect("temp dir");
    let dir = root.path().join("app");
    std::fs::create_dir_all(dir.join("assets")).expect("dirs");
    std::fs::write(dir.join("index.html"), "<!DOCTYPE html><title>app</title>").expect("write");
    std::fs::write(dir.join("assets").join("main.dart.js"), "1;").expect("write");
    // Beside the app's folder, not in it.
    std::fs::write(root.path().join("secret.txt"), "SECRET").expect("write");
    let t = T::with_app(Some(dir));
    let index = t.request("GET", "/app/", &[], None);
    assert_eq!(index.status, 200);
    assert_eq!(index.text(), "<!DOCTYPE html><title>app</title>");
    assert_eq!(index.header("Content-Security-Policy").as_deref(), Some(APP_CSP));
    let js = t.request("GET", "/app/assets/main.dart.js", &[], None);
    assert_eq!(js.status, 200);
    assert_eq!(js.text(), "1;");
    assert!(js.header("Content-Type").is_some_and(|c| c.starts_with("text/javascript")));
    // A screen of the app (no extension): the app's own page (it finds the screen from the
    // address), also when the address tries to leave the folder.
    for path in ["/app/board/wxyz-fm", "/app/settings", "/app/../secret", "/app/assets/../../secret", "/app/.git/config"] {
        let a = t.request("GET", path, &[], None);
        assert_eq!(a.status, 200, "{path}");
        assert_eq!(a.text(), "<!DOCTYPE html><title>app</title>", "{path}");
    }
    // A file that is not there, or not to be served: 404, never the page or another file.
    for path in [
        "/app/assets/missing.js",
        "/app/../secret.txt",
        "/app/%2e%2e/secret.txt",
        "/app/assets/../../secret.txt",
        "/app/..\\secret.txt",
        "/app/C:/secret.txt",
        "/app/assets//main.dart.js",
        "/app//etc/passwd.txt",
        "/app/secret.txt%00.js",
        "/app/index.html.",
        "/app/assets/main.dart.js.",
        "/app/.env",
        "/app/.hidden.js",
        "/app/.git/HEAD.txt",
        "/app/CON",
        "/app/con.txt",
        "/app/assets/Nul.js",
        "/app/aux.html",
        "/app/COM1.js",
        "/app/lpt9",
        "/app/prn.",
    ] {
        let a = t.request("GET", path, &[], None);
        let sent = a.text();
        if path.rsplit('/').next().is_some_and(|l| !l.contains('.')) {
            // Device names with no extension are screens: the page, never the device.
            assert_eq!(a.status, 200, "{path}");
            assert_eq!(sent, "<!DOCTYPE html><title>app</title>", "{path}");
        } else {
            assert_eq!(a.status, 404, "{path}: {sent}");
            assert!(sent.contains("The app has no file at this address."), "{path}: {sent}");
        }
        assert!(!sent.contains("SECRET"), "{path}: the secret: {sent}");
    }
}

/// Hidden files, files named as Windows devices and names ending in a dot are not served even
/// when they are in the folder; a file over the size limit is refused with a plain 413.
#[test]
fn app_files_not_served() {
    let root = tempfile::tempdir().expect("temp dir");
    let dir = root.path().join("app");
    std::fs::create_dir_all(dir.join(".git")).expect("dirs");
    std::fs::write(dir.join("index.html"), "page").expect("write");
    std::fs::write(dir.join(".env"), "SECRET").expect("write");
    std::fs::write(dir.join(".git").join("config.txt"), "SECRET").expect("write");
    // Windows cannot make these names; elsewhere they are plain files, and still refused.
    if !cfg!(windows) {
        std::fs::write(dir.join("con.txt"), "SECRET").expect("write");
        std::fs::write(dir.join("LPT1.js"), "SECRET").expect("write");
    }
    let big = std::fs::File::create(dir.join("big.bin")).expect("create");
    big.set_len(aired_mock::pages::APP_FILE_MAX + 1).expect("size");
    drop(big);
    let t = T::with_app(Some(dir));
    for path in ["/app/.env", "/app/.git/config.txt", "/app/con.txt", "/app/LPT1.js"] {
        let a = t.request("GET", path, &[], None);
        assert_eq!(a.status, 404, "{path}");
        assert!(!a.text().contains("SECRET"), "{path}");
    }
    let big = t.request("GET", "/app/big.bin", &[], None);
    assert_eq!(big.status, 413);
    assert!(big.text().contains("too large for the mock to send"), "{}", big.text());
}

/// A link in the folder to a file outside it is not followed.
#[cfg(unix)]
#[test]
fn app_links_out_of_the_folder_are_not_followed() {
    let root = tempfile::tempdir().expect("temp dir");
    let dir = root.path().join("app");
    std::fs::create_dir_all(&dir).expect("dirs");
    std::fs::write(dir.join("index.html"), "page").expect("write");
    std::fs::write(root.path().join("secret.txt"), "SECRET").expect("write");
    std::fs::create_dir_all(root.path().join("outside")).expect("dirs");
    std::fs::write(root.path().join("outside").join("x.js"), "SECRET").expect("write");
    std::fs::write(dir.join("real.js"), "ok").expect("write");
    std::os::unix::fs::symlink(root.path().join("secret.txt"), dir.join("link.txt")).expect("link");
    std::os::unix::fs::symlink(root.path().join("outside"), dir.join("assets")).expect("link");
    std::os::unix::fs::symlink(dir.join("real.js"), dir.join("inside.js")).expect("link");
    std::fs::write(dir.join(".env"), "SECRET").expect("write");
    std::os::unix::fs::symlink(dir.join(".env"), dir.join("plain.txt")).expect("link");
    let t = T::with_app(Some(dir));
    for path in ["/app/link.txt", "/app/assets/x.js"] {
        let a = t.request("GET", path, &[], None);
        assert_eq!(a.status, 404, "{path}");
        assert!(!a.text().contains("SECRET"), "{path}");
    }
    // A plain name that resolves to a hidden file (as a Windows short name like ENV~1 would):
    // the resolved name is checked too.
    let a = t.request("GET", "/app/plain.txt", &[], None);
    assert_eq!(a.status, 404);
    assert!(!a.text().contains("SECRET"));
    // A link that stays in the folder is fine.
    assert_eq!(t.request("GET", "/app/inside.js", &[], None).text(), "ok");
}

#[test]
fn the_mock_page_has_its_buttons() {
    let t = T::at_example();
    let a = t.request("GET", "/mock", &[], None);
    assert_eq!(a.status, 200);
    let page = a.text();
    for b in ["Make it go silent", "Stop the engines", "Drop the connection", "Slow connection", "Back to normal"] {
        assert!(page.contains(b), "{b}");
    }
    // The key is not in the page: it comes in the address after "#".
    assert!(!page.contains(TOKEN), "the page holds no key");
    assert!(page.contains("location.hash"));
    let state = t.request("GET", "/mock/state", &[], None);
    assert_eq!(state.status, 200);
    assert!(!state.text().contains(TOKEN));
    assert!(!page.contains("http://") && !page.contains("https://"), "nothing from elsewhere");
    let unknown = t.request("POST", "/mock/scenario/nope", &[], Some(b""));
    assert_eq!(unknown.status, 404);
    assert_eq!(t.request("GET", "/mock/scenario/silent", &[], None).status, 405);
}

/// A file of the app is sent whole, streamed from the one handle opened; a file with no
/// extension that is there (Flutter's `assets/NOTICES`) is the file, not the app's page.
#[test]
fn app_files_are_sent_whole() {
    let root = tempfile::tempdir().expect("temp dir");
    let dir = root.path().join("app");
    std::fs::create_dir_all(dir.join("assets")).expect("dirs");
    std::fs::write(dir.join("index.html"), "page").expect("write");
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join("main.dart.js"), &big).expect("write");
    std::fs::write(dir.join("assets").join("NOTICES"), "the notices").expect("write");
    let t = T::with_app(Some(dir));
    let a = t.request("GET", "/app/main.dart.js", &[], None);
    assert_eq!(a.status, 200);
    assert_eq!(a.header("Content-Length").as_deref(), Some("3000000"));
    assert!(a.body == big, "sent whole");
    assert_eq!(t.request("GET", "/app/assets/NOTICES", &[], None).text(), "the notices");
}

/// The policy under `/app/`: exactly the one the app's browser build runs under (WebAssembly,
/// inline styles), on its files and on its own "no such file" page; `/`, `/mock` and the API
/// keep the strict one.
const APP_CSP: &str = "default-src 'self'; connect-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'";

#[test]
fn the_app_and_the_rest_have_their_own_content_policy() {
    let root = tempfile::tempdir().expect("temp dir");
    let dir = root.path().join("app");
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(dir.join("index.html"), "page").expect("write");
    std::fs::write(dir.join("main.dart.js"), "1;").expect("write");
    let t = T::with_app(Some(dir));
    for path in ["/app/", "/app/main.dart.js", "/app/board/wxyz-fm", "/app/missing.js"] {
        let a = t.request("GET", path, &[], None);
        assert_eq!(a.header("Content-Security-Policy").as_deref(), Some(APP_CSP), "{path}");
    }
    let strict = aired_mock::http::PAGE_CSP;
    assert!(!strict.contains("wasm-unsafe-eval") && !strict.contains("style-src 'self'"));
    for path in ["/", "/mock"] {
        assert_eq!(t.request("GET", path, &[], None).header("Content-Security-Policy").as_deref(), Some(strict), "{path}");
    }
    let api = t.api("GET", "/api/v1/stations", None);
    assert!(api.header("Content-Security-Policy").is_none_or(|c| !c.contains("wasm")));
    // Without a folder, the "not included" page is under /app/ too.
    let t = T::at_example();
    assert_eq!(t.request("GET", "/app/", &[], None).header("Content-Security-Policy").as_deref(), Some(APP_CSP));
}

/// `error.404.no-such-route` asks an Aired as built today for `GET /api/v1/me`, which the mock
/// answers (mock only until the station has it); a route no Aired has gets the example's answer.
#[test]
fn a_route_no_aired_has_is_the_example() {
    let t = T::at_example();
    let want = example("error.404.no-such-route");
    let a = t.api("GET", "/api/v1/no-such-thing", None);
    assert_eq!(a.status, 404);
    same_json(&a.json(), &want["response"]["body"], &[]);
}
