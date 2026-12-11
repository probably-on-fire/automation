//! Control packets (type 4) and the fourteen messages they carry (`remote-link.md` section 7).

use crate::AirState;
use crate::wire::{CONTROL_MARK, MAX_PLAINTEXT, WireError, be16, be32, cut_text};

/// A control plaintext before its messages: the mark byte and the acknowledgement.
pub const CONTROL_HEADER_LEN: usize = 5;
/// Each message's own header: number, kind, length.
pub const MESSAGE_HEADER_LEN: usize = 7;
/// The longest body one message can have and still fit in a datagram.
pub const MAX_BODY: usize = MAX_PLAINTEXT - CONTROL_HEADER_LEN - MESSAGE_HEADER_LEN;
/// The longest JSON a `command` or an `answer` may carry.
pub const MAX_JSON: usize = 1024;
/// The longest status digest.
pub const MAX_DIGEST: usize = 900;
/// The longest text behind a one-byte length (`air`, `notice`).
pub const MAX_TEXT: usize = 255;

/// Message kinds, as numbered in section 7.
pub mod kind {
    #![allow(missing_docs)]
    pub const STATE: u8 = 1;
    pub const QUALITY: u8 = 2;
    pub const SET_STEP: u8 = 3;
    pub const PING: u8 = 4;
    pub const PONG: u8 = 5;
    pub const REQUEST_AIR: u8 = 6;
    pub const LEAVE_AIR: u8 = 7;
    pub const COMMAND: u8 = 8;
    pub const ANSWER: u8 = 9;
    pub const DIGEST: u8 = 10;
    pub const AIR: u8 = 11;
    pub const BYE: u8 = 12;
    pub const PAIRED: u8 = 13;
    pub const NOTICE: u8 = 14;
}

/// One message inside a control packet, not yet understood: its number (0 = unreliable), its
/// kind and its body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawMessage<'a> {
    /// 1, 2, 3 … for reliable messages; 0 for unreliable ones.
    pub number: u32,
    /// The kind byte. A kind this code does not know is skipped by its length.
    pub kind: u8,
    /// The body, exactly as long as the message's length field said.
    pub body: &'a [u8],
}

/// A control plaintext whose every length was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlPacket<'a> {
    /// The highest N such that every reliable message 1 to N from this end has arrived.
    pub ack: u32,
    messages: &'a [u8],
}

impl<'a> ControlPacket<'a> {
    /// Reads a control plaintext. A length that runs past the end makes the whole packet
    /// invalid (section 13).
    pub fn parse(bytes: &'a [u8]) -> Result<ControlPacket<'a>, WireError> {
        if bytes.len() < CONTROL_HEADER_LEN {
            return Err(WireError::TooShort);
        }
        if bytes.len() > MAX_PLAINTEXT {
            return Err(WireError::TooLong);
        }
        if bytes[0] != CONTROL_MARK {
            return Err(WireError::BadValue);
        }
        let messages = &bytes[CONTROL_HEADER_LEN..];
        let mut rest = messages;
        while !rest.is_empty() {
            if rest.len() < MESSAGE_HEADER_LEN {
                return Err(WireError::BadLength);
            }
            let len = usize::from(be16(rest, 5));
            if MESSAGE_HEADER_LEN + len > rest.len() {
                return Err(WireError::BadLength);
            }
            rest = &rest[MESSAGE_HEADER_LEN + len..];
        }
        Ok(ControlPacket { ack: be32(bytes, 1), messages })
    }

    /// The messages, in the order they were written.
    pub fn messages(&self) -> Messages<'a> {
        Messages { rest: self.messages }
    }
}

/// Walks the messages of a [`ControlPacket`].
#[derive(Debug, Clone)]
pub struct Messages<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for Messages<'a> {
    type Item = RawMessage<'a>;

    fn next(&mut self) -> Option<RawMessage<'a>> {
        // The lengths were checked by `ControlPacket::parse`; the checks here only keep this
        // free of any way to panic.
        if self.rest.len() < MESSAGE_HEADER_LEN {
            return None;
        }
        let len = usize::from(be16(self.rest, 5));
        let body = self.rest.get(MESSAGE_HEADER_LEN..MESSAGE_HEADER_LEN + len)?;
        let message = RawMessage { number: be32(self.rest, 0), kind: self.rest[4], body };
        self.rest = &self.rest[MESSAGE_HEADER_LEN + len..];
        Some(message)
    }
}

/// Writes the start of a control plaintext into `out`; messages are appended with
/// [`write_message`].
pub fn start_packet(ack: u32, out: &mut Vec<u8>) {
    out.clear();
    out.push(CONTROL_MARK);
    out.extend_from_slice(&ack.to_be_bytes());
}

