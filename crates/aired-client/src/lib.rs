//! The one way programs on this PC reach Aired's control API: `aired` (the command line),
//! `aired-mcp` (the assistant's tools) and their tests.
//!
//! [`find`] reads where the API listens and the key to use from Aired's own files: the settings
//! (only `runtime_dir`, `keys_dir`, `assistant_key` and `api.*`), the port Aired's API is
//! listening on (`<runtime dir>/api-port`, which exists only while it listens; never the fixed
//! port of the settings) and the key file. Callers call it afresh for each
//! request or session, so a restarted Aired (a new port, a new key) is found again.
//! [`Client`] sends one request per connection and reads one JSON answer, with fixed limits
//! ([`Limits`]). Every error is a [`ClientError`] whose text is plain words for anyone.
//!
//! **Keys stay secret.** A key is sent only in the `Authorization` header, never in a query,
//! never printed or logged; `Debug` of [`Found`] and [`Client`] shows `(hidden)` instead.
//!
//! **Only where Aired listens.** [`find`] gives the loopback address the settings name; an
//! address other computers can reach only when the settings allow it (`api.allow_lan`), as
//! Aired itself does. Listening on every address (`0.0.0.0`, `::`) is reached on loopback.
//! [`Client`] refuses to send a key elsewhere, and sends it only while Aired's supervisor holds
//! its single-instance lock (`<runtime dir>/aired-station.lock`): a port file a crash left
//! behind may name a port someone else has taken since. Key, port and settings files are read
//! only when they are small plain files.
//!
//! **No rules here.** Who may do what is the API's answer, passed on as
//! [`ClientError::Refused`] with the API's own code and words.
//!
//! With the feature `fake`, [`fake::FakeApi`] stands in for the API in other crates' tests.

use serde_json::Value;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(any(test, feature = "fake"))]
pub mod fake;
#[cfg(test)]
mod tests;

/// Which of Aired's two keys to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// The person's key: `<keys_dir>/operator.key`, or the older `<runtime dir>/api-token`
    /// when the settings have no `keys_dir`.
    Operator,
    /// The assistant's key: `assistant_key`, else `<keys_dir>/assistant.key`. There is none
    /// without `keys_dir`.
    Assistant,
}

/// Where the API is and the key to show it. Made only by [`find`] (and, in tests,
/// [`fake::FakeApi::found`]): it also carries what the settings allow (an address other
/// computers can reach) and how to tell that Aired is the one listening, which [`Client`]
/// checks before it sends the key.
#[derive(Clone)]
pub struct Found {
    pub addr: SocketAddr,
    /// 64 hex characters. Never printed.
    pub key: String,
    pub which: Key,
    /// The settings let the API listen where other computers can reach it (`api.allow_lan`).
    lan_allowed: bool,
    /// How to tell that Aired is running before the key is sent.
    alive: Alive,
}

/// How a [`Client`] tells that Aired is running before it sends a key.
#[derive(Clone, Debug)]
enum Alive {
    /// The supervisor holds its single-instance lock, `<runtime dir>/aired-station.lock`, a
    /// file owned by root or by one of `owners` (Unix: the owners of the settings folder and
    /// of the keys folder, which are Aired's).
    Lock { path: PathBuf, owners: Vec<u32> },
    /// Not checked: the stand-in for tests ([`fake::FakeApi`]).
    #[cfg_attr(not(any(test, feature = "fake")), allow(dead_code))]
    Unchecked,
}

impl fmt::Debug for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Found")
            .field("addr", &self.addr)
            .field("key", &"(hidden)")
            .field("which", &self.which)
            .field("lan_allowed", &self.lan_allowed)
            .field("alive", &self.alive)
            .finish()
    }
}

impl Found {
    /// A `Found` that is not checked for a running Aired: the stand-in's, for tests.
    #[cfg(any(test, feature = "fake"))]
    pub(crate) fn unchecked(addr: SocketAddr, key: String, which: Key) -> Found {
        Found { addr, key, which, lan_allowed: false, alive: Alive::Unchecked }
    }
}

