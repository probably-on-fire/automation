//! A stand-in for Aired's control API, for tests (feature `fake`): it listens on 127.0.0.1
//! (a free port), knows two keys of its own, answers what it was told to and records what it
//! was asked. It stops, and its thread ends, when it is dropped.
//!
//! What it checks, as the API does: a key (`Authorization: Bearer`); without one of its two
//! keys it answers 401 and records nothing. A request nobody set an answer for is answered
//! 404 `{"error": "no such route"}` (and recorded). It holds no rule about who may do what:
//! a test sets the answer the real API would give.

use crate::{Found, Key};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// One request the fake answered with a key it knows.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub method: String,
    /// The path as sent, with its query (still encoded).
    pub path: String,
    /// Whose key it carried.
    pub key: Key,
    /// The body as JSON (`Null` when there was none, or it was not JSON).
    pub body: Value,
}

#[derive(Default)]
struct State {
    answers: HashMap<String, (u16, Value)>,
    seen: Vec<Seen>,
}

/// See the module docs.
pub struct FakeApi {
    addr: SocketAddr,
    operator: String,
    assistant: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for FakeApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeApi").field("addr", &self.addr).field("keys", &"(hidden)").finish()
    }
}

impl FakeApi {
    /// Listens on 127.0.0.1, port 0 (a free one). Panics if it cannot (a test cannot go on).
    pub fn start() -> FakeApi {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("the fake API could not listen on 127.0.0.1");
        listener.set_nonblocking(true).expect("the fake API could not set its listener non-blocking");
        let addr = listener.local_addr().expect("the fake API has no address");
        // Two keys from the system's random source, as Aired makes its own.
        let key = || {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).expect("the fake API could not get random bytes");
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        let (operator, assistant) = (key(), key());
        assert_ne!(operator, assistant);
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (state, stop) = (state.clone(), stop.clone());
            let keys = (operator.clone(), assistant.clone());
            std::thread::Builder::new()
                .name("fake-api".into())
                .spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let _ = serve(stream, &keys, &state);
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                            Err(_) => std::thread::sleep(Duration::from_millis(5)),
                        }
                    }
                })
                .expect("the fake API could not start its thread")
        };
        FakeApi { addr, operator, assistant, state, stop, thread: Some(thread) }
    }

    /// From now on, answer `method_and_path` (such as `"GET /api/v1/system"`) with `status`
    /// and `body`. The path is matched with its query first, then without it.
    pub fn answer(&self, method_and_path: &str, status: u16, body: Value) {
        self.lock().answers.insert(method_and_path.to_owned(), (status, body));
    }

    /// Where the fake is, with its key for `which`.
    pub fn found(&self, which: Key) -> Found {
        let key = match which {
            Key::Operator => self.operator.clone(),
            Key::Assistant => self.assistant.clone(),
        };
        Found::unchecked(self.addr, key, which)
    }

    /// What it has been asked, in order.
    pub fn seen(&self) -> Vec<Seen> {
        self.lock().seen.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for FakeApi {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

const READ_MAX: usize = 1024 * 1024;

/// Reads one request and answers it.
fn serve(mut stream: TcpStream, keys: &(String, String), state: &Mutex<State>) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let head_len = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 || buf.len() > READ_MAX {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_len]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, target) = (first.next().unwrap_or("").to_owned(), first.next().unwrap_or("").to_owned());
    let mut length = 0usize;
    let mut bearer = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        if name.trim().eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap_or(0).min(READ_MAX);
        }
        if name.trim().eq_ignore_ascii_case("authorization") {
            // `Bearer` in any case, as the API takes it.
            bearer = value.trim().split_once(' ').filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer")).map(|(_, k)| k.trim().to_owned());
        }
    }
    let mut body = buf.split_off(head_len);
    while body.len() < length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let key = match bearer.as_deref() {
        Some(k) if k == keys.0 => Some(Key::Operator),
        Some(k) if k == keys.1 => Some(Key::Assistant),
        _ => None,
    };
    let (status, answer) = match key {
        None => (401, json!({"error": "this needs a key"})),
        Some(key) => {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
            st.seen.push(Seen { method: method.clone(), path: target.clone(), key, body });
            let bare = target.split('?').next().unwrap_or("");
            st.answers
                .get(&format!("{method} {target}"))
                .or_else(|| st.answers.get(&format!("{method} {bare}")))
                .cloned()
                .unwrap_or((404, json!({"error": "no such route"})))
        }
    };
    let text = answer.to_string();
    let out = format!(
        "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(out.as_bytes())?;
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}
