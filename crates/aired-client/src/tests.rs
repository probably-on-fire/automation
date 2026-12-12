use super::*;
use crate::fake::FakeApi;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY_B: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A settings folder with `settings` as aired.json; the path of aired.json.
fn settings_in(dir: &Path, settings: serde_json::Value) -> PathBuf {
    let path = dir.join("aired.json");
    write(&path, &settings.to_string());
    path
}

/// A one-shot server on 127.0.0.1 port 0: reads the request head, hands it over, then does
/// `answer` with the stream.
fn one_shot(answer: impl FnOnce(&mut std::net::TcpStream) + Send + 'static) -> (Found, mpsc::Receiver<String>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        answer(&mut s);
    });
    (Found::unchecked(addr, KEY_A.to_owned(), Key::Operator), rx)
}

#[test]
fn finds_port_and_key_from_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = settings_in(dir.path(), json!({"runtime_dir": "run", "keys_dir": "keys", "stations": []}));
    write(&dir.path().join("run/api-port"), "4567\n");
    write(&dir.path().join("keys/operator.key"), &format!("{KEY_A}\n"));
    write(&dir.path().join("keys/assistant.key"), KEY_B);

    let op = find(&path, Key::Operator).unwrap();
    assert_eq!(op.addr, SocketAddr::from((Ipv4Addr::LOCALHOST, 4567)));
    assert_eq!(op.key, KEY_A);
    assert_eq!(op.which, Key::Operator);
    let asst = find(&path, Key::Assistant).unwrap();
    assert_eq!(asst.key, KEY_B);
    assert_eq!(asst.which, Key::Assistant);

    // Debug never shows a key.
    for text in [format!("{op:?}"), format!("{asst:?}"), format!("{:?}", Client::new(op.clone(), "cli"))] {
        assert!(!text.contains(KEY_A) && !text.contains(KEY_B), "{text}");
        assert!(text.contains("hidden"), "{text}");
    }

    // The assistant's key somewhere else (`assistant_key`, relative to the settings file).
    let path = settings_in(
        dir.path(),
        json!({"runtime_dir": "run", "keys_dir": "keys", "assistant_key": "elsewhere/a.key"}),
    );
    write(&dir.path().join("elsewhere/a.key"), "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210");
    assert_eq!(find(&path, Key::Assistant).unwrap().key, "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210");

    // No keys folder: the older single api-token, the person's; no assistant's key.
    let old = tempfile::tempdir().unwrap();
    let path = settings_in(old.path(), json!({"runtime_dir": "run"}));
    write(&old.path().join("run/api-port"), "4568");
    write(&old.path().join("run/api-token"), KEY_B);
    let op = find(&path, Key::Operator).unwrap();
    assert_eq!((op.addr.port(), op.key.as_str()), (4568, KEY_B));
    let err = find(&path, Key::Assistant).unwrap_err();
    assert!(matches!(err, ClientError::NoAssistantKey), "{err:?}");
    assert!(err.to_string().contains("not set up"), "{err}");

    // IPv6 loopback.
    let path = settings_in(old.path(), json!({"runtime_dir": "run", "api": {"listen": "::1", "port": 9124}}));
    assert_eq!(find(&path, Key::Operator).unwrap().addr, "[::1]:4568".parse::<SocketAddr>().unwrap());

    // No api-port file: not running, whatever fixed port the settings give (something else
    // may listen there).
    std::fs::remove_file(old.path().join("run/api-port")).unwrap();
    for port in [9123, 0] {
        let path = settings_in(old.path(), json!({"runtime_dir": "run", "api": {"port": port}}));
        assert!(matches!(find(&path, Key::Operator), Err(ClientError::NotRunning(_))), "{port}");
    }
}

