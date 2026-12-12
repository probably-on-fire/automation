//! The phone-to-station audio link of `docs/live/remote-link.md`, as a pure library.
//!
//! No I/O, no clock, no threads: [`Station`] and [`Phone`] are given datagrams and a time and
//! give back datagrams and events. The same code runs in the station (`aired-live`), the
//! test client and the phone app.
//!
//! **Each end is two objects.** [`Station::new`] gives a [`Station`] and a [`StationAudio`];
//! [`Phone::new`] gives a [`Phone`] and a [`PhoneAudio`].
//!
//! - The first half decides: handshakes, pairing, control messages, the drop rule, and all
//!   encryption. The thread that owns the socket owns it.
//! - The audio half (`pull_block`, `push_return`, `push_mic`, `pull_return`) belongs to the
//!   thread that mixes, captures or plays. It never allocates, never takes a lock and never
//!   does a handshake. The two halves share only fixed-size state behind atomics; encoded
//!   frames cross from the audio half to the other in a small lock-free queue and are
//!   encrypted and sent there. After a push that returns `true`, the socket's thread should
//!   call `poll_transmit` within a few milliseconds (wake it, or let it wake every 5 ms
//!   while a phone is connected).
//!
//! How a caller drives the first half of either end:
//!
//! 1. every datagram that arrives goes to `handle_datagram` with the time it arrived;
//! 2. `poll_transmit` is called until it gives `None`, and every datagram it gives is sent;
//! 3. `poll_event` is called until it gives `None`;
//! 4. the caller sleeps until the socket has something or `next_timeout` is reached, then
//!    calls `handle_timeout` and goes back to 2. A `next_timeout` that is not in the future
//!    means "there is something to send now".
//!
//! Time is a [`Micros`] count from any origin, as long as it never goes backwards.
//!
//! **What is built so far** (track LIVE-C, first slice): the packets, the handshake and
//! pairing, the session (replay window, roaming, reliable messages, timers) and the drop
//! rule, with the sending half of the audio. The receiving half of the audio (jitter buffer,
//! concealment, drift), the rate rule and the quality figures are the next slice: until
//! then [`StationAudio::pull_block`] and [`PhoneAudio::pull_return`] give silence and say so.
//!
//! Security: no key, secret or plaintext ever appears in an error or in `Debug` output, and
//! none in an event but one: [`StationEvent::PairRequest`] carries the invite's one-time
//! secret (so the caller can tell which invite was used), which `Debug` hides. A datagram
//! that fails its tag changes nothing. Key material this crate holds is overwritten when it
//! is dropped; what remains inside `snow` is listed in `docs/live/remote-link-vectors.md`.

mod audio_tx;
pub mod control;
mod invite;
mod keys;
pub mod link;
mod noise;
mod phone;
mod reliable;
pub mod replay;
mod session;
mod shared;
mod station;
#[cfg(test)]
mod vectors;
pub mod wire;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub use audio_tx::{FRAME_SAMPLES, MAX_STEP, Rate, START_STEP, ladder, return_rate};
pub use invite::{Invite, InviteError, MAX_INVITE_ADDRESSES};
pub use keys::{Identity, PhoneId, constant_time_eq, device_id, key_id};
pub use link::{DropRule, LinkChange, LinkState};
pub use noise::{PROLOGUE, PROTOCOL_NAME};
pub use phone::{ConnectionState, PairedStation, PairingState, Phone, PhoneAudio, PhoneEvent, RequestState};
pub use station::{
    KnownDevice, LinkStats, MAX_CONNECTED, PullInfo, STATUS_ACCEPTED, STATUS_BAD_INVITE, STATUS_NOT_PAIRED,
    STATUS_PAIRING_WAITS, STATUS_REMOVED, STATUS_SWITCHED_OFF, STATUS_TOO_MANY, STATUS_WRONG_VERSION, Station,
    StationAudio, StationConfig, StationEvent,
};

/// The largest datagram either end sends or accepts.
pub const MAX_DATAGRAM: usize = 1200;

/// A monotonic time in microseconds, from any origin, that the caller supplies.
pub type Micros = u64;

/// An address a datagram comes from or goes to. IPv4 is in the first 4 bytes of `ip`, the
/// rest 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerAddr {
    /// The address bytes.
    pub ip: [u8; 16],
    /// The UDP port.
    pub port: u16,
    /// Whether `ip` is an IPv6 address.
    pub v6: bool,
}

impl From<SocketAddr> for PeerAddr {
    fn from(addr: SocketAddr) -> PeerAddr {
        let mut ip = [0u8; 16];
        match addr.ip() {
            IpAddr::V4(v4) => ip[..4].copy_from_slice(&v4.octets()),
            IpAddr::V6(v6) => ip = v6.octets(),
        }
        PeerAddr { ip, port: addr.port(), v6: addr.is_ipv6() }
    }
}

impl From<PeerAddr> for SocketAddr {
    fn from(addr: PeerAddr) -> SocketAddr {
        if addr.v6 {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::from(addr.ip)), addr.port)
        } else {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(addr.ip[0], addr.ip[1], addr.ip[2], addr.ip[3])), addr.port)
        }
    }
}

/// How much delay the receiver may use to ride out a poor connection (section 9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DelayMode {
    /// 40 to 120 ms: a back-and-forth with the studio.
    Quickest = 0,
    /// 60 to 250 ms: the default.
    Balanced = 1,
    /// 150 to 1000 ms: one person talking on a poor connection.
    Safest = 2,
}

impl DelayMode {
    /// The mode of a `welcome`'s byte; anything unknown is read as `Balanced`.
    #[must_use]
    pub fn from_u8(value: u8) -> DelayMode {
        match value {
            0 => DelayMode::Quickest,
            2 => DelayMode::Safest,
            _ => DelayMode::Balanced,
        }
    }
}

/// The air states of section 9.2. The station owns the truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AirState {
    /// Connected, microphone closed. The phone hears the station.
    Listening = 0,
    /// Microphone open and arriving; not on air.
    Standby = 1,
    /// Going on air at the end of the countdown.
    CountingIn = 2,
    /// This phone's audio is in the live mix.
    OnAir = 3,
    /// This phone's window is open but a break is playing.
    InBreak = 4,
    /// On air, but no microphone audio for 400 ms: the station waits out the grace.
    Stalled = 5,
    /// Was on air and was dropped. Off until a person acts.
    OffDropped = 6,
    /// Was on air and was taken off.
    Off = 7,
}

impl AirState {
    /// The state of an `air` message's byte.
    #[must_use]
    pub fn from_u8(value: u8) -> Option<AirState> {
        Some(match value {
            0 => AirState::Listening,
            1 => AirState::Standby,
            2 => AirState::CountingIn,
            3 => AirState::OnAir,
            4 => AirState::InBreak,
            5 => AirState::Stalled,
            6 => AirState::OffDropped,
            7 => AirState::Off,
            _ => return None,
        })
    }

    /// The state's name as the digest and the app's events write it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            AirState::Listening => "listening",
            AirState::Standby => "standby",
            AirState::CountingIn => "counting_in",
            AirState::OnAir => "on_air",
            AirState::InBreak => "in_break",
            AirState::Stalled => "stalled",
            AirState::OffDropped => "off_dropped",
            AirState::Off => "off",
        }
    }

    /// Whether the phone is on air or about to be: the states in which losing the station
    /// matters at once.
    #[must_use]
    pub fn is_on_air(self) -> bool {
        matches!(self, AirState::CountingIn | AirState::OnAir | AirState::InBreak | AirState::Stalled)
    }
}
