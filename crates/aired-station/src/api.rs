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
//! **Live status.** `GET /api/v1/stations/{id}/events` is upgraded to a WebSocket
//! ([`crate::ws`]): read, checked and answered (101) here like any request, then handed to the
//! station's sender thread, leaving the service slots above; at most
//! [`crate::ws::MAX_PER_STATION`] per station and [`crate::ws::MAX_TOTAL`] in all (the next is
//! answered 503 before the upgrade). Browsers cannot put a header on a WebSocket, so that route,
//! and no other, also takes the token as the `token` query parameter (compared in the same
//! constant time; the query is never logged or audited). It also needs an `Origin`, when one is
//! sent, of `http://` and the request's own `Host`, so a page of another site cannot open it.
//!
//! **The page.** `GET /` is the status page (`web/index.html`, built in): served without the
//! token, it holds no station data and no token; it asks the user for the token and calls the
//! API with it. Its answer forbids every outside resource (`Content-Security-Policy`).
//!
//! **The token.** Every route but `/` needs `Authorization: Bearer <token>`; the token is 32
//! random bytes in hex in `<runtime-dir>/api-token`, made at the first start (mode 0600 on
//! Unix; on Windows the file takes the runtime folder's permissions, which are the user's own
//! when the runtime folder is under their profile) and read at each start. It is compared in
//! constant time and never logged, echoed or written to the audit.

use crate::alarms::{ALARMS_FILE, Alarm, Alarms};
use crate::commands::{
    self, AuditEntry, AuditResult, Command, CommandError, CommandMsg, Done, ERROR_MAX_CHARS, Request, date_text, parse_date,
    valid_item_id,
};
use crate::settings::{Settings, StationSettings};
use crate::alarms::Bell;
use crate::status::{Status, StatusShared, alarm_json};
use crate::ws::Hub;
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
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, sync_channel};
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
/// Of those, at most this many that have not shown the token yet, so that the others are
/// always there for a client that sends its request with the token at once.
pub const MAX_UNAUTHENTICATED: usize = 8;
/// A connection over that quota waits this long for its whole head: with the token it is
/// served, without it is answered 503.
pub const GRACE: Duration = Duration::from_millis(150);
/// At most this many wait at once: one more and the one that has waited longest is answered
/// 503 at once, so a burst of connections that send nothing cannot keep a later client with
/// the token from its wait.
pub const GRACE_MAX: usize = 64;
/// How long a command is waited for.
pub const COMMAND_WAIT: Duration = Duration::from_secs(2);
/// Lines answered by `alarms?history=1` and `audit`.
pub const TAIL_LINES: usize = 500;
/// The most read from the end of the files for those lines.
const TAIL_BUDGET: u64 = 8 * 1024 * 1024;
/// A day of what aired larger than this is refused (413).
pub const AIRED_MAX_BYTES: u64 = 50 * 1024 * 1024;
/// The status page: one self-contained file, built in.
pub const PAGE: &str = include_str!("../web/index.html");
/// What the page's answer allows: its own inline script and styles, calls to this server, and
/// nothing from anywhere else.
pub const PAGE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Limits that tests shorten.
#[derive(Debug, Clone, Copy)]
pub struct ServeOptions {
    /// The request line and headers must arrive within this (of the connection's accept).
    pub head_timeout: Duration,
    /// The whole request (line, headers, body) must arrive within this.
    pub read_timeout: Duration,
    /// Each write of the answer must go through within this.
    pub write_timeout: Duration,
}

impl Default for ServeOptions {
    fn default() -> Self {
        ServeOptions { head_timeout: Duration::from_secs(2), read_timeout: Duration::from_secs(5), write_timeout: Duration::from_secs(5) }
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
    /// The bell rung when the station's alarms change (None: the live status is sent only on
    /// its own schedule).
    fn bell(&self, _station: &str) -> Option<Arc<Bell>> {
        None
    }
}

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
        let tx = self.commands.lock().unwrap_or_else(|e| e.into_inner()).clone();
        commands::send_and_wait(&tx, i, req, COMMAND_WAIT)
    }

    fn log(&self, station: &str, date: Date) -> Result<Value, (u16, String)> {
        let (_, s) = self.find(station).ok_or((404, "no such station".to_owned()))?;
        planned_log(&s.settings, date)
    }

    fn bell(&self, station: &str) -> Option<Arc<Bell>> {
        self.find(station).map(|(_, s)| s.alarms.lock().unwrap_or_else(|e| e.into_inner()).bell())
    }
}