/// The supervisor's single-instance lock file, in the runtime folder (`aired_station::LOCK_FILE`;
/// written out here, as this crate does not depend on aired-station).
const LOCK_FILE: &str = "aired-station.lock";
/// The most read of the settings file.
const SETTINGS_MAX: u64 = 1024 * 1024;
/// The most read of a key file or the port file.
const SMALL_FILE_MAX: u64 = 256;
/// The longest refusal (words or code) passed on from the API: Aired's own are at most 300
/// characters, so a longer one is not Aired's.
const REFUSAL_MAX_CHARS: usize = 300;

/// How long and how much the client waits for and takes. Tests shorten them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// To connect.
    pub connect: Duration,
    /// For the whole answer, from the start of the request.
    pub answer: Duration,
    /// The largest answer body taken, in bytes.
    pub answer_max: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { connect: Duration::from_secs(2), answer: Duration::from_secs(10), answer_max: 64 * 1024 * 1024 }
    }
}

/// The settings file: `AIRED_SETTINGS` if set (and not empty); else, on Windows,
/// `%ProgramData%\Aired\aired.json`; on macOS `/Library/Application Support/Aired/aired.json`;
/// elsewhere `/etc/aired/aired.json`.
pub fn settings_path() -> PathBuf {
    settings_path_from(std::env::var_os("AIRED_SETTINGS"))
}

fn settings_path_from(var: Option<OsString>) -> PathBuf {
    match var {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => default_settings_path(),
    }
}

#[cfg(windows)]
fn default_settings_path() -> PathBuf {
    let base = std::env::var_os("ProgramData").filter(|v| !v.is_empty()).unwrap_or_else(|| OsString::from(r"C:\ProgramData"));
    PathBuf::from(base).join("Aired").join("aired.json")
}

