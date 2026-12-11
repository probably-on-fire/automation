//! The control API: plain HTTP/1.1 on this PC (127.0.0.1 port 8787 unless the settings say
//! otherwise), JSON in and out, for screens (and later an LLM) to watch and control stations.
//! The reference, with every route, is `docs/engine/station.md`.
//!
//! **Its own small server.** The API reads requests itself, on `std::net`, so that every limit
//! holds before anything else happens: the request line and headers at most 16 KB (431), a body
//! only with a `Content-Length` of at most 64 KB (refused with 413 without being read, whatever
//! length it claims; chunked bodies 411), the whole request read within the read timeout (5 s,
//! then 408), at most [`MAX_IN_SERVICE`] connections served at once (the next answered 503 at
//! once), one request per connection (always `Connection: close`). Nothing is percent-decoded:
//! station ids, item ids and dates must match their own character rules exactly, so an encoded
//! `/` or `..` is simply not a valid id. A panic while answering is answered 500; the accept
//! loop is started again if it ever ends.
//!
//! **Threads.** One accept thread, and one thread per connection in service. They never touch
//! a station's processes: a command goes to the supervisor's main loop over a channel and is
//! waited for at most [`COMMAND_WAIT`]; a status is the latest its producer published
//! ([`crate::status`]). Only the routes that read files (`log`, `aired`, `alarms?history=1`,
//! `audit`) read them, on the connection's thread, bounded in memory (the end of a history
//! file read backwards in chunks; a day of what aired over 50 MB is refused, 413).
//!
//! **The token.** Every route but `/` needs `Authorization: Bearer <token>`; the token is 32
//! random bytes in hex in `<runtime-dir>/api-token`, made at the first start (mode 0600 on
//! Unix; on Windows the file takes the runtime folder's permissions, which are the user's own
//! when the runtime folder is under their profile) and read at each start. It is compared in
//! constant time and never logged, echoed or written to the audit.

use crate::alarms::{ALARMS_FILE, Alarm, Alarms};
use crate::commands::{self, Command, CommandError, Done, Request, date_text, parse_date, valid_item_id};
use crate::settings::{Settings, StationSettings};
use crate::status::{Status, StatusShared, alarm_json};
use aired_render::{FRAMES_PER_BLOCK, FRAMES_PER_DAY, Outcome, Planner, Settings as RenderSettings};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime, UtcOffset};

/// The token file, in the runtime folder.
pub const TOKEN_FILE: &str = "api-token";
/// The port the API listens on, written at each start (in the runtime folder).
pub const PORT_FILE: &str = "api-port";
/// The largest request body taken.
pub const BODY_MAX: u64 = 64 * 1024;
/// The largest request line and headers taken.
pub const HEAD_MAX: usize = 16 * 1024;
/// Connections served at once; the next are answered 503.
pub const MAX_IN_SERVICE: usize = 16;
/// How long a command is waited for.
pub const COMMAND_WAIT: Duration = Duration::from_secs(2);
/// Lines answered by `alarms?history=1` and `audit`.
pub const TAIL_LINES: usize = 500;
/// The most read from the end of the files for those lines.
const TAIL_BUDGET: u64 = 8 * 1024 * 1024;
/// A day of what aired larger than this is refused (413).
pub const AIRED_MAX_BYTES: u64 = 50 * 1024 * 1024;
/// The page, until the status page arrives.
const PAGE: &str = "<!doctype html><meta charset=\"utf-8\"><title>Aired</title><p>The status page arrives with the next step of Aired; the control API is under /api/v1/.</p>\n";

/// Limits that tests shorten.
#[derive(Debug, Clone, Copy)]
pub struct ServeOptions {
    /// The whole request (line, headers, body) must arrive within this.
    pub read_timeout: Duration,
    /// Each write of the answer must go through within this.
    pub write_timeout: Duration,
}

impl Default for ServeOptions {
    fn default() -> Self {
        ServeOptions { read_timeout: Duration::from_secs(5), write_timeout: Duration::from_secs(5) }
    }
}

