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
//!
//! **Two keys.** With `keys_dir` in the settings the API knows two keys instead, made and
//! kept by the same rules in that folder: the person's (`operator.key`,
//! [`Principal::Operator`]) and the assistant's (`assistant.key`, [`Principal::Assistant`]).
//! Either is taken wherever the token is; what each may do is decided per route (track A).
//!
//! **Setup.** `GET /setup` is the setup page (`web/setup.html`), served like `/`. With no
//! station in the settings the supervisor runs this API and nothing else, and
//! `GET /api/v1/system` says `"setup_needed": true`.
//!
//! **Route sets.** After the `Host` check and the token, the station routes (`routes`) answer
//! first; what they do not answer goes to each [`RouteSet`] given to [`start`], in order, and
//! what none of them answers is 404. A route set sees the request ([`ApiRequest`]) and who sent
//! it ([`Principal`]), and answers with a [`Reply`].
//!
//! The parts: `http` (reading a request, writing an answer), `auth` (the keys, `Host` and
//! `Origin`), `routes` (the system and station routes), `history` (history files, the planned
//! log), and the route sets the supervisor gives [`start`]: [`AccessRoutes`], [`SetupRoutes`],
//! [`LibraryRoutes`] (stubs until tracks A and D fill them in).

mod auth;
mod history;
mod http;
mod routes;
mod routes_access;
mod routes_library;
mod routes_setup;
#[cfg(test)]
mod test_backend {
    //! A backend with no station, for the route sets' own tests.
    use super::Backend;
    use crate::alarms::Alarm;
    use crate::commands::{CommandError, Done, Request};
    use crate::status::Status;
    use serde_json::Value;
    use std::path::PathBuf;
    use std::sync::Arc;
    use time::Date;

    pub struct NoStations;

    impl Backend for NoStations {
        fn station_ids(&self) -> Vec<String> {
            Vec::new()
        }
        fn state_dir(&self, _station: &str) -> Option<PathBuf> {
            None
        }
        fn status(&self, _station: &str) -> Option<Arc<Status>> {
            None
        }
        fn alarms(&self, _station: &str) -> Option<Vec<Alarm>> {
            None
        }
        fn command(&self, _station: &str, _req: Request) -> Result<Done, CommandError> {
            Err(CommandError::BadRequest("no station".into()))
        }
        fn log(&self, _station: &str, _date: Date) -> Result<Value, (u16, String)> {
            Err((404, "no station".into()))
        }
    }
}

pub use crate::access::{Keys, Principal};
pub(crate) use auth::{Whose, load_or_make};
pub use auth::{
    TOKEN_FILE, folder_untrusted_because, is_superuser, load_or_create_key, load_or_create_key_at, load_or_create_token,
    readable_by_others, untrusted_because,
};
pub use history::planned_log;
pub use http::Reply;
pub use routes::STATUS_MAX_AGE_MS;
pub use routes_access::AccessRoutes;
pub use routes_library::LibraryRoutes;
pub use routes_setup::SetupRoutes;

use crate::access::{AccessShared, load_or_create_keys};
use crate::alarms::{Alarm, Alarms, Bell};
use crate::commands::{self, CommandError, CommandMsg, Done, Request};
use crate::settings::{Settings, StationSettings};
use crate::status::{Status, StatusShared};
use crate::ws::Hub;
use auth::{authorized, host_allowed, host_is_ip, who};
pub use http::{QUERY_PAIRS_MAX, QUERY_TEXT_MAX};
use http::{Body, HttpRequest, Refused, head_end, parse_head, read_request, write_reply};
use serde_json::Value;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use time::Date;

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
pub const PAGE: &str = include_str!("../../web/index.html");
/// The setup page: one self-contained file, built in, served like the status page.
pub const SETUP_PAGE: &str = include_str!("../../web/setup.html");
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
    /// The station's access state: its switch and the requests waiting for a person (None:
    /// no such station, or a backend without one).
    fn access(&self, _station: &str) -> Option<Arc<AccessShared>> {
        None
    }
    /// What `GET /api/v1/system` says of this installation.
    fn system(&self) -> SystemInfo {
        SystemInfo::default()
    }
}

