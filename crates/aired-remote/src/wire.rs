//! Every layout of `remote-link.md` except the control messages (those are in `control`):
//! the outer header, the probe, the handshake payloads `hello` and `welcome`, and the audio
//! plaintext. All integers are big-endian.
//!
//! Decoding never panics, never reads past its input and never allocates from a length field
//! before that length was checked against the bytes really there.

use crate::{MAX_DATAGRAM, PeerAddr};

/// The outer header: type, version, session number, counter.
pub const HEADER_LEN: usize = 14;
/// The protocol version this code speaks.
pub const VERSION: u8 = 1;
/// A probe request or reply is exactly this long.
pub const PROBE_LEN: usize = 50;
/// The fixed part of an audio plaintext, before the copy and the Opus packet.
pub const AUDIO_HEADER_LEN: usize = 13;
/// The longest copy an audio packet may carry.
pub const MAX_COPY: usize = 1100;
/// The longest name in `hello` and `welcome`, in bytes.
pub const MAX_NAME: usize = 64;
/// The most plaintext one datagram can carry (1200 less the header and the tag).
pub const MAX_PLAINTEXT: usize = MAX_DATAGRAM - HEADER_LEN - crate::noise::TAG_LEN;

/// The first plaintext byte of an audio packet from the phone's microphone.
pub const STREAM_MIC: u8 = 0x00;
/// The first plaintext byte of an audio packet of the return feed.
pub const STREAM_RETURN: u8 = 0x01;
/// The first plaintext byte of a control packet.
pub const CONTROL_MARK: u8 = 0x10;

/// Audio flag: the frame is stereo.
pub const FLAG_STEREO: u8 = 1 << 0;
/// Audio flag: muted by the talent.
pub const FLAG_MUTED: u8 = 1 << 1;
/// Audio flag: the frame is nothing but silence.
pub const FLAG_SILENCE: u8 = 1 << 2;
/// Audio flag: the frame is 40 ms long.
pub const FLAG_40MS: u8 = 1 << 3;
/// Audio flag: muted by the phone's system (a call took the microphone).
pub const FLAG_SYSTEM_MUTED: u8 = 1 << 4;

/// Why some bytes are not what `remote-link.md` describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Fewer bytes than the layout needs.
    TooShort,
    /// More bytes than a datagram (or this layout) may have.
    TooLong,
    /// A packet type this version does not know (type 6, relay-wrap, included: not built now).
    UnknownType,
    /// Another protocol version.
    WrongVersion,
    /// A length field that runs past the end, or is outside its limits.
    BadLength,
    /// A field holds a value the contract does not allow.
    BadValue,
    /// The output buffer is too small, or the value does not fit in one datagram.
    NoRoom,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            WireError::TooShort => "too short",
            WireError::TooLong => "too long",
            WireError::UnknownType => "unknown packet type",
            WireError::WrongVersion => "another protocol version",
            WireError::BadLength => "a length runs past the end",
            WireError::BadValue => "a value that is not allowed",
            WireError::NoRoom => "does not fit",
        })
    }
}

impl std::error::Error for WireError {}

/// The packet types built now. Type 6 (relay-wrap) is deferred and dropped as unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PacketType {
    /// Phone to station: Noise message 1 with `hello`.
    Handshake1 = 1,
    /// Station to phone: Noise message 2 with `welcome`.
    Handshake2 = 2,
    /// Encrypted audio.
    Audio = 3,
    /// Encrypted control messages.
    Control = 4,
    /// Finding the station on the LAN; not encrypted.
    Probe = 5,
}

impl PacketType {
    /// The type of a header's first byte.
    #[must_use]
    pub fn from_u8(value: u8) -> Option<PacketType> {
        Some(match value {
            1 => PacketType::Handshake1,
            2 => PacketType::Handshake2,
            3 => PacketType::Audio,
            4 => PacketType::Control,
            5 => PacketType::Probe,
            _ => return None,
        })
    }
}

/// The 14-byte outer header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// What the datagram is.
    pub packet_type: PacketType,
    /// The receiver's session number (0 in handshake-1 and probes).
    pub session: u32,
    /// The counter: the nonce for types 3 and 4, a token in probes, 0 in handshakes.
    pub counter: u64,
}

impl Header {
    /// Splits a datagram into its header and what follows. Checks the datagram's length, the
    /// type and the version, as section 3 says.
    pub fn parse(datagram: &[u8]) -> Result<(Header, &[u8]), WireError> {
        if datagram.len() < HEADER_LEN {
            return Err(WireError::TooShort);
        }
        if datagram.len() > MAX_DATAGRAM {
            return Err(WireError::TooLong);
        }
        let packet_type = PacketType::from_u8(datagram[0]).ok_or(WireError::UnknownType)?;
        if datagram[1] != VERSION {
            return Err(WireError::WrongVersion);
        }
        let header = Header { packet_type, session: be32(datagram, 2), counter: be64(datagram, 6) };
        Ok((header, &datagram[HEADER_LEN..]))
    }