/// What the API asks of the supervisor. [`SupervisorBackend`] is the real one.
pub trait Backend: Send + Sync + 'static {
    /// The stations, in settings order.
    fn station_ids(&self) -> Vec<String>;
    /// `<station dir>/state` of a station (None: no such station).
    fn state_dir(&self, station: &str) -> Option<PathBuf>;
    /// The latest status (None before the first).
    fn status(&self, station: &str) -> Option<Arc<Status>>;
    /// The active alarms.
    fn alarms(&self, station: &str) -> Option<Vec<Alarm>>;
    /// Carries out a command (already checked by the API), waiting at most [`COMMAND_WAIT`].
    fn command(&self, station: &str, req: Request) -> Result<Done, CommandError>;
    /// The log of `date` in force now, with each item's planned start; or (HTTP status, why).
    fn log(&self, station: &str, date: Date) -> Result<Value, (u16, String)>;
}

/// A command handed to the supervisor's main loop: the station (its index in the settings),
/// the request, and where its answer goes.
pub type CommandMsg = (usize, Request, Sender<Result<Done, CommandError>>);

/// One station as the API sees it.
pub struct StationApi {
    pub settings: StationSettings,
    pub status: Arc<StatusShared>,
    pub alarms: Arc<Mutex<Alarms>>,
}

/// The supervisor behind the API: statuses and alarms shared with the stations' threads,
/// commands sent to the main loop.
pub struct SupervisorBackend {
    pub stations: Vec<StationApi>,
    pub commands: Mutex<Sender<CommandMsg>>,
}

impl SupervisorBackend {
    fn find(&self, id: &str) -> Option<(usize, &StationApi)> {
        self.stations.iter().enumerate().find(|(_, s)| s.settings.id == id)
    }
}

impl Backend for SupervisorBackend {
    fn station_ids(&self) -> Vec<String> {
        self.stations.iter().map(|s| s.settings.id.clone()).collect()
    }

    fn state_dir(&self, station: &str) -> Option<PathBuf> {
        self.find(station).map(|(_, s)| s.settings.dir.join("state"))
    }

    fn status(&self, station: &str) -> Option<Arc<Status>> {
        self.find(station).and_then(|(_, s)| s.status.latest())
    }

    fn alarms(&self, station: &str) -> Option<Vec<Alarm>> {
        self.find(station).map(|(_, s)| s.alarms.lock().unwrap_or_else(|e| e.into_inner()).active())
    }

    fn command(&self, station: &str, req: Request) -> Result<Done, CommandError> {
        let Some((i, _)) = self.find(station) else { return Err(CommandError::BadRequest("no such station".into())) };
        let (tx, rx) = channel();
        let sent = self.commands.lock().unwrap_or_else(|e| e.into_inner()).send((i, req, tx));
        sent.map_err(|_| CommandError::NoAnswer)?;
        rx.recv_timeout(COMMAND_WAIT).map_err(|_| CommandError::NoAnswer)?
    }

    fn log(&self, station: &str, date: Date) -> Result<Value, (u16, String)> {
        let (_, s) = self.find(station).ok_or((404, "no such station".to_owned()))?;
        planned_log(&s.settings, date)
    }
}

// --- starting ---------------------------------------------------------------------------------------