// --- starting ---------------------------------------------------------------------------------------

/// Reads the token in `<runtime_dir>/api-token`, or makes one (32 random bytes in hex, the file
/// readable by its user only) when the file is missing or does not hold one. On Unix a token
/// file that belongs to another user, or that others can read or write, is not trusted (it
/// may have been planted, or copied carelessly): it is replaced by a new one.
pub fn load_or_create_token(runtime_dir: &Path) -> io::Result<String> {
    let path = runtime_dir.join(TOKEN_FILE);
    match fs::read_to_string(&path) {
        Ok(text) if valid_token(text.trim()) && private_to_us(&path) => return Ok(text.trim().to_owned()),
        Ok(_) => {
            // Removed, not written over: the new one is a new file with its own owner and mode.
            let _ = fs::remove_file(&path);
        }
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

/// Whether the file at `path` belongs to this user and nobody else can read or write it.
#[cfg(unix)]
fn private_to_us(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    fs::metadata(path).is_ok_and(|m| m.uid() == me && m.mode() & 0o077 == 0)
}

/// Windows: the file's permissions are the installer's business (see docs/engine/station.md).
#[cfg(not(unix))]
fn private_to_us(_path: &Path) -> bool {
    true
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
    /// Connections in service (at most [`MAX_IN_SERVICE`]).
    in_service: AtomicUsize,
    /// Of those, the ones that have not shown the token yet (at most [`MAX_UNAUTHENTICATED`]).
    unauthenticated: AtomicUsize,
    /// The `Host` names taken (lower case, without a port), and the port.
    hosts: Vec<String>,
    port: u16,
    /// Listening on every address of the PC (0.0.0.0 or ::, only with `allow_lan`): a `Host`
    /// that is an IP address is taken too, whichever of the PC's addresses it is.
    any_ip: bool,
    /// Connections to answer 503 and close, off the accept thread.
    rejects: SyncSender<TcpStream>,
    /// Over-quota connections waiting a moment for their head ([`GRACE`]).
    grace: SyncSender<Waiting>,
    /// The live status connections.
    hub: Hub,
}

/// A connection over the unauthenticated quota, waiting for its head: what has arrived, when
/// it was accepted.
struct Waiting {
    stream: TcpStream,
    buf: Vec<u8>,
    accepted: Instant,
}

/// Serves the API on `listener` until `stop` (see the module docs). Returns the accept thread.
pub fn serve(
    listener: TcpListener,
    token: String,
    backend: Arc<dyn Backend>,
    options: ServeOptions,
    stop: &'static AtomicBool,
) -> io::Result<JoinHandle<()>> {
    listener.set_nonblocking(false)?;
    let addr = listener.local_addr()?;
    let mut hosts = vec!["127.0.0.1".to_owned(), "localhost".to_owned(), "[::1]".to_owned()];
    let listen = match addr.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    if !hosts.contains(&listen) {
        hosts.push(listen);
    }
    let (rejects, rejected) = sync_channel::<TcpStream>(64);
    let (grace, waiting) = sync_channel::<Waiting>(4 * GRACE_MAX);
    std::thread::Builder::new().name("api-busy".into()).spawn(move || {
        // Ends when the accept thread (the only sender) ends.
        for mut stream in rejected {
            let _ = write_reply(&mut stream, busy());
            finish(stream, Duration::from_millis(50));
        }
    })?;
    // A blocking accept is woken for the stop by a connection of our own.
    let wake = match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => SocketAddr::from(([127, 0, 0, 1], addr.port())),
        IpAddr::V6(ip) if ip.is_unspecified() => SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, addr.port())),
        _ => addr,
    };
    std::thread::Builder::new().name("api-stop".into()).spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
    })?;
    let hub = Hub::new(backend.clone(), stop);
    let shared = Arc::new(Shared {
        token,
        backend,
        options,
        in_service: AtomicUsize::new(0),
        unauthenticated: AtomicUsize::new(0),
        hosts,
        port: addr.port(),
        any_ip: addr.ip().is_unspecified(),
        rejects,
        grace,
        hub,
    });
    let in_grace = shared.clone();
    std::thread::Builder::new().name("api-grace".into()).spawn(move || grace_loop(&waiting, &in_grace))?;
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
    loop {
        let accepted = listener.accept();
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match accepted {
            Ok((stream, _)) => dispatch(stream, shared),
            // Out of file handles, say: tried again shortly.
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn busy() -> Reply {
    Reply::error(503, "the control API is busy; try again in a moment")
}

/// Answers 503 and closes, on the busy thread (or here, without waiting, when it is behind).
fn reject(stream: TcpStream, shared: &Shared) {
    if let Err(TrySendError::Full(mut stream)) = shared.rejects.try_send(stream) {
        let _ = stream.set_nonblocking(true);
        let _ = write_reply(&mut stream, busy());
    }
}

/// A connection's place in service: freed when dropped.
struct Slot {
    shared: Arc<Shared>,
    /// Counted among the connections that have not shown the token.
    unauthenticated: bool,
}

impl Slot {
    /// The token was shown: no longer counted as unauthenticated.
    fn authenticated(&mut self) {
        if std::mem::take(&mut self.unauthenticated) {
            self.shared.unauthenticated.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.authenticated();
        self.shared.in_service.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What has arrived on `stream` already, without waiting (at most the head limit and a byte).
fn arrived(stream: &mut TcpStream, buf: &mut Vec<u8>) {
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let mut chunk = [0u8; 4096];
    while buf.len() <= HEAD_MAX {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let _ = stream.set_nonblocking(false);
}

/// Whether `buf` holds a whole request head carrying the token.
fn shows_token(buf: &[u8], token: &str) -> bool {
    head_end(buf).and_then(|end| parse_head(&buf[..end]).ok()).is_some_and(|req| authorized(&req, token))
}

/// Takes a connection into service, or answers it 503: at most [`MAX_IN_SERVICE`] at once, of
/// which at most [`MAX_UNAUTHENTICATED`] that have not shown the token yet. Whatever the client
/// has sent already is looked at first, so a client that sends its request with the token at
/// once is never turned away for connections that send nothing.
fn dispatch(mut stream: TcpStream, shared: &Arc<Shared>) {
    let accepted = Instant::now();
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(shared.options.write_timeout));
    if shared.in_service.fetch_add(1, Ordering::SeqCst) >= MAX_IN_SERVICE {
        shared.in_service.fetch_sub(1, Ordering::SeqCst);
        reject(stream, shared);
        return;
    }
    let mut slot = Slot { shared: shared.clone(), unauthenticated: false };
    let mut buf = Vec::with_capacity(2048);
    arrived(&mut stream, &mut buf);
    if !shows_token(&buf, &shared.token) {
        if shared.unauthenticated.fetch_add(1, Ordering::SeqCst) >= MAX_UNAUTHENTICATED {
            shared.unauthenticated.fetch_sub(1, Ordering::SeqCst);
            // Not in service while it waits: its head may be on its way.
            drop(slot);
            wait_for_head(Waiting { stream, buf, accepted }, shared);
            return;
        }
        slot.unauthenticated = true;
    }
    serve_on_thread(stream, buf, accepted, slot);
}

/// Over the quota: waits for its head on the grace thread (503 when its queue is full).
fn wait_for_head(w: Waiting, shared: &Arc<Shared>) {
    if let Err(TrySendError::Full(w) | TrySendError::Disconnected(w)) = shared.grace.try_send(w) {
        reject(w.stream, shared);
    }
}

/// The grace thread: each waiting connection is looked at every few milliseconds (without
/// blocking) until its head is complete or its [`GRACE`] is over. A complete head with the
/// token is served (a place in service, counted as having shown the token); anything else is
/// answered 503. None of them holds a place in service while it waits.
fn grace_loop(waiting: &Receiver<Waiting>, shared: &Arc<Shared>) {
    let mut pending: Vec<(Waiting, Instant)> = Vec::new();
    loop {
        let next = if pending.is_empty() {
            match waiting.recv() {
                Ok(w) => Some(w),
                Err(_) => return,
            }
        } else {
            waiting.recv_timeout(Duration::from_millis(3)).ok()
        };
        for w in next.into_iter().chain(std::iter::from_fn(|| waiting.try_recv().ok())) {
            let _ = w.stream.set_nonblocking(true);
            if pending.len() >= GRACE_MAX {
                let (old, _) = pending.remove(0);
                let _ = old.stream.set_nonblocking(false);
                reject(old.stream, shared);
            }
            pending.push((w, Instant::now() + GRACE));
        }
        let now = Instant::now();
        let mut i = 0;
        while i < pending.len() {
            let (w, until) = &mut pending[i];
            let mut chunk = [0u8; 4096];
            let mut closed = false;
            while w.buf.len() <= HEAD_MAX {
                match w.stream.read(&mut chunk) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => w.buf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
            }
            let complete = head_end(&w.buf).is_some() || w.buf.len() > HEAD_MAX;
            if !(complete || closed || now >= *until) {
                i += 1;
                continue;
            }
            // In arrival order still, so the oldest is first.
            let (w, _) = pending.remove(i);
            let _ = w.stream.set_nonblocking(false);
            if closed {
                continue;
            }
            if shows_token(&w.buf, &shared.token) && shared.in_service.fetch_add(1, Ordering::SeqCst) < MAX_IN_SERVICE {
                let slot = Slot { shared: shared.clone(), unauthenticated: false };
                serve_on_thread(w.stream, w.buf, w.accepted, slot);
            } else {
                if shows_token(&w.buf, &shared.token) {
                    shared.in_service.fetch_sub(1, Ordering::SeqCst);
                }
                reject(w.stream, shared);
            }
        }
    }
}

/// Serves a connection taken into service (`slot`) on a thread of its own.
fn serve_on_thread(stream: TcpStream, buf: Vec<u8>, accepted: Instant, mut slot: Slot) {
    let shared = slot.shared.clone();
    // A thread that cannot be made drops the connection (and, with the slot, its count).
    let _ = std::thread::Builder::new().name("api-conn".into()).spawn(move || {
        let answered = catch_unwind(AssertUnwindSafe(|| serve_connection(stream, buf, accepted, &shared, &mut slot)));
        // The answer is out: the slot is free while what the client still sends is drained.
        drop(slot);
        if let Ok(Some(stream)) = answered {
            finish(stream, Duration::from_millis(200));
        }
    });
}

/// Reads and answers one request; the stream back to be finished (None: the client left).
fn serve_connection(mut stream: TcpStream, buf: Vec<u8>, accepted: Instant, shared: &Shared, slot: &mut Slot) -> Option<TcpStream> {
    let head_by = accepted + shared.options.head_timeout.min(shared.options.read_timeout);
    let body_by = accepted + shared.options.read_timeout;
    let reply = match read_request(&mut stream, buf, head_by, body_by, |req| {
        if authorized(req, &shared.token) {
            slot.authenticated();
        }
    }) {
        Ok(req) => catch_unwind(AssertUnwindSafe(|| route(&req, shared)))
            .unwrap_or_else(|_| Reply::error(500, "the supervisor failed while answering this request; it is still running")),
        Err(Refused::Status(code, why)) => Reply::error(code, why),
        Err(Refused::Gone) => return None,
    };
    let reply = match reply {
        Reply::Upgrade { station, accept } => match shared.hub.reserve(&station) {
            Ok(ticket) => {
                let head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
                if stream.write_all(head.as_bytes()).and_then(|()| stream.flush()).is_ok() {
                    shared.hub.join(ticket, stream);
                }
                // Out of the service slots (the caller frees this one).
                return None;
            }
            Err(full) => Reply::error(503, full.why()),
        },
        other => other,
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

/// Where the head ends in `buf` (the index of its blank line), if it has.
fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// The request line and headers (`head` without its blank line).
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

/// Reads one request: its head (after what already arrived, `buf`) by `head_by`, its body by
/// `body_by`. `on_head` sees the head as soon as it is read.
fn read_request(
    stream: &mut TcpStream,
    mut buf: Vec<u8>,
    head_by: Instant,
    body_by: Instant,
    on_head: impl FnOnce(&HttpRequest),
) -> Result<HttpRequest, Refused> {
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = head_end(&buf) {
            break i;
        }
        if buf.len() > HEAD_MAX {
            return Err(HEAD_TOO_LARGE);
        }
        let n = read_some(stream, &mut chunk, head_by)?;
        buf.extend_from_slice(&chunk[..n]);
    };
    let mut req = parse_head(&buf[..end])?;
    on_head(&req);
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
    let mut body: Vec<u8> = buf[end + 4..].to_vec();
    body.truncate(length);
    while body.len() < length {
        let want = (length - body.len()).min(chunk.len());
        let n = read_some(stream, &mut chunk[..want], body_by)?;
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
    /// A live status connection, to be upgraded (`accept`: the `Sec-WebSocket-Accept`).
    Upgrade { station: String, accept: String },
}

impl Reply {
    fn ok(body: Value) -> Reply {
        Reply::Json { status: 200, body, extra: Vec::new() }
    }

    fn error(status: u16, why: impl Into<String>) -> Reply {
        let extra = if status == 401 { vec![("WWW-Authenticate", "Bearer")] } else { Vec::new() };
        let why: String = why.into().chars().take(ERROR_MAX_CHARS).collect();
        Reply::Json { status, body: json!({"error": why}), extra }
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        421 => "Misdirected Request",
        411 => "Length Required",
        413 => "Content Too Large",
        422 => "Unprocessable Content",
        426 => "Upgrade Required",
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
            let extra = [("Content-Security-Policy", PAGE_CSP), ("Referrer-Policy", "no-referrer")];
            let mut out = head(200, "text/html; charset=utf-8", Some(PAGE.len()), &extra).into_bytes();
            out.extend_from_slice(PAGE.as_bytes());
            stream.write_all(&out)
        }
        Reply::Aired { date, path, len } => stream_aired(stream, date, &path, len),
        // Answered by the caller; never written as such.
        Reply::Upgrade { .. } => Ok(()),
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

/// Whether the request carries the token: `Authorization: Bearer <token>`, or, on the live
/// status route only, the `token` query parameter; compared in constant time.
fn authorized(req: &HttpRequest, token: &str) -> bool {
    // `Bearer`, in any case, then one or more spaces (RFC 7235).
    let bearer = req
        .header("Authorization")
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, given)| given.trim_start_matches(' '));
    if bearer.is_some_and(|given| same_token(given, token)) {
        return true;
    }
    events_station(req).is_some() && query_token(req).is_some_and(|given| same_token(given, token))
}

/// The `token` query parameter (None when missing or given twice).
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

/// The station of a live status route (`/api/v1/stations/{id}/events`).
fn events_station(req: &HttpRequest) -> Option<&str> {
    let mut parts = req.path.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(""), Some("api"), Some("v1"), Some("stations"), Some(id), Some("events"), None) => Some(id),
        _ => None,
    }
}

/// `given` is `token`, compared in constant time (of the token's length).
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

fn date_param(req: &HttpRequest) -> Result<Date, Reply> {
    let q = query(req, &["date"]).ok_or_else(|| Reply::error(400, "the only query parameter here is date=YYYY-MM-DD"))?;
    q.get("date")
        .and_then(|d| parse_date(d))
        .ok_or_else(|| Reply::error(400, "date must be a date such as 2026-12-31 (date=YYYY-MM-DD)"))
}

const STATION_ROUTES: [&str; 7] = ["status", "log", "aired", "alarms", "audit", "commands", "events"];

/// Whether the request's `Host` (if it gives one) is this PC by a name the API answers to:
/// 127.0.0.1, localhost, [::1] or the address it listens on, with no port or its own. A web
/// page from elsewhere that reaches the API through a name of its own (DNS rebinding) sends
/// its own name, and is refused.
fn host_allowed(req: &HttpRequest, hosts: &[String], port: u16) -> bool {
    req.header("Host").is_none_or(|host| host_name_allowed(host, hosts, port))
}

/// Whether `host` (a `Host` header's value: a name, with no port or `port`) is one of `hosts`.
fn host_name_allowed(host: &str, hosts: &[String], port: u16) -> bool {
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
    hosts.iter().any(|h| h == name)
}

/// Whether `host` (a `Host` header's value) is an IP address, with no port or `port`. An IP
/// address is never a name a web page from elsewhere can point at this PC (DNS rebinding
/// needs a name).
fn host_is_ip(host: &str, port: u16) -> bool {
    let own_port = format!(":{port}");
    let name = host.strip_suffix(own_port.as_str()).unwrap_or(host);
    let name = name.strip_prefix('[').and_then(|n| n.strip_suffix(']')).unwrap_or(name);
    name.parse::<IpAddr>().is_ok()
}

fn route(req: &HttpRequest, shared: &Shared) -> Reply {
    let by_ip = shared.any_ip && req.header("Host").is_some_and(|h| host_is_ip(h, shared.port));
    if !by_ip && !host_allowed(req, &shared.hosts, shared.port) {
        return Reply::error(421, "this API answers only to 127.0.0.1, localhost, [::1] or its own address (the Host header)");
    }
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
                "status" => status_reply(backend.status(id)),
                "log" => match date_param(req) {
                    Ok(date) => backend.log(id, date).map_or_else(|(code, why)| Reply::error(code, why), Reply::ok),
                    Err(r) => r,
                },
                // With no date: the station's current log date (commands::current_log_date,
                // the rule a reload without a date follows), not the client's clock.
                "aired" => match query(req, &["date"]).map(|q| q.contains_key("date")) {
                    Some(false) => match commands::current_log_date(&state, OffsetDateTime::now_utc()) {
                        Some(date) => aired_reply(&state, date),
                        None => Reply::error(404, "no log has been published for this station yet, so there is no record of what aired"),
                    },
                    _ => match date_param(req) {
                        Ok(date) => aired_reply(&state, date),
                        Err(r) => r,
                    },
                },
                "alarms" => alarms_reply(req, backend, id, &state),
                "events" => events_reply(req, shared, id),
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

/// Whether a live status request's `Origin` is the status page of this API: `http://` and
/// the request's own `Host`, which must be a name the API answers to, by the same rule as
/// for every request (so, when the API listens on every address of the PC, also an IP
/// address).
fn origin_allowed(origin: &str, host_header: Option<&str>, hosts: &[String], port: u16, any_ip: bool) -> bool {
    let origin = origin.to_ascii_lowercase();
    let host = origin.strip_prefix("http://").unwrap_or("");
    let same = host_header.is_none_or(|h| h.eq_ignore_ascii_case(host));
    !host.is_empty() && same && (host_name_allowed(host, hosts, port) || (any_ip && host_is_ip(host, port)))
}

/// A live status request: checked (the token was already), then to be upgraded. Its `Origin`,
/// when sent, must be `http://` and the request's own `Host` (a page of another site cannot
/// open it); it must ask for WebSocket version 13 with a key.
fn events_reply(req: &HttpRequest, shared: &Shared, id: &str) -> Reply {
    if query(req, &["token"]).is_none() {
        return Reply::error(400, "the only query parameter here is token=<the API token>");
    }
    if let Some(origin) = req.header("Origin") {
        if !origin_allowed(origin, req.header("Host"), &shared.hosts, shared.port, shared.any_ip) {
            return Reply::error(403, "the live status opens only from the status page of this PC (the Origin header)");
        }
    }
    let has = |name: &str, word: &str| {
        req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).flat_map(|(_, v)| v.split(',')).any(|w| w.trim().eq_ignore_ascii_case(word))
    };
    if !has("Upgrade", "websocket") || !has("Connection", "upgrade") || req.header("Sec-WebSocket-Version") != Some("13") {
        return Reply::Json {
            status: 426,
            body: json!({"error": "this route is the live status: open it as a WebSocket (version 13)"}),
            extra: vec![("Upgrade", "websocket"), ("Sec-WebSocket-Version", "13")],
        };
    }
    let key = req.header("Sec-WebSocket-Key").unwrap_or("");
    let key_ok = key.len() == 24 && key.ends_with("==") && key[..22].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    if !key_ok {
        return Reply::error(400, "the Sec-WebSocket-Key is missing or not 16 bytes in base64");
    }
    Reply::Upgrade { station: id.to_owned(), accept: tungstenite::handshake::derive_accept_key(key.as_bytes()) }
}

/// A status older than this is not served as current.
pub const STATUS_MAX_AGE_MS: i64 = 3_000;

/// The latest status with its age (`age_ms`), or 503 when there is none or it is over 3 s old
/// (its producer is stuck).
fn status_reply(status: Option<Arc<Status>>) -> Reply {
    let Some(s) = status else { return Reply::error(503, "the status is not ready yet; try again in a moment") };
    let age_ms = i64::try_from((OffsetDateTime::now_utc() - s.time).whole_milliseconds()).unwrap_or(i64::MAX);
    if age_ms > STATUS_MAX_AGE_MS {
        return Reply::error(503, format!("status not available: the newest is {} s old", age_ms / 1000));
    }
    let mut body = s.to_json();
    body["age_ms"] = json!(age_ms.max(0));
    Reply::ok(body)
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
    /// `play_now`: the item to play. `skip`: optional, with `log_date`: the item meant.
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
    #[serde(default)]
    request_id: Option<String>,
    /// `page` from the status page; `api` (the default) otherwise.
    #[serde(default)]
    source: Option<String>,
}

/// Why a body is not a command: its name for the audit (if it got that far) and why.
struct NotACommand {
    command: Option<&'static str>,
    why: String,
}

/// The command a body asks for, as a request from the API; or why it is not one, with what
/// of the request could be read (for its audit line).
fn parse_command(body: &[u8]) -> Result<Request, (Request, NotACommand)> {
    let b: CommandBody = match serde_json::from_slice(body) {
        Ok(b) => b,
        Err(e) => {
            let empty = Request { command: Command::Skip, who: String::new(), source: "api".into(), reason: String::new(), request_id: None };
            return Err((empty, NotACommand { command: None, why: format!("the body is not a command: {e}") }));
        }
    };
    let mut req = Request {
        command: Command::Skip,
        who: b.who.clone().unwrap_or_else(|| "unnamed".to_owned()),
        source: b.source.clone().unwrap_or_else(|| "api".to_owned()),
        reason: b.reason.clone().unwrap_or_default(),
        request_id: b.request_id.clone(),
    };
    let fail = |req: &Request, name: Option<&'static str>, why: String| Err((req.clone(), NotACommand { command: name, why }));
    let date = |v: &Option<String>| v.as_deref().and_then(parse_date);
    req.command = match b.command.as_str() {
        // With an item: skipped only if that item is the one on air when the skip lands.
        "skip" => match (&b.item_id, &b.log_date) {
            (None, None) => Command::Skip,
            (Some(id), Some(_)) => {
                if !valid_item_id(id) {
                    return fail(&req, Some("skip"), "item_id must be 1 to 96 letters, digits, '_', '-' or '+'".to_owned());
                }
                let Some(log_date) = date(&b.log_date) else {
                    return fail(&req, Some("skip"), "log_date must be a date such as 2026-12-31".to_owned());
                };
                Command::SkipItem { item_id: id.clone(), log_date }
            }
            _ => return fail(&req, Some("skip"), "a skip that names its item needs both item_id and log_date".to_owned()),
        },
        "stop" => Command::Stop,
        "resume" => Command::Resume,
        "play_now" => {
            let id = b.item_id.clone().unwrap_or_default();
            if !valid_item_id(&id) {
                return fail(&req, Some("play_now"), "item_id must be 1 to 96 letters, digits, '_', '-' or '+'".to_owned());
            }
            let Some(log_date) = date(&b.log_date) else {
                return fail(&req, Some("play_now"), "log_date must be a date such as 2026-12-31".to_owned());
            };
            Command::PlayNow { item_id: id, log_date }
        }
        // No date: the station's current log date, decided when it is carried out.
        "reload_log" => match (&b.date, date(&b.date)) {
            (None, _) => Command::ReloadLog { date: None },
            (Some(_), Some(date)) => Command::ReloadLog { date: Some(date) },
            (Some(_), None) => return fail(&req, Some("reload_log"), "date must be a date such as 2026-12-31".to_owned()),
        },
        _ => return fail(&req, None, "command must be one of skip, stop, resume, play_now, reload_log".to_owned()),
    };
    Ok(req)
}

fn command_reply(req: &HttpRequest, backend: &dyn Backend, id: &str, state: &Path) -> Reply {
    if query(req, &[]).is_none() {
        return Reply::error(400, "commands take no query parameters");
    }
    let refuse = |r: &Request, command: Option<&'static str>, why: String| {
        let entry = AuditEntry {
            station: id,
            command,
            args: if command.is_some() { r.command.args() } else { json!({}) },
            who: &r.who,
            source: if r.source == "page" { "page" } else { "api" },
            reason: &r.reason,
            request_id: r.request_id.as_deref(),
            result: AuditResult::Refused(why.clone()),
        };
        let _ = commands::write_audit(state, &entry);
        Reply::error(400, why)
    };
    let request = match parse_command(&req.body) {
        Ok(r) => r,
        Err((r, not)) => return refuse(&r, not.command, not.why),
    };
    if let Err(e) = commands::check_request(&request) {
        return refuse(&request, Some(request.command.name()), e.to_string());
    }
    match backend.command(id, request) {
        Ok(done) => Reply::ok(json!({
            "from_block": done.from_block,
            "heard_at": done.heard_at.format(&Rfc3339).unwrap_or_default(),
            "detail": done.detail,
            "duplicate": done.duplicate,
            "unchanged": done.unchanged,
            "date": done.date.map(date_text),
        })),
        Err(e) => {
            let status = match e {
                CommandError::NothingPlaying | CommandError::AlreadyStopped | CommandError::NotStopped | CommandError::NotOnAir(_) => 409,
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
    // The newest version in force that can be read: the one the engines play (they pass over
    // a version whose file is lost or damaged, and so does this).
    let mut versions: Vec<aired_log::Published> = list.iter().filter(|p| p.date == date && p.from_block <= now_block).cloned().collect();
    if versions.is_empty() {
        return Err((404, format!("no log for {} is in force now", date_text(date))));
    }
    versions.sort_by_key(|p| std::cmp::Reverse(p.version));
    versions.dedup_by_key(|p| p.version);
    let mut unreadable = String::new();
    let loaded = versions.iter().find_map(|p| match aired_log::load_version(&state, p) {
        Ok(log) => Some((p.clone(), log)),
        Err(e) => {
            if unreadable.is_empty() {
                unreadable = e.to_string();
            }
            None
        }
    });
    let Some((version, log)) = loaded else {
        return Err((500, format!("the log cannot be read: {unreadable}")));
    };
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
                // A stretch is asked for piece by piece (a UTC midnight, or a version coming
                // into force, ends a piece, and the next may be planned differently): an item
                // counts where it starts, and what a stretch dropped counts once the stretch
                // has played to its own end.
                let starts_here = |p: &&aired_render::Placed| p.start_frame < s.to_frame && (p.start_frame >= s.from_frame || f == first);
                for p in s.timeline.placed.iter().filter(|p| p.log_date == date).filter(starts_here) {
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
                if s.to_frame >= s.timeline.to_frame {
                    for d in s.timeline.dropped.iter().filter(|d| d.log_date == date && !placed.contains_key(&d.item_id)) {
                        dropped.entry(d.item_id.clone()).or_insert_with(|| drop_reason(&d.reason).to_owned());
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// When the API listens on every address of the PC, a `Host` that is an IP address (with
    /// no port or the API's) is taken; a name never is.
    #[test]
    fn an_ip_address_is_never_a_rebinding_name() {
        for ok in ["192.168.1.5", "192.168.1.5:8787", "10.0.0.1:8787", "[fe80::1]", "[fe80::1]:8787", "::1"] {
            assert!(host_is_ip(ok, 8787), "{ok}");
        }
        for bad in ["evil.example", "evil.example:8787", "192.168.1.5.evil.example", "192.168.1.5:80", "", "localhost", "[evil]:8787", "1.2.3"] {
            assert!(!host_is_ip(bad, 8787), "{bad}");
        }
    }

    /// The live status (a WebSocket) takes the page's `Origin` by the same rule as the page's
    /// own `Host`: listening on this PC only, nothing changes; listening on every address,
    /// the page opened by the PC's IP address may open it, and another site's page still not.
    #[test]
    fn the_live_status_origin_follows_the_host_rule() {
        let hosts = vec!["127.0.0.1".to_owned(), "localhost".to_owned(), "[::1]".to_owned()];
        let lan = "192.168.1.5:8787";
        // Listening on this PC only (the default): as before.
        assert!(origin_allowed("http://127.0.0.1:8787", Some("127.0.0.1:8787"), &hosts, 8787, false));
        assert!(origin_allowed("http://localhost:8787", Some("localhost:8787"), &hosts, 8787, false));
        assert!(!origin_allowed("http://192.168.1.5:8787", Some(lan), &hosts, 8787, false));
        assert!(!origin_allowed("http://evil.example", Some("127.0.0.1:8787"), &hosts, 8787, false));
        assert!(!origin_allowed("https://127.0.0.1:8787", Some("127.0.0.1:8787"), &hosts, 8787, false));
        // Listening on every address.
        assert!(origin_allowed("http://192.168.1.5:8787", Some(lan), &hosts, 8787, true));
        assert!(origin_allowed("http://127.0.0.1:8787", Some("127.0.0.1:8787"), &hosts, 8787, true));
        assert!(!origin_allowed("http://evil.example:8787", Some("evil.example:8787"), &hosts, 8787, true), "a name is never taken");
        assert!(!origin_allowed("http://evil.example", Some(lan), &hosts, 8787, true), "another site's page");
        assert!(!origin_allowed("http://192.168.1.6:8787", Some(lan), &hosts, 8787, true), "not the request's own host");
        assert!(!origin_allowed("http://192.168.1.5:80", Some("192.168.1.5:80"), &hosts, 8787, true), "another port");
    }
}