#[cfg(target_os = "macos")]
fn default_settings_path() -> PathBuf {
    PathBuf::from("/Library/Application Support/Aired/aired.json")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn default_settings_path() -> PathBuf {
    PathBuf::from("/etc/aired/aired.json")
}

/// The settings fields the client reads (as Aired reads them: relative paths from the
/// settings file's folder, the same defaults).
struct Wanted {
    runtime_dir: PathBuf,
    keys_dir: Option<PathBuf>,
    assistant_key: Option<PathBuf>,
    listen: String,
    allow_lan: bool,
}

/// Where the API is and the key for `which`, from the settings file at `settings`, the port
/// file and the key file, read now.
pub fn find(settings: &Path, which: Key) -> Result<Found, ClientError> {
    let w = read_settings(settings)?;
    let addr_ip = listen_ip(&w, settings)?;
    let key_path = match which {
        Key::Operator => match &w.keys_dir {
            Some(dir) => dir.join("operator.key"),
            None => w.runtime_dir.join("api-token"),
        },
        Key::Assistant => match (&w.keys_dir, &w.assistant_key) {
            (None, _) => return Err(ClientError::NoAssistantKey),
            (Some(_), Some(file)) => file.clone(),
            (Some(dir), None) => dir.join("assistant.key"),
        },
    };
    let key = read_key(&key_path, which)?;
    let port = read_port(&w)?;
    let keys_folder = w.keys_dir.clone().unwrap_or_else(|| w.runtime_dir.clone());
    let owners = [settings.parent(), Some(keys_folder.as_path())].into_iter().flatten().filter_map(owner_of).collect();
    let alive = Alive::Lock { path: w.runtime_dir.join(LOCK_FILE), owners };
    Ok(Found { addr: SocketAddr::new(addr_ip, port), key, which, lan_allowed: w.allow_lan, alive })
}

fn read_settings(path: &Path) -> Result<Wanted, ClientError> {
    let shown = path.display();
    let text = match read_small(path, SETTINGS_MAX) {
        Ok(Some(t)) => t,
        Ok(None) => {
            return Err(ClientError::NotInstalled(format!(
                "Aired's settings file ({shown}) is not a plain file of settings (it is too large, or a folder, device or pipe). Point AIRED_SETTINGS at Aired's settings file."
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(ClientError::NotInstalled(format!(
                "Aired is not set up on this computer: there is no settings file at {shown}. Install Aired, or point AIRED_SETTINGS at its settings file."
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            return Err(ClientError::NotInstalled(format!(
                "This account is not allowed to read Aired's settings file ({shown}). Run this as an account that may, or ask whoever looks after this computer."
            )));
        }
        Err(e) => {
            return Err(ClientError::NotInstalled(format!("Aired's settings file ({shown}) could not be read: {}.", words(&e))));
        }
    };
    let broken = |what: &str| {
        ClientError::NotInstalled(format!(
            "Aired's settings file ({shown}) cannot be used: {what}. Run \"aired-station --check\" to see what is wrong, and fix the file."
        ))
    };
    let v: Value = serde_json::from_str(&text).map_err(|_| broken("it is not valid"))?;
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let base = std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf());
    let path_field = |name: &str| -> Result<Option<PathBuf>, ClientError> {
        match v.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() => Ok(Some(base.join(s))),
            Some(_) => Err(broken(&format!("{name} does not name a folder or file"))),
        }
    };
    let runtime_dir = path_field("runtime_dir")?.ok_or_else(|| broken("it does not say where Aired's runtime folder is (runtime_dir)"))?;
    let keys_dir = path_field("keys_dir")?;
    let assistant_key = path_field("assistant_key")?;
    let api = match v.get("api") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(broken("api is not a group of settings")),
    };
    let listen = match api.get("listen") {
        None => "127.0.0.1".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(broken("api.listen is not an address")),
    };
    // Checked as Aired checks it, but never used: the port comes from the port file only.
    if let Some(p) = api.get("port") {
        p.as_u64().and_then(|p| u16::try_from(p).ok()).ok_or_else(|| broken("api.port is not a port number"))?;
    }
    let allow_lan = match api.get("allow_lan") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(broken("api.allow_lan is not true or false")),
    };
    Ok(Wanted { runtime_dir, keys_dir, assistant_key, listen, allow_lan })
}

/// The address to connect to: loopback, or (only with `allow_lan`, as Aired itself) the
/// address the settings name; every address of the PC is reached on loopback.
fn listen_ip(w: &Wanted, settings: &Path) -> Result<IpAddr, ClientError> {
    let shown = settings.display();
    let ip: IpAddr = w.listen.parse().map_err(|_| {
        ClientError::NotInstalled(format!(
            "Aired's settings file ({shown}) gives its address (api.listen) as {:?}, which is not an address such as 127.0.0.1. Fix the file and restart Aired.",
            w.listen
        ))
    })?;
    if ip.is_loopback() {
        return Ok(ip);
    }
    if !w.allow_lan {
        return Err(ClientError::NotInstalled(format!(
            "Aired's settings file ({shown}) gives its address (api.listen) as {ip}, which other computers can reach, without allow_lan, so Aired does not listen there. Set api.listen to 127.0.0.1 and restart Aired."
        )));
    }
    Ok(match ip {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    })
}

/// The port Aired's API listens on, from `<runtime dir>/api-port` only: Aired writes it once
/// its listener is bound and removes it when it stops, so no file means no API. The fixed port
/// of the settings is never used instead: something else may be listening there.
fn read_port(w: &Wanted) -> Result<u16, ClientError> {
    let file = w.runtime_dir.join("api-port");
    match read_small(&file, SMALL_FILE_MAX) {
        Ok(Some(text)) => match text.trim().parse::<u16>() {
            Ok(p) if p != 0 => Ok(p),
            _ => Err(ClientError::NotRunning(format!("{} does not hold a port", file.display()))),
        },
        Ok(None) => Err(ClientError::NotRunning(format!("{} is not a plain file", file.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(ClientError::NotRunning(format!("no port file at {}", file.display()))),
        Err(e) => Err(ClientError::NotRunning(format!("{} could not be read: {}", file.display(), words(&e)))),
    }
}

/// The text of a small plain file: at most `max` bytes, else None (as for a folder, a device
/// or a pipe, which are never opened for reading: nothing waits on them). Not UTF-8: empty.
fn read_small(path: &Path, max: u64) -> io::Result<Option<String>> {
    if !fs::metadata(path)?.is_file() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Ok(None);
    }
    Ok(Some(String::from_utf8(bytes).unwrap_or_default()))
}

fn read_key(path: &Path, which: Key) -> Result<String, ClientError> {
    let shown = path.display();
    let whose = match which {
        Key::Operator => "the person's key",
        Key::Assistant => "the assistant's key",
    };
    let text = match read_small(path, SMALL_FILE_MAX) {
        Ok(Some(t)) => t,
        // Too large, or not a plain file: not a key (and never read whole or waited on).
        Ok(None) => String::new(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(ClientError::KeyUnreadable(format!(
                "There is no key file at {shown} yet ({whose}). Aired makes it when it starts: start Aired, then try again."
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            return Err(ClientError::KeyUnreadable(format!(
                "This account is not allowed to read {whose} ({shown}). Run this as an account that may, or ask whoever looks after this computer."
            )));
        }
        Err(e) => return Err(ClientError::KeyUnreadable(format!("{whose} ({shown}) could not be read: {}.", words(&e)))),
    };
    let key = text.trim();
    if key.len() == 64 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        Ok(key.to_owned())
    } else {
        Err(ClientError::KeyUnreadable(format!(
            "The file {shown} does not hold {whose}. Restart Aired: it makes a new key when the file does not hold one."
        )))
    }
}

/// An I/O error as words, without Rust's `(os error N)`.
fn words(e: &io::Error) -> String {
    let text = e.to_string();
    match text.find(" (os error") {
        Some(i) => text[..i].to_owned(),
        None => text,
    }
}

/// `path` with `params` as its query, each name and value percent-encoded (every byte but
/// `A-Z a-z 0-9 - . _ ~`, so a space is `%20` and `+` is `%2B`). A name given twice, a name
/// `token` (a key never goes in a query) or a `path` that has a query already is refused.
pub fn path_with_query(path: &str, params: &[(&str, &str)]) -> Result<String, ClientError> {
    if path.contains('?') {
        return Err(ClientError::Protocol("This program put a question mark in the address it asked for; that is a mistake in the program.".into()));
    }
    let mut out = path.to_owned();
    for (i, (name, value)) in params.iter().enumerate() {
        if params[..i].iter().any(|(n, _)| n == name) {
            return Err(ClientError::Protocol(format!(
                "This program gave the setting {name:?} twice in one request, and Aired takes each once; that is a mistake in the program."
            )));
        }
        if *name == "token" {
            return Err(ClientError::Protocol("This program tried to put a key in the address it asked for; keys are never sent that way.".into()));
        }
        out.push(if i == 0 { '?' } else { '&' });
        encode_into(&mut out, name);
        out.push('=');
        encode_into(&mut out, value);
    }
    Ok(out)
}

fn encode_into(out: &mut String, text: &str) {
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
}

/// A client of the control API at one address, with one key.
pub struct Client {
    found: Found,
    source: &'static str,
    limits: Limits,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").field("found", &self.found).field("source", &self.source).field("limits", &self.limits).finish()
    }
}

impl Client {
    /// `source` names the program (`cli`, `mcp` or `api`): sent as `User-Agent: aired-client
    /// (<source>)`, and given by [`Client::source`] for the `source` of a command's body.
    pub fn new(found: Found, source: &'static str) -> Client {
        Client { found, source, limits: Limits::default() }
    }

    /// The same client with other limits (tests shorten them).
    pub fn with_limits(mut self, limits: Limits) -> Client {
        self.limits = limits;
        self
    }

    /// The program's name given to [`Client::new`].
    pub fn source(&self) -> &'static str {
        self.source
    }

    /// Which key this client shows.
    pub fn which(&self) -> Key {
        self.found.which
    }

    /// `GET path` (a path such as `/api/v1/system`, with any query already encoded; see
    /// [`Client::get_query`]). A 2xx answer's JSON; any other answer is
    /// [`ClientError::Refused`].
    pub fn get(&self, path: &str) -> Result<Value, ClientError> {
        self.exchange("GET", path, None).map(|(_, v)| v)
    }

    /// `GET` with the query `params`, encoded by [`path_with_query`].
    pub fn get_query(&self, path: &str, params: &[(&str, &str)]) -> Result<Value, ClientError> {
        self.get(&path_with_query(path, params)?)
    }

    /// `method path` with `body` as JSON: a 2xx answer's status (such as 202 for a request
    /// waiting for a person) and JSON; any other answer is [`ClientError::Refused`].
    pub fn send(&self, method: &str, path: &str, body: &Value) -> Result<(u16, Value), ClientError> {
        self.exchange(method, path, Some(body.to_string().into_bytes()))
    }

    fn exchange(&self, method: &str, path: &str, body: Option<Vec<u8>>) -> Result<(u16, Value), ClientError> {
        if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(ClientError::Protocol("This program asked for something in a way Aired does not take; that is a mistake in the program.".into()));
        }
        // Visible ASCII only, no fragment: anything else cannot go on a request line.
        if !path.starts_with('/') || !path.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b'#') {
            return Err(ClientError::Protocol(
                "This program asked for an address that cannot be sent to Aired; that is a mistake in the program.".into(),
            ));
        }
        let addr = self.found.addr;
        // The key goes only to this computer, unless the settings say Aired listens elsewhere.
        if !addr.ip().to_canonical().is_loopback() && !self.found.lan_allowed {
            return Err(ClientError::Protocol(format!(
                "This program was pointed at {}, which is not this computer, and Aired's settings do not say that Aired listens there, so nothing was sent. That is a mistake in the program.",
                addr.ip()
            )));
        }
        // ... and only while Aired is the one listening: a port file left by a crash could
        // name a port someone else has taken since.
        if let Alive::Lock { path, owners } = &self.found.alive {
            supervisor_running(path, owners)?;
        }
        let started = Instant::now();
        let deadline = started + self.limits.answer;
        let mut stream = match TcpStream::connect_timeout(&addr, self.limits.connect) {
            Ok(s) => s,
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => return Err(ClientError::Timeout),
            Err(e) => return Err(ClientError::NotRunning(format!("{addr}: {}", words(&e)))),
        };
        let host = match addr.ip() {
            IpAddr::V4(ip) => format!("{ip}:{}", addr.port()),
            IpAddr::V6(ip) => format!("[{ip}]:{}", addr.port()),
        };
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\nUser-Agent: aired-client ({})\r\nAccept: application/json\r\nConnection: close\r\n",
            self.found.key, self.source
        );
        if let Some(b) = &body {
            head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()));
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(body.as_deref().unwrap_or_default());
        write_all_by(&mut stream, &out, deadline)?;
        let _ = stream.flush();
        let (status, answer) = read_answer(&mut stream, deadline, self.limits.answer_max)?;
        let _ = stream.shutdown(Shutdown::Both);
        interpret(status, &answer, self.found.which)
    }
}

/// Whether the supervisor is running: it holds its single-instance lock for as long as it
/// runs, and the system drops the lock when it ends, however it ends.
/// - Unix: the lock is an exclusive `flock`; taking it shared, for a moment, fails while it is
///   held. (The supervisor tries again for 2 s if a start meets this moment.)
/// - Windows: the supervisor opens the file sharing nothing, so opening it fails while it runs.
/// - Elsewhere: not told; taken as running.
///
/// Unix: a lock file owned by anyone but root or the owner of Aired's settings or keys folder
/// is not Aired's, whoever holds it: another account could have made it to look like Aired.
/// Windows: who owns it is not checked (the folders' access lists are the installer's); the
/// share-mode check alone tells.
fn supervisor_running(lock: &Path, owners: &[u32]) -> Result<(), ClientError> {
    let shown = lock.display();
    let not_running = || ClientError::NotRunning(format!("{shown} is not held"));
    let file = match fs::File::open(lock) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(not_running()),
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(32) => return Ok(()), // ERROR_SHARING_VIOLATION: held
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            return Err(ClientError::NotInstalled(format!(
                "This account is not allowed to check whether Aired is running (it cannot open {shown}). Run this as an account that may, or ask whoever looks after this computer."
            )));
        }
        Err(e) => return Err(ClientError::NotRunning(format!("{shown} could not be opened: {}", words(&e)))),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = file.metadata().map_err(|e| ClientError::NotRunning(format!("{shown} could not be checked: {}", words(&e))))?.uid();
        if !lock_owner_trusted(owner, owners) {
            return Err(ClientError::NotRunning(format!(
                "{shown} belongs to another user of this computer, not to the account Aired runs as"
            )));
        }
        match file.try_lock_shared() {
            // Nobody held it: no supervisor. The shared lock goes with the file.
            Ok(()) => Err(not_running()),
            Err(fs::TryLockError::WouldBlock) => Ok(()),
            Err(fs::TryLockError::Error(e)) => Err(ClientError::NotRunning(format!("{shown} could not be checked: {}", words(&e)))),
        }
    }
    #[cfg(windows)]
    {
        // The owner is not checked here (see above).
        let _ = owners;
        drop(file);
        Err(not_running())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = owners;
        drop(file);
        Ok(())
    }
}