/// Appends one message if the plaintext stays within a datagram. Says whether it did.
pub fn write_message(number: u32, kind: u8, body: &[u8], out: &mut Vec<u8>) -> bool {
    if body.len() > MAX_BODY || out.len() + MESSAGE_HEADER_LEN + body.len() > MAX_PLAINTEXT {
        return false;
    }
    out.extend_from_slice(&number.to_be_bytes());
    out.push(kind);
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    true
}

/// What the phone hears of the station's stream, or the station of the phone's (kind 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Quality {
    /// Loss over the last 3 s, in tenths of a percent.
    pub loss_tenths: u16,
    /// Round trip in ms.
    pub round_trip_ms: u16,
    /// Jitter-buffer depth in ms.
    pub depth_ms: u16,
    /// Concealed ms in the last second.
    pub concealed_ms: u16,
    /// Station only: estimated delay from microphone to air in ms. 0 from the phone.
    pub delay_to_air_ms: u16,
    /// Station only: bars 0 to 4. 0 from the phone.
    pub bars: u8,
}

/// A control message, understood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Kind 1, phone, reliable. `route` and `system` are the bit fields of section 7;
    /// `battery` is a percentage or 255 for unknown.
    State { mic_open: bool, route: u8, system: u8, battery: u8 },
    /// Kind 2, either end, unreliable.
    Quality(Quality),
    /// Kind 3, station, unreliable: the rate step 0 to 5 for the microphone stream.
    SetStep { step: u8 },
    /// Kind 4, either end, unreliable.
    Ping { id: u32, clock_ms: u32 },
    /// Kind 5, either end, unreliable: the two words of the ping, unchanged.
    Pong { id: u32, clock_ms: u32 },
    /// Kind 6, phone, reliable.
    RequestAir { after_item: bool },
    /// Kind 7, phone, reliable. `why`: 0 the talent, 1 the app is going away, 2 the phone
    /// heard nothing from the station.
    LeaveAir { why: u8 },
    /// Kind 8, phone, reliable: a control-API command as JSON.
    Command { json: String },
    /// Kind 9, station, reliable: the answer to the phone's message `message`.
    Answer { message: u32, status: u16, json: String },
    /// Kind 10, station, unreliable: the status digest as JSON.
    Digest { json: String },
    /// Kind 11, station, reliable.
    Air { state: AirState, why: u8, countdown_ms: u32, may: u8, text: String },
    /// Kind 12, either end, sent three times.
    Bye { why: u8 },
    /// Kind 13, station, reliable. `result`: 0 allowed, 1 refused, 2 the invite ran out.
    Paired { result: u8 },
    /// Kind 14, station, reliable.
    Notice { warning: bool, text: String },
}

impl Message {
    /// The kind byte of this message.
    #[must_use]
    pub fn kind(&self) -> u8 {
        match self {
            Message::State { .. } => kind::STATE,
            Message::Quality(_) => kind::QUALITY,
            Message::SetStep { .. } => kind::SET_STEP,
            Message::Ping { .. } => kind::PING,
            Message::Pong { .. } => kind::PONG,
            Message::RequestAir { .. } => kind::REQUEST_AIR,
            Message::LeaveAir { .. } => kind::LEAVE_AIR,
            Message::Command { .. } => kind::COMMAND,
            Message::Answer { .. } => kind::ANSWER,
            Message::Digest { .. } => kind::DIGEST,
            Message::Air { .. } => kind::AIR,
            Message::Bye { .. } => kind::BYE,
            Message::Paired { .. } => kind::PAIRED,
            Message::Notice { .. } => kind::NOTICE,
        }
    }

    /// Whether this kind is numbered and sent again until acknowledged.
    #[must_use]
    pub fn is_reliable(&self) -> bool {
        matches!(
            self,
            Message::State { .. }
                | Message::RequestAir { .. }
                | Message::LeaveAir { .. }
                | Message::Command { .. }
                | Message::Answer { .. }
                | Message::Air { .. }
                | Message::Paired { .. }
                | Message::Notice { .. }
        )
    }

