# Project 6 build tracks: who owns what, and what each shows the others

For each track A–I of the design's section 23.2: the files it owns, the public types and
function signatures it must expose (**these replace crate skeletons for now**: names and
signatures are the contract, bodies are the track's), what it may assume from the others,
and its first headless test. The other pages in this folder are the behaviour; this page
is the seams.

Signatures were written against the code at `791ecb97`. Where a name here differs from the
design, the code's real names win (noted). Lines starting **Call:** are decisions made
here, each with its cost if wrong.

**Names.** Plan 4, the app design and this design each have tracks called A, B, C…. Outside
this page these tracks are written **LIVE-A** to **LIVE-I** (Plan 4's are P4-A…, the app's
are APP-R1…, APP-A1…): `docs/api/README.md` has the table of every track and the contract
sections it implements.

## Rules for every track

- **These existing types are built field by field in crates no track may edit**
  (`aired-library`, `aired-bakeoff`, `aired-engine`'s tests), so they must not gain a field
  or a variant: `aired_log::{Log, Item, Kind}`, `aired_output::TapRecord`. New data goes in
  new types beside them (below).
- `aired-engine`, `aired-fallback`, `aired-library`, `aired-media`, `aired-proc`,
  `aired-bakeoff` are not edited by any track. (`aired-render` is not edited either: see
  track D.)
- Three files are shared by every track that adds a dependency and have no owner in the
  design: `aired/Cargo.toml` (`[workspace.dependencies]`), `aired/Cargo.lock`, and
  `aired/docs/engine/dependency-licences.md`. **Ruling (controller, 2026-12-11):** a track
  that adds an owner-approved crate edits these three files **on its own branch**, for that
  crate and what it pulls in and nothing else; the controller resolves the three files at
  the merge. A track never adds a crate the owner has not approved by name
  (`docs/api/owner-questions.md` lists what is not approved yet), and never edits these
  files for any other reason.
- Every alarm is raised through Plan 4's `AlarmText` with the part names `happened`,
  `doing`, `todo` (never `what` / `action`), and no sentence names a button
  (`control-api-live.md` section 9).
- `aired_output::Live` already exists (the output's swappable ring handles). New types
  avoid the bare name `Live`.
- Every new process prints only through `aired_proc::say` / `EventFile`, installs the stop
  handlers and the panic hook, and runs on Windows, macOS and Linux.

---

## Track A — ring and output

**Owns:** `crates/aired-ring`, `crates/aired-output`, `crates/aired-testsource`.
Contract: `live-ring.md`.

**Exposes**

```rust
// aired-ring
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiveClass { None = 0, Over = 1, Cover = 2, Priority = 3 }
impl LiveClass {
    pub fn from_bits(bits: u8) -> LiveClass;            // low 2 bits
    pub fn name(self) -> &'static str;                  // "none" | "over" | "cover" | "priority"
    pub fn from_name(name: &str) -> Option<LiveClass>;
}

/// Attenuation at or above this is "covered" (the log below -20 dB).
pub const COVERED_ATTENUATION: u16 = 58_982;
pub const MAX_MIX: u16 = 16_383;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveWord(u64);
impl LiveWord {
    pub const ZERO: LiveWord;
    pub fn new(attenuation: u16, class: LiveClass, mix: u16) -> LiveWord;   // mix is masked to 14 bits
    pub fn from_bits(bits: u64) -> LiveWord;
    pub fn bits(self) -> u64;
    pub fn attenuation(self) -> u16;
    pub fn class(self) -> LiveClass;
    pub fn mix(self) -> u16;
    pub fn programme_gain(self) -> f32;                 // 1.0 - attenuation as f32 / 65535.0
    pub fn covered(self) -> bool;
    /// The attenuation nearest to a gain in dB (0.0 dB -> 0, -inf -> 65535).
    pub fn attenuation_for_db(gain_db: f32) -> u16;
}

/// What an output mixed: the part of a live word its record keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveState { pub class: LiveClass, pub mix: u16, pub covered: bool }

impl RingWriter {
    /// write_block is unchanged. open() now also clears every slot's word.
    pub fn write_live_block(&mut self, index: u64, word: LiveWord, samples: &[f32]);
}

/// A ring whose blocks carry a live word.
pub trait LiveBlockSource {
    /// Copies block `index` into `out` and returns its word, or None if the block is not there intact.
    fn read_live_block(&self, index: u64, out: &mut [f32]) -> Option<LiveWord>;
}
impl LiveBlockSource for RingReader { /* … */ }
impl LiveBlockSource for RingView { /* … */ }

impl ControlBlock {
    pub fn publish_live(&self, state: LiveState);                    // offset 60
    pub fn live(&self) -> LiveState;
    pub fn publish_live_run(&self, first_block: u64, state: LiveState);   // offset 96
    pub fn live_run(&self) -> Option<(u64, LiveState)>;
}
impl ControlView { pub fn live(&self) -> LiveState; }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveRun { pub from_block: u64, pub to_block: u64, pub state: LiveState }
#[cfg(feature = "events")]
pub fn live_runs(lines: impl Iterator<Item = String>) -> Vec<LiveRun>;   // never holds class None

// aired-output
/// The log's gain at the end of the last block built (the ramp's starting point).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgrammeGain(f32);
impl ProgrammeGain { pub const fn new() -> ProgrammeGain; /* 1.0 */ pub fn get(self) -> f32; }

pub struct Selected {            // only aired-output builds this; one field added
    pub source: Source,
    pub peak_l: f32,
    pub peak_r: f32,
    /// The live block's word when one was added.
    pub live: Option<LiveWord>,
}

#[allow(clippy::too_many_arguments)]
pub fn select_block(
    index: u64,
    a: Option<&dyn BlockSource>,
    b: Option<&dyn BlockSource>,
    fallback: Option<&dyn BlockSource>,
    live: Option<&dyn LiveBlockSource>,        // was Option<&dyn BlockSource>
    force_fallback: bool,
    gain: &mut ProgrammeGain,                  // new
    out: &mut [f32],
    scratch: &mut [f32],
) -> Selected;

/// TapRecord is unchanged. The live bytes of a tap record (9..12) are written and read beside it.
pub fn tap_bytes(rec: &TapRecord, live: Option<LiveWord>) -> [u8; TAP_RECORD_BYTES];
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapLive { pub present: bool, pub state_bits: u8, pub attenuation: u16 }
pub fn read_tap_live(bytes: &[u8]) -> Vec<TapLive>;      // one per record read_taps returns
```

`aired-testsource` gains `--signal live-script` (track A's scripted live writer for the
proof): `--live-word <attenuation>,<class>,<mix>` and `--live-from-block` / `--live-blocks`,
writing through `write_live_block` at the lead rule of `live-ring.md` section 3.

**May assume:** nothing from other tracks.

**First headless tests** (design 18.1 item 5, in this order):

1. *Unit, `select_block`:* with `live = None` and a fresh `ProgrammeGain`, the output bytes
   equal those of the function at `791ecb97` for random blocks (the old body kept in the
   test as the oracle). With a live block of attenuation 0: the same bytes as today's "add".
   With attenuation 65535: frame 479 is exactly the live sample; the block after is exactly
   live only. The ramp matches an independent `f32` computation bit for bit.
2. *Process:* real `aired-output` (null backend, `--tap`), `aired-testsource` as engine A
   and as the scripted live writer. No `live.ring`: tap checksums equal the reference. Live
   on, then the writer killed (`kill -9`) and, separately, stopped (`SIGSTOP`): the first
   tap block after the last live block is the one-block ramp; every block after equals the
   reference exactly. The events file's `live` runs equal what was written, block for block.

---

## Track B — the live process

**Owns:** `crates/aired-live` (new), `crates/aired-sound` (input side added; output side
untouched). Contracts: `live-ring.md` sections 2–3, `control-api-live.md` section 3,
`log-kinds.md`, `remote-link.md` (through track C's core).

**Exposes**

```rust
// aired-sound: additions only. DeviceInfo, StreamConfig, NullOptions keep their fields.
pub type CaptureFn = Box<dyn FnMut(&[f32]) + Send + 'static>;   // interleaved, cfg.channels wide; audio thread
pub trait InputStream {
    fn start(&mut self) -> Result<(), SoundError>;
    fn stop(&mut self);
    fn latency_ms(&self) -> Option<f64>;
}
#[derive(Clone, Debug, Serialize)]
pub struct InputDeviceInfo {
    pub backend: BackendKind, pub host_api: String, pub name: String, pub id: String,
    pub max_input_channels: u16, pub default_sample_rate: u32, pub supports_48k: bool,
}
/// The null input: a known signal at a known clock error, for tests.
#[derive(Clone, Debug, Default)]
pub struct NullInputOptions {
    pub tone_hz: f32, pub amplitude: f32, pub clock_ppm: f64,
    pub lose_device_after_ms: Option<u64>, pub silent_after_ms: Option<u64>,
}
pub trait Backend {            // two methods added, each with a default body returning NotCompiled
    fn input_devices(&self) -> Result<Vec<InputDeviceInfo>, SoundError>;
    fn open_input(&self, device_id: &str, cfg: &StreamConfig, capture: CaptureFn,
                  events: EventFn, overruns: Arc<AtomicU64>) -> Result<Box<dyn InputStream>, SoundError>;
    /* existing methods unchanged */
}
pub fn backend_with_input(kind: BackendKind, null: NullOptions, null_in: NullInputOptions)
    -> Result<Box<dyn Backend>, SoundError>;

// aired-live, library half: the records of control-api-live.md section 3, with no audio in it.
// Track D depends on this module only; B delivers it first.
pub mod records {
    pub const LIVE_FILE: &str = "live.jsonl";
    pub const ENDED_FILE: &str = "live-ended.jsonl";
    pub const EVENTS_FILE: &str = "live.events.jsonl";
    pub const STATUS_FILE: &str = "live-status.json";
    pub const DEVICES_FILE: &str = "remote-devices.json";
    pub const INVITES_FILE: &str = "remote-invites.json";

    pub enum LiveMode { Cover, Over }
    pub enum LiveRecord {                       // one line of live.jsonl
        On { grant: String, source: String, mode: LiveMode, from_block: u64, until_block: u64,
             log_item: Option<String>, log_date: Option<Date>, count_in: bool, by: String,
             request_id: Option<String> },
        Off { source: String, from_block: u64, by: String },          // source may be "all"
        Level { source: String, gain_db: f32, from_block: u64, by: String },
        MayStart { source: String, from_block: u64, until_block: u64, by: String },
        RecordStart { name: String, source: String, from_block: u64, max_blocks: u64, by: String },
        RecordStop { name: String, from_block: u64, by: String },
    }
    pub fn append_live(state_dir: &Path, rec: &LiveRecord) -> io::Result<()>;     // supervisor
    pub fn read_live(state_dir: &Path) -> io::Result<Vec<LiveRecord>>;

    pub enum Ended { Operator, Talent, Dropped, Silent, WindowClosed, Revoked, Limit, InputLost,
                     Replaced, Break, Complete, Stopped, Missing }
    pub struct EndedGrant { pub grant: String, pub block: u64, pub ended: Ended, pub why: String }
    pub fn read_ended(state_dir: &Path) -> io::Result<Vec<EndedGrant>>;

    pub enum SourceState { Offline, Connected, Standby, OnAir, InBreak, Stalled }
    pub struct LiveStatus { pub block: u64, pub wall_ms: u64, pub late_blocks_10s: u32,
                            pub sources: Vec<SourceStatus> }
    pub struct SourceStatus { /* the fields of control-api-live.md 3.5 */ }
    pub fn read_status(runtime_station_dir: &Path) -> Option<LiveStatus>;

    pub enum LiveEvent { /* one variant per kind of control-api-live.md 3.3 */ }
    pub fn parse_event(line: &str) -> Option<LiveEvent>;

    pub struct Device { pub id: String, pub key: [u8; 32], pub name: String, pub state: DeviceState,
                        pub paired: Option<OffsetDateTime>, pub by: Option<String>,
                        pub last_seen: Option<OffsetDateTime> }
    pub enum DeviceState { Waiting, Paired, Revoked }
    pub fn read_devices(state_dir: &Path) -> io::Result<Vec<Device>>;
    pub fn write_devices(state_dir: &Path, devices: &[Device]) -> io::Result<()>;   // supervisor, atomic
    pub struct Invite { pub secret: [u8; 16], pub expires: OffsetDateTime, pub used: bool, pub by: String }
    pub fn read_invites(state_dir: &Path) -> io::Result<Vec<Invite>>;
    pub fn write_invites(state_dir: &Path, invites: &[Invite]) -> io::Result<()>;   // supervisor, atomic

    /// What is on air at a block, from the files alone: the pure rule both aired-live and the
    /// supervisor (status, tests) apply. `windows` are the log's live items in force.
    pub struct Granted { pub source: String, pub grant: Option<String>, pub mode: LiveMode,
                         pub log_item: Option<String>, pub until_block: u64 }
    pub fn granted_at(records: &[LiveRecord], ended: &[EndedGrant], windows: &[aired_log::LiveItem],
                      block: u64) -> Vec<Granted>;
}
```

The program:

```
aired-live --runtime-dir <dir> --station <id> --station-dir <dir> --settings <file>
           [--api-port-file <file> --api-token-file <file>]
```

`--settings` is a file the supervisor writes for it: the station's `live` section and
`target_lufs`, `silence_dbfs`, `lookahead_blocks`, as JSON.

**May assume**

- from A: `RingWriter::write_live_block`, `LiveWord`, `Playheads`, `plan_render`; until A
  lands, a private copy of `write_live_block` is **not** allowed (the ring's write order is
  A's): B tests against `write_block` (word 0, "over at full log level") first.
- from C: `aired_remote::Station` (below).
- from D: `aired_log::{LogFile, LiveItem, RecordItem, load_version_file}`; the supervisor
  writes `live.jsonl`, the device and invite files, and the settings file; it starts,
  watches and restarts `aired-live` like any process.
- existing, used read-only: `aired_render::{Planner, read_holds, stopped_at}` (to find when
  the log underneath reaches a spot, and stops), `aired_output::clock::Resampler`,
  `aired_media`'s loudness measure, `aired_proc`.

**Call:** `aired-live` uses `aired_render::Planner` itself to know where the engines place
spots (skips and `start_break` included). *Cost if wrong:* `aired-live` opens the library
index read-only and is a third reader of the plan; if the planner cannot be read, breaks
do not lift the cover and the `live-plan` alarm says so (`control-api-live.md`).

**First headless test:** `aired-live` with the null input (a 440 Hz tone, +200 ppm), real
`aired-output` (null, `--tap`) and a test-source engine: a `live` item in a published log
puts the tone on air at its block (the tap is `programme × gain + tone` within rounding);
killing `aired-live` gives the log back within 5 blocks; `silent_after_ms` takes the source
off after `silence_seconds` with a `run_end` of `silent`; a stop silences it and a resume
brings it back.

---

## Track C — the remote core

**Owns:** `crates/aired-remote` (new; no I/O, no clock, no threads), its simulator (in the
crate's tests), `crates/aired-remote-testclient` (new). Contract: `remote-link.md`.

**Exposes**

```rust
pub const MAX_DATAGRAM: usize = 1200;
pub type Micros = u64;                                  // a monotonic time the caller supplies
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerAddr { pub ip: [u8; 16], pub port: u16, pub v6: bool }

pub struct Identity { /* X25519 key pair */ }
impl Identity {
    pub fn generate(random: &mut dyn FnMut(&mut [u8])) -> Identity;
    pub fn from_private(bytes: [u8; 32]) -> Identity;
    pub fn private_bytes(&self) -> [u8; 32];
    pub fn public(&self) -> [u8; 32];
    pub fn key_id(&self) -> [u8; 16];
}
pub fn device_id(phone_public: &[u8; 32]) -> String;     // 16 hex characters

pub struct Invite { pub station_id: String, pub station_name: String, pub station_key: [u8; 32],
                    pub addresses: Vec<PeerAddr>, pub secret: [u8; 16], pub expires_unix: u64 }
impl Invite { pub fn parse(text: &str) -> Result<Invite, InviteError>; pub fn to_text(&self) -> String; }

pub enum DelayMode { Quickest, Balanced, Safest }
pub enum AirState { Listening, Standby, CountingIn, OnAir, InBreak, Stalled, OffDropped, Off }

// ---- the station's end: many phones ---------------------------------------------------
pub struct StationConfig { pub name: String, pub max_connected: u8, pub grace_ms: u32,
                           pub delay_mode: DelayMode, pub allow_stereo: bool }
pub struct KnownDevice { pub key: [u8; 32], pub name: String, pub revoked: bool }
pub struct Station { /* … */ }
pub struct PhoneId(pub [u8; 8]);                         // the device id's bytes

impl Station {
    pub fn new(identity: Identity, cfg: StationConfig, random: Box<dyn FnMut(&mut [u8]) + Send>) -> Station;
    pub fn set_devices(&mut self, devices: Vec<KnownDevice>);
    pub fn set_invites(&mut self, secrets: Vec<([u8; 16], u64 /* expires, unix s */)>);

    pub fn handle_datagram(&mut self, now: Micros, wall_unix_s: u64, from: PeerAddr, data: &[u8]);
    pub fn handle_timeout(&mut self, now: Micros);
    pub fn next_timeout(&self) -> Option<Micros>;
    pub fn poll_transmit(&mut self, now: Micros, out: &mut [u8; MAX_DATAGRAM]) -> Option<(PeerAddr, usize)>;
    pub fn poll_event(&mut self) -> Option<StationEvent>;

    /// 480 stereo frames of this phone's microphone for the block being mixed, decoded,
    /// de-jittered and resampled to the caller's clock. Never blocks; fills silence and says so.
    pub fn pull_block(&mut self, phone: PhoneId, now: Micros, out: &mut [f32; 960]) -> PullInfo;
    /// 20 ms of this phone's return feed (mono, 960 samples) to encode and send.
    pub fn push_return(&mut self, phone: PhoneId, now: Micros, pcm: &[f32; 960]);

    pub fn set_air(&mut self, phone: PhoneId, state: AirState, why: u8, countdown_ms: u32, may: u8, text: &str);
    pub fn send_digest(&mut self, phone: PhoneId, json: &str);
    pub fn answer(&mut self, phone: PhoneId, message: u32, status: u16, json: &str);
    pub fn notice(&mut self, phone: PhoneId, warning: bool, text: &str);
    pub fn paired(&mut self, phone: PhoneId, result: u8);
    pub fn close(&mut self, phone: PhoneId, why: u8);
    pub fn stats(&self, phone: PhoneId) -> Option<LinkStats>;
}
pub struct PullInfo { pub playable: bool, pub concealed: bool, pub muted: bool, pub silent_flag: bool,
                      pub peak_db: f32, pub since_last_playable_ms: u32 }
pub struct LinkStats { pub loss_permille: u16, pub round_trip_ms: u16, pub depth_ms: u16,
                       pub concealed_ms_1s: u16, pub step: u8, pub bars: u8, pub addr: PeerAddr }
pub enum StationEvent {
    Connected { phone: PhoneId, name: String, continues: bool },
    PairRequest { phone: PhoneId, key: [u8; 32], name: String, secret: [u8; 16] },
    Refused { status: u8, from: PeerAddr },
    PhoneState { phone: PhoneId, mic_open: bool, headphones: bool, bluetooth_mic: bool,
                 interrupted: bool, background: bool, battery: Option<u8> },
    RequestAir { phone: PhoneId, message: u32, after_item: bool },
    LeaveAir { phone: PhoneId, message: u32, why: u8 },
    Command { phone: PhoneId, message: u32, json: String },
    Closed { phone: PhoneId, why: u8 },                  // bye, 15 s timeout, replaced, revoked
}

// ---- the phone's end: one station --------------------------------------------------------
pub struct PairedStation { pub id: String, pub name: String, pub key: [u8; 32], pub addresses: Vec<PeerAddr> }
pub struct Phone { /* … */ }
impl Phone {
    pub fn new(identity: Identity, name: String, random: Box<dyn FnMut(&mut [u8]) + Send>) -> Phone;
    pub fn pair(&mut self, now: Micros, invite: &Invite);
    pub fn connect(&mut self, now: Micros, station: &PairedStation, broadcast: &[PeerAddr]);
    pub fn disconnect(&mut self, now: Micros);

    pub fn handle_datagram(&mut self, now: Micros, from: PeerAddr, data: &[u8]);
    pub fn handle_timeout(&mut self, now: Micros);
    pub fn next_timeout(&self) -> Option<Micros>;
    pub fn poll_transmit(&mut self, now: Micros, out: &mut [u8; MAX_DATAGRAM]) -> Option<(PeerAddr, usize)>;
    pub fn poll_event(&mut self) -> Option<PhoneEvent>;

    pub fn open_mic(&mut self, stereo: bool);
    pub fn close_mic(&mut self);
    pub fn set_mute(&mut self, muted: bool, by_system: bool);
    pub fn set_route(&mut self, headphones: bool, bluetooth_mic: bool);
    pub fn push_mic(&mut self, now: Micros, pcm: &[f32]);              // 48 kHz, mono or stereo interleaved, any length
    pub fn pull_return(&mut self, now: Micros, out: &mut [f32]);        // 48 kHz mono
    pub fn request_air(&mut self, after_item: bool) -> u32;             // the message number
    pub fn leave_air(&mut self) -> u32;
    pub fn command(&mut self, json: &str) -> u32;
}
pub enum PhoneEvent { /* one variant per event of app-interface.md section 3, already in its final words */ }
```

`aired-remote-testclient`: a command-line phone (UDP socket, a tone or a WAV as the
microphone, the return feed to a WAV, scripted blackouts and address changes) built on
`Phone`. With `--mic-device` it uses a real microphone through `aired-sound` (owner step 1).

**May assume:** `snow` and its dependencies (approved), `opus` / `audiopus_sys` (in the
workspace), `aired_output::clock::Resampler`. Nothing from other tracks.

**First headless tests**

1. `snow` builds V2 and V3 of `remote-link.md` 14.2 from the fixed keys, byte for byte, and
   V4–V7 decrypt to the plaintexts of 14.1. (A mismatch is reported before anything else is
   built; see 14.2.)
2. Two cores joined by the in-process network model, seed 1: handshake, 10 s of tone both
   ways, no loss: every frame delivered, depth within the "balanced" limits, the marked
   reference signal arrives sample-exact after the codec's known delay.
3. The drop rule from `remote-link.md` 9.4 as a table test with the test's own clock: stall
   at 400 ± 20 ms, return inside 5 s keeps the grant flag, 5.1 s does not, a fresh
   handshake never does; and with `grace_ms` 0 the stall is at once the drop, with no
   `Stalled` state and `continues` never honoured.

---

## Track D — station integration

**Owns:** `crates/aired-station`, `crates/aired-log`, `docs/engine/station.md`, the status
page's Live and Streams panels. (`crates/aired-render`: owned per the design, **expected
to need no edit**; see `log-kinds.md`.) `docs/engine/log-format.md` belongs to another
track today; `log-kinds.md` is folded in by whoever owns it then. Contracts:
`control-api-live.md`, `log-kinds.md`.

**Exposes**

```rust
// aired-log: Log, Item, Kind and every existing function keep their signatures.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveItem {
    pub id: String, pub time: OffsetDateTime, pub until: OffsetDateTime, pub source: String,
    pub mode: LiveItemMode, pub cover_spots: bool, pub talent_may_start: bool,
    pub title: Option<String>, pub hour: Option<u8>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveItemMode { Cover, Over }
#[derive(Debug, Clone, PartialEq)]
pub struct RecordItem {
    pub id: String, pub time: OffsetDateTime, pub until: OffsetDateTime, pub source: String,
    pub name: String, pub title: Option<String>, pub hour: Option<u8>,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SideItems { pub live: Vec<LiveItem>, pub record: Vec<RecordItem> }
#[derive(Debug, Clone, PartialEq)]
pub struct LogFile { pub log: Log, pub side: SideItems }

impl LiveItem   { pub fn start_block(&self) -> u64; pub fn until_block(&self) -> u64; }
impl RecordItem { pub fn start_block(&self) -> u64; pub fn until_block(&self) -> u64; }
impl LogFile    { pub fn fnv(&self) -> u64; }           // equals log.fnv() when side is empty

pub fn parse_file(json: &str) -> Result<LogFile, LogError>;
pub fn to_json_file(file: &LogFile) -> String;
pub fn publish_file(state_dir: &Path, file: &LogFile, from_block: u64) -> io::Result<(Published, bool)>;
pub fn load_version_file(state_dir: &Path, p: &Published) -> Result<LogFile, LogError>;
// parse(json) == parse_file(json)?.log ; load_version(..) == load_version_file(..)?.log (fnv checked on the file)
// publish(state_dir, &log, b) == publish_file(.., &LogFile { log, side: default }, b)

// aired-station: the commands of control-api-live.md section 4 join `commands::Command`
// (Command is built only inside aired-station), and `Backend` gains the routes of section 5:
pub trait Backend {
    /* existing methods unchanged */
    fn live(&self, station: &str) -> Result<Value, (u16, String)>;
    fn live_invite(&self, station: &str, who: &str) -> Result<Value, (u16, String)>;
    fn live_devices(&self, station: &str) -> Result<Value, (u16, String)>;
    fn live_device_allow(&self, station: &str, device: &str, who: &str) -> Result<Value, (u16, String)>;
    fn live_device_remove(&self, station: &str, device: &str, who: &str, reason: &str) -> Result<Value, (u16, String)>;
    fn streams(&self, station: &str) -> Result<Value, (u16, String)>;
    fn stream_put(&self, station: &str, name: &str, body: Value) -> Result<Value, (u16, String)>;
    fn stream_delete(&self, station: &str, name: &str, reason: &str) -> Result<Value, (u16, String)>;
    fn stream_test(&self, station: &str, body: Value) -> Result<Value, (u16, String)>;
}
```

(Each new `Backend` method has a default body answering 501 with `"code": "not_built"`
(`error.501.not-built`), so Project 4's mock server keeps compiling.)

Also D's, from the reconciliation with `docs/api/control-api-v2.md`:

- the status field is `live.sources` (no `remotes`); `GET …/log` answers the side items
  under `side_items` and `PUT …/log` keeps them (`log-kinds.md`, "For the control API");
- `source` words `phone` and `closure` join the accepted list; the rows of
  `control-api-live.md` 4.9 join Plan 4's `access::level_of`; the rights of 4.9 and 5.1 are
  checked where Project 4's track APP-R1 checks every other route's;
- a phone's request that needs the studio is answered 202 `asked_studio` (4.2);
- the settings `default_until` and `phones.may_start_themselves`, and the three keys
  `…/settings` shows for them (`control-api-v2.md` 16.3).

**May assume**

- from A: `ControlView::live`, `live_runs`, `LiveState`.
- from B: `aired_live::records` and the program's arguments.
- from G: `aired-stream`'s arguments, `stream-status.json`, and `aired-stream --test`.
- from C: `aired_remote::{Invite, device_id}` for making an invite's text (the station's
  public key is read from `state/identity.pub`).
- The QR code is D's own encoder (no crate): design section 19 item 7.

**First headless tests**

1. `aired-log`: a log with `live` and `record` items parses; `parse(json).items` equals
   the parse of the same file with those items deleted; `LogFile::fnv` of a file without
   side items equals `Log::fnv`; a hard `live` item at the instant of a hard song is
   accepted; publishing a version that changes only a window gives a new version.
2. `aired-render`, unchanged, as a regression: `midnight_sweep` stays clean, and a stretch
   planned from a log with side items equals the stretch from the same log without them.
3. `aired-station` with stubbed files: `live_on` for a source whose `live-status.json` says
   silent is 409 with the sentence; for one with audio it appends the `on` line with
   `from_block` = playhead + lead + 2; `live_off` is 200 twice; a covered run from
   `live_runs` makes the item underneath `covered` / not aired in what-aired.

---

## Track E — the relay: **deferred, not built now**

**Would own:** `crates/aired-relay`, `docs/live/relay-deploy.md`. Nothing is to be written
for it in this round (owner, 2026-12-11: no relay server yet). What is fixed now so that it
can be added without changing packets is `remote-link.md` section 12. It will need: a
rented server, a TLS client in the station (design section 19 item 3) and a web server on
the relay (item 6), none approved.

---

## Track F — phone core and the bare test app

**Owns:** `crates/aired-remote-ffi` (new), `aired/app-test/` (throwaway Flutter app,
Android first), the `aired_remote` Flutter package inside it. Contract: `app-interface.md`.

**Exposes:** the C functions of `app-interface.md` section 2, exactly; the Dart class
`RemoteAudio` with one method per function, `Stream<RemoteEvent> events`, and `state`
(section 3.1). The bare test app pairs from the `aired://pair` link or pasted text; it has
no QR scanner (not approved). Inside the crate, the seam that lets the phone's audio be swapped:

```rust
pub trait PhoneAudio: Send {
    fn start(&mut self, stereo_mic: bool, on_mic: Box<dyn FnMut(&[f32]) + Send>,
             fill_return: Box<dyn FnMut(&mut [f32]) + Send>) -> Result<(), String>;
    fn stop(&mut self);
    fn mic_running(&self) -> bool;
}
```

**May assume:** C's `Phone`, `Identity`, `Invite`. Nothing from the station side beyond the
protocol.

**First headless test:** the library built for Linux, driven through its C functions by a
test: `init` in a temp folder, `pair` with an invite made by a `Station` in the same test
over 127.0.0.1, `connect`, a fake `PhoneAudio` feeding a tone, events arriving as the JSON
of `app-interface.md` section 3. (The Android build and a real phone are the owner's step
2 and need downloads that are not approved yet: see the report.)

---

## Track G — the stream

**Owns:** `crates/aired-stream` (new), `crates/aired-mp3enc` (new helper program, the only
place LAME is linked). Contracts: `control-api-live.md` 2.2, 3.6, 3.7; `live-ring.md`
section 9.

**Exposes**

```
aired-stream --runtime-dir <dir> --station <id> --station-dir <dir> [--mp3enc <path>]
aired-stream --test                      # one stream as JSON on stdin; prints {"ok","text","listen_url"}; exits
aired-mp3enc --bitrate <kbps> --channels <1|2> --out-rate <44100|48000>
             # stdin: 48 kHz 32-bit float little-endian interleaved; stdout: MP3; exits at end of input
```

```rust
// aired-stream, library half (used by its own tests and by D's tests)
pub struct OggOpusWriter { /* our own Ogg pages; no Ogg crate */ }
impl OggOpusWriter {
    pub fn new(channels: u8, serial: u32, pre_skip: u16) -> OggOpusWriter;
    pub fn header_pages(&mut self, vendor: &str, comments: &[(&str, &str)]) -> Vec<u8>;
    pub fn packet(&mut self, opus: &[u8], samples: u32, out: &mut Vec<u8>);
}
pub enum ServerKind { Icecast, Shoutcast }
pub struct ServerAddress { pub kind: ServerKind, pub host: String, pub port: u16, pub mount: String,
                           pub stream_id: Option<u32> }
pub fn parse_server_url(kind: ServerKind, url: &str) -> Result<ServerAddress, String>;   // plain words
pub fn now_playing_request(addr: &ServerAddress, user: &str, password: &str, text: &str) -> Vec<u8>;
```

**May assume:** from A, `select_block` with `ProgrammeGain` and `LiveBlockSource` (until A
lands: today's `select_block`); from D, `streams.json`, `now-playing.json`, being started
and restarted; `aired_media`'s decoders in tests only.

**First headless test:** `aired-stream` (Opus, 96 kbps) reading a test-source engine ring,
sending to the test's own Icecast-like server on 127.0.0.1 port 0: the bytes received are
valid Ogg Opus that `aired-media` decodes to the engine's tone at the right frequency and
level, with a steady byte rate over 60 s; then the server stalls for 15 s and the stream
resumes from **now**, not from the backlog.

---

## Track H — closures

**Owns:** `crates/aired-gpio` (new), and its own contract page `docs/live/closures.md`
(the settings table for inputs and outputs), to be written and reviewed before its code.
Fixed here: it turns a closure into `{"command":"closure","input":…,"state":…}` on the
control API with `source: "closure"`, and reads the live status WebSocket for outputs.

**May assume:** D's `closure` command; the control API as documented.

**First headless test:** a fake serial line toggled by the test: one audited `closure`
command per debounced edge (30 ms), none for chatter.

---

## Track I — MCP tools

**Owns:** the tools of design section 16 in the MCP server crate, which does not exist yet
(it arrives with the station runtime's next plan). Nothing to build now. Fixed here: every
tool is a thin client of the routes and commands in `control-api-live.md`, held to its
4.9 and 5.1 by the assistant's key itself; no tool can call `…/live/devices/<id>/allow`,
send `live_may_start` or `closure`, delete a stream, or change `silence_seconds` or
`cover_spots`.

---

## Who waits for whom

| Track | Can start | Needs first |
|---|---|---|
| A | now | nothing |
| C | now | `snow` landed in the workspace files |
| D | now (log kinds, settings, commands as stubs) | B's `records` module for the live routes |
| B | now (card path) | A's `write_live_block` for gains other than "full log"; C for phones |
| G | now (Opus to Icecast) | the owner's word on how LAME is fetched and built, for MP3 |
| F | after C | downloads not approved yet |
| H | after D's `closure` command and its own page | — |
| E, I | not now | — |

---

## Proposed amendments from LIVE-C

*Written by track LIVE-C (fix round 1, 2026-12-11) for the contract's owner to fold in or
overrule. Nothing above this line was changed. This is what `aired-remote` on branch
`live/c` really offers; track B and the test client should build against this.*

### The two ends are two objects each

The security review (I6) found that one object doing handshakes and audio forces a lock
between the socket thread and the audio thread. So:

```rust
impl Station {
    pub fn new(identity: Identity, cfg: StationConfig, random: Box<dyn FnMut(&mut [u8]) + Send>)
        -> (Station, StationAudio);
}
impl StationAudio {                 // Send; owned by the thread that mixes
    pub fn pull_block(&mut self, phone: PhoneId, now: Micros, out: &mut [f32; 960]) -> PullInfo;
    pub fn push_return(&mut self, phone: PhoneId, now: Micros, pcm: &[f32; 960]) -> bool;
}
impl Phone {
    pub fn new(identity: Identity, name: String, random: Box<dyn FnMut(&mut [u8]) + Send>)
        -> (Phone, PhoneAudio);
}
impl PhoneAudio {                   // Send; owned by the thread that captures and plays
    pub fn push_mic(&mut self, now: Micros, pcm: &[f32]) -> bool;
    pub fn pull_return(&mut self, now: Micros, out: &mut [f32]);
}
```

- `pull_block`, `push_return`, `push_mic` and `pull_return` are gone from `Station` and
  `Phone`. Everything else stays where it was.
- The audio halves never allocate, lock or do a handshake (`tests/audio_alloc.rs` counts).
  They encode; the other half encrypts and sends. The two share fixed-size state only.
- **The wake rule.** A push that returns `true` has put a frame in a small queue (8 frames a
  phone) for the other half. The thread that owns `Station`/`Phone` must then call
  `poll_transmit` soon: wake it, or let it wake every 5 ms while a phone is connected.
  `next_timeout` returns a time that is not in the future while a frame waits. If nobody
  calls for 160 ms the queue is full and further frames are lost (as if the network lost
  them).
- **Audio first.** `aired_remote::wire::is_session_packet(datagram) -> bool` says whether a
  datagram claims to belong to a session that is up. A caller that has read several
  datagrams from its socket hands those to `handle_datagram` before the others. Handshake
  work is budgeted inside the core (20 a second in all, 4 a second per IP address), so even
  a caller that does not sort spends at most about 20 key agreements a second on strangers.

### Other things track B needs to know

- `pub const MAX_CONNECTED: u8 = 32`: `StationConfig.max_connected` above that is treated as
  32 (the audio half has a fixed table).
- `StationEvent::AirLink { phone, change }` (stalled, with the grace left; returned;
  dropped): the drop rule runs inside the core. `Station::set_air(…)` with an on-air state
  arms it; it counts from the time of the last call that was given a time
  (`handle_datagram`, `handle_timeout`, `poll_transmit`), so call one of those first if the
  loop has been asleep.
- `Station::restore_grant(phone, now, since_last_on_air_ms) -> bool`: how `aired-live` hands
  a grant back after its own restart.
- `Station::set_devices` acts at once: a phone that is no longer in the list, or is now
  revoked, loses its live session (`AirLink::Dropped` if it was on air, then `Closed` with
  why 3), any half-open handshake and any restored grant. Call it **before** `paired(phone,
  0)`: allowing a phone that is not in the list is carried out as a refusal.
- `StationEvent::PairRequest` is emitted once per waiting phone, when that phone's session
  opens (not at its handshake), and carries the invite's secret so the caller can tell which
  invite was used; `Debug` output hides it. Do not log the event's fields by hand.
- Event order when a phone reconnects: `Closed { why: 4 }` for the old session, then
  `Connected { continues }` for the new one, both for the same `PhoneId`. Only `continues:
  false` means the grant is gone (and then `AirLink::Dropped` comes first).
- `StationEvent::LeaveAir` can arrive twice for one press (the phone sends it again on a new
  session if the first was not acknowledged). The second is dropped by the core when it is
  still in the queue behind the first; otherwise the caller sees it and should treat it as
  "already done".
- The event queue holds 1024 events. When the caller does not poll and it fills, the oldest
  event that is only information is thrown away to make room; events that take a phone off
  air or end something (`LeaveAir`, `AirLink`, `Closed`, `PairRequest`, `Connected`) are
  kept, up to 4096, after which the caller is far too late for anything to be right.
- A random source that returns zeros makes `Phone::connect`/`pair` fail with a plain
  sentence and makes the station answer no handshake; neither hangs.
- `Phone::set_battery(percent)` carries the battery byte of `state`.
