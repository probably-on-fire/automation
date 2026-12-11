//! HTTP on the wire: one request read within its limits ([`HttpRequest`]), one answer
//! ([`Reply`]) written.

use super::{BODY_MAX, HEAD_MAX, PAGE_CSP};
use crate::commands::{ERROR_MAX_CHARS, date_text};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Instant;
use time::Date;

// --- reading a request ----------------------------------------------------------------------------

/// One request as read.
pub(super) struct HttpRequest {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) query: Option<String>,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

impl HttpRequest {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub(super) enum Refused {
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
pub(super) fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// The request line and headers (`head` without its blank line).
pub(super) fn parse_head(head: &[u8]) -> Result<HttpRequest, Refused> {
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
pub(super) fn read_request(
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

/// One answer, written as the connection's only one (`Connection: close`).
pub struct Reply(pub(super) Body);

pub(super) enum Body {
    Json { status: u16, body: Value, extra: Vec<(&'static str, &'static str)> },
    /// A page, built in, with [`PAGE_CSP`].
    Html(&'static str),
    /// That day's record of what aired, streamed.
    Aired { date: Date, path: PathBuf, len: u64 },
    /// A live status connection, to be upgraded (`accept`: the `Sec-WebSocket-Accept`).
    Upgrade { station: String, accept: String },
}

impl Reply {
    /// 200 with `body`.
    pub fn ok(body: Value) -> Reply {
        Reply(Body::Json { status: 200, body, extra: Vec::new() })
    }

    /// `status` with `body` (such as 202 with a request waiting for a person).
    pub fn json(status: u16, body: Value) -> Reply {
        Reply(Body::Json { status, body, extra: Vec::new() })
    }

    /// `{"error": why}` with `status` (`why` cut to [`ERROR_MAX_CHARS`]; a 401 also says
    /// `WWW-Authenticate: Bearer`).
    pub fn error(status: u16, why: impl Into<String>) -> Reply {
        Reply::json_error(status, None, why.into())
    }

    /// As [`Reply::error`], with `code` beside it (`{"error": why, "code": code}`): a word a
    /// program can act on, where the plain words are for people.
    pub fn refused(status: u16, code: &'static str, why: impl Into<String>) -> Reply {
        Reply::json_error(status, Some(code), why.into())
    }

    /// 200 with a built-in page, which may load nothing from anywhere else ([`PAGE_CSP`]).
    pub fn html(page: &'static str) -> Reply {
        Reply(Body::Html(page))
    }

    fn json_error(status: u16, code: Option<&'static str>, why: String) -> Reply {
        let extra = if status == 401 { vec![("WWW-Authenticate", "Bearer")] } else { Vec::new() };
        let why: String = why.chars().take(ERROR_MAX_CHARS).collect();
        let body = match code {
            None => json!({"error": why}),
            Some(code) => json!({"error": why, "code": code}),
        };
        Reply(Body::Json { status, body, extra })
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

pub(super) fn write_reply(stream: &mut TcpStream, reply: Reply) -> io::Result<()> {
    match reply.0 {
        Body::Json { status, body, extra } => {
            let body = body.to_string();
            let mut out = head(status, "application/json", Some(body.len()), &extra).into_bytes();
            out.extend_from_slice(body.as_bytes());
            stream.write_all(&out)
        }
        Body::Html(page) => {
            let extra = [("Content-Security-Policy", PAGE_CSP), ("Referrer-Policy", "no-referrer")];
            let mut out = head(200, "text/html; charset=utf-8", Some(page.len()), &extra).into_bytes();
            out.extend_from_slice(page.as_bytes());
            stream.write_all(&out)
        }
        Body::Aired { date, path, len } => stream_aired(stream, date, &path, len),
        // Answered by the caller; never written as such.
        Body::Upgrade { .. } => Ok(()),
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

/// The query's `key=value` pairs (not decoded); None when a key is not one of `allowed` or
/// comes twice.
pub(super) fn query(req: &HttpRequest, allowed: &[&str]) -> Option<HashMap<String, String>> {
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

/// The most `key=value` pairs a route set is given ([`super::ApiRequest::query`]).
pub const QUERY_PAIRS_MAX: usize = 32;
/// The longest key or value of those, in characters, once decoded.
pub const QUERY_TEXT_MAX: usize = 1024;

/// The query's pairs, percent-decoded (`+` a space), for a route set, without `token`; or why
/// it is refused (a name given twice is refused: a client and the API could read different ones).
pub(super) fn decoded_query(query: Option<&str>) -> Result<Vec<(String, String)>, &'static str> {
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        if out.len() == QUERY_PAIRS_MAX {
            return Err("the query has more than 32 parameters");
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (percent_decoded(k)?, percent_decoded(v)?);
        // A key is never handed on, so it cannot be echoed back.
        if k == "token" {
            continue;
        }
        // A client and the API could take different ones of the two.
        if out.iter().any(|(seen, _)| *seen == k) {
            return Err("the query gives a parameter twice; give each once");
        }
        out.push((k, v));
    }
    Ok(out)
}

/// `text` with each `%XX` made the byte it names and `+` a space; refused when a `%` is not
/// followed by two hex digits, when the bytes are not UTF-8, when it holds a control character
/// or is longer than [`QUERY_TEXT_MAX`] characters.
fn percent_decoded(text: &str) -> Result<String, &'static str> {
    let hex = |b: u8| char::from(b).to_digit(16);
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let (Some(hi), Some(lo)) = (bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex)) else {
                    return Err("the query has a % that is not followed by two hex digits (write a % itself as %25)");
                };
                out.push((hi * 16 + lo) as u8);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    let text = String::from_utf8(out).map_err(|_| "the query, once decoded, is not UTF-8 text")?;
    if text.chars().any(char::is_control) {
        return Err("the query holds a control character (such as a line break)");
    }
    if text.chars().count() > QUERY_TEXT_MAX {
        return Err("a query parameter is longer than 1,024 characters");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_is_decoded() {
        let q = decoded_query(Some("q=blue+monday&category=Music%20Old&x&&r=%C3%A9t%C3%A9&token=abc")).unwrap();
        let want = [("q", "blue monday"), ("category", "Music Old"), ("x", ""), ("r", "été")];
        assert_eq!(q, want.map(|(k, v)| (k.to_owned(), v.to_owned())));
        assert_eq!(decoded_query(None).unwrap(), Vec::new());
        assert_eq!(decoded_query(Some("")).unwrap(), Vec::new());
        assert_eq!(decoded_query(Some("a=%25")).unwrap(), vec![("a".to_owned(), "%".to_owned())]);
    }

    #[test]
    fn bad_queries_are_refused() {
        for bad in ["q=1&q=2", "q&q", "q=1&%71=2", "q=%", "q=%4", "q=%GG", "q=%zz1", "%=1", "q=%FF", "q=%C3", "q=a%0Ab", "q=%00", "q=%7F"] {
            assert!(decoded_query(Some(bad)).is_err(), "{bad}");
        }
        let many = (0..=QUERY_PAIRS_MAX).map(|i| format!("k{i}=v")).collect::<Vec<_>>().join("&");
        assert!(decoded_query(Some(&many)).is_err());
        let fewer = (0..QUERY_PAIRS_MAX).map(|i| format!("k{i}=v")).collect::<Vec<_>>().join("&");
        assert_eq!(decoded_query(Some(&fewer)).unwrap().len(), QUERY_PAIRS_MAX);
        let long = "a".repeat(QUERY_TEXT_MAX + 1);
        assert!(decoded_query(Some(&format!("q={long}"))).is_err());
        assert!(decoded_query(Some(&format!("{long}=1"))).is_err());
        assert!(decoded_query(Some(&format!("q={}", &long[1..]))).is_ok());
    }
}