#[test]
fn listen_address_follows_what_the_settings_allow() {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("run/api-token"), KEY_A);
    write(&dir.path().join("run/api-port"), "5000");
    let at = |api: serde_json::Value| find(&settings_in(dir.path(), json!({"runtime_dir": "run", "api": api})), Key::Operator);

    // An address other computers can reach, without allow_lan: Aired does not listen there.
    for listen in ["192.168.1.5", "0.0.0.0", "::"] {
        let err = at(json!({"listen": listen})).unwrap_err();
        assert!(matches!(err, ClientError::NotInstalled(_)), "{listen}: {err:?}");
        assert!(err.to_string().contains("allow_lan"), "{err}");
    }
    // With allow_lan: that address; every address of the PC: its loopback.
    assert_eq!(at(json!({"listen": "192.168.1.5", "allow_lan": true})).unwrap().addr, "192.168.1.5:5000".parse::<SocketAddr>().unwrap());
    assert_eq!(at(json!({"listen": "0.0.0.0", "allow_lan": true})).unwrap().addr, "127.0.0.1:5000".parse::<SocketAddr>().unwrap());
    assert_eq!(at(json!({"listen": "::", "allow_lan": true})).unwrap().addr, "[::1]:5000".parse::<SocketAddr>().unwrap());
    // Not an address at all.
    assert!(matches!(at(json!({"listen": "localhost"})), Err(ClientError::NotInstalled(_))));
}

#[test]
fn no_settings_file_is_not_installed() {
    let dir = tempfile::tempdir().unwrap();
    let err = find(&dir.path().join("aired.json"), Key::Operator).unwrap_err();
    assert!(matches!(err, ClientError::NotInstalled(_)), "{err:?}");
    assert!(err.to_string().contains("not set up on this computer"), "{err}");

    // A settings file that is not JSON, or has no runtime_dir.
    for text in ["{nope", "{}", "{\"runtime_dir\": 5}", "{\"runtime_dir\": \"r\", \"api\": {\"port\": 70000}}"] {
        write(&dir.path().join("aired.json"), text);
        let err = find(&dir.path().join("aired.json"), Key::Operator).unwrap_err();
        assert!(matches!(err, ClientError::NotInstalled(_)), "{text}: {err:?}");
    }

    // Where the settings are looked for.
    assert_eq!(settings_path_from(Some("/x/aired.json".into())), PathBuf::from("/x/aired.json"));
    let default = settings_path_from(None);
    assert!(default.ends_with("aired.json"), "{}", default.display());
    assert_eq!(settings_path_from(Some("".into())), default);
}

#[test]
fn key_file_unreadable_is_key_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let path = settings_in(dir.path(), json!({"runtime_dir": "run", "keys_dir": "keys"}));
    write(&dir.path().join("run/api-port"), "4567");

    // Missing: Aired has not made it yet.
    let err = find(&path, Key::Operator).unwrap_err();
    assert!(matches!(err, ClientError::KeyUnreadable(_)), "{err:?}");
    assert!(err.to_string().contains("operator.key"), "{err}");

    // Not a key: its content is never repeated.
    write(&dir.path().join("keys/assistant.key"), "secret-but-not-a-key");
    let err = find(&path, Key::Assistant).unwrap_err();
    assert!(matches!(err, ClientError::KeyUnreadable(_)), "{err:?}");
    assert!(!err.to_string().contains("secret"), "{err}");

    // Not allowed to read it (root reads everything, so only checked as another user).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let key = dir.path().join("keys/operator.key");
        write(&key, KEY_A);
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&key).is_err() {
            let err = find(&path, Key::Operator).unwrap_err();
            assert!(matches!(err, ClientError::KeyUnreadable(_)), "{err:?}");
            assert!(err.to_string().contains("not allowed to read"), "{err}");
        }
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn nothing_listening_is_not_running() {
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    let found = Found::unchecked(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), KEY_A.to_owned(), Key::Operator);
    let err = Client::new(found, "cli").get("/api/v1/system").unwrap_err();
    assert!(matches!(err, ClientError::NotRunning(_)), "{err:?}");
    assert_eq!(
        err.to_string(),
        "Aired is not running on this computer (nothing answers on its address). Start it from the Aired icon, or restart the computer."
    );
}