/// How the supervisor was started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunMode {
    /// As a system service, with nobody signed in.
    Background,
    /// When a person signs in.
    SignedIn,
    /// Started by hand (a terminal, a script, a test).
    #[default]
    ByHand,
}

impl RunMode {
    /// `background`, `signed-in` or `by-hand`.
    pub fn name(self) -> &'static str {
        match self {
            RunMode::Background => "background",
            RunMode::SignedIn => "signed-in",
            RunMode::ByHand => "by-hand",
        }
    }
}

/// What `GET /api/v1/system` says besides the stations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemInfo {
    /// The folder of the settings file (None: not known).
    pub data_dir: Option<PathBuf>,
    pub run_mode: RunMode,
}

/// One station as the API sees it.
pub struct StationApi {
    pub settings: StationSettings,
    pub status: Arc<StatusShared>,
    pub alarms: Arc<Mutex<Alarms>>,
    pub access: Arc<AccessShared>,
}

/// The supervisor behind the API: statuses and alarms shared with the stations' threads,
/// commands sent to the main loop.
pub struct SupervisorBackend {
    pub stations: Vec<StationApi>,
    pub commands: Mutex<Sender<CommandMsg>>,
    pub system: SystemInfo,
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

    fn access(&self, station: &str) -> Option<Arc<AccessShared>> {
        self.find(station).map(|(_, s)| s.access.clone())
    }

    fn system(&self) -> SystemInfo {
        self.system.clone()
    }
}

// --- route sets -------------------------------------------------------------------------------------

/// More routes, beside the station routes: asked, in the order given to [`start`], for every
/// request the station routes do not answer.
pub trait RouteSet: Send + Sync + 'static {
    /// None: not mine. Called after the Host check and after `who` is known.
    fn handle(&self, req: &ApiRequest<'_>, who: Principal) -> Option<Reply>;
}

/// A request as a [`RouteSet`] sees it.
pub struct ApiRequest<'a> {
    /// `GET`, `POST`, …
    pub method: &'a str,
    /// The path split at `/`, not decoded. It keeps the leading empty segment, as the
    /// station routes match it: `/api/v1/x` is `["", "api", "v1", "x"]`.
    pub segments: Vec<&'a str>,
    /// The query's `key=value` pairs in order, percent-decoded (`+` is a space; a key without
    /// `=` has an empty value): at most [`QUERY_PAIRS_MAX`] pairs, each key and value at most
    /// [`QUERY_TEXT_MAX`] characters, no control characters, no name given twice. A query that
    /// breaks these rules is answered 400 before any route set is asked. A `token` parameter is
    /// never in it (a key is not handed on).
    pub query: Vec<(String, String)>,
    /// The body (at most [`BODY_MAX`] bytes).
    pub body: &'a [u8],
    /// The request came from this PC.
    pub peer_is_loopback: bool,
    pub backend: &'a dyn Backend,
}

