//! One station's watchers: what raises and clears its alarms, the silence watch and the log
//! folder. They run on three threads of their own, never in [`crate::Station::tick`], which
//! stays about processes only:
//!
//! - **the live watch** (about ten looks a second): the main output's level and source and the
//!   engines' own level at the playhead (read-only mappings of the control files and the
//!   rings), the silence watch and its force-fallback lease, `on-fallback`; once a second the
//!   outputs' heartbeats and clocks, the engines' status and `crash-loop`; the events lines
//!   the reader hands over; and the station's and the record's events the supervisor hands
//!   over ([`WatchMsg`]). It reads only mapped memory: it never opens or reads a file.
//! - **the reader**, once a second: every file the live watch needs. It opens (again) the
//!   outputs' control files and the engines' rings when missing or replaced, reads the stop
//!   list, the engines' status records and the new lines of every output's and engine's events
//!   file (followed from where it last read; on start only the last 60 s), and hands them to
//!   the live watch, which takes the latest without ever waiting for it. When the live watch
//!   starts (again) the reader hands over every mapping afresh.
//! - **the slow watch**: the log folder once a second ([`crate::logs`]), and every 10 s the
//!   library (its index, read-only, and `state/library-status.json`) and the free space of
//!   the store's disk. Kept apart because a busy index can make it wait for seconds, which
//!   must never hold up the lease.
//!
//! **The lease.** While the silence watch forces the fallback, every output of the station is
//! asked to play it through its control file's lease, renewed once a second to now + 5 s on
//! the wall clock the outputs read. Released, the lease is set to 0. If the supervisor dies the
//! lease runs out by itself 5 s later: nothing here outlives it. A supervisor that starts
//! while a lease is still in force keeps it (the watch starts forced).
//!
//! **What is judged.** The silence watch judges the main output only while it is seen playing:
//! its heartbeat fresh (1 s) and its playhead moving. An output that died or lost its device
//! keeps its last level and source in its control file; that is never taken for silence, and
//! a force in place ends at once. Every decision of a look is [`SilenceGate::decide`], pure.
//!
//! **Nothing waits on the lease.** The live watch never waits for the alarms' lock and never
//! writes the alarm history: its alarm changes are kept in order ([`AlarmOps`]) and applied
//! when the lock is free (`try_lock`), and the history lines and counts they make are written
//! to disk by the slow watch, outside the lock ([`Alarms::take_writes`]). Each look writes the
//! lease before anything else in that turn of the loop. The slow watch never reads a file or
//! the library index while it holds the lock either: it reads first, then locks to apply.
//!
//! A watcher that panics raises `supervisor-error` and starts again 10 s later. The live
//! watch's queued alarm changes and the deaths it has seen outlive its restart ([`Carry`]);
//! everything else it keeps is either judged again within seconds or cleared when it starts.

use crate::aired::RecorderEvent;
use crate::alarms::{AlarmOps, AlarmSink, Alarms, AudibleRun, LeaseWrite, Look, Seen, Severity, SilenceAction, SilenceGate};
use crate::logs::{LogFolder, LogFolderEvent};
use crate::procs::Kind;
use crate::settings::StationSettings;
use crate::station::StationEvent;
use crate::tail::LineTail;
use aired_render::{HoldRecord, read_holds, stopped_at};
use aired_ring::{BlockSource, ControlLease, ControlView, Role, RingView, ctl_path, events_path, ring_path};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use time::OffsetDateTime;

/// How often the live watch looks at the levels.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// Looks in the window whose loudest peak the silence watch is given (one second).
const WINDOW: usize = 10;
/// After a station starts, nothing is called down or on the fallback for this long.
pub const START_GRACE: Duration = Duration::from_secs(15);
/// A heartbeat older than this is a process down.
const HEARTBEAT_FRESH_MS: u64 = 2_000;
/// The lease is set to now + this (renewed every second, see [`crate::alarms::RENEW_EVERY`]).
const LEASE_MS: u64 = 5_000;
/// The main output is judged only while its heartbeat is this fresh...
const OBSERVE_HEARTBEAT_MS: u64 = 1_000;
/// ...and its playhead moved this recently (it moves every 10 ms block while it plays; a few
/// looks' worth, so one late look does not restart the silence count).
const MOVED_WITHIN: Duration = Duration::from_millis(500);
/// The engines' level "now" is read from the playhead to this many blocks past it (one
/// look's worth: looks are 100 ms apart, and the engines keep at least 100 ms ready): what
/// goes on air before the next look.
const RELEASE_AHEAD_BLOCKS: u64 = crate::alarms::RELEASE_LEAD_BLOCKS;
/// While the fallback is forced, every block the engines have ready is looked at, up to this
/// far past the playhead (more than the longest look-ahead a station can be set to).
const SCAN_AHEAD_BLOCKS: u64 = aired_ring::MAX_LOOKAHEAD_BLOCKS + 14;
/// At most this many `file-rejected` alarms are read from the library index at a time.
const REJECTED_LIMIT: usize = 200;
/// The source of the main output must be the fallback (or silence) this long for
/// `on-fallback`, and an engine this long to clear it.
const ON_FALLBACK_AFTER: Duration = Duration::from_secs(1);
const OFF_FALLBACK_AFTER: Duration = Duration::from_secs(2);
/// The output's clock correction is limited to 0.5 %; at the limit this long without the
/// offset closing is `clock-drift`.
const DRIFT_LIMIT_PPM: f32 = 5_000.0;
const DRIFT_AFTER: Duration = Duration::from_secs(60);
/// At the limit, an offset that got this much smaller (100 ms) in [`DRIFT_AFTER`] is being
/// caught up with after a step of the clock (the limit takes off 300 ms a minute, less the
/// card's own error): not a card that cannot be held.
const DRIFT_CLOSING_NS: u64 = 100_000_000;
/// At the limit, an offset that grew by more than this (50 ms) from one second to the next is
/// another step of the clock (a card would have to be 5 % out to do that): the minute starts
/// again.
const DRIFT_STEP_NS: u64 = 50_000_000;
/// An output is playing while its playhead moved this recently (judged once a second).
const PLAYING_WITHIN: Duration = Duration::from_secs(3);
/// The silence watch begins a force only on a stop list checked on disk this recently.
const STOP_LIST_FRESH: Duration = Duration::from_secs(3);
/// No snapshot from the file reader for this long is `watch-stalled`.
const READER_STALLED_AFTER: Duration = Duration::from_secs(10);
/// A death this recent counts as the process being down (its heartbeat is not stale yet).
const DIED_LATELY: Duration = Duration::from_secs(5);
/// `crash-loop` clears after this long without a death.
const CRASH_LOOP_CLEARS: Duration = Duration::from_secs(60);
/// On start, event lines older than this are not read.
const START_WINDOW_NS: u64 = 60_000_000_000;
/// On start, at most this much of the end of an events file is read.
const START_TAIL_BYTES: u64 = 1 << 20;
const MAX_LINE: usize = 64 * 1024;
/// How long alarms raised for a while last.
const HOUR: Duration = Duration::from_secs(3_600);
/// How often the slow watch looks at the library and the disk.
const LIBRARY_EVERY: Duration = Duration::from_secs(10);
/// `disk-low` clears above this much free space (it is raised below the library's 2 GB).
const DISK_OK_BYTES: u64 = 3 * 1024 * 1024 * 1024;
/// A watcher that panicked starts again after this.
const RESTART_AFTER: Duration = Duration::from_secs(10);
/// A supervisor held up longer than this raises `supervisor-stalled`.
const STALL_MS: u64 = 5_000;

/// [`Watch::disk_free`] before the first measure, or while the free space cannot be read.
pub const DISK_FREE_UNKNOWN: u64 = u64::MAX;

/// What the supervisor hands the live watch.
#[derive(Debug, Clone)]
pub enum WatchMsg {
    /// One tick's events, in order.
    Station(Vec<StationEvent>),
    Recorder(RecorderEvent),
}

/// A station's running watchers.
pub struct Watch {
    /// The station's alarms (the status page reads them).
    pub alarms: Arc<Mutex<Alarms>>,
    /// The free space on the store's disk as the slow watch last measured it, in bytes
    /// ([`DISK_FREE_UNKNOWN`] before the first measure or while it cannot be read).
    pub disk_free: Arc<AtomicU64>,
    tx: Sender<WatchMsg>,
    threads: Vec<JoinHandle<()>>,
    read_delay_ms: Arc<AtomicU64>,
}

/// The alarms, even if a watcher panicked while holding them.
fn lock(alarms: &Mutex<Alarms>) -> MutexGuard<'_, Alarms> {
    alarms.lock().unwrap_or_else(|e| e.into_inner())
}

fn wall_ms() -> u64 {
    aired_ring::wall_ns() / 1_000_000
}

/// The text of a panic.
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".to_owned())
}

/// Sleeps `d` in small steps; false when `stop` was set.
fn nap(d: Duration, stop: &AtomicBool) -> bool {
    let end = Instant::now() + d;
    while Instant::now() < end {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep((end - Instant::now()).min(Duration::from_millis(50)));
    }
    !stop.load(Ordering::SeqCst)
}

/// Runs `body` until `stop`; a panic raises `supervisor-error` and `body` runs again later.
fn guarded(what: &str, alarms: &Mutex<Alarms>, stop: &AtomicBool, mut body: impl FnMut()) {
    while !stop.load(Ordering::SeqCst) {
        match catch_unwind(AssertUnwindSafe(&mut body)) {
            Ok(()) => return,
            Err(p) => {
                let text = format!("Part of the supervisor ({what}) failed and was started again: {}.", panic_text(&*p));
                lock(alarms).raise_for("supervisor-error", Severity::Critical, &text, HOUR);
                if !nap(RESTART_AFTER, stop) {
                    return;
                }
            }
        }
    }
}

impl Watch {
    /// Opens the station's alarms (clearing what an earlier supervisor left active) and starts
    /// its watchers; they end soon after `stop` is set.
    pub fn start(station: &StationSettings, runtime_dir: &Path, stop: &'static AtomicBool) -> Watch {
        let state_dir = station.dir.join("state");
        let alarms = Arc::new(Mutex::new(Alarms::open(&state_dir, Some(&station.id))));
        let (tx, rx) = channel();
        let (snap_tx, snap_rx) = channel();
        let resend = Arc::new(AtomicBool::new(true));
        let read_delay_ms = Arc::new(AtomicU64::new(0));
        let disk_free = Arc::new(AtomicU64::new(DISK_FREE_UNKNOWN));
        let mut threads = Vec::new();
        let (st, al, re) = (station.clone(), alarms.clone(), resend.clone());
        let live = std::thread::Builder::new().name(format!("watch-{}", station.id)).spawn(move || {
            // Outside the part that can panic: what a restarted live watch carries on with.
            let mut carry = Carry::default();
            guarded("the live watch", &al, stop, || {
                re.store(true, Ordering::SeqCst);
                Live::new(&st, &mut carry).run(&al, &rx, &snap_rx, stop);
            });
        });
        let (st, rt, al, delay) = (station.clone(), runtime_dir.to_path_buf(), alarms.clone(), read_delay_ms.clone());
        let reader = std::thread::Builder::new().name(format!("watch-read-{}", station.id)).spawn(move || {
            guarded("the file reader", &al, stop, || Reader::new(&st, &rt, resend.clone(), delay.clone()).run(&snap_tx, stop));
        });
        let (st, rt, al, free) = (station.clone(), runtime_dir.to_path_buf(), alarms.clone(), disk_free.clone());
        let slow = std::thread::Builder::new().name(format!("watch-slow-{}", station.id)).spawn(move || {
            guarded("the log folder and library watch", &al, stop, || Slow::new(&st, &rt, free.clone()).run(&al, stop));
        });
        for t in [live, reader, slow] {
            match t {
                Ok(h) => threads.push(h),
                Err(e) => {
                    let text = format!("Part of the supervisor (a watcher) could not be started: {e}.");
                    lock(&alarms).raise("supervisor-error", Severity::Critical, &text);
                }
            }
        }
        Watch { alarms, disk_free, tx, threads, read_delay_ms }
    }

    /// TEST ONLY: every pass of the file reader takes `d` longer (a slow or hung disk).
    pub fn set_read_delay(&self, d: Duration) {
        self.read_delay_ms.store(u64::try_from(d.as_millis()).unwrap_or(u64::MAX), Ordering::SeqCst);
    }

    /// Hands the live watch one tick's station events (none: nothing sent).
    pub fn station_events(&self, events: &[StationEvent]) {
        if !events.is_empty() {
            let _ = self.tx.send(WatchMsg::Station(events.to_vec()));
        }
    }

    /// A sender for the record of what aired's events.
    pub fn sender(&self) -> Sender<WatchMsg> {
        self.tx.clone()
    }

    /// Waits for the watchers to end (after `stop`), then writes what alarm history is left.
    pub fn join(self) {
        drop(self.tx);
        for t in self.threads {
            let _ = t.join();
        }
        let writes = lock(&self.alarms).take_writes();
        writes.write();
    }
}

/// What a process is, for station staff.
fn what(kind: &Kind) -> String {
    match kind {
        Kind::Output(name) => format!("the sound output {name}"),
        Kind::EngineA => "engine A".to_owned(),
        Kind::EngineB => "engine B".to_owned(),
        Kind::Fallback => "the fallback player".to_owned(),
        Kind::Library => "the library watcher".to_owned(),
    }
}

/// Peak (absolute sample) as dBFS; 0 and below is minus infinity, NaN stays NaN (unknown).
fn db(peak: f32) -> f32 {
    if peak.is_nan() {
        f32::NAN
    } else if peak > 0.0 {
        20.0 * peak.log10()
    } else {
        f32::NEG_INFINITY
    }
}

