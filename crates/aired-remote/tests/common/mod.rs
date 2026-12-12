//! A simulated clock and a simulated network for the tests: lossy, reordering, duplicating,
//! with blackouts and filters, all from a fixed seed. No sockets, no real time.

#![allow(dead_code)]

use aired_remote::wire::{Header, PacketType};
use aired_remote::{
    DelayMode, Identity, KnownDevice, MAX_DATAGRAM, Micros, PairedStation, PeerAddr, Phone, PhoneAudio, PhoneEvent,
    PhoneId, Station, StationAudio, StationConfig, StationEvent,
};

pub const MS: Micros = 1000;
pub const SECOND: Micros = 1_000_000;
pub const WALL: u64 = 1_797_000_000;

/// SplitMix64: small, fixed, good enough to shuffle packets.
#[derive(Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
    pub fn chance(&mut self, per_thousand: u64) -> bool {
        self.below(1000) < per_thousand
    }
    pub fn fill(&mut self, out: &mut [u8]) {
        for b in out {
            *b = self.next() as u8;
        }
    }
    /// A random source for a `Station` or a `Phone`.
    pub fn source(seed: u64) -> Box<dyn FnMut(&mut [u8]) + Send> {
        let mut rng = Rng(seed);
        Box::new(move |out| rng.fill(out))
    }
}

/// A random source that also counts how many 32-byte keys were asked of it: one for every
/// handshake the station did the costly work for.
pub fn counting_source(seed: u64) -> (Box<dyn FnMut(&mut [u8]) + Send>, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&count);
    let mut rng = Rng(seed);
    let source = Box::new(move |out: &mut [u8]| {
        if out.len() == 32 {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        rng.fill(out);
    });
    (source, count)
}

pub fn key(first: u8) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = first.wrapping_add(i as u8);
    }
    out
}

pub fn addr(last: u8, port: u16) -> PeerAddr {
    let mut ip = [0u8; 16];
    ip[..4].copy_from_slice(&[10, 0, 0, last]);
    PeerAddr { ip, port, v6: false }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    digits.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()).collect()
}

