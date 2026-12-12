//! The station's end of the link: one UDP port's worth of phones (`remote-link.md`).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::audio_tx::{AudioSender, START_STEP, Sending, peak_db, return_rate};
use crate::control::{MAX_DIGEST, MAX_JSON, Message};
use crate::keys::{Identity, PhoneId, Secret, constant_time_eq, wipe};
use crate::shared::{PHONE_SLOTS, StationShared, ms_since};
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
/// Half-open places one phone key can hold at a time.
const PLACES_PER_KEY: usize = 2;
/// Handshake-1 datagrams the station does any work for, a second, in all. Everything beyond
/// it is dropped after a length check, so a flood costs at most this many key agreements a
/// second whatever its size.
const HANDSHAKE_WORK_PER_SECOND: u32 = 20;
/// The same, for one sender IP address (whatever its port).
const HANDSHAKE_WORK_PER_IP: u32 = 4;
/// Refusals and "wait for a person" answers: this many a second in all, one a second per
/// sender IP address.
const REFUSALS_PER_SECOND: u32 = 5;
/// Accepting answers to one paired phone's key, a second.
const ANSWERS_PER_KEY: u32 = 2;
/// Probe answers a second in all.
const PROBE_ANSWERS_PER_SECOND: u32 = 10;
/// How many sender addresses, and how many phone keys, the limits remember at a time. When
/// the table is full of busy entries, a newcomer gets nothing this second.
const MAX_REMEMBERED: usize = 64;
/// The most phones connected at once, whatever the configuration says.
pub const MAX_CONNECTED: u8 = 32;
/// How long a phone may wait for a person to press Allow.
const PAIRING_WAIT: Micros = 600 * SECOND;
/// At most this many phones wait to be allowed at once.
const MAX_PAIRING: usize = 8;
/// After a refused pairing the session stays this long, so the `paired` message arrives.
const PAIRING_LINGER: Micros = 2 * SECOND;
/// Events waiting for `poll_event`. Beyond this the oldest one that can be spared is lost.
const MAX_EVENTS: usize = 1024;
/// Events that cannot be spared may pile up to this before the oldest is lost anyway.
const MAX_EVENTS_HARD: usize = 4 * MAX_EVENTS;

/// What the station is set to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationConfig {
    /// The station's name as phones show it (cut to 64 bytes).
    pub name: String,
    /// How many phones may be connected at once (at most [`MAX_CONNECTED`]; more is read as
    /// that). 0 switches phone remotes off: every handshake is answered "switched off".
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

/// What [`StationAudio::pull_block`] could give.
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

/// What happened at the station's end.
///
/// One of these holds a secret: `PairRequest` carries the invite's one-time secret so the
/// caller can tell which invite was used. `Debug` prints it as `(secret)`; do not log the
/// field itself.
///
/// Order, for one phone: a new session that replaces an older one gives `Closed { why: 4 }`
/// for the old and then `Connected` for the new; `continues: true` on that `Connected` means
/// the grant was kept, so the `Closed` before it is not "off air". When a grant is lost,
/// `AirLink { change: Dropped }` comes before the `Closed` or `Connected` that explains it.
#[derive(Clone, PartialEq, Eq)]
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
    /// A phone repeats this on a new session until it is acknowledged, so the same request
    /// can arrive twice; it is never dropped from a full event queue.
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

impl std::fmt::Debug for StationEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StationEvent::Connected { phone, name, continues } => f
                .debug_struct("Connected")
                .field("phone", phone)
                .field("name", name)
                .field("continues", continues)
                .finish(),
            // The invite's secret is never printed; the phone's key is public.
            StationEvent::PairRequest { phone, name, .. } => f
                .debug_struct("PairRequest")
                .field("phone", phone)
                .field("name", name)
                .field("secret", &"(secret)")
                .finish_non_exhaustive(),
            StationEvent::Refused { status, from } => {
                f.debug_struct("Refused").field("status", status).field("from", from).finish()
            }
            StationEvent::PhoneState { phone, mic_open, headphones, bluetooth_mic, interrupted, background, battery } => f
                .debug_struct("PhoneState")
                .field("phone", phone)
                .field("mic_open", mic_open)
                .field("headphones", headphones)
                .field("bluetooth_mic", bluetooth_mic)
                .field("interrupted", interrupted)
                .field("background", background)
                .field("battery", battery)
                .finish(),
            StationEvent::RequestAir { phone, message, after_item } => f
                .debug_struct("RequestAir")
                .field("phone", phone)
                .field("message", message)
                .field("after_item", after_item)
                .finish(),
            StationEvent::LeaveAir { phone, message, why } => {
                f.debug_struct("LeaveAir").field("phone", phone).field("message", message).field("why", why).finish()
            }
            StationEvent::Command { phone, message, json } => {
                f.debug_struct("Command").field("phone", phone).field("message", message).field("json", json).finish()
            }
            StationEvent::Closed { phone, why } => f.debug_struct("Closed").field("phone", phone).field("why", why).finish(),
            StationEvent::AirLink { phone, change } => {
                f.debug_struct("AirLink").field("phone", phone).field("change", change).finish()
            }
        }
    }
}

impl StationEvent {
    /// The phone an event is about.
    fn phone(&self) -> Option<PhoneId> {
        match self {
            StationEvent::Connected { phone, .. }
            | StationEvent::PairRequest { phone, .. }
            | StationEvent::PhoneState { phone, .. }
            | StationEvent::RequestAir { phone, .. }
            | StationEvent::LeaveAir { phone, .. }
            | StationEvent::Command { phone, .. }
            | StationEvent::Closed { phone, .. }
            | StationEvent::AirLink { phone, .. } => Some(*phone),
            StationEvent::Refused { .. } => None,
        }
    }