/// Whether a lock file owned by `owner` can be Aired's: root's, or one of `owners`.
#[cfg_attr(not(unix), allow(dead_code))]
fn lock_owner_trusted(owner: u32, owners: &[u32]) -> bool {
    owner == 0 || owners.contains(&owner)
}

/// The owner of a folder (Unix; elsewhere None, and not checked).
fn owner_of(folder: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let folder = if folder.as_os_str().is_empty() { Path::new(".") } else { folder };
        fs::metadata(folder).ok().map(|m| m.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = folder;
        None
    }
}

fn remaining(deadline: Instant) -> Result<Duration, ClientError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() { Err(ClientError::Timeout) } else { Ok(left) }
}

fn lost(e: &io::Error) -> ClientError {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ClientError::Timeout,
        _ => ClientError::Protocol(format!("The connection to Aired broke off ({}). Try again; if it keeps happening, restart Aired.", words(e))),
    }
}

fn write_all_by(stream: &mut TcpStream, mut data: &[u8], deadline: Instant) -> Result<(), ClientError> {
    while !data.is_empty() {
        stream.set_write_timeout(Some(remaining(deadline)?)).map_err(|e| lost(&e))?;
        match stream.write(data) {
            Ok(0) => return Err(lost(&io::Error::from(io::ErrorKind::WriteZero))),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(lost(&e)),
        }
    }
    Ok(())
}

