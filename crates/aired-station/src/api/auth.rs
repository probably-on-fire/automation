//! Who may ask: the API's keys (made, read, checked; whose each one is) and the names the API
//! answers to (`Host`, and a live status request's `Origin`).

use super::http::HttpRequest;
use crate::access::{Keys, Principal};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::Path;

/// The token file, in the runtime folder.
pub const TOKEN_FILE: &str = "api-token";

/// Reads the token in `<runtime_dir>/api-token`, or makes one (see [`load_or_create_key`]).
pub fn load_or_create_token(runtime_dir: &Path) -> io::Result<String> {
    load_or_create_key(runtime_dir, TOKEN_FILE)
}

/// Reads the key in `<dir>/<file>`, or makes one (32 random bytes in hex, the file readable by
/// its user only) when the file is missing or does not hold one. The older single key's rule
/// (`api-token`, a name of Aired's own in Aired's runtime folder); key files whose place comes
/// from the settings use the stricter [`load_or_create_key_at`]. A file that holds a key is
/// used as it is, whoever can read it: an installer may have widened it on purpose. Who can
/// read the person's key is warned about instead (`--check`, and an alarm): see
/// [`crate::access::key_warnings`]. Only a plain file is read, and only its first bytes.
pub fn load_or_create_key(dir: &Path, file: &str) -> io::Result<String> {
    load_or_make(&dir.join(file), Whose::Other, true)
}

/// Reads the key in the file at `path`, or makes one there when **no file is there**. A file
/// that is there but does not hold a key is never removed or written over (a settings mistake
/// could name any file, such as the settings themselves or a log): it is refused, with words
/// that name it. Only a plain file is read (never a device or a pipe), and only its first bytes.
pub fn load_or_create_key_at(path: &Path) -> io::Result<String> {
    load_or_make(path, Whose::Other, false)
}

/// Whose key a file is meant to hold: the person's is held to the trust rules
/// ([`untrusted_because`], [`folder_untrusted_because`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Whose {
    Person,
    Other,
}

/// The most read of a key file: a key, a line end and some spaces.
const KEY_FILE_MAX: u64 = 256;

/// Reads the key at `path` or makes one where no file is. The file is opened once (on Unix
/// without following a link, and without waiting on a pipe), its kind and owner are taken from
/// the open handle, and the key is read from that same handle, so nothing can be swapped in
/// between the check and the read. `replace_bad`: a file that does not hold a key is removed and
/// a new key made (the older `api-token` only); else it is refused and left as it is.
pub(crate) fn load_or_make(path: &Path, whose: Whose, replace_bad: bool) -> io::Result<String> {
    let (Some(dir), Some(file)) = (path.parent(), path.file_name().and_then(|f| f.to_str())) else {
        return Err(io::Error::other(format!("{} is not a file name", path.display())));
    };
    let untrusted = |why: &str| {
        io::Error::other(format!(
            "the person's key ({}) {why}, so Aired cannot trust it and has not started its control API. Make it a \
             plain file that belongs to the account Aired runs as and that only it can change (for example \
             chmod 600), in a folder that only that account (or an administrator) can change, or delete it so \
             that Aired makes a new one; then start Aired again.",
            path.display()
        ))
    };
    if whose == Whose::Person {
        if let Some(why) = folder_problem(dir) {
            return Err(untrusted(why));
        }
    }
    let mut f = match open_key_file(path, whose) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return make_key(dir, file),
        Err(e) if is_link_refusal(&e) => return Err(untrusted("is a link to another file")),
        Err(e) => return Err(e),
    };
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(match whose {
            Whose::Person => untrusted("is not a plain file"),
            Whose::Other => io::Error::other(format!(
                "{} is not a plain file, so Aired has not read it. Check keys_dir and assistant_key in the settings.",
                path.display()
            )),
        });
    }
    if whose == Whose::Person {
        if let Some(why) = handle_problem(&meta) {
            return Err(untrusted(why));
        }
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(&mut f, KEY_FILE_MAX + 1), &mut bytes)?;
    drop(f);
    let text = std::str::from_utf8(&bytes).ok().map(str::trim).filter(|t| bytes.len() as u64 <= KEY_FILE_MAX && valid_token(t));
    match text {
        Some(t) => Ok(t.to_owned()),
        None if replace_bad => {
            // Removed, not written over: the new one is a new file with its own owner and mode.
            let _ = fs::remove_file(path);
            make_key(dir, file)
        }
        None => Err(io::Error::other(format!(
            "{} is there but does not hold a key, so Aired has left it as it is. Check keys_dir and \
             assistant_key in the settings: each key needs a file of its own (Aired makes it when there is no \
             file of that name yet).",
            path.display()
        ))),
    }
}

/// Opens a key file to read. Unix: never waits on a pipe (`O_NONBLOCK`), and the person's key is
/// not followed if it is a link (`O_NOFOLLOW`).
fn open_key_file(path: &Path, whose: Whose) -> io::Result<fs::File> {
    let mut o = OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let nofollow = if whose == Whose::Person { libc::O_NOFOLLOW } else { 0 };
        o.custom_flags(libc::O_NONBLOCK | nofollow);
    }
    #[cfg(not(unix))]
    let _ = whose;
    o.open(path)
}