    /// Events that take a phone off air or say who is connected: never the ones lost when
    /// the queue is full.
    fn must_keep(&self) -> bool {
        matches!(
            self,
            StationEvent::LeaveAir { .. }
                | StationEvent::AirLink { .. }
                | StationEvent::Closed { .. }
                | StationEvent::Connected { .. }
                | StationEvent::PairRequest { .. }
        )
    }
}

struct InviteSlot {
    secret: Secret<16>,
    expires: u64,
    used_by: Option<[u8; 32]>,
    /// A person said no to the phone that used it (or nobody answered): it is spent.
    dead: bool,
}

struct HalfOpen {
    session: Session,
    key: [u8; 32],
    name: String,
    pairing: bool,
    /// The invite's secret, for the `PairRequest` event (zeros when not pairing).
    secret: Secret<16>,
    continues: u32,
    created: Micros,
    /// BLAKE2s of the handshake-1 that made it, and the answer it got: the same handshake-1
    /// again gets the same answer again and makes nothing new.
    digest: [u8; 32],
    answer: Vec<u8>,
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
    /// The phone's newest `state` message, kept while it waits to be allowed.
    held_state: Option<StationEvent>,
    /// This phone's place in the state shared with the audio half, and its epoch there.
    slot: Option<usize>,
    epoch: u32,
}

/// A limit of `per_second` in any one second, exactly: the times of the last `per_second`
/// uses are kept, and another is allowed only when the oldest of them is a second old.
struct Bucket {
    per_second: usize,
    stamps: [Option<Micros>; MAX_RATE],
    /// The oldest stamp: the one a new use overwrites.
    next: usize,
}

/// The highest rate a [`Bucket`] can hold.
const MAX_RATE: usize = 20;

impl Bucket {
    fn new(per_second: u32) -> Bucket {
        Bucket { per_second: (per_second as usize).clamp(1, MAX_RATE), stamps: [None; MAX_RATE], next: 0 }
    }
    /// Nothing was used in the last second.
    fn is_full(&self, now: Micros) -> bool {
        self.stamps.iter().flatten().all(|t| now.saturating_sub(*t) >= SECOND)
    }
    fn has(&self, now: Micros) -> bool {
        self.stamps[self.next].is_none_or(|t| now.saturating_sub(t) >= SECOND)
    }
    fn take(&mut self, now: Micros) -> bool {
        if !self.has(now) {
            return false;
        }
        self.stamps[self.next] = Some(now);
        self.next = (self.next + 1) % self.per_second;
        true
    }
}

/// One bucket per name (an IP address, a phone's key), for at most [`MAX_REMEMBERED`] names
/// at a time. A name that has been quiet long enough for its bucket to fill is forgotten.
struct Buckets<K> {
    per_second: u32,
    entries: Vec<(K, Bucket)>,
}

impl<K: PartialEq + Copy> Buckets<K> {
    fn new(per_second: u32) -> Buckets<K> {
        Buckets { per_second, entries: Vec::new() }
    }

    fn entry(&mut self, name: K, now: Micros) -> Option<&mut Bucket> {
        if let Some(i) = self.entries.iter().position(|(k, _)| *k == name) {
            return Some(&mut self.entries[i].1);
        }
        if self.entries.len() >= MAX_REMEMBERED {
            let i = self.entries.iter().position(|(_, b)| b.is_full(now))?;
            self.entries.swap_remove(i);
        }
        self.entries.push((name, Bucket::new(self.per_second)));
        self.entries.last_mut().map(|e| &mut e.1)
    }

    /// Whether `name` has a token now (`false` too when the table has no room for it).
    fn has(&mut self, name: K, now: Micros) -> bool {
        self.entry(name, now).is_some_and(|b| b.has(now))
    }

    fn take(&mut self, name: K, now: Micros) -> bool {
        self.entry(name, now).is_some_and(|b| b.take(now))
    }
}

/// The station's end, the half that decides: handshakes, pairing, control messages, the
/// drop rule, encryption. One thread owns it (the one that owns the socket). The audio of
/// the phones goes through its other half, [`StationAudio`].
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
    shared: Arc<StationShared>,
    handshake_work: Bucket,
    handshake_work_by_ip: Buckets<[u8; 16]>,
    resends: Bucket,
    resends_by_ip: Buckets<[u8; 16]>,
    refusals: Bucket,
    refusals_by_ip: Buckets<[u8; 16]>,
    answers_by_key: Buckets<[u8; 32]>,
    probe_answers: Bucket,
}

struct Feed {
    sender: AudioSender,
    epoch: u32,
}

/// The station's end, the half that carries audio: one per station, owned by the thread that
/// mixes. It never allocates, never takes a lock and never does a handshake; all it shares
/// with [`Station`] is fixed-size state behind atomics. Its encoders are made when the
/// station is made.
pub struct StationAudio {
    shared: Arc<StationShared>,
    feeds: Box<[Feed]>,
}

impl StationAudio {
    /// 480 stereo frames of this phone's microphone for the block being mixed.
    ///
    /// Decoding and de-jittering are not built yet (the next slice of track C): the block is
    /// silence and `playable` is false. `since_last_playable_ms`, `muted`, `silent_flag` and
    /// `peak_db` are already real, from the frames that arrive.
    pub fn pull_block(&mut self, phone: PhoneId, now: Micros, out: &mut [f32; 960]) -> PullInfo {
        out.fill(0.0);
        let mut info = PullInfo {
            playable: false,
            concealed: false,
            muted: false,
            silent_flag: false,
            peak_db: -126.0,
            since_last_playable_ms: u32::MAX,
        };
        if let Some((i, _)) = self.shared.find(phone) {
            let slot = &self.shared.slots[i];
            let flags = slot.last_flags.load(Ordering::Acquire);
            info.muted = flags & (FLAG_MUTED | FLAG_SYSTEM_MUTED) != 0;
            info.silent_flag = flags & FLAG_SILENCE != 0;
            info.peak_db = peak_db(slot.last_peak.load(Ordering::Acquire)).unwrap_or(-126.0);
            info.since_last_playable_ms = ms_since(now, slot.last_frame_at.load(Ordering::Acquire));
        }
        info
    }