/// Whether a source byte (see `ControlBlock::publish_levels`) is an engine.
fn is_engine(source: u8) -> bool {
    source == 1 || source == 2
}

/// Whether a source byte is the fallback or silence.
fn is_fallback(source: u8) -> bool {
    source == 3 || source == 4
}

// --- the reader: every file the live watch needs ------------------------------------------

/// What the reader hands the live watch after a pass.
pub(crate) struct Snapshot {
    /// Per output: a new mapping of its control file (view, lease) to use from now on.
    controls: Vec<Option<(ControlView, Option<ControlLease>)>>,
    /// Per engine: a new mapping of its ring.
    rings: Vec<Option<RingView>>,
    /// The stop list, when it changed.
    holds: Option<Vec<HoldRecord>>,
    /// When this pass looked at the stop list on disk and knew what it holds (looked just
    /// before the instant; None: it could not be looked at or read, so what the live watch
    /// has may be old).
    holds_checked_at: Option<Instant>,
    /// This pass handed every mapping over afresh (the live watch had asked: it started).
    resent: bool,
    /// Per engine, its status record's heartbeat (None when it cannot be read).
    engines: Vec<Option<u64>>,
    /// New lines of the events files in time order, each with its output (None: an engine).
    lines: Vec<(Option<usize>, Value)>,
    taken: Instant,
}

/// Reads, once a second, every file the live watch needs, so the live watch itself never
/// opens or reads one: it opens (again) the outputs' control files and the engines' rings
/// when missing or replaced, reads the stop list, the engines' status records and the events
/// files, and hands the results over ([`Snapshot`]). A slow or hung disk holds up the reader,
/// never the lease. When the live watch starts (again) it asks for every mapping afresh.
pub(crate) struct Reader {
    state_dir: PathBuf,
    ctls: Vec<Option<PathBuf>>,
    /// The reader's own mapping of each control file: tells when the file was replaced.
    probes: Vec<Option<ControlView>>,
    ring_paths: Vec<Option<PathBuf>>,
    ring_probes: Vec<Option<RingView>>,
    tails: Vec<Option<LineTail>>,
    engine_tails: Vec<LineTail>,
    first: bool,
    since_ns: u64,
    holds_len: Option<u64>,
    holds: Vec<HoldRecord>,
    resend: Arc<AtomicBool>,
    delay_ms: Arc<AtomicU64>,
    /// How a control file's lease is opened (tests make it fail).
    open_lease: fn(&Path) -> Option<ControlLease>,
}

const ROLES: [(&str, Role); 2] = [("a", Role::EngineA), ("b", Role::EngineB)];

impl Reader {
    fn new(station: &StationSettings, runtime_dir: &Path, resend: Arc<AtomicBool>, delay_ms: Arc<AtomicU64>) -> Reader {
        let state_dir = station.dir.join("state");
        let ctls: Vec<Option<PathBuf>> = station.outputs.iter().map(|o| ctl_path(runtime_dir, &station.id, &o.name).ok()).collect();
        let ring_paths: Vec<Option<PathBuf>> = ROLES.iter().map(|(_, r)| ring_path(runtime_dir, &station.id, *r).ok()).collect();
        Reader {
            probes: ctls.iter().map(|_| None).collect(),
            ring_probes: ring_paths.iter().map(|_| None).collect(),
            tails: station
                .outputs
                .iter()
                .map(|o| events_path(runtime_dir, &station.id, &o.name).ok().map(|p| LineTail::new(p, MAX_LINE)))
                .collect(),
            engine_tails: ROLES.iter().map(|(role, _)| LineTail::new(aired_engine::engine_events_path(&state_dir, role), MAX_LINE)).collect(),
            ctls,
            ring_paths,
            state_dir,
            first: true,
            since_ns: aired_ring::wall_ns().saturating_sub(START_WINDOW_NS),
            holds_len: None,
            holds: Vec::new(),
            resend,
            delay_ms,
            open_lease: ControlLease::open,
        }
    }

    fn run(&mut self, tx: &Sender<Snapshot>, stop: &AtomicBool) {
        while !stop.load(Ordering::SeqCst) {
            if tx.send(self.pass()).is_err() || !nap(Duration::from_secs(1), stop) {
                return;
            }
        }
    }

    /// One pass over the files.
    fn pass(&mut self) -> Snapshot {
        let delay = self.delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            // TEST ONLY: a disk on which every read takes this long.
            std::thread::sleep(Duration::from_millis(delay));
        }
        let resend = self.resend.swap(false, Ordering::SeqCst);
        let open_lease = self.open_lease;
        let controls = self
            .ctls
            .iter()
            .zip(&mut self.probes)
            .map(|(path, probe)| {
                let path = path.as_ref()?;
                if resend || !probe.as_ref().is_some_and(|p| p.still_at(path)) {
                    *probe = ControlView::open(path);
                    probe.as_ref()?;
                    let view = ControlView::open(path);
                    let lease = open_lease(path);
                    if view.is_none() || lease.is_none() {
                        // Not everything opened: tried again at the next pass (1 s), not only
                        // when the file is replaced.
                        *probe = None;
                    }
                    return view.map(|v| (v, lease));
                }
                None
            })
            .collect();
        let rings = self
            .ring_paths
            .iter()
            .zip(&mut self.ring_probes)
            .map(|(path, probe)| {
                let path = path.as_ref()?;
                if resend || !probe.as_ref().is_some_and(|p| p.still_at(path)) {
                    *probe = RingView::open(path);
                    probe.as_ref()?;
                    let ring = RingView::open(path);
                    if ring.is_none() {
                        *probe = None;
                    }
                    return ring;
                }
                None
            })
            .collect();
        // The stop list: known when the file could be looked at (there or not there) and, if
        // its length changed, read. Timed from before the look.
        let looked = Instant::now();
        let len = match std::fs::metadata(self.state_dir.join(aired_render::COMMANDS_FILE)) {
            Ok(m) => Some(Some(m.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
        };
        let mut known = len.is_some();
        let mut holds = None;
        if let Some(len) = len.filter(|l| *l != self.holds_len) {
            match read_holds(&self.state_dir) {
                Ok(h) => {
                    self.holds = h.clone();
                    self.holds_len = len;
                    holds = Some(h);
                }
                Err(_) => known = false,
            }
        }
        if resend && holds.is_none() {
            holds = Some(self.holds.clone());
        }
        let engines = ROLES.iter().map(|(role, _)| aired_engine::read_status(&self.state_dir, role).map(|s| s.heartbeat_ms)).collect();
        let lines = self.read_events();
        Snapshot { controls, rings, holds, holds_checked_at: known.then_some(looked), resent: resend, engines, lines, taken: Instant::now() }
    }

    /// The new lines of every events file (on the first pass the last part of each, lines of
    /// the last 60 s only; after that every new line, whatever its time: after the clock
    /// steps back they carry times older than the start), in the order they happened.
    fn read_events(&mut self) -> Vec<(Option<usize>, Value)> {
        // Most lines are of other kinds: only these are parsed.
        const WANTED: [&str; 16] = [
            "device_lost",
            "open_failed",
            "log_unreadable",
            "decode_failed",
            "log_list_unreadable",
            "skips_unreadable",
            "commands_unreadable",
            "render_error",
            "first_callback",
            "clock_jump",
            "no_log",
            "item_start",
            "skip_decided",
            "late_state",
            "file_mismatch",
            "stand_in",
        ];
        let first = std::mem::take(&mut self.first);
        let mut lines = Vec::new();
        let mut read = |t: &mut LineTail, from: Option<usize>| {
            let mut sink = |l: &[u8]| lines.push((from, l.to_vec()));
            let _ = if first { t.read_last(START_TAIL_BYTES, &mut sink) } else { t.read_new(&mut sink) };
        };
        for (i, t) in self.tails.iter_mut().enumerate() {
            if let Some(t) = t.as_mut() {
                read(t, Some(i));
            }
        }
        for t in &mut self.engine_tails {
            read(t, None);
        }
        let since = first.then_some(self.since_ns);
        let mut parsed: Vec<(Option<usize>, Value)> = lines
            .into_iter()
            .filter(|(_, line)| {
                let text = String::from_utf8_lossy(line);
                WANTED.iter().any(|k| text.contains(k))
            })
            .filter_map(|(output, line)| serde_json::from_slice::<Value>(&line).ok().map(|v| (output, v)))
            .filter(|(_, v)| since.is_none_or(|since| v["wall_ns"].as_u64().is_none_or(|w| w >= since)))
            .collect();
        // In the order they happened, across files (the engines' `no_log` and `item_start`).
        parsed.sort_by_key(|(_, v)| v["wall_ns"].as_u64().unwrap_or(0));
        parsed
    }
}

// --- the live watch ------------------------------------------------------------------------

/// What outlives a restart of the live watch (it is kept outside the part that can panic):
/// the alarm changes not yet applied, and the deaths seen (so `crash-loop` still clears a
/// minute after the last one).
#[derive(Default)]
pub(crate) struct Carry {
    ops: AlarmOps,
    deaths: HashMap<String, Instant>,
}

struct OutputWatch {
    name: String,
    view: Option<ControlView>,
    lease: Option<ControlLease>,
    /// Its last words were `device_lost` (only chooses the wording of `output-down`).
    device_lost: bool,
    /// Why it last could not open its sound device, if it said.
    open_error: Option<String>,
    /// Its playhead at the last look of `every_second`, and when it was last seen to move.
    last_playhead: Option<u64>,
    moved_at: Option<Instant>,
    /// At the correction's limit since when, and the size of the clock offset (ns) then.
    drift: Option<(Instant, u64)>,
    /// The size of the clock offset at the last look at the limit.
    drift_last: Option<u64>,
    /// `clock-drift` is raised (it then stays until the correction leaves the limit).
    drift_raised: bool,
}

struct EngineWatch {
    role: &'static str,
    /// `engine-a` or `engine-b`.
    label: String,
    ring: Option<RingView>,
    /// Its status record's heartbeat at the reader's last pass.
    heartbeat: Option<u64>,
    down: bool,
}

/// The engines' status records are judged only from a pass this recent (a reader held up by
/// a slow disk must not make running engines look stopped).
const STATUS_FRESH: Duration = Duration::from_secs(3);

struct Live<'c> {
    station: StationSettings,
    started: Instant,
    outputs: Vec<OutputWatch>,
    engines: Vec<EngineWatch>,
    gate: SilenceGate,
    /// The main output's level at each of the last looks, dBFS.
    window: VecDeque<f32>,
    /// While the fallback is forced: the engines' run of audible blocks ahead of the air.
    run: AudibleRun,
    /// The main output's playhead at the last look, and when it last moved.
    last_playhead: Option<u64>,
    moved_at: Option<Instant>,
    holds: Vec<HoldRecord>,
    /// When the reader last looked at the stop list on disk and knew what it holds.
    holds_at: Option<Instant>,
    fallback_since: Option<Instant>,
    /// `on-fallback` was raised for this time on the fallback.
    fallback_raised: bool,
    engine_since: Option<Instant>,
    last_second: Option<Instant>,
    block: Vec<f32>,
    /// The first look's instant: the playhead can be "not yet known" for [`MOVED_WITHIN`]
    /// after it.
    first_look: Option<Instant>,
    /// When the reader's last snapshot was taken.
    snapshot_at: Option<Instant>,
    /// The first snapshot (the mappings) has been taken and the watch resumed.
    resumed: bool,
    /// What this watch last asked of each alarm it keeps level by level (Some(text): held,
    /// None: cleared), so a condition that does not change queues nothing. Empty at a start:
    /// the first judgement of each is always queued.
    reported: HashMap<String, Option<String>>,
    carry: &'c mut Carry,
}