/// Reads the token in `<runtime_dir>/api-token`, or makes one (32 random bytes in hex, the file
/// readable by its user only) when the file is missing or does not hold one.
pub fn load_or_create_token(runtime_dir: &Path) -> io::Result<String> {
    let path = runtime_dir.join(TOKEN_FILE);
    match fs::read_to_string(&path) {
        Ok(text) if valid_token(text.trim()) => return Ok(text.trim().to_owned()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::create_dir_all(runtime_dir)?;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = runtime_dir.join(format!("{TOKEN_FILE}.tmp"));
    let _ = fs::remove_file(&tmp);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(&tmp)?;
    f.write_all(format!("{token}\n").as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, &path)?;
    Ok(token)
}

fn valid_token(t: &str) -> bool {
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Starts the API as the settings say: refuses an address other computers can reach unless
/// `api.allow_lan` is set, takes (or makes) the token, binds, writes the port to
/// `<runtime-dir>/api-port` and serves until `stop`. The error says why it did not start (the
/// supervisor runs on without it).
pub fn start(settings: &Settings, backend: Arc<dyn Backend>, stop: &'static AtomicBool) -> Result<SocketAddr, String> {
    let ip: IpAddr = settings.api.listen.parse().map_err(|_| format!("{:?} is not an IP address", settings.api.listen))?;
    if !ip.is_loopback() && !settings.api.allow_lan {
        return Err(format!(
            "{ip} can be reached from other computers; the control API listens only on this PC (such as 127.0.0.1) unless the settings say \"api\": {{\"allow_lan\": true}}"
        ));
    }
    let token = load_or_create_token(&settings.runtime_dir).map_err(|e| format!("its token file cannot be made: {e}"))?;
    let listener = TcpListener::bind((ip, settings.api.port)).map_err(|e| format!("cannot listen on {ip} port {}: {e}", settings.api.port))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let port_file = settings.runtime_dir.join(PORT_FILE);
    let tmp = settings.runtime_dir.join(format!("{PORT_FILE}.tmp"));
    if fs::write(&tmp, format!("{}\n", addr.port())).and_then(|()| fs::rename(&tmp, &port_file)).is_err() {
        let _ = fs::remove_file(&tmp);
    }
    serve(listener, token, backend, ServeOptions::default(), stop).map_err(|e| e.to_string())?;
    Ok(addr)
}

struct Shared {
    token: String,
    backend: Arc<dyn Backend>,
    options: ServeOptions,
    in_service: AtomicUsize,
}

/// Serves the API on `listener` until `stop` (see the module docs). Returns the accept thread.
pub fn serve(
    listener: TcpListener,
    token: String,
    backend: Arc<dyn Backend>,
    options: ServeOptions,
    stop: &'static AtomicBool,
) -> io::Result<JoinHandle<()>> {
    listener.set_nonblocking(true)?;
    let shared = Arc::new(Shared { token, backend, options, in_service: AtomicUsize::new(0) });
    std::thread::Builder::new().name("api-accept".into()).spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            if catch_unwind(AssertUnwindSafe(|| accept_loop(&listener, &shared, stop))).is_ok() {
                return;
            }
            let _ = writeln!(io::stderr(), "aired-station: the control API's accept loop failed; it starts again in a second");
            std::thread::sleep(Duration::from_secs(1));
        }
    })
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => dispatch(stream, shared),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
            // Out of file handles, say: tried again shortly.
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Counts a connection in service while it lives.
struct InService(Arc<Shared>);

impl Drop for InService {
    fn drop(&mut self) {
        self.0.in_service.fetch_sub(1, Ordering::SeqCst);
    }
}

fn dispatch(mut stream: TcpStream, shared: &Arc<Shared>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(shared.options.write_timeout));
    if shared.in_service.fetch_add(1, Ordering::SeqCst) >= MAX_IN_SERVICE {
        shared.in_service.fetch_sub(1, Ordering::SeqCst);
        let reply = Reply::error(503, "the control API is busy (16 requests in service); try again in a moment");
        let _ = write_reply(&mut stream, reply);
        finish(stream, Duration::from_millis(50));
        return;
    }
    let guard = InService(shared.clone());
    let shared = shared.clone();
    // A thread that cannot be made drops the connection (and, with the guard, its count).
    let _ = std::thread::Builder::new().name("api-conn".into()).spawn(move || {
        let answered = catch_unwind(AssertUnwindSafe(|| serve_connection(stream, &shared)));
        // The answer is out: the slot is free while what the client still sends is drained.
        drop(guard);
        if let Ok(Some(stream)) = answered {
            finish(stream, Duration::from_millis(200));
        }
    });
}

/// Reads and answers one request; the stream back to be finished (None: the client left).
fn serve_connection(mut stream: TcpStream, shared: &Shared) -> Option<TcpStream> {
    let deadline = Instant::now() + shared.options.read_timeout;
    let reply = match read_request(&mut stream, deadline) {
        Ok(req) => catch_unwind(AssertUnwindSafe(|| route(&req, shared)))
            .unwrap_or_else(|_| Reply::error(500, "the supervisor failed while answering this request; it is still running")),
        Err(Refused::Status(code, why)) => Reply::error(code, why),
        Err(Refused::Gone) => return None,
    };
    let _ = write_reply(&mut stream, reply);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    Some(stream)
}