const HEAD_MAX: usize = 64 * 1024;

fn not_aired() -> ClientError {
    ClientError::Protocol(
        "Something answered on Aired's address, but not the way Aired does, so its answer could not be read. Check that no other program uses Aired's port, and restart Aired."
            .into(),
    )
}

fn too_large(max: u64) -> ClientError {
    ClientError::Protocol(format!(
        "Aired's answer was too large (over {} MB), so it was not read. Ask for less at a time.",
        max.div_ceil(1024 * 1024)
    ))
}

/// The status and body of one answer, read by `deadline`, the body at most `max` bytes.
fn read_answer(stream: &mut TcpStream, deadline: Instant, max: u64) -> Result<(u16, Vec<u8>), ClientError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    // The head.
    let head_len = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > HEAD_MAX {
            return Err(not_aired());
        }
        match read_by(stream, &mut chunk, deadline)? {
            0 => return Err(not_aired()),
            n => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = std::str::from_utf8(&buf[..head_len]).map_err(|_| not_aired())?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.splitn(3, ' ');
    let (version, code) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if !version.starts_with("HTTP/1.") || code.len() != 3 {
        return Err(not_aired());
    }
    let status: u16 = code.parse().map_err(|_| not_aired())?;
    let mut length: Option<u64> = None;
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').ok_or_else(not_aired)?;
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("transfer-encoding") {
            // Aired never sends one; a body in pieces is not Aired.
            return Err(not_aired());
        }
        if name.eq_ignore_ascii_case("content-length") {
            let n: u64 = value.parse().map_err(|_| not_aired())?;
            if length.is_some_and(|l| l != n) {
                return Err(not_aired());
            }
            length = Some(n);
        }
    }
    if length.is_some_and(|n| n > max) {
        return Err(too_large(max));
    }
    let mut body = buf.split_off(head_len);
    loop {
        if body.len() as u64 > max {
            return Err(too_large(max));
        }
        if let Some(n) = length {
            if body.len() as u64 >= n {
                if body.len() as u64 > n {
                    return Err(not_aired());
                }
                break;
            }
        }
        match read_by(stream, &mut chunk, deadline)? {
            0 if length.is_none() => break,
            0 => {
                return Err(ClientError::Protocol("Aired's answer was cut short. Try again; if it keeps happening, restart Aired.".into()));
            }
            n => body.extend_from_slice(&chunk[..n]),
        }
    }
    Ok((status, body))
}