impl<'c> Live<'c> {
    fn new(station: &StationSettings, carry: &'c mut Carry) -> Live<'c> {
        let outputs = station
            .outputs
            .iter()
            .map(|o| OutputWatch {
                name: o.name.clone(),
                view: None,
                lease: None,
                device_lost: false,
                open_error: None,
                last_playhead: None,
                moved_at: None,
                drift: None,
                drift_last: None,
                drift_raised: false,
            })
            .collect();
        let engines = ROLES
            .iter()
            .map(|(role, _)| EngineWatch { role, label: format!("engine-{role}"), ring: None, heartbeat: None, down: false })
            .collect();
        Live {
            gate: SilenceGate::new(station.silence_seconds, station.silence_dbfs),
            station: station.clone(),
            started: Instant::now(),
            outputs,
            engines,
            window: VecDeque::with_capacity(WINDOW),
            run: AudibleRun::default(),
            last_playhead: None,
            moved_at: None,
            holds: Vec::new(),
            holds_at: None,
            fallback_since: None,
            fallback_raised: false,
            engine_since: None,
            last_second: None,
            block: Vec::new(),
            first_look: None,
            snapshot_at: None,
            resumed: false,
            reported: HashMap::new(),
            carry,
        }
    }

    /// Holds `key` with `text`, unless that is what was last asked.
    fn level_hold(&mut self, key: &str, severity: Severity, text: &str) {
        if self.reported.get(key).is_some_and(|r| r.as_deref() == Some(text)) {
            return;
        }
        self.carry.ops.hold(key, severity, text);
        self.reported.insert(key.to_owned(), Some(text.to_owned()));
    }

    /// Clears `key`, unless that is what was last asked.
    fn level_clear(&mut self, key: &str) {
        if self.reported.get(key).is_some_and(Option::is_none) {
            return;
        }
        self.carry.ops.clear(key);
        self.reported.insert(key.to_owned(), None);
    }

    /// Raises `key` (an occurrence: counted) and remembers it is held.
    fn level_raise(&mut self, key: &str, severity: Severity, text: &str) {
        self.carry.ops.raise(key, severity, text);
        self.reported.insert(key.to_owned(), Some(text.to_owned()));
    }

    /// At the start of the live watch (the supervisor's, or again after a panic), once the
    /// reader's first snapshot is in: a lease still in force on an output (a supervisor
    /// restarted within its 5 s) is kept, the watch starting forced; otherwise nothing is
    /// forced and `silence` is cleared. `on-fallback` is cleared: raised afresh if it is still so.
    fn resume(&mut self) {
        let wall = wall_ms();
        let in_force = self.outputs.iter().any(|o| o.lease.as_ref().is_some_and(|l| l.in_force(wall)));
        self.level_clear("on-fallback");
        if in_force && self.station.silence_seconds > 0 {
            self.gate.resume_forced();
            let text = self.silence_text(true);
            self.level_hold("silence", Severity::Critical, &text);
        } else {
            if in_force {
                self.set_leases(0);
            }
            self.level_clear("silence");
        }
    }

    fn run(&mut self, alarms: &Mutex<Alarms>, rx: &Receiver<WatchMsg>, snapshots: &Receiver<Snapshot>, stop: &AtomicBool) {
        while !stop.load(Ordering::SeqCst) {
            let now = Instant::now();
            // The lease first: nothing before it in this turn waits for a lock, a file or a disk.
            self.look(now);
            while let Ok(snapshot) = snapshots.try_recv() {
                self.take(snapshot, now);
            }
            while let Ok(msg) = rx.try_recv() {
                self.message(msg, now);
            }
            if self.last_second.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1)) {
                self.last_second = Some(now);
                self.every_second(now);
            }
            self.apply_ops(alarms);
            std::thread::sleep(LOOK_EVERY);
        }
        // Ending: what is left is applied (waiting for the lock no longer matters).
        self.carry.ops.apply(&mut lock(alarms));
    }

    /// Applies the alarm changes made so far if the alarms' lock is free; else they wait for
    /// the next look, in order.
    fn apply_ops(&mut self, alarms: &Mutex<Alarms>) {
        if self.carry.ops.is_empty() {
            return;
        }
        match alarms.try_lock() {
            Ok(mut a) => self.carry.ops.apply(&mut a),
            Err(TryLockError::Poisoned(p)) => self.carry.ops.apply(&mut p.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
    }

    /// Takes a reader's snapshot: new mappings, the stop list, the engines' status, and the
    /// events lines. The first one resumes the watch (and looks once, renewing a lease in
    /// force) before any events line is taken.
    fn take(&mut self, snapshot: Snapshot, now: Instant) {
        for (o, c) in self.outputs.iter_mut().zip(snapshot.controls) {
            if let Some((view, lease)) = c {
                o.view = Some(view);
                o.lease = lease;
            }
        }
        for (e, r) in self.engines.iter_mut().zip(snapshot.rings) {
            if r.is_some() {
                e.ring = r;
            }
        }
        if let Some(h) = snapshot.holds {
            self.holds = h;
        }
        if let Some(t) = snapshot.holds_checked_at {
            self.holds_at = Some(t);
        }
        for (e, hb) in self.engines.iter_mut().zip(snapshot.engines) {
            e.heartbeat = hb;
        }
        self.snapshot_at = Some(snapshot.taken);
        // Resumed on the first snapshot that carries the mappings (made after this watch
        // asked for them): one made before it, still waiting to be taken after a restart,
        // has no leases to find a force in, and would drop a force in place.
        if !self.resumed && snapshot.resent {
            self.resumed = true;
            self.resume();
            self.look(now);
        }
        for (output, v) in snapshot.lines {
            let kind = v["kind"].as_str().unwrap_or("");
            match output {
                Some(i) => self.output_line(i, kind, &v),
                None => engine_line(&mut self.carry.ops, kind, &v),
            }
        }
    }

    /// The engines' own peak in the blocks from `block` to [`RELEASE_AHEAD_BLOCKS`] past it
    /// (those of them the ring holds): engine A's ring, B's when A's has no fresh writer or
    /// holds none of them. None when neither has any.
    fn engine_peak(&mut self, block: u64) -> Option<f32> {
        let now = wall_ms();
        for e in &self.engines {
            let Some(r) = e.ring.as_ref() else { continue };
            if now.abs_diff(r.writer_heartbeat_ms()) > HEARTBEAT_FRESH_MS {
                continue;
            }
            self.block.resize(r.geometry().block_samples(), 0.0);
            let mut peak = None;
            for b in block..=block + RELEASE_AHEAD_BLOCKS {
                if r.read_block(b, &mut self.block) {
                    let p = self.block.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                    peak = Some(peak.map_or(p, |q: f32| q.max(p)));
                }
            }
            if peak.is_some() {
                return peak;
            }
        }
        None
    }

    /// While the fallback is forced: looks at every block the engines have ready from the
    /// playhead on that was not looked at yet (each once, in order; either engine's ring,
    /// they hold the same audio), and gives the run of audible blocks that counts for a
    /// release ([`AudibleRun::blocks`]). Not forced: nothing is read, 0.
    fn engine_run(&mut self, playhead: u64) -> u32 {
        if !self.gate.forced() {
            self.run.reset();
            return 0;
        }
        let now = wall_ms();
        let threshold = self.station.silence_dbfs;
        let first = self.run.next(playhead, SCAN_AHEAD_BLOCKS);
        'blocks: for b in first..=playhead + SCAN_AHEAD_BLOCKS {
            for e in &self.engines {
                let Some(r) = e.ring.as_ref() else { continue };
                if now.abs_diff(r.writer_heartbeat_ms()) > HEARTBEAT_FRESH_MS {
                    continue;
                }
                self.block.resize(r.geometry().block_samples(), 0.0);
                if r.read_block(b, &mut self.block) {
                    let peak = self.block.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                    self.run.block(b, db(peak) >= threshold);
                    continue 'blocks;
                }
            }
            // Not rendered yet (or no ring): looked at again at the next look.
            break;
        }
        self.run.blocks(playhead)
    }

    /// The `silence` alarm's text for the leases this watch holds.
    /// `playing`: whether the main output is seen to play the fallback (false while a force
    /// has been in place for a look or more and it still plays something else).
    fn silence_text(&self, playing: bool) -> String {
        let opened = self.outputs.iter().filter(|o| o.lease.is_some()).count();
        silence_text(self.station.silence_seconds, opened, self.outputs.len(), playing)
    }

    /// One look at the levels: what the silence gate decides, written to the leases and the
    /// `silence` alarm whatever it is (nothing here returns before that), then `on-fallback`.
    /// Reads only mapped memory.
    fn look(&mut self, now: Instant) {
        let wall = wall_ms();
        let first = *self.first_look.get_or_insert(now);
        let main = self.outputs.first().and_then(|o| o.view.as_ref());
        let levels = main.map(ControlView::levels);
        let alive = main.is_some_and(|v| v.heartbeat_ms() != 0 && wall.abs_diff(v.heartbeat_ms()) <= OBSERVE_HEARTBEAT_MS);
        let playhead = main.and_then(ControlView::playhead_block);
        if let Some(p) = playhead {
            if self.last_playhead.is_some_and(|last| p > last) {
                self.moved_at = Some(now);
            }
            self.last_playhead = Some(p);
        }
        let moving = self.moved_at.is_some_and(|t| now.saturating_duration_since(t) <= MOVED_WITHIN);
        let seen = if !(alive && levels.is_some() && playhead.is_some()) {
            Seen::No
        } else if moving {
            Seen::Yes
        } else if self.moved_at.is_none() && now.saturating_duration_since(first) <= MOVED_WITHIN {
            // Just started: one sample of the playhead is not enough to see it move.
            Seen::NotYetKnown
        } else {
            Seen::No
        };
        let observable = seen == Seen::Yes;
        let (peak_db, engine_peak_db, engine_audible_blocks) = match (observable, levels, playhead) {
            (true, Some((pl, pr, _)), Some(p)) => {
                let engine = self.engine_peak(p).map(db);
                let run = self.engine_run(p);
                if self.window.len() == WINDOW {
                    self.window.pop_front();
                }
                self.window.push_back(if pl.is_nan() || pr.is_nan() { f32::NAN } else { db(pl.max(pr)) });
                let out = if self.window.iter().any(|w| w.is_nan()) {
                    f32::NAN
                } else {
                    self.window.iter().copied().fold(f32::NEG_INFINITY, f32::max)
                };
                // The engines' level is taken as it is now (not over the last second).
                (out, engine, run)
            }
            _ => {
                self.window.clear();
                self.run.reset();
                (f32::NAN, None, 0)
            }
        };
        let source = levels.map(|l| l.2);
        let look = Look {
            stopped: playhead.is_some_and(|p| stopped_at(&self.holds, p)),
            stop_list_fresh: self.holds_at.is_some_and(|t| now.saturating_duration_since(t) <= STOP_LIST_FRESH),
            engine_source: source.is_some_and(is_engine),
            observable: seen,
            peak_db,
            engine_peak_db,
            engine_audible_blocks,
            now,
        };
        let (action, lease) = self.gate.decide(&look);
        match lease {
            LeaseWrite::Renew => self.set_leases(wall + LEASE_MS),
            LeaseWrite::Release => self.set_leases(0),
            LeaseWrite::Leave => {}
        }
        match action {
            SilenceAction::ForceFallback => {
                let text = self.silence_text(true);
                self.level_raise("silence", Severity::Critical, &text);
            }
            SilenceAction::Release => self.level_clear("silence"),
            // Kept true: a lease that opened since, one that no longer opens, or a fallback
            // that has nothing to play (the output then goes on with the silent programme).
            SilenceAction::None if lease == LeaseWrite::Renew => {
                let playing = !observable || source == Some(aired_ring::Source::Fallback as u8);
                let text = self.silence_text(playing);
                self.level_hold("silence", Severity::Critical, &text);
            }
            SilenceAction::None => {}
        }
        self.on_fallback(source.filter(|_| observable), now);
    }

    /// `on-fallback`: the main output (seen playing) on the fallback or silence it was not
    /// forced to. Raised once each time it happens; cleared after 2 s back on an engine. While
    /// the output is not seen playing (None) nothing changes: a flicker is not a new time.
    fn on_fallback(&mut self, source: Option<u8>, now: Instant) {
        let Some(source) = source else { return };
        if is_fallback(source) && !self.gate.forced() {
            self.engine_since = None;
            let since = *self.fallback_since.get_or_insert(now);
            let grace_over = now.saturating_duration_since(self.started) >= START_GRACE;
            if !self.fallback_raised && grace_over && now.saturating_duration_since(since) > ON_FALLBACK_AFTER {
                let text = if source == 4 {
                    "The station is playing silence: neither the engines nor the fallback audio have anything to play."
                } else if self.engines.iter().all(|e| e.down || self.died_lately(&e.label, now)) {
                    "The station is playing its fallback audio because both engines stopped."
                } else {
                    "The station is playing its fallback audio because the engines have no audio for this moment."
                };
                self.level_raise("on-fallback", Severity::Critical, text);
                self.fallback_raised = true;
            }
        } else if is_engine(source) {
            self.fallback_since = None;
            self.fallback_raised = false;
            let since = *self.engine_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= OFF_FALLBACK_AFTER {
                self.level_clear("on-fallback");
            }
        } else {
            self.fallback_since = None;
            self.fallback_raised = false;
            self.engine_since = None;
        }
    }

    /// Whether the process `label` died in the last few seconds (before its heartbeat can
    /// show it).
    fn died_lately(&self, label: &str, now: Instant) -> bool {
        self.carry.deaths.get(label).is_some_and(|t| now.saturating_duration_since(*t) < DIED_LATELY)
    }

    fn set_leases(&self, until_ms: u64) {
        for o in &self.outputs {
            if let Some(l) = &o.lease {
                l.set_force_fallback_until(until_ms);
            }
        }
    }

    /// Once a second, from mapped memory and the reader's last snapshot (no file is read
    /// here): the outputs' heartbeats and clocks, the engines' status, `crash-loop`. Only
    /// changes are queued.
    fn every_second(&mut self, now: Instant) {
        let grace_over = now.saturating_duration_since(self.started) >= START_GRACE;
        let wall = wall_ms();
        // A heartbeat far in the future (the clock was set back) is as stale as an old one.
        let fresh = |hb: u64| hb != 0 && wall.abs_diff(hb) <= HEARTBEAT_FRESH_MS;
        // (key, Some((severity, text)) to hold, None to clear); judged first, asked after.
        let mut asks: Vec<(String, Option<(Severity, String)>)> = Vec::new();
        for (i, o) in self.outputs.iter_mut().enumerate() {
            let key = format!("output-down:{}", o.name);
            let alive = o.view.as_ref().is_some_and(|v| fresh(v.heartbeat_ms()));
            // Playing is judged by the thing itself: the playhead moving. (A heartbeat alone
            // says the process runs, not that it has a sound device open; an events line can
            // be missed, or forgotten when this watch starts again.)
            let playhead = o.view.as_ref().and_then(ControlView::playhead_block);
            if let (Some(before), Some(p)) = (o.last_playhead, playhead) {
                if p != before {
                    o.moved_at = Some(now);
                }
            }
            o.last_playhead = playhead;
            let playing = alive && o.moved_at.is_some_and(|t| now.saturating_duration_since(t) <= PLAYING_WITHIN);
            if playing {
                asks.push((key, None));
            } else if grace_over {
                let (severity, which) = if i == 0 { (Severity::Critical, "main ") } else { (Severity::Warning, "") };
                let text = if !alive {
                    format!("The {which}sound output {} is not running.", o.name)
                } else if o.device_lost {
                    format!("The {which}sound output {} has lost its sound device and is trying to open it again.", o.name)
                } else {
                    let why = o.open_error.as_deref().map(|e| format!(": {e}")).unwrap_or_default();
                    format!("The {which}sound output {} is running but is not playing: it cannot open its sound device{why}.", o.name)
                };
                asks.push((key, Some((severity, text))));
            }
            let (offset_ns, ppm) = o.view.as_ref().map_or((0, 0.0), |v| v.clock());
            let key = format!("clock-drift:{}", o.name);
            if alive && ppm.abs() >= DRIFT_LIMIT_PPM * 0.999 {
                let offset = offset_ns.unsigned_abs();
                let (since, was) = *o.drift.get_or_insert((now, offset));
                let stepped = o.drift_last.is_some_and(|last| offset > last.saturating_add(DRIFT_STEP_NS));
                o.drift_last = Some(offset);
                if stepped && !o.drift_raised {
                    // The clock stepped again while the last step was being caught up with.
                    o.drift = Some((now, offset));
                } else if now.saturating_duration_since(since) >= DRIFT_AFTER {
                    if !o.drift_raised && offset.saturating_add(DRIFT_CLOSING_NS) <= was {
                        // Catching up after a step of the clock: judged again over the next
                        // minute.
                        o.drift = Some((now, offset));
                        asks.push((key, None));
                    } else {
                        // Once raised it stays until the correction leaves the limit: a card
                        // that cannot be held jumps back to the clock every so often, which
                        // must not clear and raise it each time.
                        o.drift_raised = true;
                        let text = format!(
                            "The sound card of output {} runs so far from the computer's clock that it cannot be kept in step (corrected by 0.5 %, the most allowed, for a minute without getting closer).",
                            o.name
                        );
                        asks.push((key, Some((Severity::Warning, text))));
                    }
                }
            } else {
                o.drift = None;
                o.drift_last = None;
                o.drift_raised = false;
                asks.push((key, None));
            }
        }
        // A reader that cannot read (a slow or failing disk) leaves this watch blind: say so.
        let reader_stalled = match self.snapshot_at {
            Some(t) => now.saturating_duration_since(t) > READER_STALLED_AFTER,
            None => now.saturating_duration_since(self.started) > START_GRACE,
        };
        if reader_stalled {
            let text = "The supervisor cannot read the station's files (a slow or failing disk): alarms may be late, and the silence watch cannot switch to the fallback audio.";
            asks.push(("watch-stalled".to_owned(), Some((Severity::Warning, text.to_owned()))));
        } else {
            asks.push(("watch-stalled".to_owned(), None));
        }
        if self.snapshot_at.is_some_and(|t| now.saturating_duration_since(t) <= STATUS_FRESH) {
            for e in &mut self.engines {
                let key = format!("engine-down:{}", e.role);
                let alive = e.heartbeat.is_some_and(fresh);
                e.down = !alive;
                if alive {
                    asks.push((key, None));
                } else if grace_over {
                    let text = format!("Engine {} is not running; the supervisor is starting it again.", e.role.to_uppercase());
                    asks.push((key, Some((Severity::Warning, text))));
                }
            }
        }
        for (label, at) in &self.carry.deaths {
            if now.saturating_duration_since(*at) >= CRASH_LOOP_CLEARS {
                asks.push((format!("crash-loop:{label}"), None));
            }
        }
        for (key, ask) in asks {
            match ask {
                Some((severity, text)) => self.level_hold(&key, severity, &text),
                None => self.level_clear(&key),
            }
        }
    }

    fn output_line(&mut self, i: usize, kind: &str, v: &Value) {
        let o = &mut self.outputs[i];
        match kind {
            "device_lost" => o.device_lost = true,
            "first_callback" => {
                o.device_lost = false;
                o.open_error = None;
            }
            "open_failed" => {
                // Why the sound device could not be opened (its control file or a ring not
                // opening is another matter, with the same kind of line).
                let detail = v["detail"].as_str().unwrap_or("");
                if !detail.is_empty() && !detail.starts_with("control block") && !detail.starts_with("ring") {
                    o.open_error = Some(detail.chars().take(200).collect());
                }
            }
            "clock_jump" => {
                let text = format!(
                    "The computer's clock was changed by more than 5 seconds; output {} jumped to the right place in the programme (heard as a cut).",
                    o.name
                );
                // Every output sees the same step: one occurrence.
                self.carry.ops.hold_for("clock-jump", Severity::Warning, &text, HOUR);
            }
            _ => {}
        }
    }

    // --- the supervisor's events ----------------------------------------------------------

    fn message(&mut self, msg: WatchMsg, now: Instant) {
        match msg {
            WatchMsg::Station(events) => {
                let failed: HashSet<String> = events
                    .iter()
                    .filter_map(|e| match e {
                        StationEvent::RecordFailed { kind, .. } => Some(kind.label()),
                        _ => None,
                    })
                    .collect();
                for ev in &events {
                    self.station_event(ev, &failed, now);
                }
            }
            WatchMsg::Recorder(ev) => recorder_event(&mut self.carry.ops, ev),
        }
    }

    fn station_event(&mut self, ev: &StationEvent, failed: &HashSet<String>, now: Instant) {
        let a = &mut self.carry.ops;
        match ev {
            StationEvent::Started { kind, .. } => {
                a.clear(&format!("unknown-process:{}", kind.label()));
                if !failed.contains(&kind.label()) {
                    a.clear(&format!("record-failed:{}", kind.label()));
                }
            }
            StationEvent::Adopted { kind, .. } => a.clear(&format!("unknown-process:{}", kind.label())),
            StationEvent::Unknown { kind, pid } => {
                let text = format!(
                    "{} may already be running as process {pid}, which this supervisor cannot confirm it started; nothing is started in its place while that process shows signs of life as this station's. Do not end process {pid} without checking what it is: it may not be Aired's.",
                    capitalised(&what(kind))
                );
                // Reported again while it lasts: one occurrence.
                a.hold(&format!("unknown-process:{}", kind.label()), Severity::Critical, &text);
            }
            StationEvent::Died { kind, .. } | StationEvent::HangKilled(kind) => {
                self.carry.deaths.insert(kind.label(), now);
            }
            StationEvent::CrashLoop(kind) => {
                self.carry.deaths.insert(kind.label(), now);
                let text = format!("{} keeps stopping: it stopped three times within a minute.", capitalised(&what(kind)));
                self.level_raise(&format!("crash-loop:{}", kind.label()), Severity::Critical, &text);
            }
            StationEvent::RecordFailed { kind, error, .. } => {
                let text = format!(
                    "The supervisor could not note that it started {} ({error}); a restarted supervisor may not be able to take it over.",
                    what(kind)
                );
                a.raise(&format!("record-failed:{}", kind.label()), Severity::Warning, &text);
            }
            StationEvent::WatchGap { ms, .. } if *ms > STALL_MS => {
                let text = format!(
                    "The supervisor was held up for {} seconds (the computer may have been asleep or overloaded).",
                    ms / 1_000
                );
                a.raise_for("supervisor-stalled", Severity::Warning, &text, Duration::from_secs(600));
            }
            StationEvent::WatchGap { gaps, .. } if *gaps >= crate::procs::SLOW_GAPS => {
                let text = "The supervisor is running slowly: it was held up for over a second several times in the last minute (a slow disk or an overloaded computer). While this lasts it cannot tell a program that has hung from one it was slow to look at, so a hung program is not restarted.";
                a.raise_for("supervisor-stalled", Severity::Warning, text, Duration::from_secs(600));
            }
            StationEvent::LateCommandGaveUp => a.raise_for(
                "late-command",
                Severity::Warning,
                "A command could not be applied cleanly; the engines were not restarted.",
                Duration::from_secs(1800),
            ),
            StationEvent::ClockMovedBack => a.raise_for(
                "clock-moved-back",
                Severity::Warning,
                "The computer's clock moved back. Commands sent just before it moved may take effect later than ones sent after it.",
                Duration::from_secs(3600),
            ),
            StationEvent::LogStart { date, .. } => log_start_alarm(a, date),
            StationEvent::SupervisorError(what) => {
                let text = format!("Part of the supervisor ({what}) failed and carried on.");
                a.raise_for("supervisor-error", Severity::Critical, &text, HOUR);
            }
            // Both are said again every minute while they last; each alarm outlasts two
            // reports and clears itself after the last.
            StationEvent::HangKillWithheld(kind) => {
                let text = format!(
                    "{} has stopped responding and the supervisor could not end it (it cannot confirm the process is its own, or the system refused), so nothing has been started in its place. This needs a person: check what is running before ending anything, since the process may not be Aired's; restarting the computer clears it.",
                    capitalised(&what(kind))
                );
                a.hold_for(&format!("hung-not-killed:{}", kind.label()), Severity::Critical, &text, Duration::from_secs(150));
            }
            StationEvent::StatusUnreadable { kind, secs } => {
                let text = format!(
                    "The supervisor has not been able to read the status of {} for {} seconds, so it cannot tell whether it has hung (it is not restarted meanwhile).",
                    what(kind),
                    secs
                );
                a.hold_for(&format!("status-unreadable:{}", kind.label()), Severity::Warning, &text, Duration::from_secs(150));
            }
            StationEvent::WatchGap { .. } | StationEvent::Restarted(_) => {}
        }
    }
}