    /// Writes the header into the first 14 bytes of `out`.
    pub fn write(&self, out: &mut [u8]) -> Result<(), WireError> {
        if out.len() < HEADER_LEN {
            return Err(WireError::NoRoom);
        }
        out[0] = self.packet_type as u8;
        out[1] = VERSION;
        out[2..6].copy_from_slice(&self.session.to_be_bytes());
        out[6..14].copy_from_slice(&self.counter.to_be_bytes());
        Ok(())
    }
}

/// A probe (type 5): a request names the station wanted; a reply names the station and says
/// where the request came from as the station saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// The echo token (the header's counter).
    pub token: u64,
    /// The station's key id: the one wanted (request) or the answering station's own (reply).
    pub key_id: [u8; 16],
    /// `None` in a request; in a reply, the sender's address as the station saw it.
    pub seen: Option<PeerAddr>,
}

impl Probe {
    /// Reads a whole probe datagram (header included).
    pub fn parse(datagram: &[u8]) -> Result<Probe, WireError> {
        let (header, body) = Header::parse(datagram)?;
        if header.packet_type != PacketType::Probe || header.session != 0 {
            return Err(WireError::BadValue);
        }
        if datagram.len() < PROBE_LEN {
            return Err(WireError::TooShort);
        }
        if datagram.len() > PROBE_LEN {
            return Err(WireError::TooLong);
        }
        let mut key_id = [0u8; 16];
        key_id.copy_from_slice(&body[1..17]);
        let seen = match body[0] {
            1 => None,
            2 => {
                let v6 = match body[17] {
                    4 => false,
                    6 => true,
                    _ => return Err(WireError::BadValue),
                };
                let mut ip = [0u8; 16];
                ip.copy_from_slice(&body[18..34]);
                if !v6 && ip[4..].iter().any(|b| *b != 0) {
                    return Err(WireError::BadValue);
                }
                Some(PeerAddr { ip, port: be16(body, 34), v6 })
            }
            _ => return Err(WireError::BadValue),
        };
        Ok(Probe { token: header.counter, key_id, seen })
    }

    /// Writes the 50-byte datagram into `out` and returns 50.
    pub fn write(&self, out: &mut [u8]) -> Result<usize, WireError> {
        if out.len() < PROBE_LEN {
            return Err(WireError::NoRoom);
        }
        out[..PROBE_LEN].fill(0);
        Header { packet_type: PacketType::Probe, session: 0, counter: self.token }.write(out)?;
        let body = &mut out[HEADER_LEN..PROBE_LEN];
        body[1..17].copy_from_slice(&self.key_id);
        match self.seen {
            None => body[0] = 1,
            Some(addr) => {
                body[0] = 2;
                body[17] = if addr.v6 { 6 } else { 4 };
                if addr.v6 {
                    body[18..34].copy_from_slice(&addr.ip);
                } else {
                    body[18..22].copy_from_slice(&addr.ip[..4]);
                }
                body[34..36].copy_from_slice(&addr.port.to_be_bytes());
            }
        }
        Ok(PROBE_LEN)
    }
}

/// Whether a datagram claims to belong to a session that is up (type 3 or 4). A caller with
/// several datagrams waiting hands these over before any other, so audio never waits behind
/// a handshake. (Whether the claim is true is settled by the tag, later.)
#[must_use]
pub fn is_session_packet(datagram: &[u8]) -> bool {
    datagram.len() >= HEADER_LEN && matches!(datagram[0], 3 | 4) && datagram[1] == 1
}

/// `hello`: the payload of handshake-1 (section 5).
#[derive(Clone, PartialEq, Eq)]
pub struct Hello {
    /// The phone's session number: what the station must put in its headers. Never 0.
    pub session: u32,
    /// 1 session, 2 pairing. Other values are kept so the station can answer "wrong version".
    pub purpose: u8,
    /// Feature bits. All 0 now; unknown bits are ignored.
    pub features: u16,
    /// 0 for a fresh start; otherwise the station's session number of the session this one
    /// carries on from.
    pub continues: u32,
    /// The invite's one-time secret when pairing; else zero.
    pub secret: [u8; 16],
    /// The phone's name as the person typed it.
    pub name: String,
}

impl Drop for Hello {
    fn drop(&mut self) {
        crate::keys::wipe(&mut self.secret);
    }
}