/// 20 ms of a 440 Hz tone at −12 dBFS, mono.
pub fn tone() -> [f32; 960] {
    let mut out = [0f32; 960];
    for (i, s) in out.iter_mut().enumerate() {
        *s = 0.25 * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin();
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    ToStation,
    ToPhone,
}

pub struct Packet {
    pub at: Micros,
    pub seq: u64,
    pub from: PeerAddr,
    pub to: PeerAddr,
    pub data: Vec<u8>,
}

/// What the network does to datagrams.
pub struct Net {
    pub rng: Rng,
    /// Lost, in thousandths.
    pub loss: u64,
    /// Duplicated, in thousandths.
    pub duplicate: u64,
    /// Every datagram takes this long …
    pub delay: Micros,
    /// … plus up to this much more, each on its own (so they overtake each other).
    pub jitter: Micros,
    /// Nothing gets through in this direction.
    pub blackout_to_station: bool,
    pub blackout_to_phone: bool,
    /// Returns true for a datagram that must be dropped.
    pub filter: Option<Box<dyn FnMut(Dir, &[u8]) -> bool>>,
    pub queue: Vec<Packet>,
    seq: u64,
    pub sent: Vec<(Micros, Dir, PeerAddr, PeerAddr, Vec<u8>)>,
    pub keep_sent: bool,
}

impl Net {
    pub fn perfect(seed: u64) -> Net {
        Net {
            rng: Rng(seed),
            loss: 0,
            duplicate: 0,
            delay: 0,
            jitter: 0,
            blackout_to_station: false,
            blackout_to_phone: false,
            filter: None,
            queue: Vec::new(),
            seq: 0,
            sent: Vec::new(),
            keep_sent: false,
        }
    }

    pub fn send(&mut self, now: Micros, dir: Dir, from: PeerAddr, to: PeerAddr, data: &[u8]) {
        if self.keep_sent {
            self.sent.push((now, dir, from, to, data.to_vec()));
        }
        let blocked = match dir {
            Dir::ToStation => self.blackout_to_station,
            Dir::ToPhone => self.blackout_to_phone,
        };
        if blocked || self.filter.as_mut().is_some_and(|f| f(dir, data)) || self.rng.chance(self.loss) {
            return;
        }
        let copies = if self.rng.chance(self.duplicate) { 2 } else { 1 };
        for _ in 0..copies {
            let at = now + self.delay + self.rng.below(self.jitter + 1);
            self.seq += 1;
            self.queue.push(Packet { at, seq: self.seq, from, to, data: data.to_vec() });
        }
    }

    /// Puts a datagram straight into the queue, as an attacker on the LAN would.
    pub fn inject(&mut self, at: Micros, from: PeerAddr, to: PeerAddr, data: &[u8]) {
        self.seq += 1;
        self.queue.push(Packet { at, seq: self.seq, from, to, data: data.to_vec() });
    }

    fn next_time(&self) -> Option<Micros> {
        self.queue.iter().map(|p| p.at).min()
    }

    fn take_due(&mut self, now: Micros) -> Vec<Packet> {
        let mut due: Vec<Packet> = Vec::new();
        let mut i = 0;
        while i < self.queue.len() {
            if self.queue[i].at <= now {
                due.push(self.queue.swap_remove(i));
            } else {
                i += 1;
            }
        }
        due.sort_by_key(|p| (p.at, p.seq));
        due
    }
}

pub struct SimPhone {
    pub phone: Phone,
    pub audio: PhoneAudio,
    pub addr: PeerAddr,
    pub id: PhoneId,
    pub key: [u8; 32],
    /// Whether the test feeds this phone's microphone a tone every 20 ms.
    pub mic: bool,
    /// Whether the station sends this phone a return feed every 20 ms.
    pub ret: bool,
    pub events: Vec<(Micros, PhoneEvent)>,
}

/// One station and some phones on a simulated LAN, driven only by `next_timeout`.
pub struct World {
    pub now: Micros,
    pub net: Net,
    pub station: Station,
    pub station_audio: StationAudio,
    pub station_addr: PeerAddr,
    pub station_key: [u8; 32],
    pub phones: Vec<SimPhone>,
    pub station_events: Vec<(Micros, StationEvent)>,
    next_audio: Micros,
    /// When the newest microphone datagram reached the station.
    pub last_audio_at_station: Micros,
    pub datagrams_to_station: u64,
    pub datagrams_to_phone: u64,
}

pub fn config(grace_ms: u32) -> StationConfig {
    StationConfig {
        name: "WXYZ-FM".to_string(),
        max_connected: 4,
        grace_ms,
        delay_mode: DelayMode::Balanced,
        allow_stereo: false,
    }
}

impl World {
    /// A station (identity key 00 01 02 …) and `phones` paired phones, nothing connected.
    pub fn new(seed: u64, cfg: StationConfig, phones: usize) -> World {
        let identity = Identity::from_private(key(0x00));
        let station_key = identity.public();
        let (mut station, station_audio) = Station::new(identity, cfg, Rng::source(seed ^ 0x5747));
        let mut list = Vec::new();
        let mut devices = Vec::new();
        for i in 0..phones {
            let identity = Identity::from_private(key(0x20 + 0x11 * i as u8));
            let public = identity.public();
            devices.push(KnownDevice { key: public, name: format!("Phone {i}"), revoked: false });
            let (phone, audio) = Phone::new(identity, format!("Phone {i}"), Rng::source(seed ^ (0x1000 + i as u64)));
            list.push(SimPhone {
                phone,
                audio,
                addr: addr(10 + i as u8, 5000),
                id: PhoneId::of(&public),
                key: public,
                mic: false,
                ret: false,
                events: Vec::new(),
            });
        }
        station.set_devices(devices);
        World {
            now: SECOND,
            net: Net::perfect(seed),
            station,
            station_audio,
            station_addr: addr(1, 47001),
            station_key,
            phones: list,
            station_events: Vec::new(),
            next_audio: SECOND,
            last_audio_at_station: 0,
            datagrams_to_station: 0,
            datagrams_to_phone: 0,
        }
    }

    /// Adds a phone the station does not know (for pairing and refusals). Its index.
    pub fn add_stranger(&mut self, key_first: u8, name: &str) -> usize {
        let identity = Identity::from_private(key(key_first));
        let public = identity.public();
        let i = self.phones.len();
        let (phone, audio) = Phone::new(identity, name.to_string(), Rng::source(0x7000 + key_first as u64));
        self.phones.push(SimPhone {
            phone,
            audio,
            addr: addr(100 + i as u8, 5000),
            id: PhoneId::of(&public),
            key: public,
            mic: false,
            ret: false,
            events: Vec::new(),
        });
        i
    }

    /// The devices list with every phone of the world's first `n` phones in it.
    pub fn devices(&self, n: usize) -> Vec<KnownDevice> {
        self.phones[..n]
            .iter()
            .enumerate()
            .map(|(i, p)| KnownDevice { key: p.key, name: format!("Phone {i}"), revoked: false })
            .collect()
    }

    /// `aired-live` restarts: a new station core with the same identity, port and devices and
    /// no memory of any session.
    pub fn restart_station(&mut self, seed: u64, cfg: StationConfig, known: usize) {
        (self.station, self.station_audio) = Station::new(Identity::from_private(key(0x00)), cfg, Rng::source(seed));
        let devices = self.devices(known);
        self.station.set_devices(devices);
    }

    /// A new station core like [`World::restart_station`], with a random source that counts.
    pub fn count_station_work(&mut self, cfg: StationConfig, known: usize) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        let (source, count) = counting_source(0xC0FFEE);
        (self.station, self.station_audio) = Station::new(Identity::from_private(key(0x00)), cfg, source);
        let devices = self.devices(known);
        self.station.set_devices(devices);
        count
    }

    /// The app on phone `i` is started again: a new core with the same key and no memory.
    pub fn restart_phone(&mut self, i: usize, seed: u64) {
        let identity = Identity::from_private(key(0x20 + 0x11 * i as u8));
        (self.phones[i].phone, self.phones[i].audio) = Phone::new(identity, format!("Phone {i}"), Rng::source(seed));
        self.phones[i].events.clear();
    }

    pub fn paired_station(&self) -> PairedStation {
        PairedStation {
            id: "wxyz-fm".to_string(),
            name: "WXYZ-FM".to_string(),
            key: self.station_key,
            addresses: vec![self.station_addr],
        }
    }

    pub fn connect(&mut self, i: usize) {
        let station = self.paired_station();
        let now = self.now;
        self.phones[i].phone.connect(now, &station, &[addr(255, 47001)]);
    }

    /// Connects phone `i`, opens its microphone, and runs until both ends say so.
    pub fn connect_with_mic(&mut self, i: usize) {
        self.connect(i);
        self.phones[i].phone.set_route(true, false);
        self.phones[i].phone.open_mic(false);
        self.phones[i].mic = true;
        self.phones[i].ret = true;
        self.run_for(500 * MS);
        let id = self.phones[i].id;
        assert!(
            self.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Connected { phone, .. } if *phone == id)),
            "phone {i} did not connect: {:?}",
            self.station_events
        );
    }

    /// Does everything that is due at the present instant.
    fn work(&mut self) {
        let now = self.now;
        for p in self.net.take_due(now) {
            if p.to == self.station_addr || (p.to.ip[3] == 255 && p.to.port == self.station_addr.port) {
                self.datagrams_to_station += 1;
                if Header::parse(&p.data).is_ok_and(|(h, _)| h.packet_type == PacketType::Audio) {
                    self.last_audio_at_station = now;
                }
                self.station.handle_datagram(now, WALL, p.from, &p.data);
            } else if let Some(phone) = self.phones.iter_mut().find(|ph| ph.addr == p.to) {
                self.datagrams_to_phone += 1;
                phone.phone.handle_datagram(now, p.from, &p.data);
            }
        }
        if now >= self.next_audio {
            self.next_audio += 20 * MS;
            let pcm = tone();
            for phone in &mut self.phones {
                if phone.mic {
                    phone.audio.push_mic(now, &pcm);
                }
                if phone.ret {
                    self.station_audio.push_return(phone.id, now, &pcm);
                }
            }
        }
        self.station.handle_timeout(now);
        let mut buf = [0u8; MAX_DATAGRAM];
        while let Some((to, n)) = self.station.poll_transmit(now, &mut buf) {
            self.net.send(now, Dir::ToPhone, self.station_addr, to, &buf[..n]);
        }
        while let Some(event) = self.station.poll_event() {
            self.station_events.push((now, event));
        }
        for phone in &mut self.phones {
            phone.phone.handle_timeout(now);
            while let Some((to, n)) = phone.phone.poll_transmit(now, &mut buf) {
                self.net.send(now, Dir::ToStation, phone.addr, to, &buf[..n]);
            }
            while let Some(event) = phone.phone.poll_event() {
                phone.events.push((now, event));
            }
        }
    }

    fn next_wake(&self, until: Micros) -> Micros {
        let mut at = until.min(self.next_audio);
        for t in [self.net.next_time(), self.station.next_timeout()].into_iter().flatten() {
            at = at.min(t);
        }
        for phone in &self.phones {
            if let Some(t) = phone.phone.next_timeout() {
                at = at.min(t);
            }
        }
        at
    }

    /// Runs until `until`, waking only when the network, the audio clock or a `next_timeout`
    /// says so (which is also a test that `next_timeout` is honest).
    pub fn run_until(&mut self, until: Micros) {
        let mut spins = 0;
        loop {
            self.work();
            let wake = self.next_wake(until);
            if wake <= self.now {
                // At the end, what is already in flight and due this instant is still delivered.
                if self.now >= until && self.net.next_time().is_none_or(|t| t > self.now) {
                    return;
                }
                // Something claims to be due now, right after everything due was done.
                spins += 1;
                assert!(spins < 20, "something is always due at {} us: a timer that never clears", self.now);
                continue;
            }
            spins = 0;
            self.now = wake;
        }
    }

    pub fn run_for(&mut self, duration: Micros) {
        self.run_until(self.now + duration);
    }

    pub fn station_events_since(&self, since: Micros) -> Vec<&StationEvent> {
        self.station_events.iter().filter(|(t, _)| *t >= since).map(|(_, e)| e).collect()
    }

    pub fn phone_events_since(&self, i: usize, since: Micros) -> Vec<&PhoneEvent> {
        self.phones[i].events.iter().filter(|(t, _)| *t >= since).map(|(_, e)| e).collect()
    }
}