    /// The body bytes of this message. Text longer than its field allows is cut at a character
    /// boundary; JSON longer than its limit is an error (cut JSON is not JSON).
    pub fn body(&self) -> Result<Vec<u8>, WireError> {
        let mut out = Vec::new();
        match self {
            Message::State { mic_open, route, system, battery } => {
                out.extend_from_slice(&[u8::from(*mic_open), *route, *system, *battery]);
            }
            Message::Quality(q) => {
                for word in [q.loss_tenths, q.round_trip_ms, q.depth_ms, q.concealed_ms, q.delay_to_air_ms] {
                    out.extend_from_slice(&word.to_be_bytes());
                }
                out.push(q.bars);
            }
            Message::SetStep { step } => out.extend_from_slice(&[*step, 0]),
            Message::Ping { id, clock_ms } | Message::Pong { id, clock_ms } => {
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(&clock_ms.to_be_bytes());
            }
            Message::RequestAir { after_item } => out.extend_from_slice(&[u8::from(*after_item), 0]),
            Message::LeaveAir { why } | Message::Bye { why } => out.push(*why),
            Message::Command { json } => {
                if json.len() > MAX_JSON {
                    return Err(WireError::TooLong);
                }
                out.extend_from_slice(json.as_bytes());
            }
            Message::Answer { message, status, json } => {
                if json.len() > MAX_JSON {
                    return Err(WireError::TooLong);
                }
                out.extend_from_slice(&message.to_be_bytes());
                out.extend_from_slice(&status.to_be_bytes());
                out.extend_from_slice(json.as_bytes());
            }
            Message::Digest { json } => {
                if json.len() > MAX_DIGEST {
                    return Err(WireError::TooLong);
                }
                out.extend_from_slice(json.as_bytes());
            }
            Message::Air { state, why, countdown_ms, may, text } => {
                let text = cut_text(text, MAX_TEXT);
                out.extend_from_slice(&[*state as u8, *why]);
                out.extend_from_slice(&countdown_ms.to_be_bytes());
                out.extend_from_slice(&[*may, text.len() as u8]);
                out.extend_from_slice(text.as_bytes());
            }
            Message::Paired { result } => out.push(*result),
            Message::Notice { warning, text } => {
                let text = cut_text(text, MAX_TEXT);
                out.extend_from_slice(&[u8::from(*warning), text.len() as u8]);
                out.extend_from_slice(text.as_bytes());
            }
        }
        Ok(out)
    }

    /// Understands one message. `Ok(None)`: a kind this version does not know (skipped, and
    /// acknowledged if it was numbered). `Err`: a known kind whose body is too short or holds
    /// a value that is not allowed (a bug at the sender; skipped the same way). Bytes after
    /// the fields a kind defines are ignored, and text that is not UTF-8 is replaced.
    pub fn parse(kind: u8, body: &[u8]) -> Result<Option<Message>, WireError> {
        let need = |n: usize| if body.len() < n { Err(WireError::TooShort) } else { Ok(()) };
        Ok(Some(match kind {
            kind::STATE => {
                need(4)?;
                Message::State { mic_open: body[0] != 0, route: body[1], system: body[2], battery: body[3] }
            }
            kind::QUALITY => {
                need(11)?;
                Message::Quality(Quality {
                    loss_tenths: be16(body, 0),
                    round_trip_ms: be16(body, 2),
                    depth_ms: be16(body, 4),
                    concealed_ms: be16(body, 6),
                    delay_to_air_ms: be16(body, 8),
                    bars: body[10],
                })
            }
            kind::SET_STEP => {
                need(2)?;
                if body[0] > 5 {
                    return Err(WireError::BadValue);
                }
                Message::SetStep { step: body[0] }
            }
            kind::PING => {
                need(8)?;
                Message::Ping { id: be32(body, 0), clock_ms: be32(body, 4) }
            }
            kind::PONG => {
                need(8)?;
                Message::Pong { id: be32(body, 0), clock_ms: be32(body, 4) }
            }
            kind::REQUEST_AIR => {
                need(2)?;
                Message::RequestAir { after_item: body[0] != 0 }
            }
            kind::LEAVE_AIR => {
                need(1)?;
                Message::LeaveAir { why: body[0] }
            }
            kind::COMMAND => Message::Command { json: lossy(body) },
            kind::ANSWER => {
                need(6)?;
                Message::Answer { message: be32(body, 0), status: be16(body, 4), json: lossy(&body[6..]) }
            }
            kind::DIGEST => Message::Digest { json: lossy(body) },
            kind::AIR => {
                need(8)?;
                let state = AirState::from_u8(body[0]).ok_or(WireError::BadValue)?;
                let text = body.get(8..8 + usize::from(body[7])).ok_or(WireError::BadLength)?;
                Message::Air {
                    state,
                    why: body[1],
                    countdown_ms: be32(body, 2),
                    may: body[6],
                    text: lossy(text),
                }
            }
            kind::BYE => {
                need(1)?;
                Message::Bye { why: body[0] }
            }
            kind::PAIRED => {
                need(1)?;
                Message::Paired { result: body[0] }
            }
            kind::NOTICE => {
                need(2)?;
                let text = body.get(2..2 + usize::from(body[1])).ok_or(WireError::BadLength)?;
                Message::Notice { warning: body[0] != 0, text: lossy(text) }
            }
            _ => return Ok(None),
        }))
    }
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