impl std::fmt::Debug for Hello {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The invite's secret is never printed.
        f.debug_struct("Hello")
            .field("session", &self.session)
            .field("purpose", &self.purpose)
            .field("features", &self.features)
            .field("continues", &self.continues)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// `hello`'s purpose: an ordinary session.
pub const PURPOSE_SESSION: u8 = 1;
/// `hello`'s purpose: pairing with an invite.
pub const PURPOSE_PAIRING: u8 = 2;

impl Hello {
    /// The longest encoding: 29 fixed bytes and a 64-byte name.
    pub const MAX_LEN: usize = 29 + MAX_NAME;

    /// Reads a `hello`. Bytes after the name are ignored (room for the protocol to grow).
    pub fn parse(bytes: &[u8]) -> Result<Hello, WireError> {
        if bytes.len() < 29 {
            return Err(WireError::TooShort);
        }
        let session = be32(bytes, 0);
        if session == 0 {
            return Err(WireError::BadValue);
        }
        let mut secret = [0u8; 16];
        secret.copy_from_slice(&bytes[12..28]);
        Ok(Hello {
            session,
            purpose: bytes[4],
            features: be16(bytes, 6),
            continues: be32(bytes, 8),
            secret,
            name: read_name(bytes, 28)?,
        })
    }

    /// Writes the `hello` into `out` and returns its length.
    pub fn write(&self, out: &mut [u8]) -> Result<usize, WireError> {
        let name = name_bytes(&self.name)?;
        if self.session == 0 {
            return Err(WireError::BadValue);
        }
        let len = 29 + name.len();
        if out.len() < len {
            return Err(WireError::NoRoom);
        }
        out[0..4].copy_from_slice(&self.session.to_be_bytes());
        out[4] = self.purpose;
        out[5] = 0;
        out[6..8].copy_from_slice(&self.features.to_be_bytes());
        out[8..12].copy_from_slice(&self.continues.to_be_bytes());
        out[12..28].copy_from_slice(&self.secret);
        out[28] = name.len() as u8;
        out[29..len].copy_from_slice(name);
        Ok(len)
    }
}

/// `welcome`: the payload of handshake-2 (section 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Welcome {
    /// The station's session number: what the phone must put in its headers.
    pub session: u32,
    /// The status (0 accepted, 1 pairing is waiting, 2 to 7 refusals).
    pub status: u8,
    /// The rate step to start at.
    pub start_step: u8,
    /// Feature bits, as in `hello`.
    pub features: u16,
    /// Delay mode: 0 quickest, 1 balanced, 2 safest.
    pub delay_mode: u8,
    /// The grace in seconds, 0 to 15.
    pub grace_seconds: u8,
    /// The station's name.
    pub name: String,
}

impl Welcome {
    /// The longest encoding: 11 fixed bytes and a 64-byte name.
    pub const MAX_LEN: usize = 11 + MAX_NAME;

    /// Reads a `welcome`. Bytes after the name are ignored (room for the protocol to grow).
    pub fn parse(bytes: &[u8]) -> Result<Welcome, WireError> {
        if bytes.len() < 11 {
            return Err(WireError::TooShort);
        }
        Ok(Welcome {
            session: be32(bytes, 0),
            status: bytes[4],
            start_step: bytes[5],
            features: be16(bytes, 6),
            delay_mode: bytes[8],
            grace_seconds: bytes[9],
            name: read_name(bytes, 10)?,
        })
    }

    /// Writes the `welcome` into `out` and returns its length.
    pub fn write(&self, out: &mut [u8]) -> Result<usize, WireError> {
        let name = name_bytes(&self.name)?;
        let len = 11 + name.len();
        if out.len() < len {
            return Err(WireError::NoRoom);
        }
        out[0..4].copy_from_slice(&self.session.to_be_bytes());
        out[4] = self.status;
        out[5] = self.start_step;
        out[6..8].copy_from_slice(&self.features.to_be_bytes());
        out[8] = self.delay_mode;
        out[9] = self.grace_seconds;
        out[10] = name.len() as u8;
        out[11..len].copy_from_slice(name);
        Ok(len)
    }
}

/// The plaintext of an audio packet (section 6), borrowing the Opus bytes from the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFrame<'a> {
    /// [`STREAM_MIC`] or [`STREAM_RETURN`].
    pub stream: u8,
    /// Counts 20 ms steps since the stream began.
    pub frame: u32,
    /// The sender's 48 kHz sample counter at the frame's first sample, modulo 2³².
    pub capture: u32,
    /// The `FLAG_…` bits. Bits 5 to 7 are cleared when read.
    pub flags: u8,
    /// Peak level before any mute, in −dBFS (0 full scale, 126 or quieter, 255 not known).
    pub peak: u8,
    /// Which earlier frame the copy is of: frame number − `back` (1 to 7). 0 with no copy.
    pub back: u8,
    /// The complete Opus packet of that earlier frame; empty with no copy.
    pub copy: &'a [u8],
    /// The Opus packet of this frame. Empty only when [`FLAG_SILENCE`] is set.
    pub opus: &'a [u8],
}

