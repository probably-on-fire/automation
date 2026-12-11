//! The station's end of the link: one UDP port's worth of phones (`remote-link.md`).

use std::collections::VecDeque;

use crate::audio_tx::{AudioSender, START_STEP, Sending, peak_db, return_rate};
use crate::control::{MAX_DIGEST, MAX_JSON, Message};
use crate::keys::{Identity, PhoneId, constant_time_eq, wipe};
use crate::link::{DropRule, LinkChange};
use crate::noise::{self, MSG1_OVERHEAD, MSG2_OVERHEAD};
use crate::session::{SESSION_TIMEOUT, Session, TxQueue};
use crate::wire::{
    AudioFrame, FLAG_MUTED, FLAG_SILENCE, FLAG_SYSTEM_MUTED, HEADER_LEN, Header, Hello, MAX_NAME, MAX_PLAINTEXT,
    PURPOSE_PAIRING, PURPOSE_SESSION, PacketType, Probe, STREAM_MIC, STREAM_RETURN, Welcome, cut_text,
};
use crate::{AirState, DelayMode, MAX_DATAGRAM, Micros, PeerAddr};

/// `welcome` status: accepted.
pub const STATUS_ACCEPTED: u8 = 0;
/// `welcome` status: pairing, waiting for a person at the station to press Allow.
pub const STATUS_PAIRING_WAITS: u8 = 1;
/// `welcome` status: this phone was removed at the station.
pub const STATUS_REMOVED: u8 = 2;
/// `welcome` status: too many phones are connected.
pub const STATUS_TOO_MANY: u8 = 3;
/// `welcome` status: phone remotes are switched off at this station.
pub const STATUS_SWITCHED_OFF: u8 = 4;
/// `welcome` status: this version of the app is too old or too new.
pub const STATUS_WRONG_VERSION: u8 = 5;
/// `welcome` status: the invite has expired, was used already, or is not this station's.
pub const STATUS_BAD_INVITE: u8 = 6;
/// `welcome` status: this phone is not paired with this station.
pub const STATUS_NOT_PAIRED: u8 = 7;

const SECOND: Micros = 1_000_000;
/// At most this many half-open sessions, each for at most [`HALF_OPEN_LIFE`].
const MAX_HALF_OPEN: usize = 8;
const HALF_OPEN_LIFE: Micros = 5 * SECOND;
/// Handshake answers: this many a second in all, one a second per sender address.
const HANDSHAKE_ANSWERS_PER_SECOND: u32 = 5;
/// Probe answers a second in all.
const PROBE_ANSWERS_PER_SECOND: u32 = 10;
/// How many sender addresses the one-a-second rule remembers at a time.
const MAX_REMEMBERED_ADDRESSES: usize = 64;
/// How long a phone may wait for a person to press Allow.
const PAIRING_WAIT: Micros = 600 * SECOND;
/// At most this many phones wait to be allowed at once.
const MAX_PAIRING: usize = 8;
/// After a refused pairing the session stays this long, so the `paired` message arrives.
const PAIRING_LINGER: Micros = 2 * SECOND;
const MAX_EVENTS: usize = 1024;

/// What the station is set to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationConfig {
    /// The station's name as phones show it (cut to 64 bytes).
    pub name: String,
    /// How many phones may be connected at once. 0 switches phone remotes off: every
    /// handshake is answered "switched off".
    pub max_connected: u8,
    /// The grace of the drop rule, in ms: 0 to 15 000. 0 = never back on air by itself.
    pub grace_ms: u32,
    /// The delay mode phones are told.
    pub delay_mode: DelayMode,
    /// Whether a phone may send stereo (rate step 5).
    pub allow_stereo: bool,
}

/// A phone the station knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownDevice {
    /// The phone's public key.
    pub key: [u8; 32],
    /// The phone's name.
    pub name: String,
    /// Removed at the station: kept so the phone can be told "removed" instead of "not paired".
    pub revoked: bool,
}

/// What [`Station::pull_block`] could give.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PullInfo {
    /// The block holds this phone's real audio (not silence, not concealment).
    pub playable: bool,
    /// The block was made up by concealment.
    pub concealed: bool,
    /// The talent (or the phone's system) has muted the microphone.
    pub muted: bool,
    /// The phone flagged its newest frame as nothing but silence.
    pub silent_flag: bool,
    /// The newest frame's peak before any mute, in dBFS (−126 when quiet or not known).
    pub peak_db: f32,
    /// Milliseconds since the last playable frame arrived (`u32::MAX` if none ever did).
    pub since_last_playable_ms: u32,
}

