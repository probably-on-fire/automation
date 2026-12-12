//! The phone's end of the link: one station at a time (`remote-link.md`; the events are those
//! of `app-interface.md` section 3, already in their final words).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::audio_tx::{AudioSender, START_STEP, Sending, ladder};
use crate::shared::{PhoneShared, mic_mode};
use crate::control::{MAX_JSON, Message};
use crate::invite::Invite;
use crate::keys::{Identity, Secret, constant_time_eq, key_id, wipe};
use crate::noise::{self, MSG1_OVERHEAD, MSG2_OVERHEAD};
use crate::session::{SESSION_TIMEOUT, Session, TxQueue};
use crate::wire::{
    AudioFrame, FLAG_SILENCE, HEADER_LEN, Header, Hello, MAX_NAME, MAX_PLAINTEXT, PROBE_LEN, PURPOSE_PAIRING, PURPOSE_SESSION,
    PacketType, Probe, STREAM_MIC, STREAM_RETURN, Welcome, cut_text,
};
use crate::{AirState, DelayMode, MAX_DATAGRAM, Micros, PeerAddr};

const SECOND: Micros = 1_000_000;
/// Handshake-1 goes to each address this far after the one before, and again every second.
const HANDSHAKE_STAGGER: Micros = 250_000;
/// A first connection gives up after this long.
const HANDSHAKE_GIVE_UP: Micros = 10 * SECOND;
/// Probes start once the remembered addresses have not answered for this long.
const PROBE_AFTER: Micros = 2 * SECOND;
/// Nothing from the station for this long: "reconnecting", and a new handshake may start.
const RECONNECT_AFTER: Micros = SECOND;
/// The phone's own grace is never shorter than this, also when the station's is 0.
const SHORTEST_OWN_GRACE: Micros = SECOND;
/// The most remembered addresses one attempt tries.
const MAX_ADDRESSES: usize = 16;
/// The most addresses learnt from probe replies one attempt tries besides those. A reply
/// proves nothing, so the newest ones push out the oldest and never the remembered ones.
const MAX_FOUND_ADDRESSES: usize = 4;
/// Answers to a handshake that the phone works on, a second: a forged one costs two key
/// agreements, so they are not looked at without limit.
const HANDSHAKE2_WORK_PER_SECOND: u8 = 20;
const MAX_EVENTS: usize = 1024;
/// A `request_air` that needs the studio lapses after a minute.
const REQUEST_LIFE_MS: u32 = 60_000;

const TEXT_NO_ANSWER: &str = "The station did not answer. Check that this phone is on the station's Wi-Fi, then try again.";
const TEXT_LOST: &str = "The connection to the station was lost. Check the Wi-Fi, then connect again.";
const TEXT_STALLED: &str = "Connection trouble. You may not be on air.";
const TEXT_OFF_DROPPED: &str = "You are NOT on air. The connection to the station was lost.";
const TEXT_WAITING: &str = "Waiting for someone at the station to allow this phone.";
const TEXT_ASKED: &str = "Asked the studio. Waiting for someone there to put you on air.";
const TEXT_NO_RANDOM: &str =
    "This phone could not make the random numbers a safe connection needs. Close the app, open it again, and try once more.";
const TEXT_BLUETOOTH: &str =
    "A Bluetooth microphone sounds like a phone call. Use the phone's own microphone or a wired one.";

/// A station this phone is paired with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedStation {
    /// The station's id.
    pub id: String,
    /// The station's name.
    pub name: String,
    /// The station's public key.
    pub key: [u8; 32],
    /// The addresses the phone remembers for it.
    pub addresses: Vec<PeerAddr>,
}

/// The `state` of a `pairing` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PairingState {
    /// Looking for the station and shaking hands.
    Connecting,
    /// The station has the request; a person there must press Allow.
    Waiting,
    /// Allowed: the phone is paired and connected.
    Paired,
    /// A person at the station said no.
    Refused,
    /// The invite ran out, was used already, or is not this station's.
    Expired,
    /// It did not work; the text says why.
    Failed,
}

/// The `state` of a `connection` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectionState {
    /// No session.
    Idle,
    /// Looking for the station and shaking hands.
    Connecting,
    /// Connected, straight to the station.
    Direct,
    /// Nothing heard from the station for a second; trying to get back.
    Reconnecting,
    /// The session is over; the text says why.
    Failed,
}

/// The `state` of a `request` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestState {
    /// The studio is being shown the request.
    Asked,
    /// Nobody at the studio answered.
    Lapsed,
}