impl<'a> AudioFrame<'a> {
    /// Reads an audio plaintext.
    pub fn parse(bytes: &'a [u8]) -> Result<AudioFrame<'a>, WireError> {
        if bytes.len() < AUDIO_HEADER_LEN {
            return Err(WireError::TooShort);
        }
        if bytes.len() > MAX_PLAINTEXT {
            return Err(WireError::TooLong);
        }
        let stream = bytes[0];
        if stream != STREAM_MIC && stream != STREAM_RETURN {
            return Err(WireError::BadValue);
        }
        let flags = bytes[9] & 0x1f;
        let copy_field = be16(bytes, 11);
        let back = (copy_field >> 13) as u8;
        let copy_len = usize::from(copy_field & 0x1fff);
        if copy_len > MAX_COPY || AUDIO_HEADER_LEN + copy_len > bytes.len() {
            return Err(WireError::BadLength);
        }
        // "0 = no copy": a length with no "which frame", or the reverse, says nothing usable.
        if (back == 0) != (copy_len == 0) {
            return Err(WireError::BadValue);
        }
        let copy = &bytes[AUDIO_HEADER_LEN..AUDIO_HEADER_LEN + copy_len];
        let opus = &bytes[AUDIO_HEADER_LEN + copy_len..];
        if opus.is_empty() && flags & FLAG_SILENCE == 0 {
            return Err(WireError::BadLength);
        }
        Ok(AudioFrame {
            stream,
            frame: be32(bytes, 1),
            capture: be32(bytes, 5),
            flags,
            peak: bytes[10],
            back,
            copy,
            opus,
        })
    }

    /// Writes the plaintext into `out` and returns its length.
    pub fn write(&self, out: &mut [u8]) -> Result<usize, WireError> {
        if self.stream != STREAM_MIC && self.stream != STREAM_RETURN {
            return Err(WireError::BadValue);
        }
        if self.back > 7 || (self.back == 0) != self.copy.is_empty() || self.flags & !0x1f != 0 {
            return Err(WireError::BadValue);
        }
        if self.copy.len() > MAX_COPY || (self.opus.is_empty() && self.flags & FLAG_SILENCE == 0) {
            return Err(WireError::BadLength);
        }
        let len = AUDIO_HEADER_LEN + self.copy.len() + self.opus.len();
        if len > MAX_PLAINTEXT || out.len() < len {
            return Err(WireError::NoRoom);
        }
        out[0] = self.stream;
        out[1..5].copy_from_slice(&self.frame.to_be_bytes());
        out[5..9].copy_from_slice(&self.capture.to_be_bytes());
        out[9] = self.flags;
        out[10] = self.peak;
        let copy_field = (u16::from(self.back) << 13) | self.copy.len() as u16;
        out[11..13].copy_from_slice(&copy_field.to_be_bytes());
        out[13..13 + self.copy.len()].copy_from_slice(self.copy);
        out[13 + self.copy.len()..len].copy_from_slice(self.opus);
        Ok(len)
    }
}

/// A name of 1 to 64 bytes behind a length byte at `at`. Bytes that are not UTF-8 are
/// replaced, not rejected (section 13).
fn read_name(bytes: &[u8], at: usize) -> Result<String, WireError> {
    let n = usize::from(*bytes.get(at).ok_or(WireError::TooShort)?);
    if n == 0 || n > MAX_NAME {
        return Err(WireError::BadLength);
    }
    let name = bytes.get(at + 1..at + 1 + n).ok_or(WireError::BadLength)?;
    // A name is shown to a person ("Allow this phone?"): nothing in it may move the cursor,
    // break the line or turn the text around.
    let clean: String = String::from_utf8_lossy(name).chars().filter(|c| !is_hidden(*c)).collect();
    Ok(if clean.trim().is_empty() { "?".to_string() } else { clean })
}

/// Control characters, and the format characters that hide or reorder text.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}

fn name_bytes(name: &str) -> Result<&[u8], WireError> {
    if name.is_empty() || name.len() > MAX_NAME {
        return Err(WireError::BadLength);
    }
    Ok(name.as_bytes())
}

/// Cuts text to at most `max` bytes without splitting a character.
#[must_use]
pub fn cut_text(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

pub(crate) fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

pub(crate) fn be64(bytes: &[u8], at: usize) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_be_bytes(word)
}