/// Ends a connection: no more writes, and what the client still sends is read and dropped for
/// a moment (so a refused body does not reset the connection before the answer is read).
fn finish(mut stream: TcpStream, linger: Duration) {
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    let end = Instant::now() + linger;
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

// --- reading a request ----------------------------------------------------------------------------

/// One request as read.
struct HttpRequest {
    method: String,
    path: String,
    query: Option<String>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

enum Refused {
    /// Answered with this status and reason.
    Status(u16, &'static str),
    /// The client went away: nothing to answer.
    Gone,
}

const LATE: Refused = Refused::Status(408, "the request did not arrive in time");
const BAD: Refused = Refused::Status(400, "the request is not well-formed HTTP");
const HEAD_TOO_LARGE: Refused = Refused::Status(431, "the request line and headers are larger than 16 KB");

/// Reads some bytes before `deadline`: 408 when it passes, Gone when the client closed.
fn read_some(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> Result<usize, Refused> {
    let rest = deadline.saturating_duration_since(Instant::now());
    if rest.is_zero() {
        return Err(LATE);
    }
    stream.set_read_timeout(Some(rest)).map_err(|_| Refused::Gone)?;
    match stream.read(buf) {
        Ok(0) => Err(Refused::Gone),
        Ok(n) => Ok(n),
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Err(LATE),
        Err(_) => Err(Refused::Gone),
    }
}

fn read_request(stream: &mut TcpStream, deadline: Instant) -> Result<HttpRequest, Refused> {
    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > HEAD_MAX {
            return Err(HEAD_TOO_LARGE);
        }
        let n = read_some(stream, &mut chunk, deadline)?;
        buf.extend_from_slice(&chunk[..n]);
    };
    if head_end > HEAD_MAX {
        return Err(HEAD_TOO_LARGE);
    }
    let head = std::str::from_utf8(&buf[..head_end]).map_err(|_| BAD)?;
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
    let mut req = HttpRequest { method: method.to_owned(), path, query, headers, body: Vec::new() };
    if req.header("Transfer-Encoding").is_some() {
        return Err(Refused::Status(411, "send the body with a Content-Length (chunked bodies are not taken)"));
    }
    let lengths: Vec<&str> =
        req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Content-Length")).map(|(_, v)| v.as_str()).collect();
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
    let length = length as usize;
    let mut body: Vec<u8> = buf[head_end + 4..].to_vec();
    body.truncate(length);
    while body.len() < length {
        let want = (length - body.len()).min(chunk.len());
        let n = read_some(stream, &mut chunk[..want], deadline)?;
        body.extend_from_slice(&chunk[..n]);
    }
    req.body = body;
    Ok(req)
}

// --- answering ------------------------------------------------------------------------------------

enum Reply {
    Json { status: u16, body: Value, extra: Vec<(&'static str, &'static str)> },
    Page,
    /// That day's record of what aired, streamed.
    Aired { date: Date, path: PathBuf, len: u64 },
}

impl Reply {
    fn ok(body: Value) -> Reply {
        Reply::Json { status: 200, body, extra: Vec::new() }
    }

    fn error(status: u16, why: impl Into<String>) -> Reply {
        let extra = if status == 401 { vec![("WWW-Authenticate", "Bearer")] } else { Vec::new() };
        Reply::Json { status, body: json!({"error": why.into()}), extra }
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        422 => "Unprocessable Content",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "Unknown",
    }
}

fn head(status: u16, content_type: &str, length: Option<usize>, extra: &[(&str, &str)]) -> String {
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
    match reply {
        Reply::Json { status, body, extra } => {
            let body = body.to_string();
            let mut out = head(status, "application/json", Some(body.len()), &extra).into_bytes();
            out.extend_from_slice(body.as_bytes());
            stream.write_all(&out)
        }
        Reply::Page => {
            let mut out = head(200, "text/html; charset=utf-8", Some(PAGE.len()), &[]).into_bytes();
            out.extend_from_slice(PAGE.as_bytes());
            stream.write_all(&out)
        }
        Reply::Aired { date, path, len } => stream_aired(stream, date, &path, len),
    }
}

/// `{"date":"…","rows":[…]}`: every complete line of the day's file (as long as it was when
/// measured) that is a JSON object, streamed (no length: the connection's end ends it).
fn stream_aired(stream: &mut TcpStream, date: Date, path: &Path, len: u64) -> io::Result<()> {
    let file = File::open(path)?;
    let mut out = io::BufWriter::with_capacity(64 * 1024, stream);
    out.write_all(head(200, "application/json", None, &[]).as_bytes())?;
    write!(out, "{{\"date\":\"{}\",\"rows\":[", date_text(date))?;
    let mut reader = BufReader::new(file.take(len));
    let mut line = Vec::new();
    let mut first = true;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
            break;
        }
        let row = line[..line.len() - 1].trim_ascii();
        if !row.starts_with(b"{") || serde_json::from_slice::<serde::de::IgnoredAny>(row).is_err() {
            continue;
        }
        if !first {
            out.write_all(b",")?;
        }
        first = false;
        out.write_all(row)?;
    }
    out.write_all(b"]}")?;
    out.flush()
}

/// Whether the request carries the token: `Authorization: Bearer <token>`, compared in
/// constant time.
fn authorized(req: &HttpRequest, token: &str) -> bool {
    let Some(given) = req.header("Authorization").and_then(|v| v.strip_prefix("Bearer ")) else { return false };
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

fn date_param(req: &HttpRequest) -> Result<Date, Reply> {
    let q = query(req, &["date"]).ok_or_else(|| Reply::error(400, "the only query parameter here is date=YYYY-MM-DD"))?;
    q.get("date")
        .and_then(|d| parse_date(d))
        .ok_or_else(|| Reply::error(400, "date must be a date such as 2026-12-31 (date=YYYY-MM-DD)"))
}

const STATION_ROUTES: [&str; 6] = ["status", "log", "aired", "alarms", "audit", "commands"];

fn route(req: &HttpRequest, shared: &Shared) -> Reply {
    if req.path == "/" {
        return if req.method == "GET" { Reply::Page } else { method_not_allowed("GET") };
    }
    if !authorized(req, &shared.token) {
        return Reply::error(401, "this needs the API token: Authorization: Bearer <the token in the runtime folder's api-token file>");
    }
    let segments: Vec<&str> = req.path.split('/').collect();
    let backend = &*shared.backend;
    match segments[..] {
        ["", "api", "v1", "stations"] => {
            if req.method != "GET" {
                return method_not_allowed("GET");
            }
            Reply::ok(json!({"stations": backend.station_ids()}))
        }
        ["", "api", "v1", "stations", id, what] if STATION_ROUTES.contains(&what) => {
            let want = if what == "commands" { "POST" } else { "GET" };
            if req.method != want {
                return method_not_allowed(want);
            }
            let Some(state) = Some(id).filter(|id| aired_log::valid_station_id(id)).and_then(|id| backend.state_dir(id)) else {
                return Reply::error(404, "no such station");
            };
            match what {
                "status" => match backend.status(id) {
                    Some(s) => Reply::ok(s.to_json()),
                    None => Reply::error(503, "the status is not ready yet; try again in a moment"),
                },
                "log" => match date_param(req) {
                    Ok(date) => backend.log(id, date).map_or_else(|(code, why)| Reply::error(code, why), Reply::ok),
                    Err(r) => r,
                },
                "aired" => match date_param(req) {
                    Ok(date) => aired_reply(&state, date),
                    Err(r) => r,
                },
                "alarms" => alarms_reply(req, backend, id, &state),
                "audit" => match query(req, &[]) {
                    Some(_) => Reply::ok(json!({"audit": tail_lines(&commands::audit_path(&state), TAIL_LINES)})),
                    None => Reply::error(400, "audit takes no query parameters"),
                },
                _ => command_reply(req, backend, id, &state),
            }
        }
        _ => Reply::error(404, "no such route"),
    }
}

fn method_not_allowed(allow: &'static str) -> Reply {
    Reply::Json { status: 405, body: json!({"error": format!("this route answers {allow} only")}), extra: vec![("Allow", allow)] }
}

fn aired_reply(state: &Path, date: Date) -> Reply {
    let path = state.join("aired").join(format!("{}.jsonl", date_text(date)));
    match fs::metadata(&path) {
        Ok(m) if m.len() > AIRED_MAX_BYTES => {
            Reply::error(413, "that day's record of what aired is over 50 MB, too large to send at once")
        }
        Ok(m) => Reply::Aired { date, path, len: m.len() },
        Err(_) => Reply::error(404, "there is no record of what aired for that date"),
    }
}

fn alarms_reply(req: &HttpRequest, backend: &dyn Backend, id: &str, state: &Path) -> Reply {
    let Some(q) = query(req, &["history"]) else { return Reply::error(400, "the only query parameter here is history=1") };
    match q.get("history").map(String::as_str) {
        None => match backend.alarms(id) {
            Some(a) => Reply::ok(json!({"alarms": a.iter().map(alarm_json).collect::<Vec<_>>()})),
            None => Reply::error(404, "no such station"),
        },
        Some("1") => Reply::ok(json!({"history": tail_lines(&state.join(ALARMS_FILE), TAIL_LINES)})),
        Some(_) => Reply::error(400, "history must be 1"),
    }
}

/// A command's body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandBody {
    command: String,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    log_date: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    who: Option<String>,
}

/// Why a body is not a command: its name for the audit (if it got that far), who, reason, why.
type NotACommand = (Option<&'static str>, String, String, String);

/// The command a body asks for, with who and why.
fn parse_command(body: &[u8]) -> Result<(Command, String, String), NotACommand> {
    let b: CommandBody =
        serde_json::from_slice(body).map_err(|e| (None, String::new(), String::new(), format!("the body is not a command: {e}")))?;
    let who = b.who.clone().unwrap_or_else(|| "unnamed".to_owned());
    let reason = b.reason.clone().unwrap_or_default();
    let fail = |name: &'static str, why: String| (Some(name), who.clone(), reason.clone(), why);
    let date = |v: &Option<String>, name: &'static str, field: &str| {
        v.as_deref().and_then(parse_date).ok_or_else(|| fail(name, format!("{field} must be a date such as 2026-12-31")))
    };
    let command = match b.command.as_str() {
        "skip" => Command::Skip,
        "stop" => Command::Stop,
        "resume" => Command::Resume,
        "play_now" => {
            let id = b.item_id.clone().unwrap_or_default();
            if !valid_item_id(&id) {
                return Err(fail("play_now", "item_id must be 1 to 96 letters, digits, '_', '-' or '+'".to_owned()));
            }
            Command::PlayNow { item_id: id, log_date: date(&b.log_date, "play_now", "log_date")? }
        }
        "reload_log" => Command::ReloadLog { date: date(&b.date, "reload_log", "date")? },
        _ => {
            return Err((None, who, reason, "command must be one of skip, stop, resume, play_now, reload_log".to_owned()));
        }
    };
    Ok((command, who, reason))
}

fn command_reply(req: &HttpRequest, backend: &dyn Backend, id: &str, state: &Path) -> Reply {
    if query(req, &[]).is_none() {
        return Reply::error(400, "commands take no query parameters");
    }
    let refuse = |name: Option<&'static str>, args: Value, who: &str, reason: &str, why: String| {
        let _ = commands::write_audit(state, id, name, args, who, "api", reason, Err(why.clone()));
        Reply::error(400, why)
    };
    let (command, who, reason) = match parse_command(&req.body) {
        Ok(c) => c,
        Err((name, who, reason, why)) => return refuse(name, json!({}), &who, &reason, why),
    };
    let request = Request { command, who, source: "api".to_owned(), reason };
    if let Err(e) = commands::check_request(&request) {
        return refuse(Some(request.command.name()), request.command.args(), &request.who, &request.reason, e.to_string());
    }
    match backend.command(id, request) {
        Ok(done) => Reply::ok(json!({
            "from_block": done.from_block,
            "heard_at": done.heard_at.format(&Rfc3339).unwrap_or_default(),
            "detail": done.detail,
        })),
        Err(e) => {
            let status = match e {
                CommandError::NothingPlaying | CommandError::AlreadyStopped | CommandError::NotStopped => 409,
                CommandError::UnknownItem(_) | CommandError::NoSuchLog => 404,
                CommandError::InvalidLog(_) => 422,
                CommandError::BadRequest(_) => 400,
                CommandError::NoAnswer => 503,
                CommandError::Io(_) => 500,
            };
            Reply::error(status, e.to_string())
        }
    }
}