/// One event for the app: `app-interface.md` section 3. `text` is plain words ready for the
/// screen (empty when there is nothing to add). `Levels`, `Quality` and `Request::Lapsed`
/// are produced by the next slice of track C.
#[derive(Debug, Clone, PartialEq)]
pub enum PhoneEvent {
    /// Progress and the result of [`Phone::pair`].
    Pairing { state: PairingState, text: String },
    /// The connection's state. `why` is a word: `no_answer`, `removed`, `too_many`,
    /// `switched_off`, `version`, `expired`, `not_paired`, `station_closed`, `replaced`,
    /// `idle`, `you`, or empty.
    Connection { state: ConnectionState, why: &'static str, text: String },
    /// The air state. `by_station` is false when the phone worked it out because it cannot
    /// hear the station.
    Air { state: AirState, why: &'static str, countdown_ms: u32, by_station: bool, text: String },
    /// A `request_air` that needs the studio.
    Request { state: RequestState, ms_left: u32, text: String },
    /// Peaks in dBFS, ten times a second.
    Levels { mic_db: f32, return_db: f32 },
    /// The connection's quality, once a second.
    Quality {
        bars: u8,
        word: &'static str,
        loss_pct: f32,
        round_trip_ms: u16,
        step: u8,
        bitrate_kbps: u16,
        delay_to_air_ms: u16,
    },
    /// The status digest, as it arrived (JSON).
    Station { json: String },
    /// The audio route, as the app reported it.
    Route { headphones: bool, bluetooth_mic: bool, return_muted_no_headphones: bool, text: String },
    /// What the buttons may do right now.
    May { request_air: bool, start_break: bool, why_not: String },
    /// A phone call or another app took the microphone (`over`: it gave it back).
    Interrupted { by: &'static str, over: bool },
    /// A line of plain words from the station.
    Notice { warning: bool, text: String },
}

/// The word for an `air` message's why (`remote-link.md` 9.3).
fn why_word(why: u8) -> &'static str {
    match why {
        1 => "talent",
        2 => "operator",
        3 => "window_closed",
        4 => "dropped",
        5 => "silent",
        6 => "muted",
        7 => "stopped",
        8 => "revoked",
        9 => "alert",
        10 => "limit",
        11 => "restarted",
        _ => "",
    }
}

/// The word and the sentence for a refusing `welcome` status.
fn refusal(status: u8) -> (&'static str, &'static str) {
    match status {
        2 => ("removed", "This phone was removed at the station. Ask the station for a new invite."),
        3 => ("too_many", "Too many phones are connected to the station. Try again when one has disconnected."),
        4 => ("switched_off", "Phone remotes are switched off at this station."),
        6 => ("expired", "That code has expired. Ask for a new one."),
        7 => ("not_paired", "This phone is not paired with this station. Ask the station for an invite."),
        _ => (
            "version",
            "This app and the station's Aired are different versions. Update the app, or ask the station to update Aired.",
        ),
    }
}

/// The word and the sentence for a `bye` from the station.
fn farewell(why: u8) -> (&'static str, &'static str) {
    match why {
        2 => ("station_closed", "The station's live audio is shutting down. Connect again in a moment."),
        3 => ("removed", "This phone was removed at the station. Ask the station for a new invite."),
        4 => ("replaced", "This phone connected again, and the newer connection took over."),
        5 => ("idle", "The station heard nothing from this phone for too long. Connect again."),
        _ => ("station_closed", "The station ended the connection. Connect again."),
    }
}

struct Target {
    key: [u8; 32],
    addresses: Vec<PeerAddr>,
    broadcast: Vec<PeerAddr>,
}

/// A handshake in progress.
struct Attempt {
    pairing: bool,
    /// Made while a session is still held: a way back, not a first connection.
    reconnect: bool,
    ephemeral: Secret<32>,
    session: u32,
    continues: u32,
    hello: Vec<u8>,
    datagram: Vec<u8>,
    deadline: Micros,
    /// Each remembered address, and when handshake-1 next goes to it.
    sends: Vec<(PeerAddr, Micros)>,
    /// The same for addresses learnt from probe replies, oldest first.
    found: Vec<(PeerAddr, Micros)>,
    probe_token: u64,
    next_probe: Micros,
    /// The second in which handshake-2 work is being counted, and the count.
    answers_window: Micros,
    answers_tried: u8,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        // The hello holds the invite's secret while pairing.
        wipe(&mut self.hello);
    }
}

/// A `leave_air` the station has not acknowledged yet. It outlives the session it was first
/// sent on: a new session sends it again, until one of them acknowledges it.
struct Leave {
    /// 0 the talent, 2 the phone heard nothing from the station for the whole grace.
    why: u8,
    /// Its number on the session that is up now (0: not sent on it).
    number: u32,
}

/// An established session and what the phone knows through it.
struct Up {
    session: Session,
    pairing: bool,
    /// The phone's own grace: the station's, but never under a second.
    grace: Micros,
    station_grace_ms: u32,
    delay_mode: DelayMode,
    step: u8,
    air: AirState,
    may: Option<u8>,
    last_heard: Micros,
    reconnecting: bool,
    stall_shown: bool,
    /// The phone declared the drop itself: its microphone is withheld.
    self_dropped: bool,
    requests: Vec<u32>,
}

/// The phone's end, the half that decides: handshakes, control messages, the phone's own
/// half of the drop rule, encryption. One thread owns it (the one that owns the socket).
/// The microphone and the return feed go through its other half, [`PhoneAudio`].
pub struct Phone {
    identity: Identity,
    name: String,
    random: Box<dyn FnMut(&mut [u8]) + Send>,
    now: Micros,
    events: VecDeque<PhoneEvent>,
    tx: TxQueue,
    target: Option<Target>,
    attempt: Option<Attempt>,
    up: Option<Up>,
    leave: Option<Leave>,
    shared: Arc<PhoneShared>,
    mic_open: bool,
    mic_stereo: bool,
    muted: bool,
    system_muted: bool,
    headphones: bool,
    bluetooth_mic: bool,
    battery: u8,
}

/// The phone's end, the half that carries audio: owned by the thread that captures and
/// plays. It never allocates, never takes a lock and never does a handshake; all it shares
/// with [`Phone`] is fixed-size state behind atomics. Its encoders are made when the phone is
/// made.
pub struct PhoneAudio {
    shared: Arc<PhoneShared>,
    mic: AudioSender,
    step: u8,
}

impl PhoneAudio {
    /// Microphone samples: 48 kHz, mono, or stereo interleaved if [`Phone::open_mic`] said
    /// stereo; any length. Push them as they are captured. Each completed frame is encoded
    /// here, then encrypted and sent by [`Phone`] the next time it is called. `true`: a
    /// frame now waits there, so the thread that owns the `Phone` should call
    /// `poll_transmit` at once ([`Phone::next_timeout`] says "now" while a frame waits).
    ///
    /// Mute, the rate step and the phone having taken itself off air are read here from the
    /// shared state on every call, so they act on the very next frame.
    pub fn push_mic(&mut self, now: Micros, pcm: &[f32]) -> bool {
        let _ = now;
        let sending = match self.shared.mode.load(Ordering::Acquire) {
            mic_mode::AUDIO => Sending::Audio,
            mic_mode::MUTED => Sending::Muted,
            mic_mode::SYSTEM_MUTED => Sending::SystemMuted,
            mic_mode::WITHHELD => Sending::Withheld,
            _ => return false,
        };
        let step = self.shared.step.load(Ordering::Acquire);
        if step != self.step {
            self.step = step;
            self.mic.set_rate(ladder(step));
        }
        let channels = if self.shared.stereo.load(Ordering::Acquire) { 2 } else { 1 };
        let ring = &self.shared.mic_ring;
        let mut queued = false;
        self.mic.push(pcm, channels, sending, &mut |plain| queued |= ring.push(0, plain));
        queued
    }

