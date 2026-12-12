//! The invite a station shows as a QR code or a link (`remote-link.md` section 10.1):
//!
//! ```text
//! aired://pair?v=1&st=<station id>&n=<name>&k=<station public key>&a=<address:port>[,…]&s=<secret>&x=<expiry>
//! ```

use std::fmt;
use std::net::SocketAddr;

use crate::PeerAddr;

const PREFIX: &str = "aired://pair?";
/// An invite is a short text; anything longer is not one.
const MAX_INVITE_TEXT: usize = 2048;
/// The most addresses an invite lists.
pub const MAX_INVITE_ADDRESSES: usize = 8;

/// What is wrong with a text that should be an invite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteError {
    /// It does not start with `aired://pair?`, or is far too long.
    NotAnInvite,
    /// It is an invite of a version this app does not know.
    WrongVersion,
    /// A part is missing; the name is the parameter's (`st`, `n`, `k`, `a`, `s`, `x`).
    Missing(&'static str),
    /// A part cannot be read; the name is the parameter's.
    Bad(&'static str),
}

impl fmt::Display for InviteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InviteError::NotAnInvite => f.write_str("This is not an Aired invite. Scan the code on the station's screen again."),
            InviteError::WrongVersion => {
                f.write_str("This invite was made by a newer Aired than this app knows. Update the app and try again.")
            }
            InviteError::Missing(_) | InviteError::Bad(_) => {
                f.write_str("This invite is damaged. Ask for a new one at the station and scan it again.")
            }
        }
    }
}

impl std::error::Error for InviteError {}

/// A station's invitation to pair one phone.
#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    /// The station's id (`wxyz-fm`).
    pub station_id: String,
    /// The station's name as people see it.
    pub station_name: String,
    /// The station's public key.
    pub station_key: [u8; 32],
    /// Up to 8 addresses of the station PC, each with the station's UDP port.
    pub addresses: Vec<PeerAddr>,
    /// The one-time secret.
    pub secret: [u8; 16],
    /// When the invite stops being good, in Unix seconds.
    pub expires_unix: u64,
}

impl fmt::Debug for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The one-time secret is never printed.
        f.debug_struct("Invite")
            .field("station_id", &self.station_id)
            .field("station_name", &self.station_name)
            .field("addresses", &self.addresses)
            .field("expires_unix", &self.expires_unix)
            .finish_non_exhaustive()
    }
}

impl Drop for Invite {
    fn drop(&mut self) {
        crate::keys::wipe(&mut self.secret);
    }
}