fn read_by(stream: &mut TcpStream, chunk: &mut [u8], deadline: Instant) -> Result<usize, ClientError> {
    loop {
        stream.set_read_timeout(Some(remaining(deadline)?)).map_err(|e| lost(&e))?;
        match stream.read(chunk) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(lost(&e)),
        }
    }
}

/// A 2xx answer's JSON, or the refusal it carries.
fn interpret(status: u16, body: &[u8], which: Key) -> Result<(u16, Value), ClientError> {
    let json: Option<Value> = serde_json::from_slice(body).ok();
    if (200..300).contains(&status) {
        return json.map(|v| (status, v)).ok_or_else(not_aired);
    }
    let code = json.as_ref().and_then(|v| v.get("code")).and_then(Value::as_str).map(clean).filter(|c| !c.is_empty());
    let said = json.as_ref().and_then(|v| v.get("error")).and_then(Value::as_str).map(clean).filter(|s| !s.trim().is_empty());
    let message = if status == 401 {
        // The API's own text names a header; these words say what to do.
        let whose = match which {
            Key::Operator => "the person's key",
            Key::Assistant => "the assistant's key",
        };
        format!("Aired did not accept {whose}. If Aired was set up again since it started, restart it, then try again.")
    } else {
        match said {
            Some(s) => s,
            None => "Aired refused this and gave no reason. Try again; if it keeps happening, restart Aired.".to_owned(),
        }
    };
    Err(ClientError::Refused { status, code, message })
}

