//! The mock's own small HTTP server, built the way `aired-station`'s is (`std::net`, one
//! thread per connection, one request per connection, every limit checked before anything
//! else) and answering the control API's routes as the station does: the same `Host` rule
//! (421), the same key rule (401 with `WWW-Authenticate: Bearer`; the key as `?token=` on the
//! live status route only), the same 404, 405, 400, 411, 413, 431 and 408 answers and
//! sentences, the same headers on every answer.
//!
//! Beside the API it serves `/mock` (the page of pretend troubles and its
//! `POST /mock/scenario/<name>` routes), `/app/` (the app's browser build, from `--app-dir`),
//! and `/` (the station's own status page, built in from `aired-station`).
//!
//! What a scenario does to connections happens here: while connections are refused, every
//! request but the `/mock` page's is read and the connection closed with no answer; while
//! answers are slow, every answer but the `/mock` page's is held back.

use crate::clock::{Clock, floor_ms};
use crate::command::{parse_date, valid_station_id};
use crate::app;
use crate::pages;
use crate::station::date_text;
use crate::world::{BACK_TO_NORMAL, Bell, World};
use crate::ws;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The largest request body taken.
pub const BODY_MAX: u64 = 64 * 1024;
/// The largest request line and headers taken.
pub const HEAD_MAX: usize = 16 * 1024;
/// Connections served at once; the next are answered 503.
pub const MAX_IN_SERVICE: usize = 16;
/// The request line and headers must arrive within this of the connection.
pub const HEAD_TIMEOUT: Duration = Duration::from_secs(2);
/// The whole request must arrive within this.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Each write of an answer must go through within this.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// What the page's answer allows (the same as `aired-station`'s page): its own inline script
/// and styles, calls to this server, nothing from anywhere else.
pub const PAGE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
/// What the app's files are served with (contract section 5).
/// Everything under `/app/`: the app's browser build needs WebAssembly (`'wasm-unsafe-eval'`)
/// and inline styles (Flutter's own style hashes change with each version); scripts only from
/// this mock. The smallest policy the app runs under, as measured by the board's builder. The
/// API, `/` and `/mock` keep the stricter [`PAGE_CSP`].
pub const APP_CSP: &str = "default-src 'self'; connect-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'";

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What every thread of the server shares.
pub struct Shared {
    pub world: Mutex<World>,
    pub clock: Arc<Clock>,
    pub token: String,
    pub bell: Bell,
    pub stop: AtomicBool,
    pub port: u16,
    pub app_dir: Option<PathBuf>,
    in_service: AtomicUsize,
    pub ws_counts: Mutex<(usize, HashMap<String, usize>)>,
    /// Every thread started (pruned of the finished ones as new ones start).
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// Threads still running.
    pub live: AtomicUsize,
}

impl Shared {
    pub fn new(world: World, clock: Arc<Clock>, token: String, port: u16, app_dir: Option<PathBuf>) -> Shared {
        Shared {
            world: Mutex::new(world),
            clock,
            token,
            bell: Bell::default(),
            stop: AtomicBool::new(false),
            port,
            app_dir,
            in_service: AtomicUsize::new(0),
            ws_counts: Mutex::default(),
            threads: Mutex::default(),
            live: AtomicUsize::new(0),
        }
    }

    /// The world, moved on to now (the bell rung if its alarms changed).
    pub fn world_now(&self) -> MutexGuard<'_, World> {
        let mut w = lock(&self.world);
        if w.advance(self.clock.now()) {
            self.bell.ring();
        }
        w
    }

    /// Takes back every thread that has finished; the ones still running.
    pub fn join_finished(&self) -> usize {
        let mut t = lock(&self.threads);
        let (done, running): (Vec<_>, Vec<_>) = t.drain(..).partition(JoinHandle::is_finished);
        *t = running;
        for h in done {
            let _ = h.join();
        }
        t.len()
    }
}