impl ApiRequest<'_> {
    /// The value of the query parameter `name` (each is given at most once).
    pub fn param(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

// --- starting ---------------------------------------------------------------------------------------

/// Starts the API as the settings say: removes an old `<runtime-dir>/api-port` first, refuses an
/// address other computers can reach unless `api.allow_lan` is set, takes (or makes) the keys,
/// binds, writes the port to `<runtime-dir>/api-port` (a failure to write it is a failed start)
/// and serves until `stop`, with the station routes and then each of
/// `extra` (see [`RouteSet`]). The error says why it did not start (the supervisor runs on
/// without it).
pub fn start(
    settings: &Settings,
    backend: Arc<dyn Backend>,
    extra: Vec<Box<dyn RouteSet>>,
    stop: &'static AtomicBool,
) -> Result<SocketAddr, String> {
    // A port file left by an earlier run names a port that may now be anyone's: it goes before
    // anything else (even a start refused for its settings must not leave it), and a new one
    // is written only once the listener is ours.
    remove_port_file(&settings.runtime_dir);
    let ip: IpAddr = settings.api.listen.parse().map_err(|_| format!("{:?} is not an IP address", settings.api.listen))?;
    if !ip.is_loopback() && !settings.api.allow_lan {
        return Err(format!(
            "{ip} can be reached from other computers; the control API listens only on this PC (such as 127.0.0.1) unless the settings say \"api\": {{\"allow_lan\": true}}"
        ));
    }
    let keys = load_or_create_keys(settings).map_err(|e| format!("its keys cannot be used: {e}"))?;
    let listener = TcpListener::bind((ip, settings.api.port)).map_err(|e| format!("cannot listen on {ip} port {}: {e}", settings.api.port))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    // Clients find the API by this file only: without it the API would run where nothing can
    // reach it, so a file that cannot be written is a start that failed, said plainly.
    write_port_file(&settings.runtime_dir, addr.port())?;
    if let Err(e) = serve_with_routes(listener, keys, backend, extra, ServeOptions::default(), stop) {
        remove_port_file(&settings.runtime_dir);
        return Err(e.to_string());
    }
    Ok(addr)
}

/// For `--check`: a warning when the account running this cannot write the runtime folder (or,
/// when it is not there yet, the nearest folder above it), so the API could not write its port
/// file and would not start. Unix; elsewhere None.
pub fn port_file_warning(runtime_dir: &std::path::Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let folder = runtime_dir.ancestors().find(|p| p.exists())?;
        let c = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
        // SAFETY: a valid C string; access only reads.
        let writable = unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0;
        (!writable).then(|| {
            format!(
                "warning: this account cannot write {}, so Aired could not write its port file ({}) and its control API \
                 would not start. Run Aired as an account that can write there, or change runtime_dir.",
                folder.display(),
                runtime_dir.join(PORT_FILE).display()
            )
        })
    }
    #[cfg(not(unix))]
    {
        let _ = runtime_dir;
        None
    }
}

/// Writes `<runtime_dir>/api-port` (beside it first, then renamed into place).
fn write_port_file(runtime_dir: &std::path::Path, port: u16) -> Result<(), String> {
    let port_file = runtime_dir.join(PORT_FILE);
    let tmp = runtime_dir.join(format!("{PORT_FILE}.tmp"));
    fs::create_dir_all(runtime_dir)
        .and_then(|()| fs::write(&tmp, format!("{port}\n")))
        .and_then(|()| fs::rename(&tmp, &port_file))
        .map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!(
            "it could not write {} ({e}), and programs on this computer find the control API only through that file, \
             so it has not started. Let the account Aired runs as write to {}, then start Aired again",
            port_file.display(),
            runtime_dir.display()
        )
    })
}

/// Removes `<runtime_dir>/api-port`: done before the API starts and when the supervisor stops,
/// so that the file names a port only while Aired's API is the one listening on it (a crash
/// leaves it until the next start). Clients read the port from it and nowhere else.
pub fn remove_port_file(runtime_dir: &std::path::Path) {
    let _ = fs::remove_file(runtime_dir.join(PORT_FILE));
}

struct Shared {
    keys: Keys,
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
    /// The route sets asked after the station routes, in order.
    extra: Vec<Box<dyn RouteSet>>,
}

/// A connection over the unauthenticated quota, waiting for its head: what has arrived, when
/// it was accepted.
struct Waiting {
    stream: TcpStream,
    buf: Vec<u8>,
    accepted: Instant,
}