    /// 20 ms of this phone's return feed (mono, 960 samples): encoded here, then encrypted
    /// and sent by [`Station`] the next time it is called. `true`: a frame now waits there, so
    /// the thread that owns the `Station` should call `poll_transmit` soon (within a few
    /// milliseconds; [`Station::next_timeout`] says "now" while a frame waits).
    pub fn push_return(&mut self, phone: PhoneId, now: Micros, pcm: &[f32; 960]) -> bool {
        let _ = now;
        let Some((i, epoch)) = self.shared.find(phone) else { return false };
        let slot = &self.shared.slots[i];
        if !slot.return_on.load(Ordering::Acquire) {
            return false;
        }
        let feed = &mut self.feeds[i];
        if feed.epoch != epoch {
            feed.sender.restart();
            feed.epoch = epoch;
        }
        let mut queued = false;
        feed.sender.push(pcm, 1, Sending::Audio, &mut |plain| queued |= slot.return_ring.push(epoch, plain));
        queued
    }
}

impl std::fmt::Debug for StationAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StationAudio").finish_non_exhaustive()
    }
}

impl Station {
    /// A station with no phones, as its two halves. `random` must be a cryptographic random
    /// source: session numbers and the handshakes' one-time keys come from it.
    pub fn new(
        identity: Identity,
        mut cfg: StationConfig,
        random: Box<dyn FnMut(&mut [u8]) + Send>,
    ) -> (Station, StationAudio) {
        cfg.max_connected = cfg.max_connected.min(MAX_CONNECTED);
        let shared = Arc::new(StationShared::new());
        let feeds = (0..PHONE_SLOTS)
            .map(|_| Feed { sender: AudioSender::new(STREAM_RETURN, return_rate(false), false), epoch: 0 })
            .collect();
        let station = Station {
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
            shared: Arc::clone(&shared),
            handshake_work: Bucket::new(HANDSHAKE_WORK_PER_SECOND),
            handshake_work_by_ip: Buckets::new(HANDSHAKE_WORK_PER_IP),
            resends: Bucket::new(HANDSHAKE_WORK_PER_SECOND),
            resends_by_ip: Buckets::new(HANDSHAKE_WORK_PER_IP),
            refusals: Bucket::new(REFUSALS_PER_SECOND),
            refusals_by_ip: Buckets::new(1),
            answers_by_key: Buckets::new(ANSWERS_PER_KEY),
            probe_answers: Bucket::new(PROBE_ANSWERS_PER_SECOND),
        };
        (station, StationAudio { shared, feeds })
    }