/// The API's words as they may be shown: at most [`REFUSAL_MAX_CHARS`] characters, with
/// control characters (line breaks, terminal escapes) made spaces.
fn clean(text: &str) -> String {
    text.chars().take(REFUSAL_MAX_CHARS).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// Why a request did not get an answer to use. `Display` is plain words for anyone: what
/// happened and what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// Aired's settings cannot be found, read or used (the text says which and what to do).
    NotInstalled(String),
    /// Nothing answers where Aired should be (the text is the detail: the address and why).
    /// `Display` is one fixed sentence.
    NotRunning(String),
    /// The key file is missing, not readable by this account, or does not hold a key. The
    /// text says which; it never holds the file's content.
    KeyUnreadable(String),
    /// The assistant's key was asked for, but the settings have no `keys_dir`, so only the
    /// person's key exists. (Not in the plan's list; added by Task 0.3.)
    NoAssistantKey,
    /// The API answered, but not with yes: its status, its `code` when it gave one (such as
    /// `never_for_assistant`), and its words (`message`).
    Refused { status: u16, code: Option<String>, message: String },
    /// No whole answer within the time ([`Limits`]).
    Timeout,
    /// The answer could not be read as Aired's (not HTTP, not JSON, too large, cut short), or
    /// the caller asked for something that cannot be sent.
    Protocol(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::NotInstalled(s) | ClientError::KeyUnreadable(s) | ClientError::Protocol(s) => f.write_str(s),
            ClientError::NotRunning(_) => f.write_str(
                "Aired is not running on this computer (nothing answers on its address). Start it from the Aired icon, or restart the computer.",
            ),
            ClientError::NoAssistantKey => f.write_str(
                "The assistant's key is not set up on this computer: Aired's settings have no keys folder, so there is only a person's key. Whoever looks after Aired can add one (keys_dir in the settings) and restart Aired.",
            ),
            ClientError::Refused { message, .. } => f.write_str(message),
            ClientError::Timeout => f.write_str(
                "Aired did not answer in time. It may be very busy; try again in a moment. If this keeps happening, restart Aired.",
            ),
        }
    }
}

impl std::error::Error for ClientError {}