/// Whether an open failed because the file is a link that was not followed.
fn is_link_refusal(e: &io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

/// [`untrusted_because`] on the open file's own metadata (Unix; elsewhere None).
fn handle_problem(meta: &fs::Metadata) -> Option<&'static str> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        untrusted_because(false, meta.is_file(), meta.uid(), me, meta.mode())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// [`folder_untrusted_because`] on the folder of the person's key (Unix; elsewhere None).
fn folder_problem(dir: &Path) -> Option<&'static str> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::metadata(dir).ok()?;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        folder_untrusted_because(m.uid(), me, m.mode())
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// Why the folder of the person's key cannot be trusted, from its owner and mode: it belongs to
/// a user other than this one (root's is accepted), or every user may change it without the
/// sticky bit (whoever can rename files in it could swap the key). A folder its group may
/// change is accepted: many systems give each user a group of their own.
pub fn folder_untrusted_because(owner: u32, me: u32, mode: u32) -> Option<&'static str> {
    if owner != me && owner != 0 {
        Some("is in a folder that belongs to another user of this computer")
    } else if mode & 0o002 != 0 && mode & 0o1000 == 0 {
        Some("is in a folder every user of this computer can change")
    } else {
        None
    }
}

/// Makes a new key in `<dir>/<file>`: written to a temporary file readable by its user only,
/// synced, then renamed into place.
fn make_key(dir: &Path, file: &str) -> io::Result<String> {
    let path = dir.join(file);
    fs::create_dir_all(dir)?;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = dir.join(format!("{file}.tmp"));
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

/// Why the person's key file at `path` cannot be trusted (None: it can, or it is not there).
/// Unix: it is a link, not a plain file, belongs to a user other than this one (root's is
/// accepted), or other users may change it (group or other write bits); whoever could put a key
/// there could act as the person. Who may *read* it is only warned about. Windows: not told
/// from here (the folder's access list is the installer's, track G); always None.
pub fn person_key_problem(path: &Path) -> Option<&'static str> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path).ok()?;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        untrusted_because(m.file_type().is_symlink(), m.file_type().is_file(), m.uid(), me, m.mode())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The decision of [`person_key_problem`], on what the file system says of the file.
pub fn untrusted_because(is_link: bool, is_file: bool, owner: u32, me: u32, mode: u32) -> Option<&'static str> {
    if is_link {
        Some("is a link to another file")
    } else if !is_file {
        Some("is not a plain file")
    } else if owner != me && owner != 0 {
        Some("belongs to another user of this computer")
    } else if mode & 0o022 != 0 {
        Some("can be changed by other users of this computer")
    } else {
        None
    }
}

/// Whether the file at `path` exists and someone other than this user may read it: it belongs
/// to another user, or its group or other bits allow reading or writing.
#[cfg(unix)]
pub fn readable_by_others(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    fs::metadata(path).is_ok_and(|m| m.uid() != me || m.mode() & 0o066 != 0)
}

/// Windows: not told from here (the file's access list is set by the installer, see
/// docs/engine/station.md); always false.
#[cfg(not(unix))]
pub fn readable_by_others(_path: &Path) -> bool {
    false
}

/// Whether this program runs as the superuser (Unix root), who can read every file anyway.
/// Windows: false.
pub fn is_superuser() -> bool {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

fn valid_token(t: &str) -> bool {
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether the request carries one of the keys (see [`who`]).
pub(super) fn authorized(req: &HttpRequest, keys: &Keys) -> bool {
    who(req, keys).is_some()
}

/// Whose key the request carries: `Authorization: Bearer <key>`, or, on the live status route
/// only, the `token` query parameter. Compared in constant time with every key the API knows.
pub(super) fn who(req: &HttpRequest, keys: &Keys) -> Option<Principal> {
    // `Bearer`, in any case, then one or more spaces (RFC 7235).
    let bearer = req
        .header("Authorization")
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, given)| given.trim_start_matches(' '));
    if let Some(p) = bearer.and_then(|given| whose(given, keys)) {
        return Some(p);
    }
    events_station(req).and(query_token(req)).and_then(|given| whose(given, keys))
}

/// Whose key `given` is. Every key is compared, whichever matches, so the time taken does not
/// say which it was.
fn whose(given: &str, keys: &Keys) -> Option<Principal> {
    let operator = same_token(given, &keys.operator);
    let assistant = keys.assistant.as_deref().is_some_and(|k| same_token(given, k));
    if operator {
        Some(Principal::Operator)
    } else if assistant {
        Some(Principal::Assistant)
    } else {
        None
    }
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

/// Whether the request's `Host` (if it gives one) is this PC by a name the API answers to:
/// 127.0.0.1, localhost, [::1] or the address it listens on, with no port or its own. A web
/// page from elsewhere that reaches the API through a name of its own (DNS rebinding) sends
/// its own name, and is refused.
pub(super) fn host_allowed(req: &HttpRequest, hosts: &[String], port: u16) -> bool {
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
pub(super) fn host_is_ip(host: &str, port: u16) -> bool {
    let own_port = format!(":{port}");
    let name = host.strip_suffix(own_port.as_str()).unwrap_or(host);
    let name = name.strip_prefix('[').and_then(|n| n.strip_suffix(']')).unwrap_or(name);
    name.parse::<IpAddr>().is_ok()
}

/// Whether a live status request's `Origin` is the status page of this API: `http://` and
/// the request's own `Host`, which must be a name the API answers to, by the same rule as
/// for every request (so, when the API listens on every address of the PC, also an IP
/// address).
pub(super) fn origin_allowed(origin: &str, host_header: Option<&str>, hosts: &[String], port: u16, any_ip: bool) -> bool {
    let origin = origin.to_ascii_lowercase();
    let host = origin.strip_prefix("http://").unwrap_or("");
    let same = host_header.is_none_or(|h| h.eq_ignore_ascii_case(host));
    !host.is_empty() && same && (host_name_allowed(host, hosts, port) || (any_ip && host_is_ip(host, port)))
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