    /// The station's public key (what an invite carries).
    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        self.identity.public()
    }

    fn allowed(&self, key: &[u8; 32]) -> bool {
        self.devices.iter().any(|d| d.key == *key && !d.revoked)
    }

    /// Replaces the list of phones the station knows. A phone that is no longer in it, or is
    /// now revoked, is cut off at once: its session is told `bye` (removed) and closed, a
    /// handshake of its that was answered but not yet opened is forgotten, and a grant it held
    /// is dropped (`AirLink { Dropped }`, then `Closed`). Add a phone here before calling
    /// [`Station::paired`] for it.
    pub fn set_devices(&mut self, devices: Vec<KnownDevice>) {
        self.devices = devices;
        let now = self.now;
        let devices = &self.devices;
        self.half_open.retain(|h| h.pairing || devices.iter().any(|d| d.key == h.key && !d.revoked));
        for i in 0..self.peers.len() {
            let peer = &self.peers[i];
            if peer.pairing_until.is_some() || self.allowed(&peer.key) {
                continue;
            }
            if peer.session.is_some() {
                self.close_peer(i, 3, now, true);
            } else if let Some(change) = self.peers[i].rule.drop_now() {
                // A grant handed back after a restart, for a phone that has since been removed.
                let phone = self.peers[i].id;
                self.push_event(StationEvent::AirLink { phone, change });
            }
        }
        self.prune();
    }

    /// Replaces the list of invites that are good now: each a one-time secret and when it
    /// expires (Unix seconds). A secret already used by a phone stays tied to that phone.
    pub fn set_invites(&mut self, secrets: Vec<([u8; 16], u64)>) {
        let old = std::mem::take(&mut self.invites);
        self.invites = secrets
            .into_iter()
            .map(|(mut secret, expires)| {
                let was = old.iter().find(|s| constant_time_eq(&s.secret.0, &secret));
                let slot = InviteSlot {
                    secret: Secret(secret),
                    expires,
                    used_by: was.and_then(|s| s.used_by),
                    dead: was.is_some_and(|s| s.dead),
                };
                wipe(&mut secret);
                slot
            })
            .collect();
        // A phone that waits on an invite that is gone will get its answer when the wait ends;
        // a handshake of its that has not opened yet is forgotten now.
        let invites = &self.invites;
        self.half_open.retain(|h| !h.pairing || invites.iter().any(|s| s.used_by == Some(h.key) && !s.dead));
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
        let (key, name) = (device.key, device.name.clone());
        let i = self.new_peer(key, name);
        let peer = &mut self.peers[i];
        peer.rule.grant(now, Micros::from(since_last_on_air_ms) * 1000);
        peer.restored = true;
        true
    }

    /// Takes in one datagram. `wall_unix_s` is the wall clock, used only to tell whether an
    /// invite has expired.
    ///
    /// What a stranger can make the station do is bounded before any costly step: a
    /// handshake-1 beyond the limits (20 a second in all, 4 a second from one IP address) is
    /// dropped after a length check. Packets of sessions that are up (types 3 and 4) never
    /// pass through those limits and never wait for a handshake: each call handles exactly
    /// the one datagram it is given, so a caller with several waiting should hand over those
    /// for which [`crate::wire::is_session_packet`] is true first.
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

    /// Lets time pass: retries, keep-alives, the drop rule, sessions that have gone quiet, and
    /// the return-feed frames the audio half has made.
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
            consider(h.created.saturating_add(HALF_OPEN_LIFE));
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
                consider(session.last_rx.saturating_add(SESSION_TIMEOUT));
            }
            if peer.slot.is_some_and(|i| !self.shared.slots[i].return_ring.is_empty()) {
                consider(0);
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

    /// Tells the phone its air state (a reliable `air` message) and tells the drop rule:
    /// `OnAir` and `InBreak` are a grant, `Stalled` changes nothing, every other state ends
    /// the grant. `text` is cut to 255 bytes.
    ///
    /// Like [`Station::paired`] and [`Station::close`], this counts time from the last call
    /// that was given the time: call [`Station::handle_timeout`] first if that was a while ago.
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
    /// `Connected` follows), 1 refused, 2 the invite ran out. "Allowed" for a phone that is
    /// not in the list given to [`Station::set_devices`] is carried out as "refused": add the
    /// phone there first.
    pub fn paired(&mut self, phone: PhoneId, result: u8) {
        let now = self.now;
        let Some(i) = self.peer_index(phone) else { return };
        let key = self.peers[i].key;
        let result = if result == 0 && !self.allowed(&key) { 1 } else { result };
        let peer = &mut self.peers[i];
        if peer.pairing_until.is_none() || peer.pairing_answered {
            return;
        }
        let Some(session) = peer.session.as_mut() else { return };
        session.send_reliable(&Message::Paired { result });
        // Either way the invite has done its work: it admits nobody again.
        for slot in self.invites.iter_mut().filter(|s| s.used_by == Some(key)) {
            slot.dead = true;
        }
        if result == 0 {
            peer.pairing_until = None;
            let event = StationEvent::Connected { phone: peer.id, name: peer.name.clone(), continues: false };
            let state = peer.held_state.take();
            if let Some(slot) = peer.slot {
                self.shared.slots[slot].return_on.store(true, Ordering::Release);
            }
            self.push_event(event);
            if let Some(state) = state {
                self.push_event(state);
            }
        } else {
            peer.pairing_answered = true;
            peer.pairing_until = Some(now.saturating_add(PAIRING_LINGER));
        }
    }

    /// Ends this phone's session, saying why (a `bye` reason), and forgets any handshake of
    /// its that was answered but not yet opened. No event follows: the caller asked.
    pub fn close(&mut self, phone: PhoneId, why: u8) {
        let now = self.now;
        self.half_open.retain(|h| PhoneId::of(&h.key) != phone);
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

    /// The one way an event is queued. A phone's newer `state` replaces its older one if
    /// nothing else about that phone came between; a repeated `leave_air` is told once. When
    /// the queue is full the oldest event that can be spared goes; `LeaveAir`, `AirLink`,
    /// `Closed`, `Connected` and `PairRequest` are never the ones lost to make room for others.
    fn push_event(&mut self, event: StationEvent) {
        if let Some(phone) = event.phone() {
            if let Some(last) = self.events.iter_mut().rev().find(|e| e.phone() == Some(phone)) {
                match (&*last, &event) {
                    (StationEvent::PhoneState { .. }, StationEvent::PhoneState { .. }) => {
                        *last = event;
                        return;
                    }
                    (StationEvent::LeaveAir { why: a, .. }, StationEvent::LeaveAir { why: b, .. }) if a == b => return,
                    _ => {}
                }
            }
        }
        if self.events.len() >= MAX_EVENTS {
            if let Some(i) = self.events.iter().position(|e| !e.must_keep()) {
                self.events.remove(i);
            } else if !event.must_keep() {
                return;
            } else if self.events.len() >= MAX_EVENTS_HARD {
                self.events.pop_front();
            }
        }
        self.events.push_back(event);
    }

    fn peer_index(&self, phone: PhoneId) -> Option<usize> {
        self.peers.iter().position(|p| p.id == phone)
    }

    fn new_peer(&mut self, key: [u8; 32], name: String) -> usize {
        let id = PhoneId::of(&key);
        let slot = self.shared.claim(id);
        let epoch = slot.map_or(0, |i| self.shared.slots[i].epoch.load(Ordering::Acquire));
        self.peers.push(Peer {
            key,
            id,
            name,
            session: None,
            last_session: 0,
            restored: false,
            pairing_until: None,
            pairing_answered: false,
            rule: DropRule::new(self.cfg.grace_ms),
            held_state: None,
            slot,
            epoch,
        });
        self.peers.len() - 1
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

    fn on_probe(&mut self, now: Micros, from: PeerAddr, datagram: &[u8]) {
        let Ok(probe) = Probe::parse(datagram) else { return };
        if probe.seen.is_some() || probe.key_id != self.identity.key_id() {
            return;
        }
        if !self.probe_answers.take(now) {
            return;
        }
        let reply = Probe { token: probe.token, key_id: probe.key_id, seen: Some(from) };
        let mut out = vec![0u8; crate::wire::PROBE_LEN];
        if reply.write(&mut out).is_ok() {
            self.tx.push(now, from, out);
        }
    }

    fn on_handshake(&mut self, now: Micros, wall: u64, from: PeerAddr, header: &Header, message: &[u8]) {
        if header.session != 0 || header.counter != 0 || message.len() < MSG1_OVERHEAD {
            return;
        }
        self.half_open.retain(|h| now.saturating_sub(h.created) < HALF_OPEN_LIFE);

        // The same handshake-1 again (the phone sends it to several addresses and every
        // second; a recording played back is the same bytes too): the same answer again, and
        // nothing new is made. This costs one hash and no key agreement, so it is not
        // counted as work, and a recording played back fast cannot use up the budget below.
        // The answers sent again have a budget of their own, of the same size.
        let digest = if self.half_open.is_empty() { None } else { Some(noise::blake2s(message)) };
        if let Some(half) = self.half_open.iter().find(|h| Some(h.digest) == digest) {
            if half.answer.len() <= HEADER_LEN + message.len()
                && self.resends_by_ip.take(from.ip, now)
                && self.resends.take(now)
            {
                self.tx.push(now, from, half.answer.clone());
            }
            return;
        }
        // The budget for work on packets from nobody in particular, spent before any of it is
        // done: first this sender's own, so one loud address uses up only itself.
        if !self.handshake_work_by_ip.take(from.ip, now) || !self.handshake_work.take(now) {
            return;
        }
        let digest = digest.unwrap_or_else(|| noise::blake2s(message));

        let mut ephemeral = [0u8; 32];
        (self.random)(&mut ephemeral);
        if constant_time_eq(&ephemeral, &[0u8; 32]) {
            // The random source is broken: better no answer than a key anyone can guess.
            return;
        }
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

        let status = match &hello {
            Ok(h) => self.decide(wall, &key, h),
            Err(_) => STATUS_WRONG_VERSION,
        };
        let accepted = status == STATUS_ACCEPTED || status == STATUS_PAIRING_WAITS;

        // May this be answered at all? A paired phone's key has its own small budget, so no
        // one else's traffic (and no recording of another phone) can use it up. Everything
        // else shares the contract's 5 a second, 1 a second per address.
        if status == STATUS_ACCEPTED {
            if !self.answers_by_key.has(key, now) {
                return;
            }
        } else if !self.refusals.has(now) || !self.refusals_by_ip.has(from.ip, now) {
            return;
        }
        if accepted {
            // A phone key holds at most two places, and a new handshake takes the older of
            // them: one for a recording of that phone someone may be playing back, one for
            // the phone itself. So recordings of one phone never fill the table, and one
            // recording never pushes out the phone's own handshake before it has proved
            // itself.
            let mine = self.half_open.iter().filter(|h| h.key == key).count();
            let room = if mine >= PLACES_PER_KEY { self.half_open.len() - 1 } else { self.half_open.len() };
            if room >= MAX_HALF_OPEN {
                // No room to remember another handshake: stay silent, the phone tries again.
                return;
            }
        }
        let local = if accepted {
            let Some(n) = self.new_session_number() else { return };
            n
        } else {
            0
        };
        // The answer is never longer than what it answers (section 4): the name gives way.
        let room_for_name = message.len().saturating_sub(MSG2_OVERHEAD + (Welcome::MAX_LEN - MAX_NAME));
        if room_for_name == 0 {
            return;
        }
        let name = cut_text(&self.cfg.name, MAX_NAME.min(room_for_name));
        let welcome = Welcome {
            session: local,
            status,
            start_step: START_STEP,
            features: 0,
            delay_mode: self.cfg.delay_mode as u8,
            grace_seconds: self.cfg.grace_ms.min(crate::link::MAX_GRACE_MS).div_ceil(1000) as u8,
            name: if name.is_empty() { "?".to_string() } else { name.to_string() },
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
        if datagram.len() > HEADER_LEN + message.len() {
            return;
        }
        if status == STATUS_ACCEPTED {
            self.answers_by_key.take(key, now);
        } else {
            self.refusals.take(now);
            self.refusals_by_ip.take(from.ip, now);
        }
        self.tx.push(now, from, datagram.clone());

        let Ok(hello) = hello else {
            self.push_event(StationEvent::Refused { status, from });
            return;
        };
        if !accepted {
            self.push_event(StationEvent::Refused { status, from });
            return;
        }
        let pairing = status == STATUS_PAIRING_WAITS;
        if pairing {
            // Only now, with the answer on its way, is the invite tied to this phone.
            for slot in self.invites.iter_mut().filter(|s| constant_time_eq(&s.secret.0, &hello.secret)) {
                slot.used_by = Some(key);
            }
        }
        if self.half_open.iter().filter(|h| h.key == key).count() >= PLACES_PER_KEY {
            // The table is in order of arrival: the first of this key's is its oldest.
            if let Some(oldest) = self.half_open.iter().position(|h| h.key == key) {
                self.half_open.remove(oldest);
            }
        }
        self.half_open.push(HalfOpen {
            session: Session::new(local, phone_session, transport, from, now),
            key,
            name: hello.name.clone(),
            pairing,
            secret: Secret(if pairing { hello.secret } else { [0u8; 16] }),
            continues: hello.continues,
            created: now,
            digest,
            answer: datagram,
        });
    }

    /// The status for a readable `hello`.
    fn decide(&self, wall: u64, key: &[u8; 32], hello: &Hello) -> u8 {
        if self.cfg.max_connected == 0 {
            return STATUS_SWITCHED_OFF;
        }
        match hello.purpose {
            PURPOSE_SESSION => match self.devices.iter().find(|d| d.key == *key) {
                None => STATUS_NOT_PAIRED,
                Some(d) if d.revoked => STATUS_REMOVED,
                Some(_) => {
                    if self.others_connected(key) >= usize::from(self.cfg.max_connected) {
                        STATUS_TOO_MANY
                    } else {
                        STATUS_ACCEPTED
                    }
                }
            },
            PURPOSE_PAIRING => {
                // Every slot is compared, in constant time, whether or not one matched.
                let mut found = None;
                let nonzero = !constant_time_eq(&hello.secret, &[0u8; 16]);
                for (i, slot) in self.invites.iter().enumerate() {
                    if constant_time_eq(&slot.secret.0, &hello.secret) && found.is_none() {
                        found = Some(i);
                    }
                }
                let Some(i) = found.filter(|_| nonzero) else { return STATUS_BAD_INVITE };
                let slot = &self.invites[i];
                if slot.dead || slot.expires <= wall || slot.used_by.is_some_and(|k| k != *key) {
                    return STATUS_BAD_INVITE;
                }
                let waiting = self.peers.iter().filter(|p| p.pairing_until.is_some() && p.key != *key).count()
                    + self.half_open.iter().filter(|h| h.pairing && h.key != *key).count();
                if waiting >= MAX_PAIRING {
                    return STATUS_TOO_MANY;
                }
                STATUS_PAIRING_WAITS
            }
            _ => STATUS_WRONG_VERSION,
        }
    }

    fn others_connected(&self, key: &[u8; 32]) -> usize {
        self.peers.iter().filter(|p| p.session.is_some() && p.pairing_until.is_none() && p.key != *key).count()
    }

    /// A session number that is not 0 and not in use. `None` if the random source keeps
    /// giving ones that are (it is broken): the handshake then gets no answer.
    fn new_session_number(&mut self) -> Option<u32> {
        for _ in 0..16 {
            let mut bytes = [0u8; 4];
            (self.random)(&mut bytes);
            let n = u32::from_be_bytes(bytes);
            let taken = self.half_open.iter().any(|h| h.session.local == n)
                || self.peers.iter().any(|p| p.last_session == n || p.session.as_ref().is_some_and(|s| s.local == n));
            if n != 0 && !taken {
                return Some(n);
            }
        }
        None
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
    ///
    /// Everything that let the handshake be answered is checked again here, because it may
    /// have changed since: the phone must still be a known, unrevoked device (or its invite
    /// still good), and there must still be room.
    fn promote(&mut self, mut half: HalfOpen, now: Micros) -> Option<usize> {
        let still_welcome = if half.pairing {
            self.invites.iter().any(|s| s.used_by == Some(half.key) && !s.dead)
        } else {
            self.allowed(&half.key)
        };
        if !still_welcome {
            half.session.send_bye(3, now, &mut self.tx);
            return None;
        }
        if !half.pairing && self.others_connected(&half.key) >= usize::from(self.cfg.max_connected) {
            // Two phones raced for the last place: this one lost. It hears "idle too long"
            // and, trying again, the plain "too many phones".
            half.session.send_bye(5, now, &mut self.tx);
            return None;
        }
        let i = match self.peers.iter().position(|p| p.key == half.key) {
            Some(i) => i,
            None => self.new_peer(half.key, half.name.clone()),
        };
        let id = self.peers[i].id;
        let was_waiting = self.peers[i].session.is_some() && self.peers[i].pairing_until.is_some();
        if let Some(mut old) = self.peers[i].session.take() {
            old.send_bye(4, now, &mut self.tx);
            if !was_waiting {
                self.push_event(StationEvent::Closed { phone: id, why: 4 });
            }
        }
        let mut changes = Vec::new();
        let peer = &mut self.peers[i];
        while let Some(change) = peer.rule.advance(now) {
            changes.push(change);
        }
        let honoured = !half.pairing
            && half.continues != 0
            && peer.rule.may_continue(now)
            && (peer.restored || half.continues == peer.last_session);
        if !honoured {
            changes.extend(peer.rule.drop_now());
        }
        peer.restored = false;
        peer.last_session = half.session.local;
        peer.session = Some(half.session);
        peer.name.clone_from(&half.name);
        peer.held_state = None;
        if let Some(slot) = peer.slot {
            self.shared.renew(slot);
            peer.epoch = self.shared.slots[slot].epoch.load(Ordering::Acquire);
            self.shared.slots[slot].return_on.store(!half.pairing, Ordering::Release);
        }
        let event = if half.pairing {
            // A phone that was already waiting keeps the wait it had; the person is asked once.
            let asked_already = was_waiting && !peer.pairing_answered;
            peer.pairing_until = match peer.pairing_until {
                Some(t) if asked_already => Some(t),
                _ => Some(half.created.saturating_add(PAIRING_WAIT)),
            };
            peer.pairing_answered = false;
            (!asked_already).then(|| StationEvent::PairRequest {
                phone: id,
                key: half.key,
                name: half.name.clone(),
                secret: half.secret.0,
            })
        } else {
            peer.pairing_until = None;
            peer.pairing_answered = false;
            Some(StationEvent::Connected { phone: id, name: half.name.clone(), continues: honoured })
        };
        for change in changes {
            self.push_event(StationEvent::AirLink { phone: id, change });
        }
        if let Some(event) = event {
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
        let id = peer.id;
        let mut changes = Vec::new();
        while let Some(change) = peer.rule.advance(now) {
            changes.push(change);
        }
        // Until the jitter buffer is built, a frame that arrives is a frame that can be played.
        changes.extend(peer.rule.playable(now));
        if let Some(slot) = peer.slot {
            let slot = &self.shared.slots[slot];
            slot.last_flags.store(frame.flags, Ordering::Release);
            slot.last_peak.store(frame.peak, Ordering::Release);
            slot.last_frame_at.store(now, Ordering::Release);
        }
        for change in changes {
            self.push_event(StationEvent::AirLink { phone: id, change });
        }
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
                    if let Some(slot) = self.peers[i].slot {
                        self.shared.slots[slot].return_on.store(false, Ordering::Release);
                    }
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
        if let Some(slot) = self.peers[i].slot {
            self.shared.slots[slot].return_on.store(false, Ordering::Release);
        }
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

    /// Encrypts and queues the return-feed frames the audio half has made for peer `i`.
    /// Frames made for an earlier session, or for a phone with no session, are thrown away.
    fn drain_return(&mut self, i: usize, now: Micros) {
        let peer = &mut self.peers[i];
        let Some(slot) = peer.slot else { return };
        let ring = &self.shared.slots[slot].return_ring;
        let mut plain = [0u8; MAX_PLAINTEXT];
        while let Some((tag, len)) = ring.pop(&mut plain) {
            if tag != peer.epoch || peer.pairing_until.is_some() {
                continue;
            }
            if let Some(session) = peer.session.as_mut() {
                session.send_audio(&plain[..len], now, &mut self.tx);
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
            self.drain_return(i, now);
            let Some(last_rx) = self.peers[i].session.as_ref().map(|s| s.last_rx) else { continue };
            if now.saturating_sub(last_rx) >= SESSION_TIMEOUT {
                self.close_peer(i, 5, now, true);
                continue;
            }
            if self.peers[i].pairing_until.is_some_and(|t| now >= t) {
                // Nobody pressed Allow in time (or the refusal has had time to arrive).
                if !self.peers[i].pairing_answered {
                    let key = self.peers[i].key;
                    for slot in self.invites.iter_mut().filter(|s| s.used_by == Some(key)) {
                        slot.dead = true;
                    }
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

    /// Forgets phones with no session and no grant, and gives their audio slots back.
    fn prune(&mut self) {
        let shared = &self.shared;
        self.peers.retain(|p| {
            let keep = p.session.is_some() || p.rule.granted();
            if !keep {
                if let Some(slot) = p.slot {
                    shared.release(slot);
                }
            }
            keep
        });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn station() -> Station {
        let cfg = StationConfig {
            name: "Test".into(),
            max_connected: 200,
            grace_ms: 5000,
            delay_mode: DelayMode::Balanced,
            allow_stereo: false,
        };
        let (station, _) = Station::new(Identity::from_private([1; 32]), cfg, Box::new(|out| out.fill(7)));
        assert_eq!(station.cfg.max_connected, MAX_CONNECTED, "held to what the audio half has room for");
        station
    }

    #[test]
    fn a_limit_gives_its_rate_in_any_second_and_no_more() {
        let mut bucket = Bucket::new(5);
        let taken = (0..20).filter(|_| bucket.take(1000)).count();
        assert_eq!(taken, 5);
        assert!(!bucket.take(1000 + SECOND - 1), "not a second yet");
        assert!(bucket.take(1000 + SECOND));
        // Asked every millisecond for three seconds: never more than 5 in any one second,
        // wherever that second starts (a fixed window would allow 10 across its edge).
        let mut bucket = Bucket::new(5);
        let times: Vec<u64> = (0..3000u64).filter(|ms| bucket.take(ms * 1000)).collect();
        assert_eq!(times.len(), 15);
        for (i, t) in times.iter().enumerate() {
            let within = times[i..].iter().filter(|u| **u < t + 1000).count();
            assert!(within <= 5, "{within} in the second from {t} ms");
        }
        // A clock at the end of time does not overflow.
        assert!(bucket.take(u64::MAX));
        assert!(Bucket::new(1000).per_second == MAX_RATE && Bucket::new(0).per_second == 1);
    }

    #[test]
    fn the_table_of_buckets_is_bounded_and_forgets_the_quiet() {
        let mut buckets: Buckets<u32> = Buckets::new(1);
        for name in 0..MAX_REMEMBERED as u32 {
            assert!(buckets.take(name, 0));
            assert!(!buckets.take(name, 0), "one a second each");
        }
        assert!(!buckets.take(9999, 0), "no room, and every entry is busy");
        assert!(!buckets.has(9999, SECOND / 2));
        assert!(buckets.take(9999, SECOND), "a quiet entry made room");
        assert_eq!(buckets.entries.len(), MAX_REMEMBERED);
    }

    /// Without the rule in `push_event`, the oldest event is lost whatever it is.
    #[test]
    fn a_full_event_queue_never_loses_the_events_that_take_a_phone_off_air() {
        let mut s = station();
        let (a, b) = (PhoneId([1; 8]), PhoneId([2; 8]));
        s.push_event(StationEvent::LeaveAir { phone: a, message: 1, why: 0 });
        s.push_event(StationEvent::AirLink { phone: a, change: LinkChange::Dropped });
        s.push_event(StationEvent::Closed { phone: a, why: 0 });
        for n in 0..3 * MAX_EVENTS as u32 {
            s.push_event(StationEvent::Command { phone: b, message: n, json: "{}".into() });
            s.push_event(StationEvent::Refused { status: 7, from: PeerAddr { ip: [0; 16], port: 1, v6: false } });
        }
        assert_eq!(s.events.len(), MAX_EVENTS);
        assert_eq!(s.poll_event(), Some(StationEvent::LeaveAir { phone: a, message: 1, why: 0 }));
        assert_eq!(s.poll_event(), Some(StationEvent::AirLink { phone: a, change: LinkChange::Dropped }));
        assert_eq!(s.poll_event(), Some(StationEvent::Closed { phone: a, why: 0 }));
        // A late one still gets in when the queue is full of things that can be spared.
        s.push_event(StationEvent::LeaveAir { phone: b, message: 9, why: 2 });
        s.push_event(StationEvent::Command { phone: b, message: 0, json: "{}".into() });
        assert!(s.events.iter().any(|e| matches!(e, StationEvent::LeaveAir { message: 9, .. })));
        assert!(s.events.len() <= MAX_EVENTS);
        // And a queue of nothing but such events still has a bound.
        let mut s = station();
        for n in 0..2 * MAX_EVENTS_HARD as u32 {
            s.push_event(StationEvent::Closed { phone: PhoneId(u64::from(n).to_be_bytes()), why: 5 });
        }
        assert_eq!(s.events.len(), MAX_EVENTS_HARD);
    }

    #[test]
    fn a_phones_state_is_told_once_and_a_repeated_leave_once() {
        let mut s = station();
        let (a, b) = (PhoneId([1; 8]), PhoneId([2; 8]));
        let state = |phone, battery| StationEvent::PhoneState {
            phone,
            mic_open: true,
            headphones: true,
            bluetooth_mic: false,
            interrupted: false,
            background: false,
            battery: Some(battery),
        };
        for battery in 0..200u8 {
            s.push_event(state(a, battery.min(100)));
            s.push_event(state(b, 50));
        }
        assert_eq!(s.events.len(), 2, "165 `state` messages fit in one datagram: they are one event");
        assert_eq!(s.poll_event(), Some(state(a, 100)), "the newest");
        // Something else about the phone in between keeps the order of things.
        s.push_event(StationEvent::Closed { phone: b, why: 4 });
        s.push_event(state(b, 60));
        assert_eq!(s.events.len(), 3);
        // The same leave on the old session and again on the new one.
        s.push_event(StationEvent::LeaveAir { phone: a, message: 4, why: 0 });
        s.push_event(StationEvent::LeaveAir { phone: a, message: 1, why: 0 });
        s.push_event(StationEvent::LeaveAir { phone: a, message: 2, why: 2 });
        let leaves = s.events.iter().filter(|e| matches!(e, StationEvent::LeaveAir { .. })).count();
        assert_eq!(leaves, 2, "why 0 once, why 2 once");
    }

    #[test]
    fn the_invite_secret_is_not_in_debug_output() {
        let event = StationEvent::PairRequest { phone: PhoneId([1; 8]), key: [2; 32], name: "Sam".into(), secret: [0xab; 16] };
        let text = format!("{event:?}");
        assert!(text.contains("Sam") && text.contains("(secret)"), "{text}");
        assert!(!text.contains("171") && !text.to_lowercase().contains("abab"), "{text}");
    }

    /// A random source that only ever gives zeros (or only ever the same number) must not
    /// hang the station: the handshake simply gets no answer.
    #[test]
    fn a_broken_random_source_does_not_hang() {
        let cfg = StationConfig {
            name: "Test".into(),
            max_connected: 4,
            grace_ms: 5000,
            delay_mode: DelayMode::Balanced,
            allow_stereo: false,
        };
        let (mut s, _) = Station::new(Identity::from_private([1; 32]), cfg, Box::new(|out| out.fill(0)));
        assert_eq!(s.new_session_number(), None);
        // A whole handshake-1 for this station, answered by nothing.
        let phone = Identity::from_private([9; 32]);
        s.set_devices(vec![KnownDevice { key: phone.public(), name: "P".into(), revoked: false }]);
        let hello = Hello { session: 5, purpose: PURPOSE_SESSION, features: 0, continues: 0, secret: [0; 16], name: "P".into() };
        let mut hello_bytes = [0u8; Hello::MAX_LEN];
        let n = hello.write(&mut hello_bytes).unwrap();
        let mut datagram = [0u8; MAX_DATAGRAM];
        Header { packet_type: PacketType::Handshake1, session: 0, counter: 0 }.write(&mut datagram).unwrap();
        let (_, len) =
            noise::initiate(phone.private(), &s.public_key(), &[4; 32], &hello_bytes[..n], &mut datagram[HEADER_LEN..]).unwrap();
        let from = PeerAddr { ip: [1; 16], port: 9, v6: false };
        s.handle_datagram(1000, 0, from, &datagram[..HEADER_LEN + len]);
        assert!(s.poll_transmit(1000, &mut datagram).is_none());
        assert!(s.half_open.is_empty());
    }

    /// A handshake-1 whose payload is too short to be a `hello` is 114 bytes; the answer
    /// ("wrong version") must not be longer, however long the station's name is.
    #[test]
    fn an_answer_is_never_longer_than_what_it_answers() {
        let cfg = StationConfig {
            name: "A station with a very long name, sixty-four bytes of it, no less".into(),
            max_connected: 4,
            grace_ms: 5000,
            delay_mode: DelayMode::Balanced,
            allow_stereo: false,
        };
        assert_eq!(cfg.name.len(), 64);
        let mut n = 0u8;
        let random = Box::new(move |out: &mut [u8]| {
            n += 1;
            out.fill(n);
        });
        let (mut s, _) = Station::new(Identity::from_private([1; 32]), cfg, random);
        let phone = Identity::from_private([9; 32]);
        let from = PeerAddr { ip: [1; 16], port: 9, v6: false };
        for payload_len in [4usize, 5, 20, 28] {
            let mut datagram = [0u8; MAX_DATAGRAM];
            Header { packet_type: PacketType::Handshake1, session: 0, counter: 0 }.write(&mut datagram).unwrap();
            let payload = [0, 0, 0, 5, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            let (_, len) = noise::initiate(
                phone.private(),
                &s.public_key(),
                &[payload_len as u8; 32],
                &payload[..payload_len],
                &mut datagram[HEADER_LEN..],
            )
            .unwrap();
            let request = HEADER_LEN + len;
            let now = payload_len as u64 * 2 * SECOND;
            s.handle_datagram(now, 0, from, &datagram[..request]);
            let mut out = [0u8; MAX_DATAGRAM];
            let (to, answer) = s.poll_transmit(now, &mut out).expect("a readable handshake is answered");
            assert_eq!(to, from);
            assert!(answer <= request, "a {request}-byte handshake got a {answer}-byte answer");
            assert_eq!(s.poll_event(), Some(StationEvent::Refused { status: STATUS_WRONG_VERSION, from }));
        }
    }
}