/// Counts a thread as live until dropped.
struct Live(Arc<Shared>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Starts `f` on a thread of its own, counted and kept for joining.
pub fn spawn(shared: &Arc<Shared>, name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    shared.join_finished();
    shared.live.fetch_add(1, Ordering::SeqCst);
    let live = Live(shared.clone());
    match std::thread::Builder::new().name(name.to_owned()).spawn(move || {
        let _live = live;
        f();
    }) {
        Ok(h) => {
            lock(&shared.threads).push(h);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Accepts until the stop: each connection on its own thread (503 at once over
/// [`MAX_IN_SERVICE`]).
pub fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>) {
    loop {
        let accepted = listener.accept();
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok((stream, _)) = accepted else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        if shared.in_service.fetch_add(1, Ordering::SeqCst) >= MAX_IN_SERVICE {
            shared.in_service.fetch_sub(1, Ordering::SeqCst);
            let mut stream = stream;
            let _ = write_reply(&mut stream, Reply::error(503, "the control API is busy; try again in a moment"));
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let s = shared.clone();
        let started = spawn(shared, "mock-conn", move || {
            let slot = Slot(s.clone());
            let _ = catch_unwind(AssertUnwindSafe(|| serve_connection(stream, &s, slot)));
        });
        if started.is_err() {
            shared.in_service.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// A connection's place in service, given back when dropped.
struct Slot(Arc<Shared>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.in_service.fetch_sub(1, Ordering::SeqCst);
    }
}

// --- reading a request ------------------------------------------------------------------------

/// One request as read.
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn is_mock_page(&self) -> bool {
        self.path == "/mock" || self.path.starts_with("/mock/")
    }
}

enum Refused {
    Status(u16, &'static str),
    Gone,
}

const LATE: Refused = Refused::Status(408, "the request did not arrive in time");
const BAD: Refused = Refused::Status(400, "the request is not well-formed HTTP");
const HEAD_TOO_LARGE: Refused = Refused::Status(431, "the request line and headers are larger than 16 KB");

fn read_some(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant, stop: &AtomicBool) -> Result<usize, Refused> {
    loop {
        let rest = deadline.saturating_duration_since(Instant::now());
        if rest.is_zero() {
            return Err(LATE);
        }
        if stop.load(Ordering::SeqCst) {
            return Err(Refused::Gone);
        }
        // In slices, so a stop is seen.
        stream.set_read_timeout(Some(rest.min(Duration::from_millis(200)))).map_err(|_| Refused::Gone)?;
        match stream.read(buf) {
            Ok(0) => return Err(Refused::Gone),
            Ok(n) => return Ok(n),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(_) => return Err(Refused::Gone),
        }
    }
}

fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_head(head: &[u8]) -> Result<HttpRequest, Refused> {
    if head.len() > HEAD_MAX {
        return Err(HEAD_TOO_LARGE);
    }
    let head = std::str::from_utf8(head).map_err(|_| BAD)?;
    if !head.bytes().all(|b| b == b'\r' || b == b'\n' || b == b'\t' || (0x20..0x7f).contains(&b)) {
        return Err(BAD);
    }
    let mut lines = head.split("\r\n");
    let parts: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
    let [method, target, version] = parts[..] else { return Err(BAD) };
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) || !target.starts_with('/') {
        return Err(BAD);
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(Refused::Status(505, "only HTTP/1.0 and HTTP/1.1 are spoken here"));
    }
    let token_char = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    let mut headers = Vec::new();
    for l in lines {
        let Some((name, value)) = l.split_once(':') else { return Err(BAD) };
        if name.is_empty() || !name.bytes().all(token_char) {
            return Err(BAD);
        }
        headers.push((name.to_owned(), value.trim_matches([' ', '\t']).to_owned()));
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), Some(q.to_owned())),
        None => (target.to_owned(), None),
    };
    Ok(HttpRequest { method: method.to_owned(), path, query, headers, body: Vec::new() })
}

fn read_request(stream: &mut TcpStream, stop: &AtomicBool) -> Result<HttpRequest, Refused> {
    let accepted = Instant::now();
    let (head_by, body_by) = (accepted + HEAD_TIMEOUT, accepted + READ_TIMEOUT);
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = head_end(&buf) {
            break i;
        }
        if buf.len() > HEAD_MAX {
            return Err(HEAD_TOO_LARGE);
        }
        let n = read_some(stream, &mut chunk, head_by, stop)?;
        buf.extend_from_slice(&chunk[..n]);
    };
    let mut req = parse_head(&buf[..end])?;
    if req.header("Transfer-Encoding").is_some() {
        return Err(Refused::Status(411, "send the body with a Content-Length (chunked bodies are not taken)"));
    }
    let lengths: Vec<&str> = req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Content-Length")).map(|(_, v)| v.as_str()).collect();
    let length = match lengths[..] {
        [] => None,
        [v] if !v.is_empty() && v.len() <= 19 && v.bytes().all(|b| b.is_ascii_digit()) => v.parse::<u64>().ok(),
        _ => return Err(Refused::Status(400, "the Content-Length is not a number of bytes")),
    };
    let length = match (length, req.method.as_str()) {
        (Some(n), _) => n,
        (None, "POST" | "PUT" | "PATCH") => return Err(Refused::Status(411, "send the body with a Content-Length")),
        (None, _) => 0,
    };
    if length > BODY_MAX {
        return Err(Refused::Status(413, "the request body is larger than 64 KB"));
    }
    let length = usize::try_from(length).unwrap_or(0);
    let mut body: Vec<u8> = buf[end + 4..].to_vec();
    body.truncate(length);
    while body.len() < length {
        let want = (length - body.len()).min(chunk.len());
        let n = read_some(stream, &mut chunk[..want], body_by, stop)?;
        body.extend_from_slice(&chunk[..n]);
    }
    req.body = body;
    Ok(req)
}

// --- answering --------------------------------------------------------------------------------

pub enum Reply {
    Json { status: u16, body: Value, extra: Vec<(&'static str, String)>, length: bool },
    Html { status: u16, body: String, csp: &'static str },
    /// A file of the app: the open handle, its length when opened.
    File { file: std::fs::File, len: u64, content_type: &'static str },
    /// To this path (301).
    Redirect(&'static str),
    /// The live status, to be upgraded (`accept`: the `Sec-WebSocket-Accept`).
    Upgrade { station: String, accept: String },
    /// No answer: the connection is closed.
    Drop,
}

impl Reply {
    pub fn ok(body: Value) -> Reply {
        Reply::Json { status: 200, body, extra: Vec::new(), length: true }
    }

    pub fn json(status: u16, body: Value) -> Reply {
        Reply::Json { status, body, extra: Vec::new(), length: true }
    }

    pub fn error(status: u16, why: impl Into<String>) -> Reply {
        let extra = if status == 401 { vec![("WWW-Authenticate", "Bearer".to_owned())] } else { Vec::new() };
        let why: String = why.into().chars().take(300).collect();
        Reply::Json { status, body: json!({"error": why}), extra, length: true }
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        421 => "Misdirected Request",
        422 => "Unprocessable Content",
        426 => "Upgrade Required",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "Unknown",
    }
}

fn head(status: u16, content_type: &str, length: Option<usize>, extra: &[(&str, String)]) -> String {
    let mut h = format!("HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\n", reason_phrase(status));
    if let Some(n) = length {
        h.push_str(&format!("Content-Length: {n}\r\n"));
    }
    h.push_str("Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n");
    for (k, v) in extra {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    h
}

fn write_reply(stream: &mut TcpStream, reply: Reply) -> io::Result<()> {
    let out = match reply {
        Reply::Json { status, body, extra, length } => {
            let body = body.to_string();
            let mut out = head(status, "application/json", length.then_some(body.len()), &extra).into_bytes();
            out.extend_from_slice(body.as_bytes());
            out
        }
        Reply::Html { status, body, csp } => {
            let extra = [("Content-Security-Policy", csp.to_owned()), ("Referrer-Policy", "no-referrer".to_owned())];
            let mut out = head(status, "text/html; charset=utf-8", Some(body.len()), &extra).into_bytes();
            out.extend_from_slice(body.as_bytes());
            out
        }
        Reply::File { file, len, content_type } => {
            // Streamed from the one handle opened, never more than the length it had then.
            let extra = [("Content-Security-Policy", APP_CSP.to_owned()), ("Referrer-Policy", "no-referrer".to_owned())];
            let n = usize::try_from(len).unwrap_or(usize::MAX);
            stream.write_all(head(200, content_type, Some(n), &extra).as_bytes())?;
            let sent = io::copy(&mut io::Read::take(file, len), stream)?;
            if sent != len {
                // The file shrank while it was sent: the answer cannot be finished.
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the file shrank while it was sent"));
            }
            return stream.flush();
        }
        Reply::Redirect(to) => head(301, "text/plain; charset=utf-8", Some(0), &[("Location", to.to_owned())]).into_bytes(),
        Reply::Upgrade { .. } | Reply::Drop => return Ok(()),
    };
    stream.write_all(&out)?;
    stream.flush()
}

/// Sleeps `d` in slices, giving up at the stop.
fn pause(d: Duration, stop: &AtomicBool) {
    let end = Instant::now() + d;
    while !stop.load(Ordering::SeqCst) {
        let rest = end.saturating_duration_since(Instant::now());
        if rest.is_zero() {
            return;
        }
        std::thread::sleep(rest.min(Duration::from_millis(50)));
    }
}

/// Reads and answers one request.
fn serve_connection(mut stream: TcpStream, shared: &Arc<Shared>, slot: Slot) {
    let req = match read_request(&mut stream, &shared.stop) {
        Ok(r) => r,
        Err(Refused::Status(code, why)) => {
            if !refusing(shared) {
                let _ = write_reply(&mut stream, Reply::error(code, why));
            }
            finish(stream);
            return;
        }
        Err(Refused::Gone) => return,
    };
    let mock_page = req.is_mock_page();
    if !mock_page && refusing(shared) {
        // "Connection dropped": closed with no answer.
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let delay = if mock_page { 0 } else { shared.world_now().net.http_delay_ms };
    let reply = catch_unwind(AssertUnwindSafe(|| route(&req, shared)))
        .unwrap_or_else(|_| Reply::error(500, "the mock failed while answering this request; it is still running"));
    if delay > 0 {
        pause(Duration::from_millis(delay), &shared.stop);
    }
    match reply {
        Reply::Upgrade { station, accept } => {
            let Some(ticket) = ws::reserve(shared, &station) else {
                let _ = write_reply(&mut stream, Reply::error(503, ws::full_why(shared, &station)));
                finish(stream);
                return;
            };
            let head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
            if stream.write_all(head.as_bytes()).and_then(|()| stream.flush()).is_ok() {
                // Out of the service slots.
                drop(slot);
                ws::serve(stream, shared, &station, ticket);
            }
        }
        Reply::Drop => {
            let _ = stream.shutdown(Shutdown::Both);
        }
        other => {
            let _ = write_reply(&mut stream, other);
            finish(stream);
        }
    }
}

fn refusing(shared: &Shared) -> bool {
    lock(&shared.world).refusing(shared.clock.now())
}

/// Ends a connection: no more writes, and what the client still sends is read and dropped for
/// a moment (so a refused body does not reset the connection before the answer is read).
fn finish(mut stream: TcpStream) {
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    let end = Instant::now() + Duration::from_millis(200);
    let mut buf = [0u8; 16 * 1024];
    let mut left = 256 * 1024usize;
    while left > 0 {
        let rest = end.saturating_duration_since(Instant::now());
        if rest.is_zero() || stream.set_read_timeout(Some(rest)).is_err() {
            break;
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n),
        }
    }
}

// --- the rules every route shares ---------------------------------------------------------------

/// The names the mock answers to (it listens on 127.0.0.1 only).
const HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

/// Whether `host` (a `Host` header's value: a name with no port or `port`) is this PC.
pub fn host_name_allowed(host: &str, port: u16) -> bool {
    let host = host.to_ascii_lowercase();
    let name = match host.rsplit_once(':') {
        Some((name, p)) if !name.is_empty() && (name.starts_with('[') == name.ends_with(']')) && !p.contains(']') => {
            if p != port.to_string() {
                return false;
            }
            name
        }
        _ => host.as_str(),
    };
    HOSTS.contains(&name)
}

/// The key: `Authorization: Bearer <key>`, or on the live status route `?token=<key>`;
/// compared in constant time.
fn authorized(req: &HttpRequest, token: &str) -> bool {
    let bearer = req
        .header("Authorization")
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, given)| given.trim_start_matches(' '));
    if bearer.is_some_and(|given| same_token(given, token)) {
        return true;
    }
    events_route(req) && query_token(req).is_some_and(|given| same_token(given, token))
}

fn events_route(req: &HttpRequest) -> bool {
    let p: Vec<&str> = req.path.split('/').collect();
    matches!(p[..], ["", "api", "v1", "stations", _, "events"])
}

fn query_token(req: &HttpRequest) -> Option<&str> {
    let mut found = None;
    for pair in req.query.as_deref().unwrap_or("").split('&') {
        if let Some(("token", v)) = pair.split_once('=') {
            if found.replace(v).is_some() {
                return None;
            }
        }
    }
    found
}

fn same_token(given: &str, token: &str) -> bool {
    let (a, b) = (given.as_bytes(), token.as_bytes());
    let mut diff = u8::from(a.len() != b.len());
    for (i, t) in b.iter().enumerate() {
        diff |= a.get(i).copied().unwrap_or(0) ^ t;
    }
    diff == 0
}

/// The query's `key=value` pairs (not decoded); None when a key is not one of `allowed` or
/// comes twice.
fn query(req: &HttpRequest, allowed: &[&str]) -> Option<HashMap<String, String>> {
    let mut out = HashMap::new();
    let Some(q) = req.query.as_deref().filter(|q| !q.is_empty()) else { return Some(out) };
    for pair in q.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if !allowed.contains(&k) || out.insert(k.to_owned(), v.to_owned()).is_some() {
            return None;
        }
    }
    Some(out)
}

fn method_not_allowed(allow: &str) -> Reply {
    Reply::Json { status: 405, body: json!({"error": format!("this route answers {allow} only")}), extra: vec![("Allow", allow.to_owned())], length: true }
}

/// A route of this contract that this Aired does not carry out yet (contract section 5).
fn not_built() -> Reply {
    Reply::json(501, json!({"error": "This Aired cannot do that yet.", "code": "not_built"}))
}

fn no_such_route() -> Reply {
    Reply::error(404, "no such route")
}

// --- the routes ----------------------------------------------------------------------------------

/// What the mock does at a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    /// A route of Aired as built today, answered as aired-station answers it.
    Built,
    /// A route the contract adds that this mock does not carry out: 501 "not built".
    NotBuilt,
    /// A route the contract adds that the mock carries out before any station does.
    MockOnly,
    /// One of the mock's own pages (`/mock`, `/app/`) or the station page (`/`).
    Page,
}

/// One route the mock answers. Every request is routed through [`ROUTES`]: a route that is
/// not listed here is not answered (404 "no such route"), so this list is the whole of what
/// the mock serves, and `tests/drift.rs` checks it has a row for each.
#[derive(Debug, Clone, Copy)]
pub struct RouteDef {
    /// The name the tests use for it.
    pub name: &'static str,
    /// The path, by `/`-parts: `*` stands for any one part (a station, an id), `**` for the
    /// rest of the path.
    pub path: &'static [&'static str],
    pub methods: &'static [&'static str],
    pub kind: RouteKind,
    /// Whether it needs the key.
    pub key: bool,
}

impl RouteDef {
    /// Whether `segments` (the path split at `/`, the empty part before the first `/`
    /// left out) is this route's path.
    pub fn matches(&self, segments: &[&str]) -> bool {
        let mut i = 0;
        for want in self.path {
            if *want == "**" {
                return i < segments.len();
            }
            match segments.get(i) {
                Some(got) if *want == "*" || got == want => i += 1,
                _ => return false,
            }
        }
        i == segments.len()
    }

    /// A path of this route, with `wxyz-fm` and `x1` for its free parts.
    pub fn example_path(&self) -> String {
        let parts: Vec<&str> = self
            .path
            .iter()
            .enumerate()
            .map(|(i, p)| match *p {
                "*" if self.path.get(i.wrapping_sub(1)) == Some(&"stations") => "wxyz-fm",
                "*" if self.path.get(i.wrapping_sub(1)) == Some(&"scenario") => "back-to-normal",
                "*" => "x1",
                "**" => "index.html",
                other => other,
            })
            .collect();
        format!("/{}", parts.join("/"))
    }
}

macro_rules! r {
    ($name:literal, [$($p:literal),*], [$($m:literal),*], $kind:ident, $key:literal) => {
        RouteDef { name: $name, path: &[$($p),*], methods: &[$($m),*], kind: RouteKind::$kind, key: $key }
    };
}

/// Every route the mock answers.
pub const ROUTES: &[RouteDef] = &[
    // Pages, without the key.
    r!("page", [], ["GET"], Page, false),
    r!("app-redirect", ["app"], ["GET"], Page, false),
    r!("app-files", ["app", "**"], ["GET"], Page, false),
    r!("mock-page", ["mock"], ["GET"], Page, false),
    r!("mock-state", ["mock", "state"], ["GET"], Page, false),
    r!("mock-scenario", ["mock", "scenario", "*"], ["POST"], Page, false),
    // Built today.
    r!("stations", ["api", "v1", "stations"], ["GET"], Built, true),
    r!("status", ["api", "v1", "stations", "*", "status"], ["GET"], Built, true),
    r!("log", ["api", "v1", "stations", "*", "log"], ["GET"], Built, true),
    r!("aired", ["api", "v1", "stations", "*", "aired"], ["GET"], Built, true),
    r!("alarms", ["api", "v1", "stations", "*", "alarms"], ["GET"], Built, true),
    r!("audit", ["api", "v1", "stations", "*", "audit"], ["GET"], Built, true),
    r!("commands", ["api", "v1", "stations", "*", "commands"], ["POST"], Built, true),
    r!("events", ["api", "v1", "stations", "*", "events"], ["GET"], Built, true),
    // New for the app (contract section 5): "me" and Plan 4's "system" are answered by the
    // mock (MockOnly), the rest are "not built" unless marked MockOnly.
    r!("me", ["api", "v1", "me"], ["GET"], MockOnly, true),
    r!("system", ["api", "v1", "system"], ["GET"], MockOnly, true),
    r!("pairing-claim", ["api", "v1", "pairing", "claim"], ["POST"], NotBuilt, false),
    r!("pairing", ["api", "v1", "pairing"], ["POST"], NotBuilt, true),
    r!("screens", ["api", "v1", "screens"], ["GET"], NotBuilt, true),
    r!("screen", ["api", "v1", "screens", "*"], ["PUT", "DELETE"], NotBuilt, true),
    r!("overview", ["api", "v1", "overview"], ["GET"], MockOnly, true),
    r!("alarms-seen", ["api", "v1", "stations", "*", "alarms", "seen"], ["POST"], MockOnly, true),
    r!("contact", ["api", "v1", "stations", "*", "contact"], ["GET", "PUT"], NotBuilt, true),
    r!("log-check", ["api", "v1", "stations", "*", "log", "check"], ["POST"], NotBuilt, true),
    r!("log-publish", ["api", "v1", "stations", "*", "log"], ["PUT"], NotBuilt, true),
    r!("log-versions", ["api", "v1", "stations", "*", "log", "versions"], ["GET"], MockOnly, true),
    r!("library-audio", ["api", "v1", "stations", "*", "library", "*", "audio"], ["GET"], NotBuilt, true),
    r!("settings", ["api", "v1", "stations", "*", "settings"], ["GET", "PUT"], NotBuilt, true),
    r!("assistant", ["api", "v1", "stations", "*", "assistant"], ["GET"], NotBuilt, true),
    r!("assistant-messages", ["api", "v1", "stations", "*", "assistant", "messages"], ["GET", "POST"], NotBuilt, true),
];

/// The routes whose path is `path` (whatever the method).
pub fn routes_at(path: &str) -> Vec<&'static RouteDef> {
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    // "/" is the one path with no parts.
    let segments: &[&str] = if segments == [""] { &[] } else { &segments };
    ROUTES.iter().filter(|r| r.matches(segments)).collect()
}

fn route(req: &HttpRequest, shared: &Arc<Shared>) -> Reply {
    if req.header("Host").is_some_and(|h| !host_name_allowed(h, shared.port)) {
        return Reply::error(421, "this API answers only to 127.0.0.1, localhost, [::1] or its own address (the Host header)");
    }
    let on_path = routes_at(&req.path);
    let keyless = on_path.first().is_some_and(|r| !r.key);
    if !keyless && !authorized(req, &shared.token) {
        return Reply::error(401, "this needs the API token: Authorization: Bearer <the token in the runtime folder's api-token file>");
    }
    let Some(def) = on_path.iter().find(|r| r.methods.contains(&req.method.as_str())) else {
        if on_path.is_empty() {
            // Everything else, `GET /api/v1/me` and Plan 4's and Project 6's routes included:
            // an Aired as built today has no such route (contract section 4).
            return no_such_route();
        }
        // The methods of the routes built (as Aired names them), else of all of them.
        let built: Vec<&str> = on_path.iter().filter(|r| r.kind != RouteKind::NotBuilt).flat_map(|r| r.methods.iter().copied()).collect();
        let all: Vec<&str> = on_path.iter().flat_map(|r| r.methods.iter().copied()).collect();
        return method_not_allowed(&if built.is_empty() { all } else { built }.join(", "));
    };
    let segments: Vec<&str> = req.path.split('/').collect();
    let station = if segments.get(3) == Some(&"stations") { segments.get(4).copied() } else { None };
    match (def.kind, def.name, station) {
        (_, "page", _) => Reply::Html { status: 200, body: pages::STATION_PAGE.to_owned(), csp: PAGE_CSP },
        (_, "app-redirect", _) => Reply::Redirect("/app/"),
        (_, "app-files", _) => pages::app_file(shared.app_dir.as_deref(), &req.path["/app/".len()..]),
        (RouteKind::Page, _, _) => mock_route(req, shared),
        (_, "stations", _) => Reply::ok(json!({"stations": shared.world_now().station_ids()})),
        (RouteKind::Built, what, Some(id)) => station_route(req, shared, id, what),
        (RouteKind::MockOnly, "me", _) => Reply::ok(app::me(shared)),
        (RouteKind::MockOnly, "system", _) => Reply::ok(app::system(&shared.world_now())),
        (RouteKind::MockOnly, "overview", _) => Reply::ok(app::overview(&shared.world_now(), shared.clock.now())),
        (RouteKind::MockOnly, what, Some(id)) => station_route(req, shared, id, what),
        (RouteKind::NotBuilt, _, Some(id)) => with_station(shared, id, not_built),
        (RouteKind::NotBuilt, _, None) => not_built(),
        _ => no_such_route(),
    }
}

/// `then()` for a station that exists; else 404 "no such station".
fn with_station(shared: &Arc<Shared>, id: &str, then: impl FnOnce() -> Reply) -> Reply {
    if valid_station_id(id) && shared.world_now().station_ids().iter().any(|s| s == id) {
        then()
    } else {
        Reply::error(404, "no such station")
    }
}

fn date_param(q: &HashMap<String, String>) -> Result<time::Date, Reply> {
    q.get("date").and_then(|d| parse_date(d)).ok_or_else(|| Reply::error(400, "date must be a date such as 2026-12-31 (date=YYYY-MM-DD)"))
}

fn station_route(req: &HttpRequest, shared: &Arc<Shared>, id: &str, what: &str) -> Reply {
    let now = shared.clock.now();
    let mut world = shared.world_now();
    let Some(index) = world.stations.iter().position(|s| s.id == id).filter(|_| valid_station_id(id)) else {
        return Reply::error(404, "no such station");
    };
    match what {
        "status" => {
            let t = floor_ms(now, 250);
            let age = i64::try_from((now - t).whole_milliseconds()).unwrap_or(0);
            Reply::ok(world.stations[index].status_json(t, age))
        }
        "log" => {
            // `version=` is NEW (R1, capability `log_versions`): mock only until the station has it.
            let Some(q) = query(req, &["date", "version"]) else { return Reply::error(400, "the only query parameter here is date=YYYY-MM-DD") };
            let date = match date_param(&q) {
                Ok(date) => date,
                Err(r) => return r,
            };
            let st = &mut world.stations[index];
            let answer = match q.get("version") {
                None => st.log_json(date, now),
                Some(v) => match v.parse::<u32>().ok().filter(|n| *n >= 1 && n.to_string() == *v) {
                    Some(n) => st.log_version_json(date, n, now),
                    None => return Reply::error(400, "version must be a whole number from 1 (version=N)"),
                },
            };
            answer.map_or_else(|(code, why)| Reply::error(code, why), Reply::ok)
        }
        "log-versions" => {
            let Some(q) = query(req, &["date"]) else { return Reply::error(400, "the only query parameter here is date=YYYY-MM-DD") };
            match date_param(&q) {
                Ok(date) => world.stations[index].versions_json(date, now).map_or_else(|(code, why)| Reply::error(code, why), Reply::ok),
                Err(r) => r,
            }
        }
        "alarms-seen" => {
            if query(req, &[]).is_none() {
                return Reply::error(400, "this route takes no query parameters");
            }
            let (key, who) = match app::seen_body(&req.body) {
                Ok(kw) => kw,
                Err(why) => return Reply::error(400, why),
            };
            let at = crate::clock::floor_ms(now, 1000);
            match world.stations[index].mark_seen(&key, &who, at) {
                Some(seen) => {
                    drop(world);
                    // Every live status carries it at once.
                    shared.bell.ring();
                    Reply::ok(json!({"key": key, "seen": seen}))
                }
                None => Reply::json(404, json!({"error": "That alarm has already cleared.", "code": "no_such_alarm"})),
            }
        }
        "aired" => {
            let Some(q) = query(req, &["date"]) else { return Reply::error(400, "the only query parameter here is date=YYYY-MM-DD") };
            let st = &world.stations[index];
            let date = if q.contains_key("date") {
                match date_param(&q) {
                    Ok(d) => d,
                    Err(r) => return r,
                }
            } else {
                st.local_date(now)
            };
            match st.aired_rows(date) {
                // Streamed by Aired: no Content-Length; the end of the connection ends it.
                Some(rows) => Reply::Json { status: 200, body: json!({"date": date_text(date), "rows": rows}), extra: Vec::new(), length: false },
                None => Reply::error(404, "there is no record of what aired for that date"),
            }
        }
        "alarms" => {
            let Some(q) = query(req, &["history"]) else { return Reply::error(400, "the only query parameter here is history=1") };
            let st = &world.stations[index];
            match q.get("history").map(String::as_str) {
                None => Reply::ok(json!({"alarms": st.alarms()})),
                Some("1") => Reply::ok(json!({"history": st.history()})),
                Some(_) => Reply::error(400, "history must be 1"),
            }
        }
        "audit" => match query(req, &[]) {
            Some(_) => Reply::ok(json!({"audit": world.stations[index].audit()})),
            None => Reply::error(400, "audit takes no query parameters"),
        },
        "events" => {
            drop(world);
            ws::events_reply(req, shared, id)
        }
        _ => {
            if query(req, &[]).is_none() {
                return Reply::error(400, "commands take no query parameters");
            }
            let (status, body) = world.command(index, &req.body, now);
            Reply::json(status, body)
        }
    }
}

/// `/mock`, `GET /mock/state`, `POST /mock/scenario/<name>`.
/// Whether `req` comes from a page of this mock, or from a program (which sends no `Origin`):
/// a page of another site, or a sandboxed one (`Origin: null`), does not.
fn own_origin(req: &HttpRequest) -> bool {
    let own = req.header("Host").map(|h| format!("http://{}", h.to_ascii_lowercase()));
    req.header("Origin").is_none_or(|o| Some(o.to_ascii_lowercase()) == own)
}

fn mock_route(req: &HttpRequest, shared: &Arc<Shared>) -> Reply {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/mock") => Reply::Html { status: 200, body: pages::MOCK_PAGE_HTML.to_owned(), csp: PAGE_CSP },
        ("GET", "/mock/state") => {
            if !own_origin(req) {
                return Reply::error(403, "The pretend station's state can be read only from this mock's own page.");
            }
            let now = shared.clock.now();
            Reply::ok(shared.world_now().state_json(now))
        }
        ("POST", path) if path.starts_with("/mock/scenario/") => {
            if !own_origin(req) {
                return Reply::error(403, "The pretend troubles can be switched only from this mock's own page.");
            }
            let name = &path["/mock/scenario/".len()..];
            let now = shared.clock.now();
            let mut world = shared.world_now();
            let changed = if name == BACK_TO_NORMAL { Some(world.back_to_normal(now)) } else { world.start(name, now) };
            drop(world);
            match changed {
                Some(c) => {
                    if c {
                        shared.bell.ring();
                    }
                    // A dropped connection must be seen at once.
                    shared.bell.ring();
                    Reply::ok(shared.world_now().state_json(now))
                }
                None => Reply::error(404, format!("There is no pretend trouble called {:?}.", name.chars().take(40).collect::<String>())),
            }
        }
        (_, "/mock") | (_, "/mock/state") => method_not_allowed("GET"),
        (_, path) if path.starts_with("/mock/scenario/") => method_not_allowed("POST"),
        _ => Reply::error(404, "no such page"),
    }
}