// --- reading history files from their end ---------------------------------------------------------

/// The last `n` complete lines (that are JSON) of the history file at `path`, with
/// `<path>.1` before them when `path` alone has fewer; read backwards in 64 KB chunks, at most
/// 8 MB in all.
fn tail_lines(path: &Path, n: usize) -> Vec<Value> {
    let mut budget = TAIL_BUDGET;
    let mut lines = last_lines(path, n, &mut budget);
    if lines.len() < n {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let mut older = last_lines(Path::new(&rotated), n - lines.len(), &mut budget);
        older.append(&mut lines);
        lines = older;
    }
    lines.iter().filter_map(|l| serde_json::from_slice::<Value>(l).ok()).collect()
}

/// The last `n` complete lines of the file at `path` (an unfinished last line left out), in
/// file order, reading at most `budget` bytes (taken from it).
fn last_lines(path: &Path, n: usize, budget: &mut u64) -> Vec<Vec<u8>> {
    const CHUNK: u64 = 64 * 1024;
    let Ok(mut f) = File::open(path) else { return Vec::new() };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return Vec::new() };
    let mut pos = len;
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut newlines = 0usize;
    while pos > 0 && *budget > 0 && newlines <= n {
        let step = CHUNK.min(pos).min(*budget);
        pos -= step;
        *budget -= step;
        let mut chunk = vec![0u8; step as usize];
        if f.seek(SeekFrom::Start(pos)).and_then(|_| f.read_exact(&mut chunk)).is_err() {
            return Vec::new();
        }
        newlines += chunk.iter().filter(|&&b| b == b'\n').count();
        chunks.push(chunk);
    }
    let data: Vec<u8> = chunks.into_iter().rev().flatten().collect();
    let Some(end) = data.iter().rposition(|&b| b == b'\n') else { return Vec::new() };
    let mut pieces: Vec<&[u8]> = data[..end].split(|&b| b == b'\n').collect();
    if pos > 0 && !pieces.is_empty() {
        // Starts part-way through a line.
        pieces.remove(0);
    }
    let skip = pieces.len().saturating_sub(n);
    pieces.into_iter().skip(skip).filter(|l| !l.is_empty()).map(<[u8]>::to_vec).collect()
}