impl Invite {
    /// Reads the text of a QR code or link. Parameters this version does not know (a relay's
    /// `r=`, later) are ignored.
    pub fn parse(text: &str) -> Result<Invite, InviteError> {
        let text = text.trim();
        if text.len() > MAX_INVITE_TEXT {
            return Err(InviteError::NotAnInvite);
        }
        let query = text.strip_prefix(PREFIX).ok_or(InviteError::NotAnInvite)?;
        let (mut v, mut st, mut n, mut k, mut a, mut s, mut x) = (None, None, None, None, None, None, None);
        for part in query.split('&') {
            let Some((name, value)) = part.split_once('=') else { continue };
            let slot = match name {
                "v" => &mut v,
                "st" => &mut st,
                "n" => &mut n,
                "k" => &mut k,
                "a" => &mut a,
                "s" => &mut s,
                "x" => &mut x,
                _ => continue,
            };
            // The first one wins: a repeated parameter cannot replace what was read.
            if slot.is_none() {
                *slot = Some(value);
            }
        }
        match v {
            Some("1") => {}
            Some(_) => return Err(InviteError::WrongVersion),
            None => return Err(InviteError::Missing("v")),
        }
        let station_id = percent_decode(st.ok_or(InviteError::Missing("st"))?).ok_or(InviteError::Bad("st"))?;
        let station_name = percent_decode(n.ok_or(InviteError::Missing("n"))?).ok_or(InviteError::Bad("n"))?;
        if station_id.is_empty() || station_id.len() > 64 {
            return Err(InviteError::Bad("st"));
        }
        if station_name.is_empty() || station_name.len() > 64 {
            return Err(InviteError::Bad("n"));
        }
        let mut station_key = [0u8; 32];
        if !base64url_decode(k.ok_or(InviteError::Missing("k"))?, &mut station_key) {
            return Err(InviteError::Bad("k"));
        }
        let mut secret = [0u8; 16];
        if !base64url_decode(s.ok_or(InviteError::Missing("s"))?, &mut secret) {
            return Err(InviteError::Bad("s"));
        }
        let list = percent_decode(a.ok_or(InviteError::Missing("a"))?).ok_or(InviteError::Bad("a"))?;
        let mut addresses = Vec::new();
        for item in list.split(',') {
            if addresses.len() == MAX_INVITE_ADDRESSES {
                return Err(InviteError::Bad("a"));
            }
            let addr: SocketAddr = item.parse().map_err(|_| InviteError::Bad("a"))?;
            addresses.push(PeerAddr::from(addr));
        }
        let x = x.ok_or(InviteError::Missing("x"))?;
        if x.is_empty() || x.len() > 20 || !x.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InviteError::Bad("x"));
        }
        let expires_unix = x.parse().map_err(|_| InviteError::Bad("x"))?;
        Ok(Invite { station_id, station_name, station_key, addresses, secret, expires_unix })
    }

    /// The text for the QR code and the link.
    #[must_use]
    pub fn to_text(&self) -> String {
        let addresses: Vec<String> =
            self.addresses.iter().take(MAX_INVITE_ADDRESSES).map(|a| SocketAddr::from(*a).to_string()).collect();
        format!(
            "{PREFIX}v=1&st={}&n={}&k={}&a={}&s={}&x={}",
            percent_encode(&self.station_id),
            percent_encode(&self.station_name),
            base64url_encode(&self.station_key),
            addresses.join(","),
            base64url_encode(&self.secret),
            self.expires_unix
        )
    }
}