    /// The return feed for the headphones, 48 kHz mono.
    ///
    /// Receiving audio is not built yet (the next slice of track C): this fills silence.
    pub fn pull_return(&mut self, now: Micros, out: &mut [f32]) {
        let _ = now;
        out.fill(0.0);
    }
}

impl std::fmt::Debug for PhoneAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhoneAudio").finish_non_exhaustive()
    }
}

impl Phone {
    /// A phone with no session, as its two halves. `name` is what the person called it (cut
    /// to 64 bytes). `random` must be a cryptographic random source.
    pub fn new(identity: Identity, name: String, random: Box<dyn FnMut(&mut [u8]) + Send>) -> (Phone, PhoneAudio) {
        let name = cut_text(name.trim(), MAX_NAME);
        let shared = Arc::new(PhoneShared::new(START_STEP));
        let audio = PhoneAudio {
            shared: Arc::clone(&shared),
            mic: AudioSender::new(STREAM_MIC, ladder(START_STEP), true),
            step: START_STEP,
        };
        let phone = Phone {
            identity,
            name: if name.is_empty() { "Phone".to_string() } else { name.to_string() },
            random,
            now: 0,
            events: VecDeque::new(),
            tx: TxQueue::new(),
            target: None,
            attempt: None,
            up: None,
            leave: None,
            shared,
            mic_open: false,
            mic_stereo: false,
            muted: false,
            system_muted: false,
            headphones: false,
            bluetooth_mic: false,
            battery: 255,
        };
        (phone, audio)
    }