/// A log was taken in (dropped in the folder or reloaded): a version taken in can be read, so
/// `log-unreadable:<date>` goes. (A log whose first item has no fixed time needs no alarm: a
/// log with no fixed-time item at all starts at its first item's time, see
/// `docs/engine/log-format.md`.)
fn log_start_alarm(a: &mut impl AlarmSink, date: &str) {
    a.clear(&format!("log-unreadable:{date}"));
}

fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// One line of an engine's events file. Both engines render the same programme and say the
/// same things: what one says while the alarm is active is not counted again.
fn engine_line(a: &mut impl AlarmSink, kind: &str, v: &Value) {
    let item = v["item_id"].as_str().unwrap_or("?");
    let path = v["path"].as_str();
    match kind {
        "no_log" => a.hold("no-log", Severity::Critical, "There is no log for this moment, so the engines have nothing to play."),
        "item_start" => a.clear("no-log"),
        "skip_decided" => {
            let date = v["log_date"].as_str().unwrap_or("");
            let text = format!("Item {item} of the {date} log will be skipped: its audio file made the engines stop twice.");
            a.hold_for(&format!("item-skipped:{item}"), Severity::Warning, &text, HOUR);
        }
        "stand_in" => {
            let file = path.unwrap_or("its audio file");
            let text = format!("The audio file {file} for item {item} is not in the library; a fill file played in its place.");
            a.hold_for(&format!("file-missing:{item}"), Severity::Warning, &text, HOUR);
        }
        "file_mismatch" => {
            let file = path.unwrap_or("its audio file");
            let text = format!(
                "The library's converted copy of {file} for item {item} is missing or cannot be read; the fallback audio played in its place. The library converts the file again within the hour; saving the audio file again does it at once."
            );
            a.hold_for(&format!("file-missing:{item}"), Severity::Warning, &text, HOUR);
        }
        "decode_failed" => {
            let file = path.unwrap_or("its audio file");
            let text = format!(
                "The library's converted copy of {file} for item {item} could not be read to its end; the fallback audio played for the rest of the item."
            );
            a.hold_for(&format!("file-failed:{item}"), Severity::Warning, &text, HOUR);
        }
        "log_unreadable" => {
            let date = v["log_date"].as_str().unwrap_or("?");
            let version = v["version"].as_u64().unwrap_or(0);
            let text = format!(
                "Version {version} of the {date} log cannot be read; the version before it (if there is one) is playing instead. Load the log again (Reload, or save its file again) to repair it."
            );
            a.hold_for(&format!("log-unreadable:{date}"), Severity::Critical, &text, HOUR);
        }
        "log_list_unreadable" | "skips_unreadable" | "commands_unreadable" => {
            let (which, effect) = match kind {
                "log_list_unreadable" => ("the list of loaded logs", "a newly loaded log may not be played"),
                "skips_unreadable" => ("the list of skips", "a skip may not be heard"),
                _ => ("the list of stops", "a Stop or Back to log may not be heard"),
            };
            let reason = v["reason"].as_str().unwrap_or("unknown error");
            let text = format!("An engine cannot read {which} ({reason}); it plays by the one it read before, so {effect}.");
            a.hold_for(&format!("state-unreadable:{kind}"), Severity::Critical, &text, HOUR);
        }
        "render_error" => {
            let error = v["error"].as_str().unwrap_or("unknown error");
            let text = format!("The engines could not look the audio up in the library index ({error}); the fallback audio plays for those moments.");
            a.hold_for("render-error", Severity::Warning, &text, HOUR);
        }
        "late_state" => {
            let text = "A change (a log, a skip, a stop or a resume) arrived after the audio for that moment was ready; for a moment the two engines may have had different audio.";
            a.hold_for("late-state", Severity::Warning, text, HOUR);
        }
        _ => {}
    }
}