#[test]
fn refusal_carries_status_code_and_message() {
    let api = FakeApi::start();
    let words = "An assistant can never stop a station. A person can press Stop on the Aired page.";
    api.answer("POST /api/v1/stations/wtst/commands", 403, json!({"error": words, "code": "never_for_assistant"}));
    api.answer("GET /api/v1/stations/nope/status", 404, json!({"error": "no such station"}));
    let client = Client::new(api.found(Key::Assistant), "mcp");

    let err = client.send("POST", "/api/v1/stations/wtst/commands", &json!({"command": "stop"})).unwrap_err();
    match &err {
        ClientError::Refused { status, code, message } => {
            assert_eq!((*status, code.as_deref(), message.as_str()), (403, Some("never_for_assistant"), words));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(err.to_string(), words);

    match client.get("/api/v1/stations/nope/status").unwrap_err() {
        ClientError::Refused { status: 404, code: None, message } => assert_eq!(message, "no such station"),
        other => panic!("{other:?}"),
    }

    // A wrong key: plain words, not the API's own.
    let mut wrong = api.found(Key::Operator);
    wrong.key = "f".repeat(64);
    let err = Client::new(wrong, "cli").get("/api/v1/system").unwrap_err();
    match &err {
        ClientError::Refused { status: 401, .. } => assert!(err.to_string().contains("did not accept"), "{err}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn slow_server_times_out_in_10_s() {
    assert_eq!(Limits::default(), Limits { connect: Duration::from_secs(2), answer: Duration::from_secs(10), answer_max: 64 * 1024 * 1024 });
    let (found, _head) = one_shot(|_s| thread::sleep(Duration::from_secs(3)));
    let client = Client::new(found, "cli").with_limits(Limits { answer: Duration::from_millis(300), ..Limits::default() });
    let started = Instant::now();
    let err = client.get("/api/v1/system").unwrap_err();
    assert!(matches!(err, ClientError::Timeout), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());

    // A server that answers a byte at a time still has to finish within the time.
    let (found, _head) = one_shot(|s| {
        for b in b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}" {
            if s.write_all(&[*b]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    let client = Client::new(found, "cli").with_limits(Limits { answer: Duration::from_millis(500), ..Limits::default() });
    assert!(matches!(client.get("/x"), Err(ClientError::Timeout)));
}

#[test]
fn huge_answer_is_refused() {
    // A length over the limit is refused before the body is read.
    let (found, _head) = one_shot(|s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000000\r\n\r\n{");
        thread::sleep(Duration::from_millis(500));
    });
    let started = Instant::now();
    let err = Client::new(found, "cli").get("/x").unwrap_err();
    assert!(matches!(err, ClientError::Protocol(_)), "{err:?}");
    assert!(err.to_string().contains("too large"), "{err}");
    assert!(started.elapsed() < Duration::from_millis(400));

    // No length: counted as it comes (limit shortened).
    let (found, _head) = one_shot(|s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n[");
        let _ = s.write_all(&[b'1'; 5000]);
    });
    let client = Client::new(found, "cli").with_limits(Limits { answer_max: 1000, ..Limits::default() });
    assert!(matches!(client.get("/x"), Err(ClientError::Protocol(m)) if m.contains("too large")));
}

#[test]
fn an_answer_that_is_not_json_is_protocol() {
    for answer in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello"[..],
        b"SSH-2.0-OpenSSH_9.6\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{}",
    ] {
        let (found, _head) = one_shot(move |s| {
            let _ = s.write_all(answer);
        });
        let err = Client::new(found, "cli").get("/x").unwrap_err();
        assert!(matches!(err, ClientError::Protocol(_)), "{:?}: {err:?}", String::from_utf8_lossy(answer));
    }
    // A refusal that is not JSON is still a refusal, in plain words.
    let (found, _head) = one_shot(|s| {
        let _ = s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\nbusy");
    });
    match Client::new(found, "cli").get("/x").unwrap_err() {
        ClientError::Refused { status: 503, code: None, message } => assert!(!message.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_request_is_what_the_api_expects() {
    let (found, head) = one_shot(|s| {
        let _ = s.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 15\r\n\r\n{\"waiting\":\"1\"}");
    });
    let port = found.addr.port();
    let (status, v) = Client::new(found, "mcp").send("POST", "/api/v1/stations/wtst/commands", &json!({"command": "skip"})).unwrap();
    assert_eq!((status, v), (202, json!({"waiting": "1"})));
    let head = head.recv().unwrap();
    assert!(head.starts_with("POST /api/v1/stations/wtst/commands HTTP/1.1\r\n"), "{head}");
    assert!(head.contains(&format!("\r\nHost: 127.0.0.1:{port}\r\n")), "{head}");
    assert!(head.contains(&format!("\r\nAuthorization: Bearer {KEY_A}\r\n")), "{head}");
    assert!(head.contains("\r\nConnection: close\r\n"), "{head}");
    assert!(head.contains("\r\nContent-Type: application/json\r\n"), "{head}");
    assert!(head.contains("\r\nUser-Agent: aired-client (mcp)\r\n"), "{head}");

    // A path that cannot go on a request line is refused before anything is sent.
    let client = Client::new(Found::unchecked(SocketAddr::from((Ipv4Addr::LOCALHOST, 9)), KEY_A.into(), Key::Operator), "cli");
    for bad in ["api/v1/system", "/a b", "/a\r\nX: y", "/ü", "/a#b", ""] {
        assert!(matches!(client.get(bad), Err(ClientError::Protocol(_))), "{bad:?}");
    }
    assert!(matches!(client.send("get it", "/x", &json!({})), Err(ClientError::Protocol(_))));
}

#[test]
fn the_query_is_percent_encoded() {
    assert_eq!(
        path_with_query("/api/v1/stations/wtst/library", &[("q", "Blue Monday & co/ü+%=?#"), ("limit", "5"), ("category", "")]).unwrap(),
        "/api/v1/stations/wtst/library?q=Blue%20Monday%20%26%20co%2F%C3%BC%2B%25%3D%3F%23&limit=5&category="
    );
    assert_eq!(path_with_query("/x", &[]).unwrap(), "/x");
    assert_eq!(path_with_query("/x", &[("a-b_c.d~", "A-Z_0.9~")]).unwrap(), "/x?a-b_c.d~=A-Z_0.9~");
    // The station refuses a name given twice; a key is never put in a query.
    assert!(matches!(path_with_query("/x", &[("q", "a"), ("q", "b")]), Err(ClientError::Protocol(_))));
    assert!(matches!(path_with_query("/x", &[("token", KEY_A)]), Err(ClientError::Protocol(m)) if !m.contains(KEY_A)));
    assert!(matches!(path_with_query("/x?y=1", &[("q", "a")]), Err(ClientError::Protocol(_))));

    // Through the fake: the path it saw is the encoded one.
    let api = FakeApi::start();
    api.answer("GET /api/v1/stations/wtst/library", 200, json!({"items": [], "more": false}));
    let client = Client::new(api.found(Key::Operator), "cli");
    let v = client.get_query("/api/v1/stations/wtst/library", &[("q", "Blue Monday"), ("limit", "5")]).unwrap();
    assert_eq!(v, json!({"items": [], "more": false}));
    assert_eq!(api.seen()[0].path, "/api/v1/stations/wtst/library?q=Blue%20Monday&limit=5");
    assert!(client.get_query("/api/v1/stations/wtst/library", &[("q", "a"), ("q", "b")]).is_err());
    assert_eq!(api.seen().len(), 1, "a refused query is never sent");
}

#[test]
fn fake_api_records_what_it_saw() {
    let api = FakeApi::start();
    api.answer("GET /api/v1/system", 200, json!({"setup_needed": true}));
    api.answer("POST /api/v1/stations/wtst/commands", 202, json!({"waiting_id": "w1"}));

    let person = Client::new(api.found(Key::Operator), "cli");
    let assistant = Client::new(api.found(Key::Assistant), "mcp");
    assert_ne!(api.found(Key::Operator).key, api.found(Key::Assistant).key);
    assert_eq!(person.get("/api/v1/system").unwrap(), json!({"setup_needed": true}));
    let body = json!({"command": "skip", "reason": "test"});
    assert_eq!(assistant.send("POST", "/api/v1/stations/wtst/commands", &body).unwrap(), (202, json!({"waiting_id": "w1"})));
    // Nothing set for it: 404, as the API says.
    assert!(matches!(person.get("/api/v1/nothing"), Err(ClientError::Refused { status: 404, .. })));
    // A key the fake does not know: 401, not recorded.
    let mut wrong = api.found(Key::Operator);
    wrong.key = "e".repeat(64);
    assert!(matches!(Client::new(wrong, "cli").get("/api/v1/system"), Err(ClientError::Refused { status: 401, .. })));

    let seen = api.seen();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str(), seen[0].key, &seen[0].body), ("GET", "/api/v1/system", Key::Operator, &Value::Null));
    assert_eq!((seen[1].method.as_str(), seen[1].path.as_str(), seen[1].key, &seen[1].body), ("POST", "/api/v1/stations/wtst/commands", Key::Assistant, &body));
    assert_eq!(seen[2].path, "/api/v1/nothing");
}

#[test]
fn fake_api_binds_loopback_and_stops_on_drop() {
    let api = FakeApi::start();
    let addr = api.found(Key::Operator).addr;
    assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(addr.port(), 0);
    let started = Instant::now();
    drop(api);
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert!(std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err(), "still listening after drop");
}

#[test]
fn every_error_reads_plainly() {
    let errors = [
        ClientError::NotInstalled("Aired is not set up on this computer.".into()),
        ClientError::NotRunning("127.0.0.1:8787".into()),
        ClientError::KeyUnreadable("The key cannot be read.".into()),
        ClientError::NoAssistantKey,
        ClientError::Timeout,
        ClientError::Protocol("The answer could not be read.".into()),
    ];
    let mut texts: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
    for t in &texts {
        assert!(t.ends_with('.'), "{t:?}");
    }

    // The real messages, from each way find() and the client can fail.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("aired.json");
    texts.push(find(&path, Key::Operator).unwrap_err().to_string());
    for settings in [
        "{nope".to_string(),
        "{}".to_string(),
        json!({"runtime_dir": "run", "api": {"listen": "10.0.0.1"}}).to_string(),
        json!({"runtime_dir": "run", "api": {"listen": "x"}}).to_string(),
        json!({"runtime_dir": "run", "api": {"port": 0}}).to_string(),
        json!({"runtime_dir": "run", "keys_dir": "keys"}).to_string(),
    ] {
        write(&path, &settings);
        write(&dir.path().join("run/.keep"), "");
        texts.push(find(&path, Key::Operator).unwrap_err().to_string());
        if let Err(e) = find(&path, Key::Assistant) {
            texts.push(e.to_string());
        }
    }
    texts.push(path_with_query("/x", &[("a", "1"), ("a", "2")]).unwrap_err().to_string());
    texts.push(path_with_query("/x", &[("token", "1")]).unwrap_err().to_string());
    let client = Client::new(Found::unchecked(SocketAddr::from((Ipv4Addr::LOCALHOST, 9)), KEY_A.into(), Key::Operator), "cli");
    texts.push(client.get("no slash").unwrap_err().to_string());
    let api = FakeApi::start();
    let mut wrong = api.found(Key::Operator);
    wrong.key = "e".repeat(64);
    texts.push(Client::new(wrong, "cli").get("/x").unwrap_err().to_string());
    let (found, _head) = one_shot(|s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
    });
    texts.push(Client::new(found, "cli").get("/x").unwrap_err().to_string());

    let banned = ["segment", "ring", "block", "playhead", "heartbeat", "supervisor", "token", "principal", "http", "tcp"];
    for text in &texts {
        // File names are named as they are on disk.
        let text = &text.replace("api-token", "FILE");
        for word in text.split(|c: char| !c.is_alphanumeric()).map(str::to_lowercase) {
            assert!(!banned.contains(&word.as_str()), "{word:?} in {text:?}");
        }
        assert!(!text.contains("Error") && !text.contains("::"), "{text:?}");
    }
}

/// Something else on the port (Aired stopped, the port taken since) never gets the key: the
/// client sends it only while the supervisor holds its lock.
#[test]
fn the_key_goes_only_to_a_running_aired() {
    let dir = tempfile::tempdir().unwrap();
    let path = settings_in(dir.path(), json!({"runtime_dir": "run"}));
    write(&dir.path().join("run/api-token"), KEY_A);
    let ask = |answer: &'static [u8]| {
        let (found_at, head) = one_shot(move |s| {
            let _ = s.write_all(answer);
        });
        write(&dir.path().join("run/api-port"), &found_at.addr.port().to_string());
        let found = find(&path, Key::Operator).unwrap();
        (Client::new(found, "cli").get("/api/v1/system"), head)
    };
    // No lock file at all, then a lock file nobody holds: not running, and nothing was sent.
    for lock in [false, true] {
        if lock {
            write(&dir.path().join("run/aired-station.lock"), "123\n");
        }
        let (r, head) = ask(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        assert!(matches!(r, Err(ClientError::NotRunning(_))), "{r:?}");
        assert!(head.recv_timeout(Duration::from_millis(300)).is_err(), "something was sent to a stranger");
    }
    // The supervisor holds it (as an exclusive lock, as it does): the request goes.
    #[cfg(unix)]
    {
        let held = std::fs::File::options().read(true).write(true).open(dir.path().join("run/aired-station.lock")).unwrap();
        held.lock().unwrap();
        let (r, head) = ask(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        assert_eq!(r.unwrap(), json!({}));
        assert!(head.recv().unwrap().contains(KEY_A));
        drop(held);
    }
}

/// A `Found` pointed elsewhere by hand is refused before anything is sent; one the settings
/// allow (`allow_lan`) is not refused for that.
#[test]
fn the_key_goes_only_to_this_computer_unless_the_settings_allow_it() {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("run/api-token"), KEY_A);
    write(&dir.path().join("run/api-port"), "5000");
    let path = settings_in(dir.path(), json!({"runtime_dir": "run"}));
    let mut found = find(&path, Key::Operator).unwrap();
    found.addr = "10.0.0.1:5000".parse().unwrap();
    let err = Client::new(found, "cli").get("/api/v1/system").unwrap_err();
    assert!(matches!(&err, ClientError::Protocol(m) if m.contains("not this computer")), "{err:?}");
    // Allowed by the settings: it goes on to the next check (here, no Aired holds the lock).
    let path = settings_in(dir.path(), json!({"runtime_dir": "run", "api": {"listen": "10.0.0.1", "allow_lan": true}}));
    let found = find(&path, Key::Operator).unwrap();
    assert!(matches!(Client::new(found, "cli").get("/api/v1/system"), Err(ClientError::NotRunning(_))));
}

/// The API's words are shown as text: cut to 300 characters, control characters (line breaks,
/// terminal escapes) made spaces; the same for the code.
#[test]
fn refusal_words_are_capped_and_cleaned() {
    let long = format!("Not done.\u{1b}[31m red\nline {}", "x".repeat(2000));
    let body = json!({"error": long, "code": "odd\u{7}code"}).to_string();
    let answer: &'static [u8] =
        Box::leak(format!("HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes().into_boxed_slice());
    let (found, _head) = one_shot(move |s| {
        let _ = s.write_all(answer);
    });
    match Client::new(found, "cli").get("/x").unwrap_err() {
        ClientError::Refused { status: 403, code, message } => {
            assert_eq!(message.chars().count(), 300);
            assert!(message.starts_with("Not done. [31m red line x"), "{message}");
            assert!(!message.chars().any(char::is_control));
            assert_eq!(code.as_deref(), Some("odd code"));
        }
        other => panic!("{other:?}"),
    }
}

/// Key, port and settings files are small plain files: a folder, a huge file or (Unix) a pipe
/// is refused at once, never read whole or waited on.
#[test]
fn files_are_read_small_and_plain() {
    let dir = tempfile::tempdir().unwrap();
    let path = settings_in(dir.path(), json!({"runtime_dir": "run", "keys_dir": "keys"}));
    write(&dir.path().join("run/api-port"), "4567");
    std::fs::create_dir_all(dir.path().join("keys/operator.key")).unwrap();
    assert!(matches!(find(&path, Key::Operator), Err(ClientError::KeyUnreadable(_))));
    write(&dir.path().join("keys/assistant.key"), &"a".repeat(1 << 20));
    assert!(matches!(find(&path, Key::Assistant), Err(ClientError::KeyUnreadable(_))));
    #[cfg(unix)]
    {
        let fifo = dir.path().join("pipe");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let path = settings_in(dir.path(), json!({"runtime_dir": "run", "keys_dir": "keys", "assistant_key": "pipe"}));
        let started = Instant::now();
        assert!(matches!(find(&path, Key::Assistant), Err(ClientError::KeyUnreadable(_))));
        assert!(started.elapsed() < Duration::from_secs(2));
        // A settings file that is a pipe.
        let started = Instant::now();
        assert!(matches!(find(&fifo, Key::Operator), Err(ClientError::NotInstalled(_))));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    // A huge settings file.
    let big = dir.path().join("big.json");
    write(&big, &" ".repeat(2 << 20));
    assert!(matches!(find(&big, Key::Operator), Err(ClientError::NotInstalled(_))));
}

/// The lock is Aired's only when root or the owner of Aired's settings or keys folder owns it:
/// another account's lock file, held, is not taken as Aired running.
#[test]
fn a_lock_file_of_another_user_is_not_aireds() {
    assert!(lock_owner_trusted(0, &[]));
    assert!(lock_owner_trusted(1000, &[0, 1000]));
    assert!(!lock_owner_trusted(1001, &[0, 1000]));
    assert!(!lock_owner_trusted(1001, &[]));
}