const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..=chunk.len() {
            out.push(BASE64URL[(word >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// Decodes base64url without padding into exactly `out.len()` bytes. The text must be exactly
/// as long as that needs, and its last character may not carry stray bits.
fn base64url_decode(text: &str, out: &mut [u8]) -> bool {
    let text = text.as_bytes();
    if text.len() != (out.len() * 4).div_ceil(3) {
        return false;
    }
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut at = 0;
    for c in text {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return false,
        };
        acc = acc << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if at == out.len() {
                return false;
            }
            out[at] = (acc >> bits) as u8;
            at += 1;
            acc &= (1 << bits) - 1;
        }
    }
    at == out.len() && acc == 0
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from(b"0123456789ABCDEF"[usize::from(b >> 4)]));
            out.push(char::from(b"0123456789ABCDEF"[usize::from(b & 15)]));
        }
    }
    out
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let pair = bytes.get(i + 1..i + 3)?;
            let pair = std::str::from_utf8(pair).ok()?;
            if !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(pair, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Invite {
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = 0xf0u8.wrapping_add(i as u8 * 7);
        }
        Invite {
            station_id: "wxyz-fm".into(),
            station_name: "WXYZ-FM & Søn's 100%".into(),
            station_key: key,
            addresses: vec![
                PeerAddr::from("192.168.1.10:47001".parse::<SocketAddr>().unwrap()),
                PeerAddr::from("[fe80::1]:47001".parse::<SocketAddr>().unwrap()),
            ],
            secret: [0xff, 0xfe, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0x3f],
            expires_unix: 1_797_000_000,
        }
    }

    #[test]
    fn round_trip_and_the_exact_text() {
        let invite = sample();
        let text = invite.to_text();
        assert!(text.starts_with("aired://pair?v=1&st=wxyz-fm&n=WXYZ-FM%20%26%20S%C3%B8n%27s%20100%25&k="), "{text}");
        assert!(text.contains("&a=192.168.1.10:47001,[fe80::1]:47001&s="), "{text}");
        assert!(text.ends_with("&x=1797000000"));
        let k = text.split("&k=").nth(1).unwrap().split('&').next().unwrap();
        let s = text.split("&s=").nth(1).unwrap().split('&').next().unwrap();
        assert_eq!((k.len(), s.len()), (43, 22), "43 and 22 characters, no padding");
        assert_eq!(Invite::parse(&text).unwrap(), invite);
        // A parameter from the future is ignored; one given twice cannot replace the first.
        assert_eq!(Invite::parse(&format!("{text}&r=relay.example&st=other")).unwrap(), invite);
    }

    #[test]
    fn debug_output_never_holds_the_secret() {
        let text = format!("{:?}", sample());
        assert!(!text.contains("secret") && !text.contains("255, 254") && !text.contains("fffe"), "{text}");
    }

    #[test]
    fn what_is_refused() {
        let good = sample().to_text();
        assert_eq!(Invite::parse("https://example.com/"), Err(InviteError::NotAnInvite));
        assert_eq!(Invite::parse(""), Err(InviteError::NotAnInvite));
        assert_eq!(Invite::parse(&"a".repeat(5000)), Err(InviteError::NotAnInvite));
        assert_eq!(Invite::parse(&good.replace("v=1", "v=2")), Err(InviteError::WrongVersion));
        assert_eq!(Invite::parse(&good.replace("v=1&", "")), Err(InviteError::Missing("v")));
        for name in ["st", "n", "k", "a", "s", "x"] {
            let without: Vec<&str> =
                good[PREFIX.len()..].split('&').filter(|p| !p.starts_with(&format!("{name}="))).collect();
            assert_eq!(Invite::parse(&format!("{PREFIX}{}", without.join("&"))), Err(InviteError::Missing(name)));
        }
        let k = good.split("&k=").nth(1).unwrap().split('&').next().unwrap().to_string();
        assert_eq!(Invite::parse(&good.replace(&k, &k[1..])), Err(InviteError::Bad("k")), "a short key");
        assert_eq!(Invite::parse(&good.replace(&k, &format!("{k}A"))), Err(InviteError::Bad("k")), "a long key");
        assert_eq!(Invite::parse(&good.replace(&k, &format!("{}=", &k[1..]))), Err(InviteError::Bad("k")));
        assert_eq!(Invite::parse(&good.replace("192.168.1.10:47001", "192.168.1.10")), Err(InviteError::Bad("a")));
        assert_eq!(Invite::parse(&good.replace("192.168.1.10:47001", "station.local:47001")), Err(InviteError::Bad("a")));
        let nine = vec!["10.0.0.1:1"; 9].join(",");
        assert_eq!(Invite::parse(&good.replace("192.168.1.10:47001,[fe80::1]:47001", &nine)), Err(InviteError::Bad("a")));
        assert_eq!(Invite::parse(&good.replace("x=1797000000", "x=-5")), Err(InviteError::Bad("x")));
        assert_eq!(Invite::parse(&good.replace("x=1797000000", "x=99999999999999999999")), Err(InviteError::Bad("x")));
        assert_eq!(Invite::parse(&good.replace("%20", "%zz")), Err(InviteError::Bad("n")));
        assert_eq!(Invite::parse(&good.replace("%20%26", "%ff%fe")), Err(InviteError::Bad("n")), "not UTF-8");
    }

    #[test]
    fn base64url_is_strict() {
        let mut two = [0u8; 2];
        assert!(base64url_decode("AAA", &mut two));
        assert!(!base64url_decode("AAB", &mut two), "stray bits in the last character");
        assert!(!base64url_decode("AA", &mut two));
        assert!(!base64url_decode("AA+A", &mut [0u8; 3]), "the + of plain base64");
        for len in 0..40usize {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let text = base64url_encode(&bytes);
            let mut back = vec![0u8; len];
            assert!(base64url_decode(&text, &mut back), "length {len}");
            assert_eq!(back, bytes);
        }
    }
}