/// One event of the record of what aired.
fn recorder_event(a: &mut impl AlarmSink, ev: RecorderEvent) {
    match ev {
        RecorderEvent::Error(e) => {
            a.raise("record-held", Severity::Warning, &format!("The record of what aired is waiting: {e}."));
        }
        RecorderEvent::Recovered => a.clear("record-held"),
        RecorderEvent::Gap { from_block, to_block } => {
            let at = |b: u64| {
                OffsetDateTime::from_unix_timestamp(i64::try_from(b / 100).unwrap_or(0))
                    .ok()
                    .and_then(|t| t.format(&time::format_description::well_known::Rfc3339).ok())
                    .unwrap_or_default()
            };
            let text = format!(
                "The record of what aired has a gap from {} to {}: nothing was recorded for that time.",
                at(from_block),
                at(to_block)
            );
            a.raise_for("record-gap", Severity::Warning, &text, Duration::from_secs(24 * 3_600));
        }
        RecorderEvent::Panicked(e) => {
            let text = format!("Part of the supervisor (the record of what aired) failed and was started again: {e}.");
            a.raise_for("supervisor-error", Severity::Critical, &text, HOUR);
        }
        RecorderEvent::MissingDropped { item_id, title } => {
            let name = title.map_or_else(|| format!("Item {item_id}"), |t| format!("{t} (item {item_id})"));
            let text = format!("{name} was left out: its audio file is not in the library and nothing could stand in for it.");
            a.raise_for(&format!("file-missing:{item_id}"), Severity::Warning, &text, HOUR);
        }
    }
}

/// The `silence` alarm's text: `opened` of the station's `total` outputs could be asked to
/// play the fallback.
fn silence_text(seconds: u32, opened: usize, total: usize, playing: bool) -> String {
    if opened == 0 {
        format!(
            "The station has been silent for {seconds} seconds, and its fallback audio could NOT be switched in: no sound output's control file could be opened (is the sound output running?)."
        )
    } else if opened < total {
        format!(
            "The station was silent for {seconds} seconds, so it is playing its fallback audio until the programme is heard again; but only {opened} of its {total} sound outputs could be switched to it (the others' control files could not be opened)."
        )
    } else if !playing {
        format!(
            "The station has been silent for {seconds} seconds and its fallback audio was switched in, but the fallback has NOTHING TO PLAY (is the fallback player running, and is there audio in the fallback folder?). The station is silent."
        )
    } else {
        format!(
            "The station was silent for {seconds} seconds, so it is playing its fallback audio until the programme is heard again."
        )
    }
}

/// The `store-away` alarm's text: what is wrong, and the way out.
fn store_away_text(waiting: u64) -> String {
    let waiting = match waiting {
        0 => String::new(),
        n => format!(" {n} new or changed audio files are waiting for it."),
    };
    format!(
        "The folder the library keeps its converted audio in (store) holds none of the files the library knows: its drive or share is probably not connected. Nothing new is made ready to play until it is back.{waiting} If the drive was replaced and the old files are gone for good, stop the station, delete its library.sqlite file and start it again: the library then converts every file afresh."
    )
}

/// `disk-low` and `disk-unreadable` from the free space of the store's disk (or why it cannot
/// be read) and whether the library says the disk is full.
fn disk_alarms(a: &mut Alarms, free: Result<u64, String>, disk_full: bool) {
    let free = match free {
        Ok(f) => {
            a.clear("disk-unreadable");
            Some(f)
        }
        Err(e) => {
            let text =
                format!("The free space on the disk for the station's audio cannot be read ({e}), so a full disk would not be noticed.");
            a.hold("disk-unreadable", Severity::Warning, &text);
            None
        }
    };
    if free.is_some_and(|f| f < aired_library::MIN_FREE_BYTES) || disk_full {
        let room = free.map(|f| format!(" ({:.1} GB free)", f as f64 / 1e9)).unwrap_or_default();
        let text = format!("The disk for the station's audio is nearly full{room}; new audio files are not taken in below 2 GB.");
        a.hold("disk-low", Severity::Critical, &text);
    } else if free.is_some_and(|f| f > DISK_OK_BYTES) {
        a.clear("disk-low");
    }
}

/// Writes the alarm history lines and counts waiting in the set, outside its lock (the lock
/// is held only to take them).
fn write_history(alarms: &Mutex<Alarms>) {
    let writes = lock(alarms).take_writes();
    writes.write();
}

// --- the slow watch ------------------------------------------------------------------------

struct Slow {
    station: StationSettings,
    folder: LogFolder,
    ctls: Vec<PathBuf>,
    views: Vec<Option<ControlView>>,
    index: Option<aired_library::Index>,
    last_library: Option<Instant>,
    disk_free: Arc<AtomicU64>,
}

impl Slow {
    fn new(station: &StationSettings, runtime_dir: &Path, disk_free: Arc<AtomicU64>) -> Slow {
        let ctls: Vec<PathBuf> = station.outputs.iter().filter_map(|o| ctl_path(runtime_dir, &station.id, &o.name).ok()).collect();
        Slow {
            folder: LogFolder::new(&station.dir, &station.id),
            views: ctls.iter().map(|_| None).collect(),
            ctls,
            station: station.clone(),
            index: None,
            last_library: None,
            disk_free,
        }
    }

    fn run(&mut self, alarms: &Mutex<Alarms>, stop: &AtomicBool) {
        while !stop.load(Ordering::SeqCst) {
            let now = Instant::now();
            lock(alarms).expire(OffsetDateTime::now_utc());
            write_history(alarms);
            self.logs(alarms);
            if self.last_library.is_none_or(|t| now.saturating_duration_since(t) >= LIBRARY_EVERY) {
                self.last_library = Some(now);
                self.library(alarms);
            }
            write_history(alarms);
            if !nap(Duration::from_secs(1), stop) {
                return;
            }
        }
    }

    fn logs(&mut self, alarms: &Mutex<Alarms>) {
        let now_block = aired_ring::wall_ns() / 10_000_000;
        let (views, ctls) = (&mut self.views, &self.ctls);
        // Asked for each file just before it is published.
        let mut playhead = || furthest_playhead(views, ctls).unwrap_or_else(|| aired_ring::wall_ns() / 10_000_000);
        let events = self.folder.poll_with(now_block, &mut playhead, self.station.lookahead_blocks);
        let starts = self.folder.take_starts();
        if events.is_empty() && starts.is_empty() {
            return;
        }
        let mut a = lock(alarms);
        for (date, _) in starts {
            log_start_alarm(&mut *a, &crate::commands::date_text(date));
        }
        for ev in events {
            let key = format!("log-invalid:{}", ev.file());
            match ev {
                LogFolderEvent::Invalid { file, reason } => {
                    a.raise(&key, Severity::Warning, &format!("The log file {file} was not loaded: {reason}."));
                }
                LogFolderEvent::Published(_) | LogFolderEvent::Unchanged(_) | LogFolderEvent::Gone { .. } => a.clear(&key),
            }
        }
    }

    /// The library's alarms and the disk's. Everything is read first (the index, the status
    /// file, the free space, and a copy of the active keys taken under a short lock); the lock
    /// is then taken again only to apply.
    fn library(&mut self, alarms: &Mutex<Alarms>) {
        let dir = &self.station.dir;
        if self.index.is_none() && dir.join(aired_library::INDEX_FILE).exists() {
            self.index = aired_library::Index::open_ro(dir).ok();
        }
        let rejected = match self.index.as_ref().map(|ix| ix.rejected(REJECTED_LIMIT)) {
            Some(Ok(r)) => Some(r),
            Some(Err(_)) => {
                // Opened again next time (the index may have been replaced).
                self.index = None;
                None
            }
            None => None,
        };
        let disk_full_rows = self.index.as_ref().and_then(|ix| ix.rejected_for(aired_library::DISK_FULL).ok()).unwrap_or(0);
        let status = aired_library::read_status(dir).ok().flatten();
        let store = dir.join(aired_library::STORE_DIR);
        let free = aired_library::free_bytes(if store.is_dir() { &store } else { dir }).map_err(|e| e.to_string());
        self.disk_free.store(free.as_ref().map_or(DISK_FREE_UNKNOWN, |f| *f), Ordering::SeqCst);
        let disk_full = status.is_some_and(|s| s.disk_full > 0) || disk_full_rows > 0;
        let mut raise = Vec::new();
        let mut clear = Vec::new();
        if let Some((rows, count)) = rejected {
            let mut listed = HashSet::new();
            for r in &rows {
                if let aired_library::Status::Rejected(why) = &r.status {
                    let key = format!("file-rejected:{}", r.path);
                    raise.push((key.clone(), format!("The library could not use the audio file {}: {why}.", r.path)));
                    listed.insert(key);
                }
            }
            let active = lock(alarms).keys_with("file-rejected:");
            let all_listed = count <= rows.len() as u64;
            let index = self.index.as_ref();
            clear = rejected_to_clear(&active, &listed, all_listed, |path| match index {
                Some(ix) => ix.lookup(path, u64::MAX).map_err(|e| e.to_string()),
                None => Err("the index is not open".to_owned()),
            });
        }
        let mut a = lock(alarms);
        for (key, text) in &raise {
            a.hold(key, Severity::Warning, text);
        }
        for key in &clear {
            a.clear(key);
        }
        if let Some(s) = status {
            if s.held_removals > 0 {
                let text = format!(
                    "{} audio files disappeared from the audio folder at once; the library keeps them until it is sure they are gone (is a drive or share missing?).",
                    s.held_removals
                );
                a.hold("library-held-removals", Severity::Warning, &text);
            } else {
                a.clear("library-held-removals");
            }
            if s.store_away > 0 || s.store_is_away {
                a.hold("store-away", Severity::Critical, &store_away_text(s.store_away));
            } else {
                a.clear("store-away");
            }
        }
        disk_alarms(&mut a, free, disk_full);
    }
}

/// The furthest playhead of the outputs that are playing (a heartbeat under a second old: a
/// dead output's control file keeps its last playhead for ever), if one is. Opens (again) a
/// control file not mapped yet or replaced.
fn furthest_playhead(views: &mut [Option<ControlView>], ctls: &[PathBuf]) -> Option<u64> {
    for (v, path) in views.iter_mut().zip(ctls) {
        if !v.as_ref().is_some_and(|v| v.still_at(path)) {
            *v = ControlView::open(path);
        }
    }
    let wall = wall_ms();
    views
        .iter()
        .flatten()
        .filter(|v| v.heartbeat_ms() != 0 && wall.abs_diff(v.heartbeat_ms()) <= OBSERVE_HEARTBEAT_MS)
        .filter_map(ControlView::playhead_block)
        .max()
}