// --- the planned log ------------------------------------------------------------------------------

/// The log of `date` in force now, each item with where the timeline places it:
/// `planned_start` and `planned_end` (RFC 3339, the item's own offset) and `outcome`, or
/// `dropped` with why. Planned as the engines plan ([`Planner`]), so a skip or a later version
/// shows here as it will play. The fill the timeline adds is listed under `fill`.
pub fn planned_log(station: &StationSettings, date: Date) -> Result<Value, (u16, String)> {
    let state = station.dir.join("state");
    let list = aired_log::read_published(&state).map_err(|e| (500, format!("the list of published logs cannot be read: {e}")))?;
    let now_block = aired_ring::wall_ns() / 10_000_000;
    let Some(version) = aired_log::in_force(&list, now_block).into_iter().find(|p| p.date == date) else {
        return Err((404, format!("no log for {} is in force now", date_text(date))));
    };
    let log = aired_log::load_version(&state, &version).map_err(|e| (500, format!("the log cannot be read: {e}")))?;
    let render = RenderSettings { target_lufs: station.target_lufs, ..RenderSettings::default() };
    let mut planner = Planner::open(&station.dir, render).map_err(|e| (500, format!("the log cannot be planned: {e}")))?;
    let frame_of = |t: OffsetDateTime| u64::try_from(t.unix_timestamp_nanos() * 48 / 1_000_000).unwrap_or(0);
    let first = log.items.iter().map(|i| frame_of(i.time)).min().unwrap_or(0);
    let last = log.items.iter().map(|i| frame_of(i.time)).max().unwrap_or(0);
    // Items run on past their times; a day past the last is more than enough.
    let end = last.saturating_add(FRAMES_PER_DAY);
    let mut placed: HashMap<String, (u64, u64, &'static str)> = HashMap::new();
    let mut fill: Vec<(String, u64, u64)> = Vec::new();
    let mut dropped: HashMap<String, String> = HashMap::new();
    let mut f = first;
    // Bounded: each pass moves at least a block, and a day of stretches is far fewer.
    for _ in 0..20_000 {
        if f > end || log.items.iter().all(|i| placed.contains_key(&i.id) || dropped.contains_key(&i.id)) {
            break;
        }
        match planner.stretch_holding(f) {
            Ok(Some(s)) => {
                for p in s.timeline.placed.iter().filter(|p| p.log_date == date) {
                    if p.role == Outcome::Fill {
                        if !fill.iter().any(|x| x.0 == p.item_id) {
                            fill.push((p.item_id.clone(), p.start_frame, p.end_frame()));
                        }
                    } else {
                        let outcome = match &p.outcome {
                            Outcome::AsScheduled => "as_scheduled",
                            Outcome::Cut => "cut",
                            Outcome::Fill => "fill",
                            Outcome::StandIn { .. } => "stand_in",
                        };
                        placed.entry(p.item_id.clone()).or_insert((p.start_frame, p.end_frame(), outcome));
                    }
                }
                for d in s.timeline.dropped.iter().filter(|d| d.log_date == date) {
                    dropped.entry(d.item_id.clone()).or_insert_with(|| drop_reason(&d.reason).to_owned());
                }
                f = s.to_frame.max(f + FRAMES_PER_BLOCK);
            }
            Ok(None) => {
                let next = planner.no_stretch_until(f).map_err(|e| (500, format!("the library index cannot be read: {e}")))?;
                f = next.unwrap_or(f).max(f + FRAMES_PER_BLOCK);
            }
            Err(e) => return Err((500, format!("the library index cannot be read: {e}"))),
        }
    }
    let at = |frame: u64, offset: UtcOffset| {
        let ns = i128::from(frame) * 1_000_000_000 / 48_000;
        OffsetDateTime::from_unix_timestamp_nanos(ns).ok().and_then(|t| t.to_offset(offset).format(&Rfc3339).ok())
    };
    let items: Vec<Value> = log
        .items
        .iter()
        .map(|i| {
            let p = placed.get(&i.id);
            json!({
                "item_id": i.id,
                "kind": i.kind.name(),
                "title": i.title,
                "artist": i.artist,
                "time": i.time.format(&Rfc3339).unwrap_or_default(),
                "timing": match i.timing {
                    aired_log::Timing::Hard => "hard",
                    aired_log::Timing::Soft => "soft",
                    aired_log::Timing::None => "none",
                },
                "planned_start": p.and_then(|p| at(p.0, i.time.offset())),
                "planned_end": p.and_then(|p| at(p.1, i.time.offset())),
                "outcome": p.map(|p| p.2),
                "dropped": if p.is_none() { dropped.get(&i.id).cloned() } else { None },
            })
        })
        .collect();
    let offset = log.items.first().map_or(UtcOffset::UTC, |i| i.time.offset());
    let fill: Vec<Value> =
        fill.iter().map(|(id, s, e)| json!({"item_id": id, "planned_start": at(*s, offset), "planned_end": at(*e, offset)})).collect();
    Ok(json!({
        "date": date_text(date),
        "version": version.version,
        "from_block": version.from_block,
        "items": items,
        "fill": fill,
    }))
}

fn drop_reason(r: &aired_render::DropReason) -> &'static str {
    use aired_render::DropReason;
    match r {
        DropReason::Droppable => "droppable",
        DropReason::SoftOverrun => "soft_overrun",
        DropReason::HardOverrun => "hard_overrun",
        DropReason::Missing => "missing",
        DropReason::Skipped => "skipped",
    }
}
