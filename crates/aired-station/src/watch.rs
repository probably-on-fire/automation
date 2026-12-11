//! One station's watchers: what raises and clears its alarms, the silence watch and the log
//! folder. They run on two threads of their own, never in [`crate::Station::tick`], which
//! stays about processes only:
//!
//! - **the live watch** (about ten looks a second): the main output's level and source and the
//!   engines' own level at the playhead (read-only views of the control file and the rings),
//!   the silence watch and its force-fallback lease, `on-fallback`; once a second the outputs'
//!   and engines' heartbeats and clocks, the stop list, and the new lines of every output's and
//!   engine's events file (followed from where it last read; on start only the last 60 s);
//!   and the station's and the record's events the supervisor hands over ([`WatchMsg`]).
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
//! A watcher that panics raises `supervisor-error` and starts again 10 s later.

use crate::aired::RecorderEvent;
use crate::alarms::{Alarms, LeaseWrite, Look, Severity, SilenceAction, SilenceGate};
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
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
/// At most this many `file-rejected` alarms are read from the library index at a time.
const REJECTED_LIMIT: usize = 200;
/// The source of the main output must be the fallback (or silence) this long for
/// `on-fallback`, and an engine this long to clear it.
const ON_FALLBACK_AFTER: Duration = Duration::from_secs(1);
const OFF_FALLBACK_AFTER: Duration = Duration::from_secs(2);
/// The output's clock correction is limited to 0.5 %; at the limit this long is `clock-drift`.
const DRIFT_LIMIT_PPM: f32 = 5_000.0;
const DRIFT_AFTER: Duration = Duration::from_secs(60);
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
    tx: Sender<WatchMsg>,
    threads: Vec<JoinHandle<()>>,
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
        let mut threads = Vec::new();
        let (st, rt, al) = (station.clone(), runtime_dir.to_path_buf(), alarms.clone());
        let live = std::thread::Builder::new().name(format!("watch-{}", station.id)).spawn(move || {
            guarded("the live watch", &al, stop, || Live::new(&st, &rt).run(&al, &rx, stop));
        });
        let (st, rt, al) = (station.clone(), runtime_dir.to_path_buf(), alarms.clone());
        let slow = std::thread::Builder::new().name(format!("watch-slow-{}", station.id)).spawn(move || {
            guarded("the log folder and library watch", &al, stop, || Slow::new(&st, &rt).run(&al, stop));
        });
        for t in [live, slow] {
            match t {
                Ok(h) => threads.push(h),
                Err(e) => {
                    let text = format!("Part of the supervisor (a watcher) could not be started: {e}.");
                    lock(&alarms).raise("supervisor-error", Severity::Critical, &text);
                }
            }
        }
        Watch { alarms, tx, threads }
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

    /// Waits for the watchers to end (after `stop`).
    pub fn join(self) {
        drop(self.tx);
        for t in self.threads {
            let _ = t.join();
        }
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

// --- the live watch ------------------------------------------------------------------------

struct OutputWatch {
    name: String,
    ctl: Option<PathBuf>,
    view: Option<ControlView>,
    lease: Option<ControlLease>,
    events: Option<LineTail>,
    device_lost: bool,
    drift_since: Option<Instant>,
}

struct EngineWatch {
    role: &'static str,
    /// `engine-a` or `engine-b`.
    label: String,
    ring_path: Option<PathBuf>,
    ring: Option<RingView>,
    events: LineTail,
    down: bool,
}

struct Live {
    station: StationSettings,
    state_dir: PathBuf,
    started: Instant,
    /// On start, event lines older than this (wall ns) are not read.
    since_ns: u64,
    outputs: Vec<OutputWatch>,
    engines: Vec<EngineWatch>,
    gate: SilenceGate,
    /// (output level, engines' level or None when unreadable) of the last looks, dBFS.
    window: VecDeque<(f32, Option<f32>)>,
    /// The main output's playhead at the last look, and when it last moved.
    last_playhead: Option<u64>,
    moved_at: Option<Instant>,
    holds: Vec<HoldRecord>,
    holds_len: Option<u64>,
    fallback_since: Option<Instant>,
    /// `on-fallback` was raised for this time on the fallback.
    fallback_raised: bool,
    engine_since: Option<Instant>,
    deaths: HashMap<String, Instant>,
    last_second: Option<Instant>,
    block: Vec<f32>,
}

impl Live {
    fn new(station: &StationSettings, runtime_dir: &Path) -> Live {
        let state_dir = station.dir.join("state");
        let outputs = station
            .outputs
            .iter()
            .map(|o| OutputWatch {
                name: o.name.clone(),
                ctl: ctl_path(runtime_dir, &station.id, &o.name).ok(),
                view: None,
                lease: None,
                events: events_path(runtime_dir, &station.id, &o.name).ok().map(|p| LineTail::new(p, MAX_LINE)),
                device_lost: false,
                drift_since: None,
            })
            .collect();
        let engines = [("a", Role::EngineA), ("b", Role::EngineB)]
            .into_iter()
            .map(|(role, r)| EngineWatch {
                role,
                label: format!("engine-{role}"),
                ring_path: ring_path(runtime_dir, &station.id, r).ok(),
                ring: None,
                events: LineTail::new(aired_engine::engine_events_path(&state_dir, role), MAX_LINE),
                down: false,
            })
            .collect();
        let mut live = Live {
            gate: SilenceGate::new(station.silence_seconds, station.silence_dbfs),
            station: station.clone(),
            state_dir,
            started: Instant::now(),
            since_ns: aired_ring::wall_ns().saturating_sub(START_WINDOW_NS),
            outputs,
            engines,
            window: VecDeque::with_capacity(WINDOW),
            last_playhead: None,
            moved_at: None,
            holds: Vec::new(),
            holds_len: None,
            fallback_since: None,
            fallback_raised: false,
            engine_since: None,
            deaths: HashMap::new(),
            last_second: None,
            block: Vec::new(),
        };
        live.open_views();
        live
    }

    /// At the start of the live watch (the supervisor's, or again after a panic): a lease
    /// still in force on an output (a supervisor restarted within its 5 s) is kept, the watch
    /// starting forced; otherwise nothing is forced and `silence` is cleared. `on-fallback` is
    /// cleared: raised afresh if it is still so.
    fn resume(&mut self, alarms: &Mutex<Alarms>) {
        let wall = wall_ms();
        let in_force = self.outputs.iter().any(|o| o.lease.as_ref().is_some_and(|l| l.in_force(wall)));
        let mut a = lock(alarms);
        a.clear("on-fallback");
        if in_force && self.station.silence_seconds > 0 {
            self.gate.resume_forced();
            a.hold("silence", Severity::Critical, &self.silence_text());
        } else {
            if in_force {
                self.set_leases(0);
            }
            a.clear("silence");
        }
    }

    fn run(&mut self, alarms: &Mutex<Alarms>, rx: &Receiver<WatchMsg>, stop: &AtomicBool) {
        self.resume(alarms);
        self.read_events_start(alarms);
        while !stop.load(Ordering::SeqCst) {
            let now = Instant::now();
            while let Ok(msg) = rx.try_recv() {
                self.message(alarms, msg, now);
            }
            self.look(alarms, now);
            if self.last_second.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1)) {
                self.last_second = Some(now);
                self.every_second(alarms, now);
            }
            std::thread::sleep(LOOK_EVERY);
        }
    }

    /// Opens what is missing, and again what its path no longer names.
    fn open_views(&mut self) {
        for o in &mut self.outputs {
            let Some(path) = o.ctl.as_ref() else { continue };
            if !o.view.as_ref().is_some_and(|v| v.still_at(path)) {
                o.view = ControlView::open(path);
            }
            if !o.lease.as_ref().is_some_and(|l| l.still_at(path)) {
                o.lease = ControlLease::open(path);
            }
        }
        for e in &mut self.engines {
            let Some(path) = e.ring_path.as_ref() else { continue };
            if !e.ring.as_ref().is_some_and(|r| r.still_at(path)) {
                e.ring = RingView::open(path);
            }
        }
    }

    /// The engines' own peak at `block`: engine A's ring, B's when A's has no fresh writer or
    /// does not hold the block. None when neither has it.
    fn engine_peak(&mut self, block: u64) -> Option<f32> {
        let now = wall_ms();
        for e in &self.engines {
            let Some(r) = e.ring.as_ref() else { continue };
            if now.saturating_sub(r.writer_heartbeat_ms()) > HEARTBEAT_FRESH_MS {
                continue;
            }
            self.block.resize(r.geometry().block_samples(), 0.0);
            if r.read_block(block, &mut self.block) {
                return Some(self.block.iter().fold(0.0f32, |m, s| m.max(s.abs())));
            }
        }
        None
    }

    /// The `silence` alarm's text for the leases this watch holds.
    fn silence_text(&self) -> String {
        let opened = self.outputs.iter().filter(|o| o.lease.is_some()).count();
        silence_text(self.station.silence_seconds, opened, self.outputs.len())
    }

    /// One look at the levels: what the silence gate decides, written to the leases and the
    /// `silence` alarm whatever it is (nothing here returns before that), then `on-fallback`.
    fn look(&mut self, alarms: &Mutex<Alarms>, now: Instant) {
        let wall = wall_ms();
        let main = self.outputs.first().and_then(|o| o.view.as_ref());
        let levels = main.map(ControlView::levels);
        let alive = main.is_some_and(|v| v.heartbeat_ms() != 0 && wall.saturating_sub(v.heartbeat_ms()) <= OBSERVE_HEARTBEAT_MS);
        let playhead = main.and_then(ControlView::playhead_block);
        if let Some(p) = playhead {
            if self.last_playhead.is_some_and(|last| p > last) {
                self.moved_at = Some(now);
            }
            self.last_playhead = Some(p);
        }
        let moving = self.moved_at.is_some_and(|t| now.saturating_duration_since(t) <= MOVED_WITHIN);
        let observable = alive && moving && levels.is_some() && playhead.is_some();
        let (peak_db, engine_peak_db) = match (observable, levels, playhead) {
            (true, Some((pl, pr, _)), Some(p)) => {
                let engine = self.engine_peak(p).map(db);
                if self.window.len() == WINDOW {
                    self.window.pop_front();
                }
                self.window.push_back((if pl.is_nan() || pr.is_nan() { f32::NAN } else { db(pl.max(pr)) }, engine));
                let out = if self.window.iter().any(|w| w.0.is_nan()) {
                    f32::NAN
                } else {
                    self.window.iter().map(|w| w.0).fold(f32::NEG_INFINITY, f32::max)
                };
                let engine = self.window.iter().filter_map(|w| w.1).reduce(f32::max);
                (out, engine)
            }
            _ => {
                self.window.clear();
                (f32::NAN, None)
            }
        };
        let source = levels.map(|l| l.2);
        let look = Look {
            stopped: playhead.is_some_and(|p| stopped_at(&self.holds, p)),
            engine_source: source.is_some_and(is_engine),
            observable,
            peak_db,
            engine_peak_db,
            now,
        };
        let (action, lease) = self.gate.decide(&look);
        match lease {
            LeaseWrite::Renew => self.set_leases(wall + LEASE_MS),
            LeaseWrite::Release => self.set_leases(0),
            LeaseWrite::Leave => {}
        }
        match action {
            SilenceAction::ForceFallback => lock(alarms).raise("silence", Severity::Critical, &self.silence_text()),
            SilenceAction::Release => lock(alarms).clear("silence"),
            // Kept true: a lease that opened since, or one that no longer opens.
            SilenceAction::None if lease == LeaseWrite::Renew => {
                lock(alarms).hold("silence", Severity::Critical, &self.silence_text());
            }
            SilenceAction::None => {}
        }
        self.on_fallback(alarms, source.filter(|_| observable), now);
    }

    /// `on-fallback`: the main output (seen playing) on the fallback or silence it was not
    /// forced to. Raised once each time it happens; cleared after 2 s back on an engine.
    fn on_fallback(&mut self, alarms: &Mutex<Alarms>, source: Option<u8>, now: Instant) {
        let Some(source) = source else {
            self.fallback_since = None;
            self.fallback_raised = false;
            self.engine_since = None;
            return;
        };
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
                lock(alarms).raise("on-fallback", Severity::Critical, text);
                self.fallback_raised = true;
            }
        } else if is_engine(source) {
            self.fallback_since = None;
            self.fallback_raised = false;
            let since = *self.engine_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= OFF_FALLBACK_AFTER {
                lock(alarms).clear("on-fallback");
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
        self.deaths.get(label).is_some_and(|t| now.saturating_duration_since(*t) < DIED_LATELY)
    }

    fn set_leases(&self, until_ms: u64) {
        for o in &self.outputs {
            if let Some(l) = &o.lease {
                l.set_force_fallback_until(until_ms);
            }
        }
    }

    fn every_second(&mut self, alarms: &Mutex<Alarms>, now: Instant) {
        self.open_views();
        self.refresh_holds();
        self.read_events(alarms);
        let grace_over = now.saturating_duration_since(self.started) >= START_GRACE;
        let wall = wall_ms();
        let fresh = |hb: u64| hb != 0 && wall.saturating_sub(hb) <= HEARTBEAT_FRESH_MS;
        let mut a = lock(alarms);
        for (i, o) in self.outputs.iter_mut().enumerate() {
            let key = format!("output-down:{}", o.name);
            let alive = o.view.as_ref().is_some_and(|v| fresh(v.heartbeat_ms()));
            if alive && !o.device_lost {
                a.clear(&key);
            } else if grace_over {
                let (severity, which) = if i == 0 { (Severity::Critical, "main ") } else { (Severity::Warning, "") };
                let text = if alive {
                    format!("The {which}sound output {} has lost its sound device and is trying to open it again.", o.name)
                } else {
                    format!("The {which}sound output {} is not running.", o.name)
                };
                a.hold(&key, severity, &text);
            }
            let ppm = o.view.as_ref().map_or(0.0, |v| v.clock().1);
            let key = format!("clock-drift:{}", o.name);
            if ppm.abs() >= DRIFT_LIMIT_PPM * 0.999 {
                let since = *o.drift_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= DRIFT_AFTER {
                    let text = format!(
                        "The sound card of output {} runs so far from the computer's clock that it cannot be kept in step (corrected by 0.5 %, the most allowed).",
                        o.name
                    );
                    a.hold(&key, Severity::Warning, &text);
                }
            } else {
                o.drift_since = None;
                a.clear(&key);
            }
        }
        for e in &mut self.engines {
            let key = format!("engine-down:{}", e.role);
            let alive = aired_engine::read_status(&self.state_dir, e.role).is_some_and(|s| fresh(s.heartbeat_ms));
            e.down = !alive;
            if alive {
                a.clear(&key);
            } else if grace_over {
                let text = format!("Engine {} is not running; the supervisor is starting it again.", e.role.to_uppercase());
                a.hold(&key, Severity::Warning, &text);
            }
        }
        for (label, at) in &self.deaths {
            if now.saturating_duration_since(*at) >= CRASH_LOOP_CLEARS {
                a.clear(&format!("crash-loop:{label}"));
            }
        }
        a.expire(OffsetDateTime::now_utc());
    }

    /// Reads the stop list again when the file's length changed (kept as it was when it
    /// cannot be read).
    fn refresh_holds(&mut self) {
        let path = self.state_dir.join(aired_render::COMMANDS_FILE);
        let len = std::fs::metadata(&path).ok().map(|m| m.len());
        if len != self.holds_len {
            if let Ok(h) = read_holds(&self.state_dir) {
                self.holds = h;
                self.holds_len = len;
            }
        }
    }

    // --- events files ---------------------------------------------------------------------

    /// On start: the last part of every events file, lines of the last 60 s only.
    fn read_events_start(&mut self, alarms: &Mutex<Alarms>) {
        let mut lines = Vec::new();
        for (i, o) in self.outputs.iter_mut().enumerate() {
            if let Some(t) = o.events.as_mut() {
                let _ = t.read_last(START_TAIL_BYTES, &mut |l: &[u8]| lines.push((Some(i), l.to_vec())));
            }
        }
        for e in &mut self.engines {
            let _ = e.events.read_last(START_TAIL_BYTES, &mut |l: &[u8]| lines.push((None, l.to_vec())));
        }
        self.take_lines(alarms, lines, Some(self.since_ns));
    }

    fn read_events(&mut self, alarms: &Mutex<Alarms>) {
        let mut lines = Vec::new();
        for (i, o) in self.outputs.iter_mut().enumerate() {
            if let Some(t) = o.events.as_mut() {
                let _ = t.read_new(&mut |l: &[u8]| lines.push((Some(i), l.to_vec())));
            }
        }
        for e in &mut self.engines {
            let _ = e.events.read_new(&mut |l: &[u8]| lines.push((None, l.to_vec())));
        }
        // Every new line, whatever its time: after the clock steps back they carry times
        // older than the start.
        self.take_lines(alarms, lines, None);
    }

    /// Lines read, each with the output it is from (None: an engine); with `since`, lines
    /// older than it (wall ns) are left out.
    fn take_lines(&mut self, alarms: &Mutex<Alarms>, lines: Vec<(Option<usize>, Vec<u8>)>, since: Option<u64>) {
        // Most lines are of other kinds: only these are parsed.
        const WANTED: [&str; 9] = [
            "device_lost",
            "first_callback",
            "clock_jump",
            "no_log",
            "item_start",
            "skip_decided",
            "late_state",
            "file_mismatch",
            "stand_in",
        ];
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
        for (output, v) in parsed {
            let kind = v["kind"].as_str().unwrap_or("");
            match output {
                Some(i) => self.output_line(alarms, i, kind),
                None => engine_line(&mut lock(alarms), kind, &v),
            }
        }
    }

    fn output_line(&mut self, alarms: &Mutex<Alarms>, i: usize, kind: &str) {
        let o = &mut self.outputs[i];
        match kind {
            "device_lost" => o.device_lost = true,
            "first_callback" => o.device_lost = false,
            "clock_jump" => {
                let text = format!(
                    "The computer's clock was changed by more than 5 seconds; output {} jumped to the right place in the programme (heard as a cut).",
                    o.name
                );
                // Every output sees the same step: one occurrence.
                lock(alarms).hold_for("clock-jump", Severity::Warning, &text, HOUR);
            }
            _ => {}
        }
    }

    // --- the supervisor's events ----------------------------------------------------------

    fn message(&mut self, alarms: &Mutex<Alarms>, msg: WatchMsg, now: Instant) {
        let mut a = lock(alarms);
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
                    self.station_event(&mut a, ev, &failed, now);
                }
            }
            WatchMsg::Recorder(ev) => recorder_event(&mut a, ev),
        }
    }

    fn station_event(&mut self, a: &mut Alarms, ev: &StationEvent, failed: &HashSet<String>, now: Instant) {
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
                    "A copy of {} (process {pid}) is running that this supervisor did not start; nothing is started in its place while it runs. If it is stuck, end it by hand.",
                    what(kind)
                );
                // Reported again while it lasts: one occurrence.
                a.hold(&format!("unknown-process:{}", kind.label()), Severity::Critical, &text);
            }
            StationEvent::Died { kind, .. } | StationEvent::HangKilled(kind) => {
                self.deaths.insert(kind.label(), now);
            }
            StationEvent::CrashLoop(kind) => {
                self.deaths.insert(kind.label(), now);
                let text = format!("{} keeps stopping: it stopped three times within a minute.", capitalised(&what(kind)));
                a.raise(&format!("crash-loop:{}", kind.label()), Severity::Critical, &text);
            }
            StationEvent::RecordFailed { kind, error, .. } => {
                let text = format!(
                    "The supervisor could not note that it started {} ({error}); a restarted supervisor may not be able to take it over.",
                    what(kind)
                );
                a.raise(&format!("record-failed:{}", kind.label()), Severity::Warning, &text);
            }
            StationEvent::WatchGap { ms } if *ms > STALL_MS => {
                let text = format!(
                    "The supervisor was held up for {} seconds (the computer may have been asleep or overloaded).",
                    ms / 1_000
                );
                a.raise_for("supervisor-stalled", Severity::Warning, &text, Duration::from_secs(600));
            }
            StationEvent::WatchGap { .. } => {}
        }
    }
}

fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// One line of an engine's events file. Both engines render the same programme and say the
/// same things: what one says while the alarm is active is not counted again.
fn engine_line(a: &mut Alarms, kind: &str, v: &Value) {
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
                "The audio file {file} for item {item} is not the one the library knows (it was changed or replaced); something else played in its place."
            );
            a.hold_for(&format!("file-missing:{item}"), Severity::Warning, &text, HOUR);
        }
        "late_state" => {
            let text = "A change (a log, a skip, a stop or a resume) arrived after the audio for that moment was ready; for a moment the two engines may have had different audio.";
            a.hold_for("late-state", Severity::Warning, text, HOUR);
        }
        _ => {}
    }
}

/// One event of the record of what aired.
fn recorder_event(a: &mut Alarms, ev: RecorderEvent) {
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
fn silence_text(seconds: u32, opened: usize, total: usize) -> String {
    if opened == 0 {
        format!(
            "The station has been silent for {seconds} seconds, and its fallback audio could NOT be switched in: no sound output's control file could be opened (is the sound output running?)."
        )
    } else if opened < total {
        format!(
            "The station was silent for {seconds} seconds, so it is playing its fallback audio until the programme is heard again; but only {opened} of its {total} sound outputs could be switched to it (the others' control files could not be opened)."
        )
    } else {
        format!(
            "The station was silent for {seconds} seconds, so it is playing its fallback audio until the programme is heard again."
        )
    }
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

// --- the slow watch ------------------------------------------------------------------------

struct Slow {
    station: StationSettings,
    folder: LogFolder,
    ctls: Vec<PathBuf>,
    views: Vec<Option<ControlView>>,
    index: Option<aired_library::Index>,
    last_library: Option<Instant>,
}

impl Slow {
    fn new(station: &StationSettings, runtime_dir: &Path) -> Slow {
        let ctls: Vec<PathBuf> = station.outputs.iter().filter_map(|o| ctl_path(runtime_dir, &station.id, &o.name).ok()).collect();
        Slow {
            folder: LogFolder::new(&station.dir, &station.id),
            views: ctls.iter().map(|_| None).collect(),
            ctls,
            station: station.clone(),
            index: None,
            last_library: None,
        }
    }

    fn run(&mut self, alarms: &Mutex<Alarms>, stop: &AtomicBool) {
        while !stop.load(Ordering::SeqCst) {
            let now = Instant::now();
            self.logs(alarms);
            if self.last_library.is_none_or(|t| now.saturating_duration_since(t) >= LIBRARY_EVERY) {
                self.last_library = Some(now);
                self.library(alarms);
            }
            if !nap(Duration::from_secs(1), stop) {
                return;
            }
        }
    }

    /// The furthest playhead of the station's outputs, if one plays.
    fn playhead(&mut self) -> Option<u64> {
        for (v, path) in self.views.iter_mut().zip(&self.ctls) {
            if !v.as_ref().is_some_and(|v| v.still_at(path)) {
                *v = ControlView::open(path);
            }
        }
        self.views.iter().flatten().filter_map(ControlView::playhead_block).max()
    }

    fn logs(&mut self, alarms: &Mutex<Alarms>) {
        let now_block = aired_ring::wall_ns() / 10_000_000;
        let playhead = self.playhead().unwrap_or(now_block);
        let events = self.folder.poll(now_block, playhead, self.station.lookahead_blocks);
        if events.is_empty() {
            return;
        }
        let mut a = lock(alarms);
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
        let status = aired_library::read_status(dir).ok().flatten();
        let store = dir.join(aired_library::STORE_DIR);
        let free = aired_library::free_bytes(if store.is_dir() { &store } else { dir }).map_err(|e| e.to_string());
        let mut a = lock(alarms);
        let mut disk_full = status.is_some_and(|s| s.disk_full > 0);
        if let Some((rows, count)) = rejected {
            let mut listed = HashSet::new();
            for r in &rows {
                if let aired_library::Status::Rejected(why) = &r.status {
                    if why == aired_library::DISK_FULL {
                        disk_full = true;
                    } else {
                        let key = format!("file-rejected:{}", r.path);
                        let text = format!("The library could not use the audio file {}: {why}.", r.path);
                        a.hold(&key, Severity::Warning, &text);
                        listed.insert(key);
                    }
                }
            }
            let all_listed = count <= rows.len() as u64;
            for key in a.keys_with("file-rejected:") {
                if listed.contains(&key) {
                    continue;
                }
                // Not among the newest listed: still rejected only if there are more than
                // were listed and its newest row says so.
                let path = &key["file-rejected:".len()..];
                let still = !all_listed
                    && self.index.as_ref().and_then(|ix| ix.lookup(path, u64::MAX).ok().flatten()).is_some_and(|r| {
                        !r.is_removed() && matches!(&r.status, aired_library::Status::Rejected(w) if w != aired_library::DISK_FULL)
                    });
                if !still {
                    a.clear(&key);
                }
            }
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
        }
        disk_alarms(&mut a, free, disk_full);
    }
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

    fn keys(a: &Mutex<Alarms>) -> Vec<String> {
        lock(a).active().into_iter().map(|x| x.key).collect()
    }

    #[test]
    fn station_events_raise_and_clear_their_alarms() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let mut live = Live::new(&st, &dir.path().join("run"));
        let now = Instant::now();
        let msg = |v: Vec<StationEvent>| WatchMsg::Station(v);
        live.message(&alarms, msg(vec![StationEvent::Unknown { kind: Kind::EngineA, pid: 7 }]), now);
        live.message(&alarms, msg(vec![StationEvent::WatchGap { ms: 4_000 }]), now);
        assert_eq!(keys(&alarms), ["unknown-process:engine-a"]);
        live.message(&alarms, msg(vec![StationEvent::WatchGap { ms: 6_000 }]), now);
        live.message(&alarms, msg(vec![StationEvent::Adopted { kind: Kind::EngineA, pid: 7 }]), now);
        assert_eq!(keys(&alarms), ["supervisor-stalled"]);
        // A start whose record failed in the same tick keeps its alarm; the next good one clears it.
        let fail = StationEvent::RecordFailed { kind: Kind::Fallback, pid: 9, error: "disk full".into() };
        live.message(&alarms, msg(vec![StationEvent::Started { kind: Kind::Fallback, pid: 9 }, fail]), now);
        assert!(lock(&alarms).is_active("record-failed:fallback"));
        live.message(&alarms, msg(vec![StationEvent::Started { kind: Kind::Fallback, pid: 10 }]), now);
        assert!(!lock(&alarms).is_active("record-failed:fallback"));
        // A crash loop clears after a minute without a death.
        live.message(&alarms, msg(vec![StationEvent::CrashLoop(Kind::EngineB)]), now);
        live.every_second(&alarms, now + Duration::from_secs(59));
        assert!(lock(&alarms).is_active("crash-loop:engine-b"));
        live.every_second(&alarms, now + Duration::from_secs(61));
        assert!(!lock(&alarms).is_active("crash-loop:engine-b"));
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
        let mut live = Live::new(&st, &dir.path().join("run"));
        live.read_events_start(&alarms);
        assert!(keys(&alarms).is_empty(), "{:?}", keys(&alarms));
        write("b", line(aired_ring::wall_ns(), "late_state"));
        live.read_events(&alarms);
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
        let mut live = Live::new(&st, &dir.path().join("run"));
        live.read_events_start(&alarms);
        // The clock was stepped back two minutes: new lines carry older times than the start.
        let back = aired_ring::wall_ns() - 120_000_000_000;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(aired_engine::engine_events_path(&state, "a"))
            .unwrap();
        writeln!(f, "{{\"wall_ns\":{back},\"block\":1,\"kind\":\"no_log\"}}").unwrap();
        live.read_events(&alarms);
        assert_eq!(keys(&alarms), ["no-log"]);
        writeln!(f, "{{\"wall_ns\":{},\"block\":2,\"kind\":\"item_start\",\"item_id\":\"x\"}}", back + 1).unwrap();
        live.read_events(&alarms);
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
        let mut live = Live::new(&st, &dir.path().join("run"));
        live.resume(&alarms);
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
        let mut live = Live::new(&st, &dir.path().join("run"));
        live.resume(&alarms);
        assert!(live.gate.forced());
        assert!(lock(&alarms).is_active("silence"));
        // The output has no heartbeat: it cannot be judged, so the force ends at once.
        live.look(&alarms, Instant::now());
        assert!(!c.force_fallback(wall_ms()));
        assert!(!live.gate.forced());
        assert!(!lock(&alarms).is_active("silence"));
    }

    /// Looks every 100 ms for `n` looks from `t`, the output alive, its playhead moving (or not)
    /// and its source and level as given. The instant after the last look.
    fn looks(live: &mut Live, alarms: &Mutex<Alarms>, c: &aired_ring::ControlBlock, t: Instant, n: u32, source: u8, peak: f32, moving: bool) -> Instant {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);
        for k in 0..n {
            c.heartbeat();
            c.publish_levels(peak, peak, source);
            let block = if moving { NEXT.fetch_add(10, Ordering::SeqCst) } else { NEXT.load(Ordering::SeqCst) };
            c.publish(block, aired_ring::wall_ns());
            live.look(alarms, t + LOOK_EVERY * k);
        }
        t + LOOK_EVERY * n
    }

    #[test]
    fn on_fallback_is_counted_once_per_time_it_happens() {
        let dir = tempfile::tempdir().unwrap();
        let st = station(dir.path());
        let alarms = Mutex::new(Alarms::open(&st.dir.join("state"), Some("wtst")));
        let c = main_control(dir.path());
        let mut live = Live::new(&st, &dir.path().join("run"));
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
        let mut live = Live::new(&st, &dir.path().join("run"));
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
        assert!(lock(&alarms).active()[0].text.contains("playing its fallback"), "{:?}", lock(&alarms).active());
    }

    #[test]
    fn the_silence_text_says_when_the_fallback_could_not_be_switched_in() {
        assert!(silence_text(20, 2, 2).contains("so it is playing its fallback audio"));
        let none = silence_text(20, 0, 2);
        assert!(none.contains("could NOT be switched in") && !none.contains("is playing its fallback"), "{none}");
        assert!(none.contains("control file"), "{none}");
        assert!(silence_text(20, 1, 2).contains("1 of its 2 sound outputs"));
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
}