/// Serves the API on `listener` until `stop` (see the module docs), with the station routes
/// only. Returns the accept thread.
pub fn serve(
    listener: TcpListener,
    token: String,
    backend: Arc<dyn Backend>,
    options: ServeOptions,
    stop: &'static AtomicBool,
) -> io::Result<JoinHandle<()>> {
    serve_with_routes(listener, Keys::operator_only(token), backend, Vec::new(), options, stop)
}

/// As [`serve`], with the keys `keys` (two with an assistant's key), and each of `extra`
/// asked, in order, for what the station routes do not answer (see [`RouteSet`]).
pub fn serve_with_routes(
    listener: TcpListener,
    keys: Keys,
    backend: Arc<dyn Backend>,
    extra: Vec<Box<dyn RouteSet>>,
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
        keys,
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
        extra,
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
fn shows_token(buf: &[u8], keys: &Keys) -> bool {
    head_end(buf).and_then(|end| parse_head(&buf[..end]).ok()).is_some_and(|req| authorized(&req, keys))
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
    if !shows_token(&buf, &shared.keys) {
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
            if shows_token(&w.buf, &shared.keys) && shared.in_service.fetch_add(1, Ordering::SeqCst) < MAX_IN_SERVICE {
                let slot = Slot { shared: shared.clone(), unauthenticated: false };
                serve_on_thread(w.stream, w.buf, w.accepted, slot);
            } else {
                if shows_token(&w.buf, &shared.keys) {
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
    let peer_is_loopback = stream.peer_addr().is_ok_and(|a| a.ip().to_canonical().is_loopback());
    let reply = match read_request(&mut stream, buf, head_by, body_by, |req| {
        if authorized(req, &shared.keys) {
            slot.authenticated();
        }
    }) {
        Ok(req) => catch_unwind(AssertUnwindSafe(|| route(&req, shared, peer_is_loopback)))
            .unwrap_or_else(|_| Reply::error(500, "the supervisor failed while answering this request; it is still running")),
        Err(Refused::Status(code, why)) => Reply::error(code, why),
        Err(Refused::Gone) => return None,
    };
    let reply = match reply {
        Reply(Body::Upgrade { station, accept }) => match shared.hub.reserve(&station) {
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

// --- routing ----------------------------------------------------------------------------------------

/// The `Host` check, the page, the token; then the station routes, then each route set.
fn route(req: &HttpRequest, shared: &Shared, peer_is_loopback: bool) -> Reply {
    let by_ip = shared.any_ip && req.header("Host").is_some_and(|h| host_is_ip(h, shared.port));
    if !by_ip && !host_allowed(req, &shared.hosts, shared.port) {
        return Reply::error(421, "this API answers only to 127.0.0.1, localhost, [::1] or its own address (the Host header)");
    }
    for (path, page) in [("/", PAGE), ("/setup", SETUP_PAGE)] {
        if req.path == path {
            return if req.method == "GET" { Reply::html(page) } else { routes::method_not_allowed("GET") };
        }
    }
    let Some(who) = who(req, &shared.keys) else {
        // The person's key file: operator.key in the keys folder when there is one, else the
        // old api-token in the runtime folder.
        return Reply::error(
            401,
            if shared.keys.assistant.is_some() {
                "this needs a key: Authorization: Bearer <the person's key, in operator.key in the keys folder>"
            } else {
                "this needs a key: Authorization: Bearer <the key in the api-token file in the runtime folder>"
            },
        );
    };
    let segments: Vec<&str> = req.path.split('/').collect();
    if let Some(reply) = routes::station_routes(req, &segments, shared, who) {
        return reply;
    }
    let query = match http::decoded_query(req.query.as_deref()) {
        Ok(q) => q,
        Err(why) => return Reply::error(400, why),
    };
    let api_req = ApiRequest { method: &req.method, segments, query, body: &req.body, peer_is_loopback, backend: &*shared.backend };
    shared.extra.iter().find_map(|set| set.handle(&api_req, who)).unwrap_or_else(|| Reply::error(404, "no such route"))
}