/// What the station knows about one phone's connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkStats {
    /// Loss over the last 3 s, in tenths of a percent.
    pub loss_permille: u16,
    /// Round trip in ms.
    pub round_trip_ms: u16,
    /// Jitter-buffer depth in ms.
    pub depth_ms: u16,
    /// Concealed ms in the last second.
    pub concealed_ms_1s: u16,
    /// The rate step in use.
    pub step: u8,
    /// Bars 0 to 4.
    pub bars: u8,
    /// Where the phone is now.
    pub addr: PeerAddr,
}

/// What happened at the station's end. None of these carries a secret; `PairRequest` carries
/// the invite's one-time secret only so the caller can tell which invite was used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StationEvent {
    /// A paired phone's session is up. `continues`: it carries on from the session before it
    /// and the grant was kept (`remote-link.md` 9.4).
    Connected { phone: PhoneId, name: String, continues: bool },
    /// A phone with a good invite waits for a person to press Allow.
    PairRequest { phone: PhoneId, key: [u8; 32], name: String, secret: [u8; 16] },
    /// A readable handshake was refused with this status (2 to 7).
    Refused { status: u8, from: PeerAddr },
    /// The phone's `state` message.
    PhoneState {
        phone: PhoneId,
        mic_open: bool,
        headphones: bool,
        bluetooth_mic: bool,
        interrupted: bool,
        background: bool,
        battery: Option<u8>,
    },
    /// The talent asked to go on air. `message` is the number to answer.
    RequestAir { phone: PhoneId, message: u32, after_item: bool },
    /// The phone is coming off air: carry it out at once. `message` is the number to answer.
    LeaveAir { phone: PhoneId, message: u32, why: u8 },
    /// A control-API command as JSON. `message` is the number to answer.
    Command { phone: PhoneId, message: u32, json: String },
    /// The session ended: `why` is a `bye` reason (the phone's own, 3 removed, 4 a newer
    /// session took over, 5 nothing heard for 15 s).
    Closed { phone: PhoneId, why: u8 },
    /// The drop rule decided something for a phone that is on air (added by track C: the rule
    /// runs inside the core so both ends share one implementation; the caller tells the phone
    /// with [`Station::set_air`]).
    AirLink { phone: PhoneId, change: LinkChange },
}

struct InviteSlot {
    secret: [u8; 16],
    expires: u64,
    used_by: Option<[u8; 32]>,
}

struct HalfOpen {
    session: Session,
    key: [u8; 32],
    name: String,
    pairing: bool,
    continues: u32,
    created: Micros,
}

struct Peer {
    key: [u8; 32],
    id: PhoneId,
    name: String,
    session: Option<Session>,
    /// The station's number of the session this phone last had (0: none remembered).
    last_session: u32,
    /// The grant was handed back after a restart: any `continues` that is not 0 is honoured.
    restored: bool,
    /// Set while the phone waits to be allowed: when the wait ends.
    pairing_until: Option<Micros>,
    /// The pairing was answered (refused or expired); the session only lingers.
    pairing_answered: bool,
    rule: DropRule,
    last_frame_at: Option<Micros>,
    last_flags: u8,
    last_peak: u8,
    /// The phone's newest `state` message, kept while it waits to be allowed.
    held_state: Option<StationEvent>,
    return_feed: AudioSender,
}

/// A count of answers in the current second.
struct PerSecond {
    limit: u32,
    window: Micros,
    used: u32,
}

impl PerSecond {
    fn new(limit: u32) -> PerSecond {
        PerSecond { limit, window: 0, used: 0 }
    }
    fn roll(&mut self, now: Micros) {
        if now.saturating_sub(self.window) >= SECOND {
            self.window = now;
            self.used = 0;
        }
    }
    fn allows(&mut self, now: Micros) -> bool {
        self.roll(now);
        self.used < self.limit
    }
    fn spend(&mut self, now: Micros) {
        self.roll(now);
        self.used += 1;
    }
}

/// The station's end: many phones, one socket.
pub struct Station {
    identity: Identity,
    cfg: StationConfig,
    random: Box<dyn FnMut(&mut [u8]) + Send>,
    devices: Vec<KnownDevice>,
    invites: Vec<InviteSlot>,
    half_open: Vec<HalfOpen>,
    peers: Vec<Peer>,
    events: VecDeque<StationEvent>,
    tx: TxQueue,
    now: Micros,
    handshake_answers: PerSecond,
    probe_answers: PerSecond,
    answered: Vec<(PeerAddr, Micros)>,
}