/// Which of the `active` `file-rejected:` keys to clear, given the keys `listed` by the newest
/// rejected rows. Everything listed: every other key. Some not listed (over the limit): those
/// whose newest row, looked up, shows the file usable, removed, or waiting for room (the
/// disk's business). A lookup that fails or finds nothing keeps the alarm.
fn rejected_to_clear(
    active: &[String],
    listed: &HashSet<String>,
    all_listed: bool,
    lookup: impl Fn(&str) -> Result<Option<aired_library::Row>, String>,
) -> Vec<String> {
    active
        .iter()
        .filter(|key| !listed.contains(*key))
        .filter(|key| {
            all_listed
                || lookup(&key["file-rejected:".len()..]).ok().flatten().is_some_and(|r| match &r.status {
                    aired_library::Status::Ok => true,
                    aired_library::Status::Rejected(why) => r.is_removed() || why == aired_library::DISK_FULL,
                })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn station(dir: &Path) -> StationSettings {
        let text = format!(
            r#"{{"runtime_dir": "run", "stations": [{{"id": "wtst", "dir": "{}", "outputs": [{{"name": "main", "backend": "null", "device": "x"}}]}}]}}"#,
            dir.join("wtst").display()
        );
        crate::settings::parse(&text, dir).unwrap().stations.remove(0)
    }

    /// The station's file reader, as the watch starts it.
    fn reader_for(st: &StationSettings, dir: &Path) -> Reader {
        // As the watch starts it: asked to hand every mapping over.
        Reader::new(st, &dir.join("run"), Arc::new(AtomicBool::new(true)), Arc::new(AtomicU64::new(0)))
    }

    fn keys(a: &Mutex<Alarms>) -> Vec<String> {
        lock(a).active().into_iter().map(|x| x.key).collect()
    }

    /// A supervisor slow all the time (the third gap of over a second within a minute, none of
    /// them long) raises `supervisor-stalled`: while it lasts no hang is judged.
    #[test]
    fn a_supervisor_slow_all_the_time_raises_supervisor_stalled() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let now = Instant::now();
        for gaps in 1..=2 {
            live.message(WatchMsg::Station(vec![StationEvent::WatchGap { ms: 1_300, gaps }]), now);
            live.apply_ops(&alarms);
            assert_eq!(keys(&alarms), Vec::<String>::new());
        }
        live.message(WatchMsg::Station(vec![StationEvent::WatchGap { ms: 1_300, gaps: 3 }]), now);
        live.apply_ops(&alarms);
        assert_eq!(keys(&alarms), ["supervisor-stalled"]);
        assert!(lock(&alarms).active().iter().any(|a| a.text.contains("running slowly")));
    }

    #[test]
    fn station_events_raise_and_clear_their_alarms() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let now = Instant::now();
        let msg = |v: Vec<StationEvent>| WatchMsg::Station(v);
        live.message(msg(vec![StationEvent::Unknown { kind: Kind::EngineA, pid: 7 }]), now);
        live.apply_ops(&alarms);
        live.message(msg(vec![StationEvent::WatchGap { ms: 4_000, gaps: 1 }]), now);
        live.apply_ops(&alarms);
        assert_eq!(keys(&alarms), ["unknown-process:engine-a"]);
        live.message(msg(vec![StationEvent::WatchGap { ms: 6_000, gaps: 1 }]), now);
        live.apply_ops(&alarms);
        live.message(msg(vec![StationEvent::Adopted { kind: Kind::EngineA, pid: 7 }]), now);
        live.apply_ops(&alarms);
        assert_eq!(keys(&alarms), ["supervisor-stalled"]);
        // A start whose record failed in the same tick keeps its alarm; the next good one clears it.
        let fail = StationEvent::RecordFailed { kind: Kind::Fallback, pid: 9, error: "disk full".into() };
        live.message(msg(vec![StationEvent::Started { kind: Kind::Fallback, pid: 9 }, fail]), now);
        live.apply_ops(&alarms);
        assert!(lock(&alarms).is_active("record-failed:fallback"));
        live.message(msg(vec![StationEvent::Started { kind: Kind::Fallback, pid: 10 }]), now);
        live.apply_ops(&alarms);
        assert!(!lock(&alarms).is_active("record-failed:fallback"));
        // A crash loop clears after a minute without a death.
        live.message(msg(vec![StationEvent::CrashLoop(Kind::EngineB)]), now);
        live.apply_ops(&alarms);
        live.every_second(now + Duration::from_secs(59));
        live.apply_ops(&alarms);
        assert!(lock(&alarms).is_active("crash-loop:engine-b"));
        live.every_second(now + Duration::from_secs(61));
        live.apply_ops(&alarms);
        assert!(!lock(&alarms).is_active("crash-loop:engine-b"));
        // A hang that could not be killed, and a status that cannot be read: said, and held
        // (one occurrence) while the supervisor repeats them; each clears itself after.
        for _ in 0..2 {
            live.message(msg(vec![StationEvent::HangKillWithheld(Kind::EngineA)]), now);
            live.message(msg(vec![StationEvent::StatusUnreadable { kind: Kind::EngineB, secs: 60 }]), now);
            live.apply_ops(&alarms);
        }
        let held: Vec<(String, u32, Severity)> = lock(&alarms)
            .active()
            .into_iter()
            .filter(|a| a.key.starts_with("hung-not-killed") || a.key.starts_with("status-unreadable"))
            .map(|a| (a.key, a.count, a.severity))
            .collect();
        assert_eq!(
            held,
            [("hung-not-killed:engine-a".to_owned(), 1, Severity::Critical), ("status-unreadable:engine-b".to_owned(), 1, Severity::Warning)]
        );
        lock(&alarms).expire(OffsetDateTime::now_utc() + Duration::from_secs(151));
        assert!(!lock(&alarms).is_active("hung-not-killed:engine-a") && !lock(&alarms).is_active("status-unreadable:engine-b"));
    }

    #[test]
    fn recorder_events_raise_and_clear_their_alarms() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Alarms::open(dir.path(), None);
        recorder_event(&mut a, RecorderEvent::Error("the library index cannot be opened".into()));
        assert!(a.active()[0].text.contains("library index"));
        recorder_event(&mut a, RecorderEvent::Recovered);
        assert!(a.active().is_empty());
        recorder_event(&mut a, RecorderEvent::MissingDropped { item_id: "i3".into(), title: Some("Song 3".into()) });
        let active = a.active();
        assert_eq!(active[0].key, "file-missing:i3");
        assert!(active[0].text.starts_with("Song 3 (item i3) was left out"), "{}", active[0].text);
    }

    #[test]
    fn events_files_are_read_in_time_order_from_the_last_minute() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let state = st.dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let alarms = Mutex::new(Alarms::open(&state, Some("wtst")));
        let now_ns = aired_ring::wall_ns();
        let line = |ns: u64, kind: &str| format!("{{\"wall_ns\":{ns},\"block\":1,\"kind\":\"{kind}\",\"item_id\":\"x\"}}\n");
        let write = |role: &str, text: String| {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(aired_engine::engine_events_path(&state, role))
                .unwrap();
            f.write_all(text.as_bytes()).unwrap();
        };
        // Older than a minute: not read.
        write("a", line(now_ns - 120_000_000_000, "skip_decided"));
        // A said there was no log, then started an item; B's `no_log` came between the two.
        write("a", line(now_ns - 3_000_000_000, "no_log") + &line(now_ns - 1_000_000_000, "item_start"));
        write("b", line(now_ns - 2_000_000_000, "no_log"));
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        assert!(keys(&alarms).is_empty(), "{:?}", keys(&alarms));
        write("b", line(aired_ring::wall_ns(), "late_state"));
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        assert_eq!(keys(&alarms), ["late-state"]);
    }

    /// A control file for the station's main output, as the output makes it.
    fn main_control(dir: &Path) -> aired_ring::ControlBlock {
        let path = ctl_path(&dir.join("run"), "wtst", "main").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        aired_ring::ControlBlock::open(&path).unwrap()
    }

    fn count(a: &Mutex<Alarms>, key: &str) -> Option<u32> {
        lock(a).active().into_iter().find(|x| x.key == key).map(|x| x.count)
    }

    #[test]
    fn events_after_the_clock_steps_back_are_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let state = st.dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let alarms = Mutex::new(Alarms::open(&state, Some("wtst")));
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        // The clock was stepped back two minutes: new lines carry older times than the start.
        let back = aired_ring::wall_ns() - 120_000_000_000;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(aired_engine::engine_events_path(&state, "a"))
            .unwrap();
        writeln!(f, "{{\"wall_ns\":{back},\"block\":1,\"kind\":\"no_log\"}}").unwrap();
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        assert_eq!(keys(&alarms), ["no-log"]);
        writeln!(f, "{{\"wall_ns\":{},\"block\":2,\"kind\":\"item_start\",\"item_id\":\"x\"}}", back + 1).unwrap();
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        assert!(keys(&alarms).is_empty(), "{:?}", keys(&alarms));
    }

    #[test]
    fn a_restarted_live_watch_clears_what_it_cannot_still_be_doing() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        lock(&alarms).raise("silence", Severity::Critical, "silent");
        lock(&alarms).raise("on-fallback", Severity::Critical, "on the fallback");
        // After a panic the watch starts again 10 s later: its lease has run out.
        let _c = main_control(dir.path());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        assert!(!live.gate.forced());
        assert!(keys(&alarms).is_empty(), "{:?}", keys(&alarms));
    }

    #[test]
    fn a_lease_in_force_at_start_is_kept_until_the_output_is_judged() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let c = main_control(dir.path());
        c.set_force_fallback_until(wall_ms() + 4_000);
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        // Resumed forced, then judged at the first look: the output has no heartbeat, so it
        // cannot be judged and the force ends at once.
        assert!(!c.force_fallback(wall_ms()));
        assert!(!live.gate.forced());
        assert!(!lock(&alarms).is_active("silence"));
        let mut a = lock(&alarms);
        a.flush();
        let silence: Vec<String> = std::fs::read_to_string(a.history_path())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|v| v["key"] == "silence")
            .map(|v| v["event"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(silence, ["raised", "cleared"]);
    }

    /// Looks every 100 ms for `n` looks from `t`, the output alive, its playhead moving (or not)
    /// and its source and level as given. The instant after the last look.
    fn looks(live: &mut Live, alarms: &Mutex<Alarms>, c: &aired_ring::ControlBlock, t: Instant, n: u32, source: u8, peak: f32, moving: bool) -> Instant {
        for k in 0..n {
            c.heartbeat();
            c.publish_levels(peak, peak, source);
            // From this control file's own playhead (a counter shared by the tests would let
            // one test's looks move another's "stuck" playhead).
            let at = c.snapshot().map_or(1_000, |s| s.playhead_block);
            let block = if moving { at + 10 } else { at };
            c.publish(block, aired_ring::wall_ns());
            // The reader looks at the stop list every second.
            live.holds_at = Some(t + LOOK_EVERY * k);
            live.look(t + LOOK_EVERY * k);
            live.apply_ops(alarms);
        }
        t + LOOK_EVERY * n
    }

    #[test]
    fn on_fallback_is_counted_once_per_time_it_happens() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let c = main_control(dir.path());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let t0 = Instant::now();
        live.started = t0 - START_GRACE;
        let t = looks(&mut live, &alarms, &c, t0, 30, 3, 0.5, true);
        assert_eq!(count(&alarms, "on-fallback"), Some(1));
        // Back on an engine for 1 s (not long enough to clear), then the fallback again.
        let t = looks(&mut live, &alarms, &c, t, 10, 1, 0.5, true);
        let t = looks(&mut live, &alarms, &c, t, 30, 3, 0.5, true);
        assert_eq!(count(&alarms, "on-fallback"), Some(2));
        looks(&mut live, &alarms, &c, t, 30, 1, 0.5, true);
        assert_eq!(count(&alarms, "on-fallback"), None);
    }

    #[test]
    fn a_stuck_output_is_not_silence_a_playing_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let c = main_control(dir.path());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let t0 = Instant::now();
        // Alive, an engine its source, silent: but its playhead does not move.
        let after = Duration::from_secs(u64::from(st.silence_seconds) + 5);
        let n = (after.as_millis() / LOOK_EVERY.as_millis()) as u32;
        let t = looks(&mut live, &alarms, &c, t0, n, 1, 0.0, false);
        assert!(!lock(&alarms).is_active("silence"));
        assert!(!c.force_fallback(wall_ms()));
        // Playing: silence forces the fallback through the lease.
        looks(&mut live, &alarms, &c, t, n, 1, 0.0, true);
        assert_eq!(count(&alarms, "silence"), Some(1));
        assert!(c.force_fallback(wall_ms()));
        // This output went on playing the (silent) engine for 5 s after the lease: the
        // fallback had nothing to play, and the alarm says so.
        assert!(lock(&alarms).active()[0].text.contains("NOTHING TO PLAY"), "{:?}", lock(&alarms).active());
        // Once it plays the fallback, the alarm says that instead (still the same alarm).
        looks(&mut live, &alarms, &c, t + LOOK_EVERY * n, 15, 3, 0.5, true);
        assert_eq!(count(&alarms, "silence"), Some(1));
        assert!(lock(&alarms).active()[0].text.contains("playing its fallback"), "{:?}", lock(&alarms).active());
    }

    #[test]
    fn the_silence_text_says_when_the_fallback_could_not_be_switched_in() {
        assert!(silence_text(20, 2, 2, true).contains("so it is playing its fallback audio"));
        // Switched in, but the output is seen to play something else: it says so.
        let nothing = silence_text(20, 2, 2, false);
        assert!(nothing.contains("NOTHING TO PLAY") && !nothing.contains("is playing its fallback"), "{nothing}");
        let none = silence_text(20, 0, 2, true);
        assert!(none.contains("could NOT be switched in") && !none.contains("is playing its fallback"), "{none}");
        assert!(none.contains("control file"), "{none}");
        assert!(silence_text(20, 1, 2, true).contains("1 of its 2 sound outputs"));
    }

    #[test]
    fn disk_low_and_unreadable_never_stick() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Alarms::open(dir.path(), None);
        const GB: u64 = 1_000_000_000;
        disk_alarms(&mut a, Ok(GB), false);
        assert!(a.is_active("disk-low"));
        for _ in 0..3 {
            disk_alarms(&mut a, Err("permission denied".into()), false);
        }
        assert!(a.is_active("disk-unreadable") && a.is_active("disk-low"));
        assert_eq!(a.active().iter().find(|x| x.key == "disk-unreadable").unwrap().count, 1);
        assert_eq!(a.active().iter().find(|x| x.key == "disk-low").unwrap().count, 1);
        // Between 2 and 3 GB: readable again, still low.
        disk_alarms(&mut a, Ok(2_500 * 1_024 * 1_024), false);
        assert!(!a.is_active("disk-unreadable") && a.is_active("disk-low"));
        disk_alarms(&mut a, Err("gone".into()), false);
        disk_alarms(&mut a, Ok(5 * GB), false);
        assert!(a.active().is_empty(), "{:?}", a.active());
        // The library says the disk is full: low whatever the free space reads.
        disk_alarms(&mut a, Ok(5 * GB), true);
        assert!(a.is_active("disk-low"));
    }

    /// `store-away` says what is wrong and the way out, with or without a file waiting.
    #[test]
    fn the_store_away_alarm_says_the_way_out() {
        let none = store_away_text(0);
        assert!(none.contains("not connected") && none.contains("library.sqlite"), "{none}");
        assert!(!none.contains("waiting"), "{none}");
        assert!(store_away_text(3).contains("3 new or changed audio files are waiting"));
    }

    /// The station's main output and engine A, played by a thread as the real ones would:
    /// alive, an engine on air, silent, the playhead moving with the wall clock. It notes
    /// whether a lease, once in force, ever ran out.
    struct FakeOutput {
        stop: Arc<AtomicBool>,
        forced: Arc<AtomicBool>,
        lapsed: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl FakeOutput {
        fn start(dir: &Path) -> FakeOutput {
            FakeOutput::start_with(dir, Arc::new(AtomicBool::new(true)))
        }

        /// Silent while `quiet`, else at -6 dBFS (its level and engine A's audio).
        fn start_with(dir: &Path, quiet: Arc<AtomicBool>) -> FakeOutput {
            let c = main_control(dir);
            let ring = ring_path(&dir.join("run"), "wtst", Role::EngineA).unwrap();
            let g = aired_ring::Geometry::program(48_000);
            let mut w = aired_ring::RingWriter::open(&ring, g).unwrap();
            let (stop, forced, lapsed) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
            let (st, fo, la) = (stop.clone(), forced.clone(), lapsed.clone());
            let thread = std::thread::spawn(move || {
                let silent = vec![0.0f32; g.block_samples()];
                let loud = vec![0.5f32; g.block_samples()];
                while !st.load(Ordering::SeqCst) {
                    let block = aired_ring::wall_ns() / 10_000_000;
                    let level = if quiet.load(Ordering::SeqCst) { 0.0 } else { 0.5 };
                    w.write_block(block, if level == 0.0 { &silent } else { &loud });
                    w.heartbeat();
                    c.heartbeat();
                    c.publish_levels(level, level, 1);
                    c.publish(block, aired_ring::wall_ns());
                    if c.force_fallback(wall_ms()) {
                        fo.store(true, Ordering::SeqCst);
                    } else if fo.load(Ordering::SeqCst) {
                        la.store(true, Ordering::SeqCst);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
            FakeOutput { stop, forced, lapsed, thread: Some(thread) }
        }
    }

    impl Drop for FakeOutput {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn quick_station(dir: &Path) -> StationSettings {
        let text = format!(
            r#"{{"runtime_dir": "run", "stations": [{{"id": "wtst", "dir": "{}", "silence_seconds": 1, "outputs": [{{"name": "main", "backend": "null", "device": "x"}}]}}]}}"#,
            dir.join("wtst").display()
        );
        crate::settings::parse(&text, dir).unwrap().stations.remove(0)
    }

    fn wait(timeout: Duration, f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + timeout;
        while !f() {
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// A whole watch (its three threads) for `st`, and its stop flag.
    fn start_watch(st: &StationSettings, dir: &Path) -> (Watch, &'static AtomicBool) {
        let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        (Watch::start(st, &dir.join("run"), stop), stop)
    }

    /// The history's (event, key) lines, `silence` left out.
    fn history_of(alarms: &Mutex<Alarms>) -> Vec<(String, String)> {
        let path = lock(alarms).history_path().to_path_buf();
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .map(|v| (v["event"].as_str().unwrap().to_owned(), v["key"].as_str().unwrap().to_owned()))
            .filter(|(_, k)| k != "silence")
            .collect()
    }

    /// The alarms held up by another thread for 6 s, and the history written to a disk that
    /// takes 2 s a write, while the watch forces the fallback: the lease keeps being renewed,
    /// and the alarm changes made meanwhile land afterwards, in order.
    #[test]
    fn the_lease_is_renewed_while_the_alarms_are_held_up() {
        let dir = tempfile::tempdir().unwrap();
        let st = quick_station(dir.path());
        let out = FakeOutput::start(dir.path());
        let (watch, stop) = start_watch(&st, dir.path());
        let alarms = watch.alarms.clone();
        lock(&alarms).set_write_delay(Duration::from_secs(2));
        let forced = wait(Duration::from_secs(10), || out.forced.load(Ordering::SeqCst));
        if !forced {
            stop.store(true, Ordering::SeqCst);
        }
        assert!(forced, "the silence was never forced");
        {
            let _held = lock(&alarms);
            watch.station_events(&[StationEvent::Unknown { kind: Kind::EngineA, pid: 7 }]);
            std::thread::sleep(Duration::from_millis(300));
            watch.station_events(&[StationEvent::Adopted { kind: Kind::EngineA, pid: 7 }]);
            std::thread::sleep(Duration::from_millis(300));
            watch.station_events(&[StationEvent::CrashLoop(Kind::EngineB)]);
            std::thread::sleep(Duration::from_millis(5_400));
        }
        let applied = wait(Duration::from_secs(3), || lock(&alarms).is_active("crash-loop:engine-b"));
        // And while the slow disk writes what that made.
        std::thread::sleep(Duration::from_secs(3));
        stop.store(true, Ordering::SeqCst);
        watch.join();
        let lapsed = out.lapsed.load(Ordering::SeqCst);
        drop(out);
        assert!(!lapsed, "the lease ran out while the alarms were held up");
        assert!(applied, "{:?}", keys(&alarms));
        let want = [("raised", "unknown-process:engine-a"), ("cleared", "unknown-process:engine-a"), ("raised", "crash-loop:engine-b")];
        assert_eq!(history_of(&alarms), want.map(|(e, k)| (e.to_owned(), k.to_owned())));
    }

    /// Every file read of the watch takes 8 s (a slow or hung state disk) while it forces the
    /// fallback: the lease stays in force for 20 s.
    #[test]
    fn a_slow_disk_never_holds_up_the_lease() {
        let dir = tempfile::tempdir().unwrap();
        let st = quick_station(dir.path());
        let out = FakeOutput::start(dir.path());
        let (watch, stop) = start_watch(&st, dir.path());
        let forced = wait(Duration::from_secs(10), || out.forced.load(Ordering::SeqCst));
        if forced {
            watch.set_read_delay(Duration::from_secs(8));
            std::thread::sleep(Duration::from_secs(20));
        }
        let lapsed = out.lapsed.load(Ordering::SeqCst);
        let still = out.forced.load(Ordering::SeqCst);
        stop.store(true, Ordering::SeqCst);
        watch.join();
        drop(out);
        assert!(forced, "the silence was never forced");
        assert!(still && !lapsed, "the lease ran out while the disk was slow");
    }

    /// A live watch that panics loses none of its queued alarm changes, and the next one
    /// still clears `crash-loop` a minute after the last death.
    #[test]
    fn a_restarted_live_watch_carries_its_changes_and_deaths() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let mut carry = Carry::default();
        let t0 = Instant::now();
        let held = lock(&alarms);
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let mut live = Live::new(&st, &mut carry);
            live.message(WatchMsg::Station(vec![StationEvent::CrashLoop(Kind::EngineB)]), t0);
            live.apply_ops(&alarms);
            panic!("a test panic in the live watch");
        }));
        drop(held);
        assert!(panicked.is_err());
        let mut live = Live::new(&st, &mut carry);
        live.apply_ops(&alarms);
        assert!(lock(&alarms).is_active("crash-loop:engine-b"), "the queued raise was lost");
        live.every_second(t0 + Duration::from_secs(59));
        live.apply_ops(&alarms);
        assert!(lock(&alarms).is_active("crash-loop:engine-b"));
        live.every_second(t0 + Duration::from_secs(61));
        live.apply_ops(&alarms);
        assert!(!lock(&alarms).is_active("crash-loop:engine-b"), "crash-loop stuck after a restart");
    }

    /// What lasts queues one change, not one a second.
    #[test]
    fn conditions_that_last_queue_only_changes() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let mut carry = Carry::default();
        let mut live = Live::new(&st, &mut carry);
        let t0 = Instant::now();
        live.started = t0 - START_GRACE;
        // The output is not running (no control file), its clock is not drifting, and the
        // file reader has handed nothing over yet.
        live.every_second(t0);
        assert_eq!(live.carry.ops.len(), 3, "output-down held, clock-drift and watch-stalled cleared, once each");
        // A second later the reader counts as stalled: one more change.
        live.every_second(t0 + Duration::from_secs(1));
        let first = live.carry.ops.len();
        assert_eq!(first, 4, "watch-stalled held");
        for k in 2..10 {
            live.every_second(t0 + Duration::from_secs(k));
        }
        assert_eq!(live.carry.ops.len(), first, "queued again while nothing changed");
    }

    /// The main output and engine A as a test drives them look by look. The engine renders
    /// as a real one does: every block, 300 ms ahead of the playhead.
    struct Driven {
        c: aired_ring::ControlBlock,
        w: aired_ring::RingWriter,
        block: u64,
        /// The next block engine A has not rendered.
        next: u64,
    }

    /// How far ahead of the playhead `Driven`'s engine renders.
    const DRIVEN_AHEAD: u64 = 30;

    impl Driven {
        fn new(dir: &Path) -> Driven {
            let c = main_control(dir);
            let ring = ring_path(&dir.join("run"), "wtst", Role::EngineA).unwrap();
            let w = aired_ring::RingWriter::open(&ring, aired_ring::Geometry::program(48_000)).unwrap();
            // Running, as when the watch starts.
            let block = aired_ring::wall_ns() / 10_000_000;
            c.heartbeat();
            c.publish(block, aired_ring::wall_ns());
            Driven { c, w, block, next: block }
        }

        /// `n` looks 100 ms apart from `t`: the output alive (or not), its playhead moving (or
        /// not), playing `source` at `out`, while the engine renders what it has not yet
        /// rendered up to 300 ms ahead of the playhead at `engine` (peak). The instant after
        /// the last look.
        #[allow(clippy::too_many_arguments)]
        fn looks(&mut self, live: &mut Live, alarms: &Mutex<Alarms>, t: Instant, n: u32, alive: bool, moving: bool, source: u8, out: f32, engine: f32) -> Instant {
            self.looks_with(live, alarms, t, n, alive, moving, source, out, &|_| engine)
        }

        /// [`Driven::looks`] with the engine's level given block by block.
        #[allow(clippy::too_many_arguments)]
        fn looks_with(&mut self, live: &mut Live, alarms: &Mutex<Alarms>, t: Instant, n: u32, alive: bool, moving: bool, source: u8, out: f32, engine: &dyn Fn(u64) -> f32) -> Instant {
            let len = aired_ring::Geometry::program(48_000).block_samples();
            for k in 0..n {
                if moving {
                    self.block += 10;
                }
                while self.next < self.block + DRIVEN_AHEAD {
                    self.w.write_block(self.next, &vec![engine(self.next); len]);
                    self.next += 1;
                }
                self.w.heartbeat();
                if alive {
                    self.c.heartbeat();
                }
                self.c.publish_levels(out, out, source);
                self.c.publish(self.block, aired_ring::wall_ns());
                live.holds_at = Some(t + LOOK_EVERY * k);
                live.look(t + LOOK_EVERY * k);
                live.apply_ops(alarms);
            }
            t + LOOK_EVERY * n
        }
    }

    #[test]
    fn a_lease_in_force_at_start_is_kept_while_the_output_plays_until_the_programme_is_heard() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let mut d = Driven::new(dir.path());
        d.c.set_force_fallback_until(wall_ms() + 4_000);
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        // The output plays the fallback (its source while forced); the engines are still silent.
        let t = d.looks(&mut live, &alarms, Instant::now(), 30, true, true, 3, 0.5, 0.0);
        assert!(live.gate.forced(), "released though the output plays and the programme is silent");
        assert!(lock(&alarms).is_active("silence"));
        assert!(d.c.force_fallback(wall_ms() + 4_500), "the lease was not renewed");
        // The programme is back: the engine renders it from here on, 300 ms ahead of the air.
        // Nothing is released while its first block is more than a look away from the air...
        let back = d.next;
        let t = d.looks(&mut live, &alarms, t, 1, true, true, 3, 0.5, 0.5);
        assert!(live.gate.forced(), "released {} blocks before the sound", back - d.block);
        // ...and it is at the look that finds it within 100 ms of the air: the fallback is
        // gone as the sound reaches the air, not after it.
        d.looks(&mut live, &alarms, t, 1, true, true, 3, 0.5, 0.5);
        assert!(!live.gate.forced());
        assert!((d.block..=d.block + 10).contains(&back), "released {} blocks from the sound", back as i64 - d.block as i64);
        assert!(!d.c.force_fallback(wall_ms()));
        assert!(!lock(&alarms).is_active("silence"));
    }

    /// A single loud block, a click of a few blocks, or a short sound whose end the engines
    /// have already rendered is not the programme coming back: the fallback is held through
    /// all of them, with no dead air at all.
    #[test]
    fn a_click_or_a_short_sound_in_a_silence_never_lets_the_fallback_go() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let mut d = Driven::new(dir.path());
        d.c.set_force_fallback_until(wall_ms() + 4_000);
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        let mut t = d.looks(&mut live, &alarms, Instant::now(), 10, true, true, 3, 0.5, 0.0);
        assert!(live.gate.forced());
        // One loud block, then 30 ms, 90 ms and 190 ms of sound, each followed by silence.
        for blocks in [1u64, 3, 9, 19] {
            let from = d.next + 5;
            let level = move |b: u64| if (from..from + blocks).contains(&b) { 0.5 } else { 0.0 };
            for _ in 0..12 {
                t = d.looks_with(&mut live, &alarms, t, 1, true, true, 3, 0.5, &level);
                assert!(live.gate.forced(), "a sound of {blocks} blocks released the fallback");
                assert!(d.c.force_fallback(wall_ms() + 3_000), "the lease lapsed");
            }
        }
        assert!(lock(&alarms).is_active("silence"));
    }

    #[test]
    fn a_lease_in_force_at_start_ends_when_the_playhead_never_moves() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let mut d = Driven::new(dir.path());
        d.c.set_force_fallback_until(wall_ms() + 4_000);
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        live.apply_ops(&alarms);
        let t0 = Instant::now();
        // A fresh heartbeat but a stuck playhead: not yet known for 500 ms, kept meanwhile.
        let t = d.looks(&mut live, &alarms, t0, 5, true, false, 3, 0.5, 0.0);
        assert!(live.gate.forced() && d.c.force_fallback(wall_ms()), "released before 500 ms");
        d.looks(&mut live, &alarms, t, 2, true, false, 3, 0.5, 0.0);
        assert!(!live.gate.forced());
        assert!(!d.c.force_fallback(wall_ms()));
        assert!(!lock(&alarms).is_active("silence"));
    }

    #[test]
    fn a_flicker_of_the_output_is_not_a_new_time_on_the_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let mut d = Driven::new(dir.path());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let t0 = Instant::now();
        live.started = t0 - START_GRACE;
        let t = d.looks(&mut live, &alarms, t0, 30, true, true, 3, 0.5, 0.0);
        assert_eq!(count(&alarms, "on-fallback"), Some(1));
        // Its playhead stops for a second (not seen playing), then it plays the fallback on.
        let t = d.looks(&mut live, &alarms, t, 10, true, false, 3, 0.5, 0.0);
        d.looks(&mut live, &alarms, t, 30, true, true, 3, 0.5, 0.0);
        assert_eq!(count(&alarms, "on-fallback"), Some(1));
    }

    fn text_of(a: &Mutex<Alarms>, key: &str) -> Option<String> {
        lock(a).active().into_iter().find(|x| x.key == key).map(|x| x.text)
    }

    /// `n` seconds of `every_second` from `t`, the output's heartbeat fresh; its playhead
    /// moves when `moving`. The instant after the last.
    fn seconds(live: &mut Live, alarms: &Mutex<Alarms>, c: &aired_ring::ControlBlock, t: Instant, n: u64, moving: bool) -> Instant {
        for k in 0..n {
            c.heartbeat();
            if moving {
                let at = c.snapshot().map_or(5_000, |s| s.playhead_block);
                c.publish(at + 100, aired_ring::wall_ns());
            }
            live.every_second(t + Duration::from_secs(k));
            live.apply_ops(alarms);
        }
        t + Duration::from_secs(n)
    }

    /// An output that runs (a fresh heartbeat) but has never opened its sound device publishes
    /// no playhead: `output-down` must be held, saying so, not cleared by the heartbeat.
    #[test]
    fn an_output_that_runs_but_does_not_play_is_down() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let c = main_control(dir.path());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let t0 = Instant::now();
        live.started = t0 - START_GRACE;
        // Why it cannot open the device, from its events file.
        live.output_line(0, "open_failed", &serde_json::json!({"kind": "open_failed", "detail": "cpal: no device matches \"USB Audio\""}));
        let t = seconds(&mut live, &alarms, &c, t0, 3, false);
        let text = text_of(&alarms, "output-down:main").expect("no output-down while nothing plays");
        assert!(text.contains("running but is not playing") && text.contains("no device matches"), "{text}");
        // It opens the device and plays: cleared (on the second look: one sample of the
        // playhead does not show it moving).
        live.output_line(0, "first_callback", &serde_json::json!({"kind": "first_callback"}));
        let t = seconds(&mut live, &alarms, &c, t, 3, true);
        assert_eq!(text_of(&alarms, "output-down:main"), None);
        // The device goes: the playhead stops, the heartbeat goes on.
        live.output_line(0, "device_lost", &serde_json::json!({"kind": "device_lost"}));
        seconds(&mut live, &alarms, &c, t, 5, false);
        let text = text_of(&alarms, "output-down:main").expect("no output-down after the device was lost");
        assert!(text.contains("lost its sound device"), "{text}");
    }

    /// A watch started (again) long after the device was lost has seen no `device_lost` line
    /// (only the last minute of events is read): the stale playhead alone must hold the alarm.
    #[test]
    fn a_new_watch_holds_output_down_for_an_output_that_stopped_playing_long_ago() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let c = main_control(dir.path());
        c.publish(123_456, aired_ring::wall_ns());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let t0 = Instant::now();
        live.started = t0 - START_GRACE;
        seconds(&mut live, &alarms, &c, t0, 4, false);
        assert!(text_of(&alarms, "output-down:main").is_some_and(|t| t.contains("not playing")));
    }

    /// `n` seconds at the correction's limit, the clock offset going from `from_ms` by
    /// `step_ms` a second.
    fn at_the_limit(live: &mut Live, alarms: &Mutex<Alarms>, c: &aired_ring::ControlBlock, t: Instant, n: u64, from_ms: i64, step_ms: i64) -> Instant {
        for k in 0..n {
            c.heartbeat();
            c.publish_clock((from_ms + step_ms * k as i64) * 1_000_000, -5_000.0);
            live.every_second(t + Duration::from_secs(k));
            live.apply_ops(alarms);
        }
        t + Duration::from_secs(n)
    }

    /// The output catching up with a step of the computer's clock runs at the limit for a
    /// while (0.5 s: 100 s), its offset closing by 5 ms every second. That is not a sound card
    /// that cannot be held: no `clock-drift`.
    #[test]
    fn catching_up_with_a_clock_step_is_not_clock_drift() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let c = main_control(dir.path());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let t0 = Instant::now();
        let t = at_the_limit(&mut live, &alarms, &c, t0, 100, 500, -5);
        assert_eq!(text_of(&alarms, "clock-drift:main"), None);
        // The clock steps again, by a second the other way, before the correction has left
        // the limit: three more minutes of catching up, still not a card that cannot be held.
        at_the_limit(&mut live, &alarms, &c, t, 190, -1_000, 5);
        assert_eq!(text_of(&alarms, "clock-drift:main"), None);
    }

    /// At the limit for a minute with the offset not closing (or growing): the card cannot be
    /// held. Raised; it stays while the correction is at the limit, also when the output
    /// jumps back to the clock (offset 0) and drifts off again; cleared when it leaves it.
    #[test]
    fn a_card_that_cannot_be_held_is_clock_drift() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let c = main_control(dir.path());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        let t0 = Instant::now();
        let t = at_the_limit(&mut live, &alarms, &c, t0, 60, 100, 1);
        assert_eq!(text_of(&alarms, "clock-drift:main"), None, "before a minute");
        let t = at_the_limit(&mut live, &alarms, &c, t, 2, 160, 1);
        assert!(text_of(&alarms, "clock-drift:main").is_some(), "the offset grew for a minute at the limit");
        // It jumped to the clock (5 s reached): the offset is 0 again, the correction still
        // at the limit. Not cleared.
        let t = at_the_limit(&mut live, &alarms, &c, t, 130, 0, 1);
        assert_eq!(count(&alarms, "clock-drift:main"), Some(1), "cleared and raised again by a jump");
        // The correction leaves the limit: cleared.
        c.heartbeat();
        c.publish_clock(1_000_000, -200.0);
        live.every_second(t);
        live.apply_ops(&alarms);
        assert_eq!(text_of(&alarms, "clock-drift:main"), None);
        // A constant offset at the limit: raised after a minute.
        at_the_limit(&mut live, &alarms, &c, t + Duration::from_secs(1), 62, 400, 0);
        assert!(text_of(&alarms, "clock-drift:main").is_some());
    }

    /// A control file whose lease does not open at the first try (the view did) is tried
    /// again at the next pass, not only when the file is replaced.
    #[test]
    fn a_lease_that_failed_to_open_is_tried_again() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        fn failing_once(path: &Path) -> Option<ControlLease> {
            if CALLS.fetch_add(1, Ordering::SeqCst) == 0 { None } else { ControlLease::open(path) }
        }
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let _c = main_control(dir.path());
        let mut carry = Carry::default();
        let mut reader = reader_for(&st, dir.path());
        reader.open_lease = failing_once;
        let mut live = Live::new(&st, &mut carry);
        live.take(reader.pass(), Instant::now());
        assert!(live.outputs[0].view.is_some() && live.outputs[0].lease.is_none());
        live.take(reader.pass(), Instant::now());
        assert!(live.outputs[0].lease.is_some(), "the lease was never opened again");
        // And then left alone: nothing handed over while the file stays.
        let again = reader.pass();
        assert!(again.controls[0].is_none());
    }

    /// The reader says when it knew the stop list: not when the file cannot be read.
    #[test]
    fn a_stop_list_that_cannot_be_read_is_not_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let state = st.dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let mut reader = reader_for(&st, dir.path());
        // No file: known (no stops).
        assert!(reader.pass().holds_checked_at.is_some());
        aired_render::append_hold(&state, &HoldRecord { kind: aired_render::Hold::Stop, from_block: 5 }).unwrap();
        let snap = reader.pass();
        assert!(snap.holds_checked_at.is_some());
        assert_eq!(snap.holds.map(|h| h.len()), Some(1));
        // A folder where the file was: it cannot be read. Not known; the list is kept.
        let file = state.join(aired_render::COMMANDS_FILE);
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        let snap = reader.pass();
        assert!(snap.holds_checked_at.is_none(), "an unreadable stop list counted as known");
        assert!(snap.holds.is_none());
    }

    /// A log with no fixed start raises no alarm (it starts at its first item's time), and a
    /// version taken in clears `log-unreadable` for its date.
    #[test]
    fn a_log_taken_in_clears_log_unreadable_and_raises_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Alarms::open(dir.path(), None);
        let today = crate::commands::date_text(OffsetDateTime::now_utc().date());
        log_start_alarm(&mut a, &today);
        assert!(a.active().is_empty());
        engine_line(&mut a, "log_unreadable", &serde_json::json!({"log_date": today, "version": 3, "reason": "empty"}));
        assert!(a.active()[0].text.contains("Version 3"), "{}", a.active()[0].text);
        assert_eq!(a.active()[0].severity, Severity::Critical);
        log_start_alarm(&mut a, &today);
        assert!(a.active().is_empty());
        // The engines' note that a stretch starts at a log's first item is not an alarm.
        engine_line(&mut a, "no_hard_anchor", &serde_json::json!({}));
        assert!(a.active().is_empty());
    }

    #[test]
    fn engine_events_that_mean_not_playing_what_was_asked_raise_alarms() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Alarms::open(dir.path(), None);
        let line = |kind: &str| serde_json::json!({"kind": kind, "item_id": "i7", "path": "music/a.wav", "reason": "access denied", "error": "database is locked"});
        for (kind, key, severity) in [
            ("decode_failed", "file-failed:i7", Severity::Warning),
            ("log_list_unreadable", "state-unreadable:log_list_unreadable", Severity::Critical),
            ("skips_unreadable", "state-unreadable:skips_unreadable", Severity::Critical),
            ("commands_unreadable", "state-unreadable:commands_unreadable", Severity::Critical),
            ("render_error", "render-error", Severity::Warning),
            ("file_mismatch", "file-missing:i7", Severity::Warning),
        ] {
            engine_line(&mut a, kind, &line(kind));
            let found = a.active().into_iter().find(|x| x.key == key).unwrap_or_else(|| panic!("{kind}: no {key}"));
            assert_eq!(found.severity, severity, "{kind}");
            a.clear(key);
        }
        engine_line(&mut a, "file_mismatch", &line("file_mismatch"));
        let text = a.active()[0].text.clone();
        assert!(text.contains("converted copy") && text.contains("fallback audio played"), "{text}");
        assert!(!text.contains("changed or replaced"), "{text}");
    }

    /// A reader held up by a slow disk has not seen a Stop: when the station then goes silent
    /// (stopped on purpose), the fallback must not be forced over it, and the watch says it
    /// is blind.
    #[test]
    fn a_stop_the_reader_has_not_seen_is_never_forced_over() {
        let dir = tempfile::tempdir().unwrap();
        let st = quick_station(dir.path());
        let quiet = Arc::new(AtomicBool::new(false));
        let out = FakeOutput::start_with(dir.path(), quiet.clone());
        let (watch, stop) = start_watch(&st, dir.path());
        let alarms = watch.alarms.clone();
        // Playing for a while; then the disk goes slow, and a Stop is written that the
        // reader will not see for half a minute.
        std::thread::sleep(Duration::from_millis(2_500));
        watch.set_read_delay(Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(3_500));
        let state = st.dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        aired_render::append_hold(&state, &HoldRecord { kind: aired_render::Hold::Stop, from_block: 1 }).unwrap();
        quiet.store(true, Ordering::SeqCst);
        // silence_seconds is 1: with the stop list taken on trust it would be forced by now.
        std::thread::sleep(Duration::from_secs(9));
        let forced = out.forced.load(Ordering::SeqCst);
        let silence = lock(&alarms).is_active("silence");
        let stalled = wait(Duration::from_secs(5), || lock(&alarms).is_active("watch-stalled"));
        stop.store(true, Ordering::SeqCst);
        drop(out);
        // (The reader is in its 30 s pass: not waited for.)
        std::mem::forget(watch);
        assert!(!forced && !silence, "the fallback was forced over a stop the reader had not seen");
        assert!(stalled, "{:?}", keys(&alarms));
    }

    #[test]
    fn a_rejected_file_alarm_clears_only_on_proof() {
        let row = |status: aired_library::Status| aired_library::Row {
            path: "x".into(),
            version: 2,
            effective_ns: 1,
            status,
            size: 1,
            mtime_ns: 1,
            category: String::new(),
            analysis: None,
            store_file: None,
        };
        let active: Vec<String> = ["ok", "bad", "broken-index", "gone", "roomless", "listed"]
            .iter()
            .map(|p| format!("file-rejected:{p}"))
            .collect();
        let listed: HashSet<String> = HashSet::from(["file-rejected:listed".to_owned()]);
        let lookup = |path: &str| match path {
            "ok" => Ok(Some(row(aired_library::Status::Ok))),
            "bad" => Ok(Some(row(aired_library::Status::Rejected("too short".into())))),
            "gone" => Ok(Some(row(aired_library::Status::Rejected(aired_library::REMOVED.into())))),
            "roomless" => Ok(Some(row(aired_library::Status::Rejected(aired_library::DISK_FULL.into())))),
            _ => Err("database is locked".to_owned()),
        };
        // More rejected than listed: only a lookup that shows it no longer rejected clears.
        assert_eq!(rejected_to_clear(&active, &listed, false, lookup), ["file-rejected:ok", "file-rejected:gone", "file-rejected:roomless"]);
        // All listed: every other key clears, no lookup needed.
        let never = |_: &str| -> Result<Option<aired_library::Row>, String> { panic!("looked up") };
        assert_eq!(rejected_to_clear(&active, &listed, true, never).len(), 5);
    }
}