    /// The phone's public key.
    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        self.identity.public()
    }

    /// Starts pairing with the station of an invite. Progress comes as `pairing` events.
    pub fn pair(&mut self, now: Micros, invite: &Invite) {
        self.now = self.now.max(now);
        self.end_session(self.now, 0);
        self.target = Some(Target {
            key: invite.station_key,
            addresses: invite.addresses.iter().copied().take(MAX_ADDRESSES).collect(),
            broadcast: Vec::new(),
        });
        self.push_event(PhoneEvent::Pairing { state: PairingState::Connecting, text: String::new() });
        let deadline = self.now.saturating_add(HANDSHAKE_GIVE_UP);
        if !self.start_attempt(self.now, true, invite.secret, 0, false, deadline, None) {
            self.push_event(PhoneEvent::Pairing { state: PairingState::Failed, text: TEXT_NO_RANDOM.to_string() });
        }
        self.publish();
    }

    /// Starts a session with a paired station. `broadcast` lists the broadcast addresses of
    /// the networks the phone is on (with the station's port), for finding a station whose
    /// address changed.
    pub fn connect(&mut self, now: Micros, station: &PairedStation, broadcast: &[PeerAddr]) {
        self.now = self.now.max(now);
        self.end_session(self.now, 0);
        self.target = Some(Target {
            key: station.key,
            addresses: station.addresses.iter().copied().take(MAX_ADDRESSES).collect(),
            broadcast: broadcast.iter().copied().take(MAX_ADDRESSES).collect(),
        });
        self.push_event(PhoneEvent::Connection { state: ConnectionState::Connecting, why: "", text: String::new() });
        let deadline = self.now.saturating_add(HANDSHAKE_GIVE_UP);
        if !self.start_attempt(self.now, false, [0; 16], 0, false, deadline, None) {
            self.push_event(PhoneEvent::Connection {
                state: ConnectionState::Failed,
                why: "no_answer",
                text: TEXT_NO_RANDOM.to_string(),
            });
        }
        self.publish();
    }

    /// Says goodbye and ends the session. If on air, the station goes back to its log at once.
    pub fn disconnect(&mut self, now: Micros) {
        self.now = self.now.max(now);
        let had = self.up.is_some() || self.attempt.is_some();
        self.end_session(self.now, 0);
        if had {
            self.push_event(PhoneEvent::Connection { state: ConnectionState::Idle, why: "you", text: String::new() });
        }
        self.publish();
    }

    /// Takes in one datagram.
    pub fn handle_datagram(&mut self, now: Micros, from: PeerAddr, data: &[u8]) {
        self.now = self.now.max(now);
        let now = self.now;
        if let Ok((header, body)) = Header::parse(data) {
            match header.packet_type {
                PacketType::Probe => self.on_probe(now, from, data),
                PacketType::Handshake2 => self.on_handshake2(now, from, &header, body),
                PacketType::Audio | PacketType::Control => self.on_transport(now, from, &header, body),
                PacketType::Handshake1 => {}
            }
        }
        self.run_timers(now);
    }

    /// Lets time pass: handshake retries, keep-alives, the phone's own half of the drop
    /// rule, and the microphone frames the audio half has made.
    pub fn handle_timeout(&mut self, now: Micros) {
        self.now = self.now.max(now);
        self.run_timers(self.now);
    }

    /// When [`Phone::handle_timeout`] next has something to do. A time that is not in the
    /// future means "now".
    #[must_use]
    pub fn next_timeout(&self) -> Option<Micros> {
        let mut at: Option<Micros> = self.tx.next_time();
        let mut consider = |t: Micros| at = Some(at.map_or(t, |a| a.min(t)));
        if let Some(a) = &self.attempt {
            consider(a.deadline);
            consider(a.next_probe);
            for (_, t) in a.sends.iter().chain(a.found.iter()) {
                consider(*t);
            }
        }
        if let Some(up) = &self.up {
            consider(up.session.next_deadline());
            consider(up.last_heard.saturating_add(SESSION_TIMEOUT));
            if !up.reconnecting && !up.pairing {
                consider(up.last_heard.saturating_add(RECONNECT_AFTER));
            }
            if up.air.is_on_air() && !up.self_dropped {
                consider(up.last_heard.saturating_add(up.grace));
            }
        }
        if !self.shared.mic_ring.is_empty() {
            consider(0);
        }
        at
    }

    /// The next datagram to send, if one is due.
    pub fn poll_transmit(&mut self, now: Micros, out: &mut [u8; MAX_DATAGRAM]) -> Option<(PeerAddr, usize)> {
        self.handle_timeout(now);
        self.tx.pop(self.now, out)
    }

    /// The next event for the app.
    pub fn poll_event(&mut self) -> Option<PhoneEvent> {
        self.events.pop_front()
    }

    /// Starts sending the microphone: standby, heard by nobody on air.
    pub fn open_mic(&mut self, stereo: bool) {
        self.mic_open = true;
        self.mic_stereo = stereo;
        self.send_state();
        self.publish();
    }

    /// Stops sending the microphone. If on air this is `leave_air` first.
    pub fn close_mic(&mut self) {
        if self.up.as_ref().is_some_and(|up| up.air.is_on_air()) {
            self.leave_air();
        }
        self.mic_open = false;
        self.send_state();
        self.publish();
    }

    /// Mutes or unmutes. Acts at once, with no network: the frames that follow are silence
    /// and say so. `by_system`: the phone's system took the microphone (a call).
    pub fn set_mute(&mut self, muted: bool, by_system: bool) {
        if by_system {
            if self.system_muted != muted {
                self.system_muted = muted;
                self.push_event(PhoneEvent::Interrupted { by: "call", over: !muted });
                self.send_state();
            }
        } else {
            self.muted = muted;
        }
        self.publish();
    }

    /// The audio route changed (called by the package's own Kotlin or Swift).
    pub fn set_route(&mut self, headphones: bool, bluetooth_mic: bool) {
        self.headphones = headphones;
        self.bluetooth_mic = bluetooth_mic;
        self.push_event(PhoneEvent::Route {
            headphones,
            bluetooth_mic,
            return_muted_no_headphones: !headphones,
            text: if bluetooth_mic { TEXT_BLUETOOTH.to_string() } else { String::new() },
        });
        self.send_state();
    }

    /// The battery's charge in percent (`None`: not known). The station is told when it
    /// changes.
    pub fn set_battery(&mut self, percent: Option<u8>) {
        let battery = percent.map_or(255, |p| p.min(100));
        if battery != self.battery {
            self.battery = battery;
            self.send_state();
        }
    }

    /// Asks to go on air. The message number, or 0 if there is no session to ask on.
    pub fn request_air(&mut self, after_item: bool) -> u32 {
        let Some(up) = self.up.as_mut().filter(|up| !up.pairing) else { return 0 };
        let number = up.session.send_reliable(&Message::RequestAir { after_item });
        if number != 0 {
            if up.requests.len() >= 8 {
                up.requests.remove(0);
            }
            up.requests.push(number);
        }
        number
    }

    /// Comes off air at once. The message number, or 0 if there is no session.
    ///
    /// This is the one message that must not be lost. It is sent again every 200 ms like any
    /// reliable message, and if the session is replaced before the station has acknowledged
    /// it, it is sent again on the new one. A handshake already on its way that says "I
    /// continue the session I had" is thrown away and made again without that, so the
    /// station cannot keep the talent on air on the strength of it.
    pub fn leave_air(&mut self) -> u32 {
        let Some(up) = self.up.as_mut().filter(|up| !up.pairing) else { return 0 };
        let number = up.session.send_reliable(&Message::LeaveAir { why: 0 });
        let (addr, deadline) = (up.session.addr, up.last_heard.saturating_add(SESSION_TIMEOUT));
        if self.leave.is_none() {
            self.leave = Some(Leave { why: 0, number });
        }
        if self.attempt.as_ref().is_some_and(|a| a.reconnect && a.continues != 0) {
            self.start_attempt(self.now, false, [0; 16], 0, true, deadline, Some(addr));
        }
        number
    }

    /// Sends a control-API command (JSON, at most 1024 bytes). The message number, or 0 if it
    /// is too long or there is no session.
    pub fn command(&mut self, json: &str) -> u32 {
        if json.len() > MAX_JSON {
            return 0;
        }
        let Some(up) = self.up.as_mut().filter(|up| !up.pairing) else { return 0 };
        up.session.send_reliable(&Message::Command { json: json.to_string() })
    }

    /// The station's grace as `welcome` said it, in ms, and its delay mode and the rate step in
    /// use; `None` with no session.
    #[must_use]
    pub fn session_settings(&self) -> Option<(u32, DelayMode, u8)> {
        self.up.as_ref().map(|up| (up.station_grace_ms, up.delay_mode, up.step))
    }

    // ---- inside ----------------------------------------------------------------------------

    /// Tells the audio half what to do with the microphone from its next frame on.
    fn publish(&self) {
        let mode = match &self.up {
            Some(up) if self.mic_open && !up.pairing => {
                if up.self_dropped {
                    mic_mode::WITHHELD
                } else if self.system_muted {
                    mic_mode::SYSTEM_MUTED
                } else if self.muted {
                    mic_mode::MUTED
                } else {
                    mic_mode::AUDIO
                }
            }
            _ => mic_mode::CLOSED,
        };
        self.shared.mode.store(mode, Ordering::Release);
        self.shared.stereo.store(self.mic_stereo, Ordering::Release);
        if let Some(up) = &self.up {
            self.shared.step.store(up.step, Ordering::Release);
        }
    }

    /// Encrypts and queues the microphone frames the audio half has made. Once the phone has
    /// taken itself off air, only frames that carry no audio leave it.
    fn drain_mic(&mut self, now: Micros) {
        let mut plain = [0u8; MAX_PLAINTEXT];
        while let Some((_, len)) = self.shared.mic_ring.pop(&mut plain) {
            let Some(up) = self.up.as_mut() else { continue };
            if up.pairing || !self.mic_open {
                continue;
            }
            let withheld =
                AudioFrame::parse(&plain[..len]).is_ok_and(|f| f.flags & FLAG_SILENCE != 0 && f.opus.is_empty());
            if up.self_dropped && !withheld {
                continue;
            }
            up.session.send_audio(&plain[..len], now, &mut self.tx);
        }
        wipe(&mut plain);
    }

    fn push_event(&mut self, event: PhoneEvent) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn state_message(&self) -> Message {
        Message::State {
            mic_open: self.mic_open,
            route: u8::from(self.headphones) | u8::from(self.bluetooth_mic) << 1 | u8::from(!self.headphones) << 2,
            system: u8::from(self.system_muted),
            battery: self.battery,
        }
    }

    fn send_state(&mut self) {
        let message = self.state_message();
        if let Some(up) = self.up.as_mut() {
            up.session.send_reliable(&message);
        }
    }

    /// Ends whatever is going on, with a `bye` if a session is up. No event.
    fn end_session(&mut self, now: Micros, why: u8) {
        self.attempt = None;
        self.leave = None;
        if let Some(mut up) = self.up.take() {
            up.session.send_bye(why, now, &mut self.tx);
        }
    }

    /// Builds handshake-1 and its sending schedule. `first` is an address to try before the
    /// remembered ones (where the station was last heard). `false`: the random source gave
    /// nothing usable, and no attempt was started.
    #[allow(clippy::too_many_arguments)]
    fn start_attempt(
        &mut self,
        now: Micros,
        pairing: bool,
        mut secret: [u8; 16],
        continues: u32,
        reconnect: bool,
        deadline: Micros,
        first: Option<PeerAddr>,
    ) -> bool {
        self.attempt = None;
        let Some(target) = self.target.as_ref() else { return false };
        let mut ephemeral = Secret([0u8; 32]);
        (self.random)(&mut ephemeral.0);
        let mut session = 0u32;
        for _ in 0..16 {
            let mut bytes = [0u8; 4];
            (self.random)(&mut bytes);
            session = u32::from_be_bytes(bytes);
            if session != 0 {
                break;
            }
        }
        if session == 0 || constant_time_eq(&ephemeral.0, &[0u8; 32]) {
            // A random source that gives zeros: better no connection than a guessable key.
            wipe(&mut secret);
            return false;
        }
        let mut token = [0u8; 8];
        (self.random)(&mut token);

        let hello = Hello {
            session,
            purpose: if pairing { PURPOSE_PAIRING } else { PURPOSE_SESSION },
            features: 0,
            continues,
            secret,
            name: self.name.clone(),
        };
        wipe(&mut secret);
        let mut hello_bytes = vec![0u8; Hello::MAX_LEN];
        let Ok(n) = hello.write(&mut hello_bytes) else { return false };
        hello_bytes.truncate(n);
        let mut datagram = vec![0u8; HEADER_LEN + MSG1_OVERHEAD + n];
        if (Header { packet_type: PacketType::Handshake1, session: 0, counter: 0 }).write(&mut datagram).is_err() {
            wipe(&mut hello_bytes);
            return false;
        }
        let built =
            noise::initiate(self.identity.private(), &target.key, &ephemeral.0, &hello_bytes, &mut datagram[HEADER_LEN..]);
        let Ok((_, len)) = built else {
            wipe(&mut hello_bytes);
            return false;
        };
        datagram.truncate(HEADER_LEN + len);

        let mut sends: Vec<(PeerAddr, Micros)> = Vec::new();
        for addr in first.iter().chain(target.addresses.iter()) {
            if sends.len() < MAX_ADDRESSES && !sends.iter().any(|(a, _)| a == addr) {
                sends.push((*addr, now.saturating_add(sends.len() as Micros * HANDSHAKE_STAGGER)));
            }
        }
        self.attempt = Some(Attempt {
            pairing,
            reconnect,
            ephemeral,
            session,
            continues,
            hello: hello_bytes,
            datagram,
            deadline,
            sends,
            found: Vec::new(),
            probe_token: u64::from_be_bytes(token),
            next_probe: now.saturating_add(PROBE_AFTER),
            answers_window: now,
            answers_tried: 0,
        });
        true
    }

    fn on_probe(&mut self, now: Micros, from: PeerAddr, datagram: &[u8]) {
        let (Some(attempt), Some(target)) = (self.attempt.as_mut(), self.target.as_ref()) else { return };
        let Ok(probe) = Probe::parse(datagram) else { return };
        // A reply proves nothing; it only names one more address to shake hands with.
        if probe.seen.is_none() || probe.token != attempt.probe_token || probe.key_id != key_id(&target.key) {
            return;
        }
        if attempt.sends.iter().chain(attempt.found.iter()).any(|(a, _)| *a == from) {
            return;
        }
        // Anyone can write such a reply. It may add an address to try, in a small list of its
        // own where the newest pushes out the oldest; it can never push out a remembered one.
        if attempt.found.len() >= MAX_FOUND_ADDRESSES {
            attempt.found.remove(0);
        }
        attempt.found.push((from, now));
    }

    fn on_handshake2(&mut self, now: Micros, from: PeerAddr, header: &Header, message: &[u8]) {
        let (Some(attempt), Some(target)) = (self.attempt.as_mut(), self.target.as_ref()) else { return };
        if header.session != attempt.session || header.counter != 0 || message.len() < MSG2_OVERHEAD {
            return;
        }
        // Reading an answer costs two key agreements whether it is real or forged: so many a
        // second and no more.
        if now.saturating_sub(attempt.answers_window) >= SECOND {
            attempt.answers_window = now;
            attempt.answers_tried = 0;
        }
        if attempt.answers_tried >= HANDSHAKE2_WORK_PER_SECOND {
            return;
        }
        attempt.answers_tried += 1;
        // The handshake is built again from its stored one-time key, so a message that fails
        // leaves nothing changed and the real answer can still be read after it.
        let mut scratch = [0u8; MAX_DATAGRAM];
        let Ok((initiator, _)) =
            noise::initiate(self.identity.private(), &target.key, &attempt.ephemeral.0, &attempt.hello, &mut scratch)
        else {
            return;
        };
        wipe(&mut scratch);
        let mut payload = [0u8; MAX_DATAGRAM];
        let Ok((transport, n, _)) = initiator.finish(message, &mut payload) else { return };
        let welcome = Welcome::parse(&payload[..n]);

        // From here the answer is the station's own: the attempt is over either way.
        let Some(attempt) = self.attempt.take() else { return };
        let status = welcome.as_ref().map_or(5, |w| w.status);
        let usable = matches!(&welcome, Ok(w) if w.session != 0)
            && ((status == 0 && !attempt.pairing) || (status == 1 && attempt.pairing));
        let Some(welcome) = welcome.ok().filter(|_| usable) else {
            self.refused(now, &attempt, if status <= 1 { 5 } else { status });
            return;
        };

        let old = self.up.take();
        let mut up = Up {
            session: Session::new(attempt.session, welcome.session, transport, from, now),
            pairing: attempt.pairing,
            grace: (Micros::from(welcome.grace_seconds.min(15)) * SECOND).max(SHORTEST_OWN_GRACE),
            station_grace_ms: u32::from(welcome.grace_seconds.min(15)) * 1000,
            delay_mode: DelayMode::from_u8(welcome.delay_mode),
            step: welcome.start_step.min(5),
            air: AirState::Listening,
            may: None,
            last_heard: now,
            reconnecting: false,
            stall_shown: false,
            self_dropped: false,
            requests: Vec::new(),
        };
        // The first datagram of every session carries `state`: it opens the session.
        up.session.send_reliable(&self.state_message());
        let mut lost_grant = false;
        let mut left = false;
        if let Some(old) = old {
            up.may = old.may;
            if old.self_dropped {
                // The phone took itself off air and the station may not know yet.
                up.self_dropped = true;
                up.air = AirState::OffDropped;
            } else if attempt.continues != 0 {
                // The station says what became of the grant; until then, what it last said.
                up.air = old.air;
            } else if old.air.is_on_air() {
                // A session that does not continue never keeps a grant.
                if self.leave.as_ref().is_some_and(|l| l.why == 0) {
                    left = true;
                    up.air = AirState::Off;
                } else {
                    lost_grant = true;
                    up.air = AirState::OffDropped;
                }
            }
        } else {
            self.leave = None;
        }
        // A "leave air" the station never acknowledged goes again, first thing, on this session.
        if let Some(leave) = self.leave.as_mut() {
            leave.number = up.session.send_reliable(&Message::LeaveAir { why: leave.why });
        }
        up.session.flush(now, &mut self.tx);
        self.up = Some(up);
        self.publish();

        if attempt.pairing {
            self.push_event(PhoneEvent::Pairing { state: PairingState::Waiting, text: TEXT_WAITING.to_string() });
        } else {
            self.push_event(PhoneEvent::Connection { state: ConnectionState::Direct, why: "", text: String::new() });
        }
        if lost_grant {
            self.push_event(PhoneEvent::Air {
                state: AirState::OffDropped,
                why: "dropped",
                countdown_ms: 0,
                by_station: false,
                text: TEXT_OFF_DROPPED.to_string(),
            });
        }
        if left {
            self.push_event(PhoneEvent::Air {
                state: AirState::Off,
                why: "talent",
                countdown_ms: 0,
                by_station: false,
                text: String::new(),
            });
        }
    }

    /// The station answered a handshake with a refusal.
    fn refused(&mut self, now: Micros, attempt: &Attempt, status: u8) {
        let (why, text) = refusal(status);
        let was_on_air = self.up.as_ref().is_some_and(|up| up.air.is_on_air() && !up.self_dropped);
        if attempt.reconnect {
            // The way back is closed (the phone was removed, say): the old session is over too.
            self.end_session(now, 0);
            if was_on_air {
                self.push_event(PhoneEvent::Air {
                    state: AirState::OffDropped,
                    why: "dropped",
                    countdown_ms: 0,
                    by_station: false,
                    text: TEXT_OFF_DROPPED.to_string(),
                });
            }
        }
        if attempt.pairing {
            let state = if status == 6 { PairingState::Expired } else { PairingState::Failed };
            self.push_event(PhoneEvent::Pairing { state, text: text.to_string() });
        } else {
            self.push_event(PhoneEvent::Connection { state: ConnectionState::Failed, why, text: text.to_string() });
        }
    }

    fn on_transport(&mut self, now: Micros, from: PeerAddr, header: &Header, sealed: &[u8]) {
        let Some(up) = self.up.as_mut() else { return };
        if header.session != up.session.local {
            return;
        }
        let mut plain = [0u8; MAX_PLAINTEXT];
        let Some(n) = up.session.open(header, sealed, from, now, &mut plain) else { return };
        up.last_heard = now;
        let came_back = up.reconnecting;
        let show_air = up.stall_shown && !up.self_dropped;
        let air = up.air;
        up.reconnecting = false;
        up.stall_shown = false;
        if came_back {
            if self.attempt.as_ref().is_some_and(|a| a.reconnect) {
                self.attempt = None;
            }
            self.push_event(PhoneEvent::Connection { state: ConnectionState::Direct, why: "", text: String::new() });
            if show_air {
                self.push_event(PhoneEvent::Air {
                    state: air,
                    why: "",
                    countdown_ms: 0,
                    by_station: false,
                    text: String::new(),
                });
            }
        }
        match header.packet_type {
            PacketType::Control => {
                let messages = match self.up.as_mut() {
                    Some(up) => up.session.receive_control(&plain[..n], now),
                    None => Vec::new(),
                };
                for (_, message) in messages {
                    if !self.on_message(now, message) {
                        break;
                    }
                }
            }
            PacketType::Audio => {
                // The return feed. Playing it is the next slice; a frame that makes no sense
                // is ignored either way.
                let _ = AudioFrame::parse(&plain[..n]).is_ok_and(|f| f.stream == STREAM_RETURN);
            }
            _ => {}
        }
        wipe(&mut plain);
    }

    /// Carries out one control message. `false`: the session is gone, stop.
    fn on_message(&mut self, now: Micros, message: Message) -> bool {
        let Some(up) = self.up.as_mut() else { return false };
        match message {
            Message::Air { state, why, countdown_ms, may, text } if !up.pairing => {
                // After the phone took itself off air, a late "you are on air" from before
                // the station heard of it is not shown: the microphone is withheld.
                if up.self_dropped && state.is_on_air() {
                    return true;
                }
                up.air = state;
                if matches!(state, AirState::CountingIn | AirState::OnAir) {
                    up.requests.clear();
                }
                let may_changed = up.may != Some(may);
                up.may = Some(may);
                self.push_event(PhoneEvent::Air { state, why: why_word(why), countdown_ms, by_station: true, text });
                if may_changed {
                    self.push_event(PhoneEvent::May {
                        request_air: may & 1 != 0,
                        start_break: may & 2 != 0,
                        why_not: String::new(),
                    });
                }
            }
            Message::Digest { json } if !up.pairing => {
                if json.len() <= crate::control::MAX_DIGEST {
                    self.push_event(PhoneEvent::Station { json });
                }
            }
            Message::SetStep { step } => {
                up.step = step.min(5);
                self.shared.step.store(up.step, Ordering::Release);
            }
            Message::Ping { id, clock_ms } => up.session.send_unreliable(&Message::Pong { id, clock_ms }),
            Message::Answer { message, status, json } if !up.pairing => {
                let asked = up.requests.contains(&message);
                up.requests.retain(|n| *n != message);
                let value: Option<serde_json::Value> = serde_json::from_str(&json).ok();
                let word = |name: &str| {
                    value.as_ref().and_then(|v| v.get(name)).and_then(|v| v.as_str()).map(|s| cut_text(s, 255).to_string())
                };
                if asked && status == 202 {
                    self.push_event(PhoneEvent::Request {
                        state: RequestState::Asked,
                        ms_left: REQUEST_LIFE_MS,
                        text: word("say").unwrap_or_else(|| TEXT_ASKED.to_string()),
                    });
                } else if status >= 400 {
                    self.push_event(PhoneEvent::Notice {
                        warning: true,
                        text: word("error").unwrap_or_else(|| "The station could not do that.".to_string()),
                    });
                }
            }
            Message::Paired { result } if up.pairing => match result {
                0 => {
                    up.pairing = false;
                    self.publish();
                    self.push_event(PhoneEvent::Pairing { state: PairingState::Paired, text: String::new() });
                    self.push_event(PhoneEvent::Connection { state: ConnectionState::Direct, why: "", text: String::new() });
                }
                other => {
                    self.end_session(now, 0);
                    let (state, text) = if other == 1 {
                        (PairingState::Refused, "Someone at the station said no to this phone.")
                    } else {
                        (PairingState::Expired, "Nobody at the station answered in time. Ask for a new code.")
                    };
                    self.push_event(PhoneEvent::Pairing { state, text: text.to_string() });
                    return false;
                }
            },
            Message::Notice { warning, text } => self.push_event(PhoneEvent::Notice { warning, text }),
            Message::Bye { why } => {
                let was_pairing = up.pairing;
                let was_on_air = up.air.is_on_air() && !up.self_dropped;
                self.up = None;
                self.attempt = None;
                self.leave = None;
                let (word, text) = farewell(why);
                if was_on_air {
                    self.push_event(PhoneEvent::Air {
                        state: AirState::OffDropped,
                        why: "dropped",
                        countdown_ms: 0,
                        by_station: false,
                        text: TEXT_OFF_DROPPED.to_string(),
                    });
                }
                if was_pairing {
                    self.push_event(PhoneEvent::Pairing { state: PairingState::Failed, text: text.to_string() });
                } else {
                    self.push_event(PhoneEvent::Connection {
                        state: ConnectionState::Failed,
                        why: word,
                        text: text.to_string(),
                    });
                }
                return false;
            }
            // Quality and pong feed the figures of the next slice; the rest are messages only
            // a phone sends, or ones not for a phone that is still waiting to be allowed.
            _ => {}
        }
        true
    }

    fn run_timers(&mut self, now: Micros) {
        self.drain_mic(now);
        self.run_session_timers(now);
        self.run_attempt_timers(now);
        self.publish();
    }

    /// The phone's own half of the drop rule (`remote-link.md` 9.4): it goes by what it hears
    /// from the station.
    fn run_session_timers(&mut self, now: Micros) {
        let Some(up) = self.up.as_mut() else { return };
        let silent = now.saturating_sub(up.last_heard);

        if silent >= SESSION_TIMEOUT {
            let was_on_air = up.air.is_on_air() && !up.self_dropped;
            let was_pairing = up.pairing;
            self.up = None;
            self.attempt = None;
            self.leave = None;
            if was_on_air {
                self.push_event(PhoneEvent::Air {
                    state: AirState::OffDropped,
                    why: "dropped",
                    countdown_ms: 0,
                    by_station: false,
                    text: TEXT_OFF_DROPPED.to_string(),
                });
            }
            if was_pairing {
                self.push_event(PhoneEvent::Pairing { state: PairingState::Failed, text: TEXT_LOST.to_string() });
            } else {
                self.push_event(PhoneEvent::Connection {
                    state: ConnectionState::Failed,
                    why: "no_answer",
                    text: TEXT_LOST.to_string(),
                });
            }
            return;
        }

        // A `leave_air` has been acknowledged: the station knows. If it was the phone's own
        // drop, the microphone is no longer withheld (the phone is in standby).
        if self.leave.as_ref().is_some_and(|l| l.number != 0 && up.session.outbox.is_acknowledged(l.number)) {
            self.leave = None;
            up.self_dropped = false;
        }

        if silent >= RECONNECT_AFTER && !up.reconnecting && !up.pairing {
            up.reconnecting = true;
            let on_air = up.air.is_on_air() && !up.self_dropped;
            up.stall_shown = on_air;
            // "I continue" only while nothing says the talent should be off: not after the
            // phone's own drop, and not while a `leave_air` waits to be acknowledged.
            let continues = if !up.self_dropped && self.leave.is_none() { up.session.remote } else { 0 };
            let (addr, deadline) = (up.session.addr, up.last_heard.saturating_add(SESSION_TIMEOUT));
            let left = (up.grace.saturating_sub(silent) / 1000) as u32;
            self.push_event(PhoneEvent::Connection {
                state: ConnectionState::Reconnecting,
                why: "",
                text: String::new(),
            });
            if on_air {
                self.push_event(PhoneEvent::Air {
                    state: AirState::Stalled,
                    why: "dropped",
                    countdown_ms: left,
                    by_station: false,
                    text: TEXT_STALLED.to_string(),
                });
            }
            // A way back: a new handshake, while the old session goes on being used.
            self.start_attempt(now, false, [0; 16], continues, true, deadline, Some(addr));
        }

        let Some(up) = self.up.as_mut() else { return };
        if up.air.is_on_air() && !up.self_dropped && silent >= up.grace {
            // Nothing from the station for the whole grace while on air: the phone declares
            // the drop itself. Its microphone is withheld from this moment.
            up.self_dropped = true;
            up.air = AirState::OffDropped;
            let number = up.session.send_reliable(&Message::LeaveAir { why: 2 });
            self.leave = Some(Leave { why: 2, number });
            let deadline = up.last_heard.saturating_add(SESSION_TIMEOUT);
            let addr = up.session.addr;
            if self.attempt.as_ref().is_some_and(|a| a.reconnect && a.continues != 0) {
                // The handshake in flight says "I continue": it must not any more.
                self.start_attempt(now, false, [0; 16], 0, true, deadline, Some(addr));
            }
            self.push_event(PhoneEvent::Air {
                state: AirState::OffDropped,
                why: "dropped",
                countdown_ms: 0,
                by_station: false,
                text: TEXT_OFF_DROPPED.to_string(),
            });
        }
        if let Some(up) = self.up.as_mut() {
            up.session.flush(now, &mut self.tx);
        }
    }

    fn run_attempt_timers(&mut self, now: Micros) {
        let Some(attempt) = self.attempt.as_mut() else { return };
        if now >= attempt.deadline {
            let (pairing, reconnect) = (attempt.pairing, attempt.reconnect);
            self.attempt = None;
            if pairing {
                self.push_event(PhoneEvent::Pairing { state: PairingState::Failed, text: TEXT_NO_ANSWER.to_string() });
            } else if !reconnect {
                self.push_event(PhoneEvent::Connection {
                    state: ConnectionState::Failed,
                    why: "no_answer",
                    text: TEXT_NO_ANSWER.to_string(),
                });
            }
            return;
        }
        for (addr, at) in attempt.sends.iter_mut().chain(attempt.found.iter_mut()) {
            if *at <= now {
                self.tx.push(now, *addr, attempt.datagram.clone());
                // The next one a second on; after a long sleep, a second from now.
                let next = at.saturating_add(SECOND);
                *at = if next > now { next } else { now.saturating_add(SECOND) };
            }
        }
        if now >= attempt.next_probe {
            attempt.next_probe = now.saturating_add(SECOND);
            if let Some(target) = self.target.as_ref() {
                let probe = Probe { token: attempt.probe_token, key_id: key_id(&target.key), seen: None };
                for addr in target.addresses.iter().chain(target.broadcast.iter()) {
                    let mut out = vec![0u8; PROBE_LEN];
                    if probe.write(&mut out).is_ok() {
                        self.tx.push(now, *addr, out);
                    }
                }
            }
        }
    }
}

impl std::fmt::Debug for Phone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Phone")
            .field("identity", &self.identity)
            .field("name", &self.name)
            .field("connected", &self.up.is_some())
            .finish_non_exhaustive()
    }
}