impl Station {
    /// A station with no phones. `random` must be a cryptographic random source: session
    /// numbers and the handshakes' one-time keys come from it.
    pub fn new(identity: Identity, cfg: StationConfig, random: Box<dyn FnMut(&mut [u8]) + Send>) -> Station {
        Station {
            identity,
            cfg,
            random,
            devices: Vec::new(),
            invites: Vec::new(),
            half_open: Vec::new(),
            peers: Vec::new(),
            events: VecDeque::new(),
            tx: TxQueue::new(),
            now: 0,
            handshake_answers: PerSecond::new(HANDSHAKE_ANSWERS_PER_SECOND),
            probe_answers: PerSecond::new(PROBE_ANSWERS_PER_SECOND),
            answered: Vec::new(),
        }
    }

    /// The station's public key (what an invite carries).
    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        self.identity.public()
    }

    /// Replaces the list of phones the station knows. A connected phone that is no longer in
    /// it, or is now revoked, is told `bye` (removed) and dropped. Add a phone here before
    /// calling [`Station::paired`] for it.
    pub fn set_devices(&mut self, devices: Vec<KnownDevice>) {
        self.devices = devices;
        let now = self.now;
        for i in 0..self.peers.len() {
            let peer = &self.peers[i];
            if peer.session.is_none() || peer.pairing_until.is_some() {
                continue;
            }
            let allowed = self.devices.iter().any(|d| d.key == peer.key && !d.revoked);
            if !allowed {
                self.close_peer(i, 3, now, true);
            }
        }
        self.prune();
    }

    /// Replaces the list of invites that are good now: each a one-time secret and when it
    /// expires (Unix seconds). A secret already used by a phone stays tied to that phone.
    pub fn set_invites(&mut self, secrets: Vec<([u8; 16], u64)>) {
        let mut old = std::mem::take(&mut self.invites);
        self.invites = secrets
            .into_iter()
            .map(|(secret, expires)| {
                let used_by = old.iter().find(|s| constant_time_eq(&s.secret, &secret)).and_then(|s| s.used_by);
                InviteSlot { secret, expires, used_by }
            })
            .collect();
        for slot in &mut old {
            wipe(&mut slot.secret);
        }
    }

    /// After `aired-live` itself restarted: this phone was on air `since_last_on_air_ms` ago
    /// (from the last line of the events file written while it was). Until the grace runs out
    /// a continuing handshake from it keeps the grant. `false` if the phone is not a known,
    /// unrevoked device or the grace is 0.
    pub fn restore_grant(&mut self, phone: PhoneId, now: Micros, since_last_on_air_ms: u32) -> bool {
        self.now = self.now.max(now);
        if self.cfg.grace_ms == 0 || self.peer_index(phone).is_some() {
            return false;
        }
        let Some(device) = self.devices.iter().find(|d| !d.revoked && PhoneId::of(&d.key) == phone) else {
            return false;
        };
        let mut peer = Peer::new(device.key, device.name.clone(), self.cfg.grace_ms);
        peer.rule.grant(now, Micros::from(since_last_on_air_ms) * 1000);
        peer.restored = true;
        self.peers.push(peer);
        true
    }

    /// Takes in one datagram. `wall_unix_s` is the wall clock, used only to tell whether an
    /// invite has expired.
    pub fn handle_datagram(&mut self, now: Micros, wall_unix_s: u64, from: PeerAddr, data: &[u8]) {
        self.now = self.now.max(now);
        let now = self.now;
        if let Ok((header, body)) = Header::parse(data) {
            match header.packet_type {
                PacketType::Probe => self.on_probe(now, from, data),
                PacketType::Handshake1 => self.on_handshake(now, wall_unix_s, from, &header, body),
                PacketType::Audio | PacketType::Control => self.on_transport(now, from, &header, body),
                PacketType::Handshake2 => {}
            }
        }
        self.run_timers(now);
    }

    /// Lets time pass: retries, keep-alives, the drop rule, sessions that have gone quiet.
    pub fn handle_timeout(&mut self, now: Micros) {
        self.now = self.now.max(now);
        self.run_timers(self.now);
    }

    /// When [`Station::handle_timeout`] next has something to do. A time that is not in the
    /// future means "now".
    #[must_use]
    pub fn next_timeout(&self) -> Option<Micros> {
        let mut at: Option<Micros> = self.tx.next_time();
        let mut consider = |t: Micros| at = Some(at.map_or(t, |a| a.min(t)));
        for h in &self.half_open {
            consider(h.created + HALF_OPEN_LIFE);
        }
        for peer in &self.peers {
            if let Some(t) = peer.rule.next_deadline() {
                consider(t);
            }
            if let Some(t) = peer.pairing_until {
                consider(t);
            }
            if let Some(session) = &peer.session {
                consider(session.next_deadline());
                consider(session.last_rx + SESSION_TIMEOUT);
            }
        }
        at
    }

    /// The next datagram to send, if one is due.
    pub fn poll_transmit(&mut self, now: Micros, out: &mut [u8; MAX_DATAGRAM]) -> Option<(PeerAddr, usize)> {
        self.handle_timeout(now);
        self.tx.pop(self.now, out)
    }

    /// The next thing that happened.
    pub fn poll_event(&mut self) -> Option<StationEvent> {
        self.events.pop_front()
    }

    /// 480 stereo frames of this phone's microphone for the block being mixed.
    ///
    /// Decoding and de-jittering are not built yet (the next slice of track C): the block is
    /// silence and `playable` is false. `since_last_playable_ms`, `muted`, `silent_flag` and
    /// `peak_db` are already real, from the frames that arrive.
    pub fn pull_block(&mut self, phone: PhoneId, now: Micros, out: &mut [f32; 960]) -> PullInfo {
        self.now = self.now.max(now);
        out.fill(0.0);
        let mut info = PullInfo {
            playable: false,
            concealed: false,
            muted: false,
            silent_flag: false,
            peak_db: -126.0,
            since_last_playable_ms: u32::MAX,
        };
        if let Some(peer) = self.peer_index(phone).map(|i| &self.peers[i]) {
            info.muted = peer.last_flags & (FLAG_MUTED | FLAG_SYSTEM_MUTED) != 0;
            info.silent_flag = peer.last_flags & FLAG_SILENCE != 0;
            info.peak_db = peak_db(peer.last_peak).unwrap_or(-126.0);
            if let Some(at) = peer.last_frame_at {
                info.since_last_playable_ms = (self.now.saturating_sub(at) / 1000).min(u64::from(u32::MAX)) as u32;
            }
        }
        info
    }

    /// 20 ms of this phone's return feed (mono, 960 samples): encoded and sent.
    pub fn push_return(&mut self, phone: PhoneId, now: Micros, pcm: &[f32; 960]) {
        self.now = self.now.max(now);
        let now = self.now;
        let Some(i) = self.peer_index(phone) else { return };
        let peer = &mut self.peers[i];
        if peer.pairing_until.is_some() {
            return;
        }
        let Some(session) = peer.session.as_mut() else { return };
        let tx = &mut self.tx;
        peer.return_feed.push(pcm, 1, Sending::Audio, &mut |plain| session.send_audio(plain, now, tx));
    }

    /// Tells the phone its air state (a reliable `air` message) and tells the drop rule:
    /// `OnAir` and `InBreak` are a grant, `Stalled` changes nothing, every other state ends
    /// the grant. `text` is cut to 255 bytes.
    pub fn set_air(&mut self, phone: PhoneId, state: AirState, why: u8, countdown_ms: u32, may: u8, text: &str) {
        let now = self.now;
        let Some(i) = self.peer_index(phone) else { return };
        let peer = &mut self.peers[i];
        match state {
            AirState::OnAir | AirState::InBreak => {
                if peer.session.is_some() && peer.pairing_until.is_none() {
                    peer.rule.grant(now, 0);
                }
            }
            AirState::Stalled => {}
            _ => peer.rule.end(),
        }
        self.send_to(phone, &Message::Air { state, why, countdown_ms, may, text: text.to_string() });
    }

    /// Sends the status digest (JSON, at most 900 bytes; a longer one is not sent).
    pub fn send_digest(&mut self, phone: PhoneId, json: &str) {
        if json.len() <= MAX_DIGEST {
            self.send_to(phone, &Message::Digest { json: json.to_string() });
        }
    }

    /// Answers the phone's message `message` (a `request_air`, `leave_air` or `command`).
    pub fn answer(&mut self, phone: PhoneId, message: u32, status: u16, json: &str) {
        let json = if json.len() <= MAX_JSON { json } else { r#"{"error":"The answer was too long to send to the phone."}"# };
        self.send_to(phone, &Message::Answer { message, status, json: json.to_string() });
    }

    /// Shows the phone a line of plain words.
    pub fn notice(&mut self, phone: PhoneId, warning: bool, text: &str) {
        self.send_to(phone, &Message::Notice { warning, text: text.to_string() });
    }

    /// Ends a pairing wait: 0 allowed (the session becomes an ordinary one and
    /// `Connected` follows), 1 refused, 2 the invite ran out.
    pub fn paired(&mut self, phone: PhoneId, result: u8) {
        let now = self.now;
        let Some(i) = self.peer_index(phone) else { return };
        let peer = &mut self.peers[i];
        if peer.pairing_until.is_none() || peer.pairing_answered {
            return;
        }
        let Some(session) = peer.session.as_mut() else { return };
        session.send_reliable(&Message::Paired { result });
        if result == 0 {
            peer.pairing_until = None;
            let event = StationEvent::Connected { phone: peer.id, name: peer.name.clone(), continues: false };
            let state = peer.held_state.take();
            self.push_event(event);
            if let Some(state) = state {
                self.push_event(state);
            }
        } else {
            peer.pairing_answered = true;
            peer.pairing_until = Some(now + PAIRING_LINGER);
        }
    }

    /// Ends this phone's session, saying why (a `bye` reason). No event follows: the caller
    /// asked.
    pub fn close(&mut self, phone: PhoneId, why: u8) {
        let now = self.now;
        if let Some(i) = self.peer_index(phone) {
            self.peers[i].rule.end();
            self.close_peer(i, why, now, false);
            self.prune();
        }
    }

    /// What is known about this phone's connection. Only `addr` and `step` are real so far;
    /// the measured figures come with the receiving half of the audio.
    #[must_use]
    pub fn stats(&self, phone: PhoneId) -> Option<LinkStats> {
        let peer = &self.peers[self.peer_index(phone)?];
        let session = peer.session.as_ref()?;
        Some(LinkStats {
            loss_permille: 0,
            round_trip_ms: 0,
            depth_ms: 0,
            concealed_ms_1s: 0,
            step: START_STEP,
            bars: 0,
            addr: session.addr,
        })
    }

    // ---- inside ----------------------------------------------------------------------------

    fn push_event(&mut self, event: StationEvent) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn peer_index(&self, phone: PhoneId) -> Option<usize> {
        self.peers.iter().position(|p| p.id == phone)
    }

    fn send_to(&mut self, phone: PhoneId, message: &Message) {
        let Some(i) = self.peer_index(phone) else { return };
        let peer = &mut self.peers[i];
        if peer.pairing_until.is_some() {
            return;
        }
        if let Some(session) = peer.session.as_mut() {
            if message.is_reliable() {
                session.send_reliable(message);
            } else {
                session.send_unreliable(message);
            }
        }
    }

    fn name_for_wire(&self) -> &str {
        let name = cut_text(&self.cfg.name, MAX_NAME);
        if name.is_empty() { "Aired" } else { name }
    }

    fn on_probe(&mut self, now: Micros, from: PeerAddr, datagram: &[u8]) {
        let Ok(probe) = Probe::parse(datagram) else { return };
        if probe.seen.is_some() || probe.key_id != self.identity.key_id() {
            return;
        }
        if !self.probe_answers.allows(now) {
            return;
        }
        let reply = Probe { token: probe.token, key_id: probe.key_id, seen: Some(from) };
        let mut out = vec![0u8; crate::wire::PROBE_LEN];
        if reply.write(&mut out).is_ok() {
            self.probe_answers.spend(now);
            self.tx.push(now, from, out);
        }
    }

    fn on_handshake(&mut self, now: Micros, wall: u64, from: PeerAddr, header: &Header, message: &[u8]) {
        if header.session != 0 || header.counter != 0 || message.len() < MSG1_OVERHEAD {
            return;
        }
        // Nothing is answered beyond the limits, so nothing is worked out beyond them either.
        self.answered.retain(|(_, at)| now.saturating_sub(*at) < SECOND);
        if !self.handshake_answers.allows(now)
            || self.answered.iter().any(|(addr, _)| *addr == from)
            || self.answered.len() >= MAX_REMEMBERED_ADDRESSES
        {
            return;
        }
        self.half_open.retain(|h| now.saturating_sub(h.created) < HALF_OPEN_LIFE);

        let mut ephemeral = [0u8; 32];
        (self.random)(&mut ephemeral);
        let mut payload = [0u8; MAX_DATAGRAM];
        let read = noise::respond(self.identity.private(), &ephemeral, message, &mut payload);
        wipe(&mut ephemeral);
        // Unreadable: not for this station, or damaged. No answer, no trace.
        let Ok((responder, n)) = read else { return };
        let key = responder.phone_key;

        let hello = Hello::parse(&payload[..n]);
        // Where the answer is addressed: the phone's session number, if the hello got that far.
        let phone_session = match &hello {
            Ok(h) => h.session,
            Err(_) if n >= 4 => u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]),
            Err(_) => 0,
        };
        wipe(&mut payload);
        if phone_session == 0 {
            return;
        }

        let (status, first_use) = match &hello {
            Ok(h) => self.decide(wall, &key, h),
            Err(_) => (STATUS_WRONG_VERSION, false),
        };
        let accepted = status == STATUS_ACCEPTED || status == STATUS_PAIRING_WAITS;
        if accepted && self.half_open.len() >= MAX_HALF_OPEN {
            // No room to remember another handshake: stay silent, the phone tries again.
            return;
        }
        let local = if accepted { self.new_session_number() } else { 0 };
        let welcome = Welcome {
            session: local,
            status,
            start_step: START_STEP,
            features: 0,
            delay_mode: self.cfg.delay_mode as u8,
            grace_seconds: self.cfg.grace_ms.min(crate::link::MAX_GRACE_MS).div_ceil(1000) as u8,
            name: self.name_for_wire().to_string(),
        };
        let mut welcome_bytes = [0u8; Welcome::MAX_LEN];
        let Ok(welcome_len) = welcome.write(&mut welcome_bytes) else { return };
        let mut datagram = vec![0u8; HEADER_LEN + MSG2_OVERHEAD + welcome_len];
        if (Header { packet_type: PacketType::Handshake2, session: phone_session, counter: 0 }).write(&mut datagram).is_err() {
            return;
        }
        let Ok((transport, len, _)) = responder.finish(&welcome_bytes[..welcome_len], &mut datagram[HEADER_LEN..]) else {
            return;
        };
        datagram.truncate(HEADER_LEN + len);
        self.handshake_answers.spend(now);
        self.answered.push((from, now));
        self.tx.push(now, from, datagram);

        let Ok(hello) = hello else {
            self.push_event(StationEvent::Refused { status, from });
            return;
        };
        if !accepted {
            self.push_event(StationEvent::Refused { status, from });
            return;
        }
        let pairing = status == STATUS_PAIRING_WAITS;
        if pairing && first_use {
            self.push_event(StationEvent::PairRequest {
                phone: PhoneId::of(&key),
                key,
                name: hello.name.clone(),
                secret: hello.secret,
            });
        }
        self.half_open.push(HalfOpen {
            session: Session::new(local, phone_session, transport, from, now),
            key,
            name: hello.name,
            pairing,
            continues: hello.continues,
            created: now,
        });
    }

    /// The status for a readable `hello`, and whether an invite was used for the first time.
    fn decide(&mut self, wall: u64, key: &[u8; 32], hello: &Hello) -> (u8, bool) {
        if self.cfg.max_connected == 0 {
            return (STATUS_SWITCHED_OFF, false);
        }
        match hello.purpose {
            PURPOSE_SESSION => match self.devices.iter().find(|d| d.key == *key) {
                None => (STATUS_NOT_PAIRED, false),
                Some(d) if d.revoked => (STATUS_REMOVED, false),
                Some(_) => {
                    let others = self
                        .peers
                        .iter()
                        .filter(|p| p.session.is_some() && p.pairing_until.is_none() && p.key != *key)
                        .count();
                    if others >= usize::from(self.cfg.max_connected) {
                        (STATUS_TOO_MANY, false)
                    } else {
                        (STATUS_ACCEPTED, false)
                    }
                }
            },
            PURPOSE_PAIRING => {
                // Every slot is compared, in constant time, whether or not one matched.
                let mut found = None;
                let nonzero = !constant_time_eq(&hello.secret, &[0u8; 16]);
                for (i, slot) in self.invites.iter().enumerate() {
                    if constant_time_eq(&slot.secret, &hello.secret) && found.is_none() {
                        found = Some(i);
                    }
                }
                let Some(i) = found.filter(|_| nonzero) else { return (STATUS_BAD_INVITE, false) };
                let slot = &mut self.invites[i];
                if slot.expires <= wall || slot.used_by.is_some_and(|k| k != *key) {
                    return (STATUS_BAD_INVITE, false);
                }
                let waiting = self.peers.iter().filter(|p| p.pairing_until.is_some() && p.key != *key).count()
                    + self.half_open.iter().filter(|h| h.pairing && h.key != *key).count();
                if waiting >= MAX_PAIRING {
                    return (STATUS_TOO_MANY, false);
                }
                let first_use = slot.used_by.is_none();
                slot.used_by = Some(*key);
                (STATUS_PAIRING_WAITS, first_use)
            }
            _ => (STATUS_WRONG_VERSION, false),
        }
    }

    fn new_session_number(&mut self) -> u32 {
        loop {
            let mut bytes = [0u8; 4];
            (self.random)(&mut bytes);
            let n = u32::from_be_bytes(bytes);
            let taken = self.half_open.iter().any(|h| h.session.local == n)
                || self.peers.iter().any(|p| p.last_session == n || p.session.as_ref().is_some_and(|s| s.local == n));
            if n != 0 && !taken {
                return n;
            }
        }
    }

    fn on_transport(&mut self, now: Micros, from: PeerAddr, header: &Header, sealed: &[u8]) {
        if header.session == 0 {
            return;
        }
        let mut plain = [0u8; MAX_PLAINTEXT];
        let index = if let Some(i) =
            self.peers.iter().position(|p| p.session.as_ref().is_some_and(|s| s.local == header.session))
        {
            let Some(session) = self.peers[i].session.as_mut() else { return };
            let Some(n) = session.open(header, sealed, from, now, &mut plain) else { return };
            Some((i, n))
        } else if let Some(h) = self.half_open.iter().position(|h| h.session.local == header.session) {
            if now.saturating_sub(self.half_open[h].created) >= HALF_OPEN_LIFE {
                return;
            }
            // The first valid transport packet opens the session.
            let Some(n) = self.half_open[h].session.open(header, sealed, from, now, &mut plain) else { return };
            let half = self.half_open.remove(h);
            self.promote(half, now).map(|i| (i, n))
        } else {
            None
        };
        if let Some((i, n)) = index {
            match header.packet_type {
                PacketType::Audio => self.on_audio(i, now, &plain[..n]),
                PacketType::Control => self.on_control(i, now, &plain[..n]),
                _ => {}
            }
        }
        wipe(&mut plain);
    }

    /// A half-open session received its first valid packet: it replaces the phone's older
    /// session, and keeps the grant only as a valid continuation.
    fn promote(&mut self, mut half: HalfOpen, now: Micros) -> Option<usize> {
        let existing = self.peers.iter().position(|p| p.key == half.key);
        if !half.pairing {
            let others = self
                .peers
                .iter()
                .filter(|p| p.session.is_some() && p.pairing_until.is_none() && p.key != half.key)
                .count();
            if others >= usize::from(self.cfg.max_connected) {
                // Two phones raced for the last place: this one lost. It hears "idle too long"
                // and, trying again, the plain "too many phones".
                half.session.send_bye(5, now, &mut self.tx);
                return None;
            }
        }
        let i = match existing {
            Some(i) => i,
            None => {
                self.peers.push(Peer::new(half.key, half.name.clone(), self.cfg.grace_ms));
                self.peers.len() - 1
            }
        };
        let id = self.peers[i].id;
        if let Some(mut old) = self.peers[i].session.take() {
            old.send_bye(4, now, &mut self.tx);
            if self.peers[i].pairing_until.is_none() {
                self.push_event(StationEvent::Closed { phone: id, why: 4 });
            }
        }
        let peer = &mut self.peers[i];
        while let Some(change) = peer.rule.advance(now) {
            self.events.push_back(StationEvent::AirLink { phone: id, change });
        }
        let honoured = !half.pairing
            && half.continues != 0
            && peer.rule.may_continue(now)
            && (peer.restored || half.continues == peer.last_session);
        if !honoured {
            if let Some(change) = peer.rule.drop_now() {
                self.events.push_back(StationEvent::AirLink { phone: id, change });
            }
        }
        peer.restored = false;
        peer.last_session = half.session.local;
        peer.session = Some(half.session);
        peer.name = half.name;
        peer.last_frame_at = None;
        peer.last_flags = 0;
        peer.last_peak = 255;
        peer.pairing_answered = false;
        peer.held_state = None;
        if half.pairing {
            peer.pairing_until = Some(half.created + PAIRING_WAIT);
        } else {
            peer.pairing_until = None;
            let event = StationEvent::Connected { phone: id, name: peer.name.clone(), continues: honoured };
            self.push_event(event);
        }
        Some(i)
    }

    fn on_audio(&mut self, i: usize, now: Micros, plain: &[u8]) {
        let peer = &mut self.peers[i];
        // While a phone waits to be allowed, its audio is dropped.
        if peer.pairing_until.is_some() {
            return;
        }
        let Ok(frame) = AudioFrame::parse(plain) else { return };
        if frame.stream != STREAM_MIC {
            return;
        }
        debug_assert_ne!(frame.stream, STREAM_RETURN);
        let id = peer.id;
        while let Some(change) = peer.rule.advance(now) {
            self.events.push_back(StationEvent::AirLink { phone: id, change });
        }
        // Until the jitter buffer is built, a frame that arrives is a frame that can be played.
        if let Some(change) = peer.rule.playable(now) {
            self.events.push_back(StationEvent::AirLink { phone: id, change });
        }
        peer.last_frame_at = Some(now);
        peer.last_flags = frame.flags;
        peer.last_peak = frame.peak;
    }

    fn on_control(&mut self, i: usize, now: Micros, plain: &[u8]) {
        let Some(session) = self.peers[i].session.as_mut() else { return };
        let messages = session.receive_control(plain, now);
        let phone = self.peers[i].id;
        let pairing = self.peers[i].pairing_until.is_some();
        for (number, message) in messages {
            match message {
                Message::State { mic_open, route, system, battery } => {
                    let event = StationEvent::PhoneState {
                        phone,
                        mic_open,
                        headphones: route & 1 != 0,
                        bluetooth_mic: route & 2 != 0,
                        interrupted: system & 1 != 0,
                        background: system & 2 != 0,
                        battery: (battery <= 100).then_some(battery),
                    };
                    if pairing {
                        // Nobody has allowed this phone yet: its state is told when they do.
                        self.peers[i].held_state = Some(event);
                    } else {
                        self.push_event(event);
                    }
                }
                Message::Ping { id, clock_ms } => {
                    if let Some(session) = self.peers[i].session.as_mut() {
                        session.send_unreliable(&Message::Pong { id, clock_ms });
                    }
                }
                Message::RequestAir { after_item } if !pairing => {
                    self.push_event(StationEvent::RequestAir { phone, message: number, after_item });
                }
                Message::LeaveAir { why } if !pairing => {
                    // The app going away, or the phone having heard nothing: a drop, at once.
                    if why == 1 || why == 2 {
                        if let Some(change) = self.peers[i].rule.drop_now() {
                            self.push_event(StationEvent::AirLink { phone, change });
                        }
                    }
                    self.push_event(StationEvent::LeaveAir { phone, message: number, why });
                }
                Message::Command { json } if !pairing => {
                    if json.len() > MAX_JSON {
                        if let Some(session) = self.peers[i].session.as_mut() {
                            session.send_reliable(&Message::Answer {
                                message: number,
                                status: 413,
                                json: r#"{"error":"That request was too long for the station to read."}"#.to_string(),
                            });
                        }
                    } else {
                        self.push_event(StationEvent::Command { phone, message: number, json });
                    }
                }
                Message::Bye { why } => {
                    if let Some(change) = self.peers[i].rule.drop_now() {
                        self.push_event(StationEvent::AirLink { phone, change });
                    }
                    self.peers[i].session = None;
                    self.peers[i].pairing_until = None;
                    self.push_event(StationEvent::Closed { phone, why });
                    return;
                }
                // Quality and pong feed the figures of the next slice; the rest are messages
                // only a station sends.
                _ => {}
            }
        }
    }

    /// Ends peer `i`'s session with a `bye`. With `announce`, the drop and the `Closed` event
    /// are reported.
    fn close_peer(&mut self, i: usize, why: u8, now: Micros, announce: bool) {
        let id = self.peers[i].id;
        self.peers[i].pairing_until = None;
        if let Some(mut session) = self.peers[i].session.take() {
            session.flush(now, &mut self.tx);
            session.send_bye(why, now, &mut self.tx);
            if announce {
                if let Some(change) = self.peers[i].rule.drop_now() {
                    self.push_event(StationEvent::AirLink { phone: id, change });
                }
                self.push_event(StationEvent::Closed { phone: id, why });
            }
        }
    }

    fn run_timers(&mut self, now: Micros) {
        self.half_open.retain(|h| now.saturating_sub(h.created) < HALF_OPEN_LIFE);
        for i in 0..self.peers.len() {
            let id = self.peers[i].id;
            while let Some(change) = self.peers[i].rule.advance(now) {
                self.push_event(StationEvent::AirLink { phone: id, change });
            }
            let Some(last_rx) = self.peers[i].session.as_ref().map(|s| s.last_rx) else { continue };
            if now.saturating_sub(last_rx) >= SESSION_TIMEOUT {
                self.close_peer(i, 5, now, true);
                continue;
            }
            if self.peers[i].pairing_until.is_some_and(|t| now >= t) {
                // Nobody pressed Allow in time (or the refusal has had time to arrive).
                if !self.peers[i].pairing_answered {
                    if let Some(session) = self.peers[i].session.as_mut() {
                        session.send_reliable(&Message::Paired { result: 2 });
                    }
                }
                self.close_peer(i, 5, now, true);
                continue;
            }
            if let Some(session) = self.peers[i].session.as_mut() {
                session.flush(now, &mut self.tx);
            }
        }
        self.prune();
    }

    /// Forgets phones with no session and no grant.
    fn prune(&mut self) {
        self.peers.retain(|p| p.session.is_some() || p.rule.granted());
    }
}

impl Peer {
    fn new(key: [u8; 32], name: String, grace_ms: u32) -> Peer {
        Peer {
            key,
            id: PhoneId::of(&key),
            name,
            session: None,
            last_session: 0,
            restored: false,
            pairing_until: None,
            pairing_answered: false,
            rule: DropRule::new(grace_ms),
            last_frame_at: None,
            last_flags: 0,
            last_peak: 255,
            held_state: None,
            return_feed: AudioSender::new(STREAM_RETURN, return_rate(false)),
        }
    }
}

impl std::fmt::Debug for Station {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Station")
            .field("identity", &self.identity)
            .field("cfg", &self.cfg)
            .field("phones", &self.peers.len())
            .finish_non_exhaustive()
    }
}
