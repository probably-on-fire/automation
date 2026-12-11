//! Alarms and the silence watch.
//!
//! **Alarms** ([`Alarms`], one set per station) are local: what is wrong now, in plain words
//! for station staff, each under a stable key (`engine-down:a`, `file-rejected:<path>`; the
//! table is in `docs/engine/station.md`). An alarm is raised once: raising a key that is
//! already active counts it (`count`) and writes nothing to the history. `count` is of times
//! it happened: a condition seen on every look while it lasts is [`Alarms::hold`]ed (raised
//! if not active, else only its text kept up to date), never raised again and again. The
//! active alarms' counts are kept in `state/alarms-active.json` (rewritten with a rename at
//! each change) so the next supervisor's clear writes the real count. Every raise and every clear is one
//! line in `<station-dir>/state/alarms.jsonl`, appended with a single write:
//!
//! ```text
//! {"time":"2026-12-11T10:00:00Z","event":"raised","key":"no-log","station":"wxyz-fm","severity":"critical","text":"..."}
//! {"time":"2026-12-11T10:05:00Z","event":"cleared","key":"no-log","station":"wxyz-fm","count":3}
//! ```
//!
//! (a clear made by a supervisor start carries `"reason":"supervisor restarted"`). The file is
//! moved to `alarms.jsonl.1` once it reaches 10 MB (the rename replaces the previous `.1`; the
//! current file is never deleted before it). A supervisor that starts clears every alarm the
//! history still shows active (raised, never cleared), so no alarm outlives the supervisor
//! that could clear it; the conditions still true are raised afresh as they are seen.
//!
//! **The silence watch** ([`SilenceWatch`]) is the rule alone, driven by levels and instants;
//! [`SilenceGate`] adds its gates (a stop, the source, an output not seen playing, an
//! unknown or unreadable level) and the lease: every decision of a look, pure. The supervisor
//! feeds it plain values and writes what it answers (see [`crate::watch`]).

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// The history file, in `<station-dir>/state`.
pub const ALARMS_FILE: &str = "alarms.jsonl";
/// The history is moved to `.1` once it reaches this.
pub const HISTORY_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// The active alarms' counts, in `<station-dir>/state`, kept so a supervisor start can write
/// the real count of what it clears.
pub const COUNTS_FILE: &str = "alarms-active.json";
/// The reason written for alarms cleared by a supervisor start.
pub const RESTART_REASON: &str = "supervisor restarted";

/// Rung at each raise and each clear of a station's alarms (and by whoever else wants that
/// station's live status sent at once): the WebSocket sender ([`crate::ws`]) waits on it, so
/// an alarm reaches the status page without waiting for the next quarter second. Ringing takes
/// a lock held only for an increment, never across any I/O.
#[derive(Default)]
pub struct Bell {
    rung: Mutex<u64>,
    wake: Condvar,
}

impl Bell {
    /// Rings: every waiter wakes.
    pub fn ring(&self) {
        let mut n = self.rung.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.wrapping_add(1);
        self.wake.notify_all();
    }

    /// How many times it has rung so far (to pass to [`Bell::wait`]).
    pub fn rung(&self) -> u64 {
        *self.rung.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until it rings after `seen` (a [`Bell::rung`] value) or `timeout` passes; the
    /// count now.
    pub fn wait(&self, seen: u64, timeout: Duration) -> u64 {
        let guard = self.rung.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = self.wake.wait_timeout_while(guard, timeout, |n| *n == seen).unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

/// How much an alarm matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    /// `info`, `warning` or `critical`, as the history spells it.
    pub fn name(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }
}

/// One alarm.
#[derive(Debug, Clone, PartialEq)]
pub struct Alarm {
    /// Stable identifier, such as `output-down:main`.
    pub key: String,
    pub station: Option<String>,
    pub severity: Severity,
    /// For station staff; the latest raise's text.
    pub text: String,
    pub raised: OffsetDateTime,
    /// None while active.
    pub cleared: Option<OffsetDateTime>,
    /// How many times it was raised while active.
    pub count: u32,
}

struct Active {
    alarm: Alarm,
    /// When it clears itself (an alarm raised "for a while").
    clears_at: Option<OffsetDateTime>,
}

/// One station's active alarms and their history file.
///
/// Raising and clearing never touch the disk: the history lines and the counts wait in the
/// set until [`Alarms::take_writes`] hands them over, to be written by whoever does the
/// station's slow work ([`HistoryWrites::write`], without holding the set's lock), or
/// [`Alarms::flush`]. So a thread that must never wait on a disk (the live watch, which keeps
/// the lease) can change alarms. Dropping the set writes what is still waiting.
pub struct Alarms {
    path: PathBuf,
    station: Option<String>,
    active: BTreeMap<String, Active>,
    limit: u64,
    pending: Vec<Value>,
    counts_changed: bool,
    delay: Option<Duration>,
    bell: Arc<Bell>,
}

/// History lines and counts handed over by [`Alarms::take_writes`], to be written.
pub struct HistoryWrites {
    path: PathBuf,
    limit: u64,
    lines: Vec<Value>,
    counts: Option<BTreeMap<String, u32>>,
    delay: Option<Duration>,
}

impl HistoryWrites {
    /// Nothing to write.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.counts.is_none()
    }

    /// Appends each line with one write (the file moved to `.1` first when a line would take
    /// it past the limit), then replaces the counts file. Failures are let go: the alarms
    /// themselves are kept in memory.
    pub fn write(self) {
        if self.is_empty() {
            return;
        }
        if let Some(d) = self.delay {
            std::thread::sleep(d);
        }
        for line in &self.lines {
            let mut bytes = line.to_string().into_bytes();
            bytes.push(b'\n');
            rotate_before_append(&self.path, bytes.len() as u64, self.limit);
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&self.path) {
                let _ = f.write(&bytes);
            }
        }
        if let Some(counts) = self.counts {
            let path = self.path.with_file_name(COUNTS_FILE);
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, json!(counts).to_string()).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }
}

/// Before `adding` bytes are appended to the history file at `path`: when they would take it
/// past `limit`, it is moved to `<path>.1` (the rename replaces the previous `.1`; the current
/// file is never removed before it, so a crash leaves one or the other, never neither).
/// Shared by the alarm history and the audit file ([`crate::commands`]).
pub(crate) fn rotate_before_append(path: &Path, adding: u64, limit: u64) {
    let len = fs::metadata(path).map_or(0, |m| m.len());
    if len > 0 && len + adding > limit {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let _ = fs::rename(path, &rotated);
    }
}

impl Drop for Alarms {
    fn drop(&mut self) {
        self.flush();
    }
}

fn time_text(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

impl Alarms {
    /// The alarms of `station`, with their history in `state_dir` (made if missing). Every
    /// alarm the history shows still active is cleared first, with reason "supervisor
    /// restarted". Never fails: a history that cannot be read or written is left as it is
    /// and the alarms are kept in memory all the same.
    pub fn open(state_dir: &Path, station: Option<&str>) -> Alarms {
        let _ = fs::create_dir_all(state_dir);
        let mut a = Alarms {
            path: state_dir.join(ALARMS_FILE),
            station: station.map(str::to_owned),
            active: BTreeMap::new(),
            limit: HISTORY_MAX_BYTES,
            pending: Vec::new(),
            counts_changed: false,
            delay: None,
            bell: Arc::new(Bell::default()),
        };
        let now = OffsetDateTime::now_utc();
        let counts = a.read_counts();
        for key in a.left_active() {
            let mut line = a.line(now, "cleared", &key);
            line["count"] = json!(counts.get(&key).copied().unwrap_or(1).max(1));
            line["reason"] = json!(RESTART_REASON);
            a.write(line);
        }
        a.write_counts();
        // Written before any watcher runs.
        a.flush();
        a
    }

    fn counts_path(&self) -> PathBuf {
        self.path.with_file_name(COUNTS_FILE)
    }

    /// The counts of the alarms the last supervisor had active.
    fn read_counts(&self) -> HashMap<String, u64> {
        fs::read(self.counts_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// The active alarms' counts are to be written again (a temporary file renamed over the
    /// old one), so the next supervisor's clear can write them.
    fn write_counts(&mut self) {
        self.counts_changed = true;
    }

    /// Hands over the history lines and the counts waiting to be written, in order.
    pub fn take_writes(&mut self) -> HistoryWrites {
        let counts = std::mem::take(&mut self.counts_changed)
            .then(|| self.active.iter().map(|(k, a)| (k.clone(), a.alarm.count)).collect());
        HistoryWrites { path: self.path.clone(), limit: self.limit, lines: std::mem::take(&mut self.pending), counts, delay: self.delay }
    }

    /// Writes what is waiting, now (on this thread).
    pub fn flush(&mut self) {
        self.take_writes().write();
    }

    /// TEST ONLY: every write of the history takes `d` longer (a slow disk).
    pub fn set_write_delay(&mut self, d: Duration) {
        self.delay = Some(d);
    }

    /// TEST ONLY: rotates the history at `bytes` instead of [`HISTORY_MAX_BYTES`].
    pub fn set_history_limit(&mut self, bytes: u64) {
        self.limit = bytes;
    }

    /// The history file.
    pub fn history_path(&self) -> &Path {
        &self.path
    }

    fn rotated(&self) -> PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".1");
        PathBuf::from(p)
    }

    /// The keys raised and not cleared in the history (`.1`, then the current file).
    fn left_active(&self) -> Vec<String> {
        let mut open: HashSet<String> = HashSet::new();
        for path in [self.rotated(), self.path.clone()] {
            let mut bytes = Vec::new();
            if File::open(&path).and_then(|mut f| f.read_to_end(&mut bytes)).is_err() {
                continue;
            }
            for v in bytes.split(|&b| b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok()) {
                let Some(key) = v["key"].as_str() else { continue };
                match v["event"].as_str() {
                    Some("raised") => {
                        open.insert(key.to_owned());
                    }
                    Some("cleared") => {
                        open.remove(key);
                    }
                    _ => {}
                }
            }
        }
        let mut keys: Vec<String> = open.into_iter().collect();
        keys.sort();
        keys
    }

    fn line(&self, at: OffsetDateTime, event: &str, key: &str) -> Value {
        json!({"time": time_text(at), "event": event, "key": key, "station": self.station})
    }

    /// The bell rung at each raise and clear.
    pub fn bell(&self) -> Arc<Bell> {
        self.bell.clone()
    }

    /// One history line, to be written. Every raise and every clear comes through here (and
    /// nothing else does), after the change is made in the set, so this is where the bell is
    /// rung; a waiter reads the set under its lock, so it sees the change.
    fn write(&mut self, line: Value) {
        self.pending.push(line);
        self.bell.ring();
    }

    /// Raises `key`. Already active: counted, its text updated (and its severity raised if
    /// this one is higher), nothing written.
    pub fn raise(&mut self, key: &str, severity: Severity, text: &str) {
        self.raise_until(key, severity, text, None, true);
    }

    /// Raises `key` until `lasts` after the last raise, when it clears itself (at the next
    /// [`Alarms::expire`]).
    pub fn raise_for(&mut self, key: &str, severity: Severity, text: &str, lasts: Duration) {
        self.raise_until(key, severity, text, Some(OffsetDateTime::now_utc() + lasts), true);
    }

    fn raise_until(&mut self, key: &str, severity: Severity, text: &str, clears_at: Option<OffsetDateTime>, counted: bool) {
        if let Some(a) = self.active.get_mut(key) {
            if counted {
                a.alarm.count = a.alarm.count.saturating_add(1);
            }
            a.alarm.text = text.to_owned();
            a.alarm.severity = a.alarm.severity.max(severity);
            if clears_at.is_some() {
                a.clears_at = clears_at;
            }
            if counted {
                self.write_counts();
            }
            return;
        }
        let now = OffsetDateTime::now_utc();
        let mut line = self.line(now, "raised", key);
        line["severity"] = json!(severity.name());
        line["text"] = json!(text);
        let alarm = Alarm {
            key: key.to_owned(),
            station: self.station.clone(),
            severity,
            text: text.to_owned(),
            raised: now,
            cleared: None,
            count: 1,
        };
        self.active.insert(key.to_owned(), Active { alarm, clears_at });
        self.write(line);
        self.write_counts();
    }

    /// Raises `key` if it is not active; if it is, only its text (and severity, if higher) is
    /// updated: not counted. For a condition seen again and again while it lasts.
    pub fn hold(&mut self, key: &str, severity: Severity, text: &str) {
        self.raise_until(key, severity, text, None, false);
    }

    /// As [`Alarms::hold`], for an alarm raised for a while: the while starts again.
    pub fn hold_for(&mut self, key: &str, severity: Severity, text: &str, lasts: Duration) {
        self.raise_until(key, severity, text, Some(OffsetDateTime::now_utc() + lasts), false);
    }

    /// Clears `key` if it is active.
    pub fn clear(&mut self, key: &str) {
        let Some(a) = self.active.remove(key) else { return };
        let mut line = self.line(OffsetDateTime::now_utc(), "cleared", key);
        line["count"] = json!(a.alarm.count);
        self.write(line);
        self.write_counts();
    }

    /// The active keys that start with `prefix`.
    pub fn keys_with(&self, prefix: &str) -> Vec<String> {
        self.active.keys().filter(|k| k.starts_with(prefix)).cloned().collect()
    }

    /// Clears the alarms raised for a while whose time is up at `now`.
    pub fn expire(&mut self, now: OffsetDateTime) {
        let due: Vec<String> =
            self.active.iter().filter(|(_, a)| a.clears_at.is_some_and(|t| t <= now)).map(|(k, _)| k.clone()).collect();
        for k in due {
            self.clear(&k);
        }
    }

    /// Whether `key` is active.
    pub fn is_active(&self, key: &str) -> bool {
        self.active.contains_key(key)
    }

    /// The active alarms, by key.
    pub fn active(&self) -> Vec<Alarm> {
        self.active.values().map(|a| a.alarm.clone()).collect()
    }
}

/// Where alarm changes go: the set itself, or [`AlarmOps`] waiting to be applied to it.
pub trait AlarmSink {
    fn raise(&mut self, key: &str, severity: Severity, text: &str);
    fn raise_for(&mut self, key: &str, severity: Severity, text: &str, lasts: Duration);
    fn hold(&mut self, key: &str, severity: Severity, text: &str);
    fn hold_for(&mut self, key: &str, severity: Severity, text: &str, lasts: Duration);
    fn clear(&mut self, key: &str);
}

impl AlarmSink for Alarms {
    fn raise(&mut self, key: &str, severity: Severity, text: &str) {
        Alarms::raise(self, key, severity, text);
    }
    fn raise_for(&mut self, key: &str, severity: Severity, text: &str, lasts: Duration) {
        Alarms::raise_for(self, key, severity, text, lasts);
    }
    fn hold(&mut self, key: &str, severity: Severity, text: &str) {
        Alarms::hold(self, key, severity, text);
    }
    fn hold_for(&mut self, key: &str, severity: Severity, text: &str, lasts: Duration) {
        Alarms::hold_for(self, key, severity, text, lasts);
    }
    fn clear(&mut self, key: &str) {
        Alarms::clear(self, key);
    }
}

enum Op {
    Raise { key: String, severity: Severity, text: String, clears_at: Option<OffsetDateTime>, counted: bool },
    Clear(String),
    Expire(OffsetDateTime),
}

/// Alarm changes made by a thread that must never wait for the set's lock (the live watch):
/// kept in order and applied when the lock is free ([`AlarmOps::apply`]). A while is measured
/// from when the change was made.
#[derive(Default)]
pub struct AlarmOps(Vec<Op>);

impl AlarmOps {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many changes wait.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Clears what is raised for a while and is due at `now` (see [`Alarms::expire`]).
    pub fn expire(&mut self, now: OffsetDateTime) {
        self.0.push(Op::Expire(now));
    }

    /// Applies the changes to `alarms`, in the order they were made.
    pub fn apply(&mut self, alarms: &mut Alarms) {
        for op in self.0.drain(..) {
            match op {
                Op::Raise { key, severity, text, clears_at, counted } => alarms.raise_until(&key, severity, &text, clears_at, counted),
                Op::Clear(key) => alarms.clear(&key),
                Op::Expire(now) => alarms.expire(now),
            }
        }
    }

    fn push(&mut self, key: &str, severity: Severity, text: &str, lasts: Option<Duration>, counted: bool) {
        let clears_at = lasts.map(|d| OffsetDateTime::now_utc() + d);
        self.0.push(Op::Raise { key: key.to_owned(), severity, text: text.to_owned(), clears_at, counted });
    }
}

impl AlarmSink for AlarmOps {
    fn raise(&mut self, key: &str, severity: Severity, text: &str) {
        self.push(key, severity, text, None, true);
    }
    fn raise_for(&mut self, key: &str, severity: Severity, text: &str, lasts: Duration) {
        self.push(key, severity, text, Some(lasts), true);
    }
    fn hold(&mut self, key: &str, severity: Severity, text: &str) {
        self.push(key, severity, text, None, false);
    }
    fn hold_for(&mut self, key: &str, severity: Severity, text: &str, lasts: Duration) {
        self.push(key, severity, text, Some(lasts), false);
    }
    fn clear(&mut self, key: &str) {
        self.0.push(Op::Clear(key.to_owned()));
    }
}

// --- the silence watch ---------------------------------------------------------------------

/// One look of the live watch, as plain values: what [`SilenceGate::decide`] judges.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    /// The station is stopped at the main output's playhead (silent on purpose).
    pub stopped: bool,
    /// The stop list `stopped` was judged by was checked on disk in the last few seconds.
    /// While it is not (a slow or failing disk: a Stop may not have been seen), no force is
    /// begun: the fallback must never come up over a deliberate stop.
    pub stop_list_fresh: bool,
    /// The main output plays an engine.
    pub engine_source: bool,
    /// Whether the main output is seen running and playing.
    pub observable: Seen,
    /// The main output's loudest peak of the last second, dBFS (NaN: unknown).
    pub peak_db: f32,
    /// The engines' own level now, dBFS: their loudest peak in the blocks from the main
    /// output's playhead to a little ahead of it (what they have ready to go on air in the
    /// next tenth of a second); None when it cannot be read.
    pub engine_peak_db: Option<f32>,
    pub now: Instant,
}

/// Whether the main output is seen playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// Its heartbeat is fresh and its playhead moves.
    Yes,
    /// Its heartbeat is stale, its playhead does not move, or its levels cannot be read.
    No,
    /// Its heartbeat is fresh but the watch has just started and has not yet seen the
    /// playhead move (it takes two looks). The caller gives this for at most 500 ms after the
    /// watch starts. Nothing is counted; a force in place is kept and renewed.
    NotYetKnown,
}

/// What to write in the outputs' leases after a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseWrite {
    /// Nothing.
    Leave,
    /// Now + 5 s.
    Renew,
    /// 0.
    Release,
}

/// While forced, the engines' level unreadable this long releases the force (and the count
/// starts again).
pub const UNREADABLE_RELEASE_AFTER: Duration = Duration::from_secs(10);
/// The lease is renewed this often while forced.
pub const RENEW_EVERY: Duration = Duration::from_secs(1);

/// The silence watch with its gates and its lease: every decision of a look, pure.
pub struct SilenceGate {
    watch: SilenceWatch,
    unreadable_since: Option<Instant>,
    renewed: Option<Instant>,
}

impl SilenceGate {
    pub fn new(silence_seconds: u32, silence_dbfs: f32) -> SilenceGate {
        SilenceGate { watch: SilenceWatch::new(silence_seconds, silence_dbfs), unreadable_since: None, renewed: None }
    }

    /// Starts forced (a lease found in force when the supervisor starts); the next look renews.
    pub fn resume_forced(&mut self) {
        self.watch.force();
        self.unreadable_since = None;
        self.renewed = None;
    }

    pub fn forced(&self) -> bool {
        self.watch.forced()
    }

    /// One look: what the silence watch does, and what to write in the leases.
    ///
    /// - stopped, or the main output not seen playing ([`Seen::No`]: a stale heartbeat, a
    ///   playhead that does not move; or an unknown level): not judged; the count starts again
    ///   and a force ends at once;
    /// - [`Seen::NotYetKnown`] (just started): nothing counts, a force in place is kept;
    /// - not forced: counted only while the output plays an engine; a force begins only on a
    ///   stop list checked in the last few seconds (`stop_list_fresh`); a force in place is
    ///   never ended by a stale list;
    /// - forced: judged by the engines' own level whatever the output plays (released by the
    ///   first look that finds it audible, see [`SilenceWatch`]); that level unreadable (or
    ///   NaN) for over [`UNREADABLE_RELEASE_AFTER`] ends the force, and the count starts
    ///   again.
    ///
    /// The lease is renewed when the force starts and every [`RENEW_EVERY`] while it lasts, and
    /// set to 0 when it ends, whichever gate ended it.
    pub fn decide(&mut self, look: &Look) -> (SilenceAction, LeaseWrite) {
        let now = look.now;
        let engine = look.engine_peak_db.filter(|d| !d.is_nan());
        let action = if look.stopped || look.observable == Seen::No || (look.observable == Seen::Yes && look.peak_db.is_nan()) {
            self.unreadable_since = None;
            self.watch.pause()
        } else if look.observable == Seen::NotYetKnown {
            // Not judged yet: a force in place is kept (and renewed below); nothing counts.
            if self.watch.forced() {
                SilenceAction::None
            } else {
                self.watch.pause()
            }
        } else if self.watch.forced() {
            match engine {
                Some(e) => {
                    self.unreadable_since = None;
                    self.watch.observe(look.peak_db, e, now)
                }
                None => {
                    let since = *self.unreadable_since.get_or_insert(now);
                    if now.saturating_duration_since(since) > UNREADABLE_RELEASE_AFTER {
                        self.unreadable_since = None;
                        self.watch.pause()
                    } else {
                        // Not audible: the release count starts again.
                        self.watch.observe(look.peak_db, f32::NEG_INFINITY, now)
                    }
                }
            }
        } else if look.engine_source {
            if look.stop_list_fresh {
                self.watch.observe(look.peak_db, engine.unwrap_or(f32::NEG_INFINITY), now)
            } else {
                // The silence is counted, but nothing is forced on a stop list that may be old.
                // Once it is fresh again: forced at once if the silence has lasted (and the
                // station is not stopped), or the count starts again if it is stopped.
                self.watch.count_only(look.peak_db, now);
                SilenceAction::None
            }
        } else {
            self.watch.pause()
        };
        let lease = match action {
            SilenceAction::ForceFallback => {
                self.renewed = Some(now);
                LeaseWrite::Renew
            }
            SilenceAction::Release => {
                self.renewed = None;
                LeaseWrite::Release
            }
            SilenceAction::None if self.watch.forced() && self.renewed.is_none_or(|t| now.saturating_duration_since(t) >= RENEW_EVERY) => {
                self.renewed = Some(now);
                LeaseWrite::Renew
            }
            SilenceAction::None => LeaseWrite::Leave,
        };
        (action, lease)
    }
}

/// After a forced fallback is released, the programme is on probation this long: silent
/// again for [`REFORCE_AFTER`] (not `silence_seconds`), the fallback is forced again.
pub const PROBATION: Duration = Duration::from_secs(10);
/// Silence this long during the probation forces the fallback again.
pub const REFORCE_AFTER: Duration = Duration::from_secs(2);
/// The first time the fallback is forced again during a probation, the engines must then be
/// audible this long before it is released; twice as long each further time, up to
/// [`RELEASE_AFTER`]. (So a stretch of short sounds in a long silence cannot switch the
/// station to and fro for long: after a few returns the fallback holds through them.)
pub const FIRST_HOLD: Duration = Duration::from_millis(250);
/// The longest the engines must be audible before a forced fallback is released.
pub const RELEASE_AFTER: Duration = Duration::from_secs(2);

/// What the supervisor must do after a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SilenceAction {
    None,
    /// Force the fallback on every output of the station (and keep renewing the lease).
    ForceFallback,
    /// End the forced fallback.
    Release,
}

/// One station's silence rule: the programme quieter than `silence_dbfs` for
/// `silence_seconds` forces the fallback; once forced, the first look that finds the engines'
/// own level at or above it releases it, so that the fallback is gone when real audio is
/// back (the engines' level is read a little ahead of air, so the release lands on the first
/// audible moment, not after it). For [`PROBATION`] after a release, [`REFORCE_AFTER`] of
/// silence is enough to force the fallback again (a blip in a silent stretch costs 2 s of
/// silence, not `silence_seconds`), and each such return makes the next release wait for the
/// engines to stay audible ([`FIRST_HOLD`], doubling up to [`RELEASE_AFTER`]): it does not
/// go to and fro. Pure: driven by levels and instants.
///
/// The supervisor calls [`SilenceWatch::observe`] about ten times a second while the main
/// output plays an engine (or while forced), with the loudest peak of the last second, and
/// [`SilenceWatch::pause`] instead while the station is stopped (silent on purpose) or plays
/// something else (the fallback or silence: the on-fallback alarm's business).
pub struct SilenceWatch {
    after: Option<Duration>,
    threshold_db: f32,
    quiet_since: Option<Instant>,
    loud_since: Option<Instant>,
    forced: bool,
    /// When the last force was released (until the probation is over).
    released_at: Option<Instant>,
    /// How long the engines must be audible before the force in place is released.
    hold: Duration,
}

impl SilenceWatch {
    /// `silence_seconds` 0 switches the watch off.
    pub fn new(silence_seconds: u32, silence_dbfs: f32) -> SilenceWatch {
        let after = (silence_seconds > 0).then(|| Duration::from_secs(u64::from(silence_seconds)));
        SilenceWatch { after, threshold_db: silence_dbfs, quiet_since: None, loud_since: None, forced: false, released_at: None, hold: Duration::ZERO }
    }

    /// One look: `peak_db` is the main output's level, `engine_peak_db` the engines' own (read
    /// from their ring at and just ahead of the playhead), both in dBFS (digital silence is
    /// minus infinity). Not forced, only the output's level counts; forced, the output plays
    /// the fallback, so only the engines' level does.
    pub fn observe(&mut self, peak_db: f32, engine_peak_db: f32, now: Instant) -> SilenceAction {
        let Some(after) = self.after else { return SilenceAction::None };
        if self.forced {
            if engine_peak_db >= self.threshold_db {
                let since = *self.loud_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= self.hold {
                    self.forced = false;
                    self.loud_since = None;
                    self.quiet_since = None;
                    self.released_at = Some(now);
                    return SilenceAction::Release;
                }
            } else {
                self.loud_since = None;
            }
            return SilenceAction::None;
        }
        let probation = self.released_at.is_some_and(|t| now.saturating_duration_since(t) <= PROBATION);
        if !probation && self.released_at.take().is_some() {
            // The programme held for the whole probation: the next silence is a new one.
            self.hold = Duration::ZERO;
        }
        if peak_db < self.threshold_db {
            let since = *self.quiet_since.get_or_insert(now);
            let after = if probation { after.min(REFORCE_AFTER) } else { after };
            if now.saturating_duration_since(since) >= after {
                self.forced = true;
                self.quiet_since = None;
                self.loud_since = None;
                self.hold = if probation { (self.hold * 2).clamp(FIRST_HOLD, RELEASE_AFTER) } else { Duration::ZERO };
                return SilenceAction::ForceFallback;
            }
        } else {
            self.quiet_since = None;
        }
        SilenceAction::None
    }

    /// The not-forced half of [`SilenceWatch::observe`] without the force: the silence is
    /// counted (or the count ended by sound), nothing else.
    pub fn count_only(&mut self, peak_db: f32, now: Instant) {
        if self.after.is_none() || self.forced {
            return;
        }
        if peak_db < self.threshold_db {
            self.quiet_since.get_or_insert(now);
        } else {
            self.quiet_since = None;
        }
    }

    /// The station is stopped, or does not play an engine while not forced: the count starts
    /// again, and a forced fallback is released.
    pub fn pause(&mut self) -> SilenceAction {
        self.quiet_since = None;
        self.loud_since = None;
        self.released_at = None;
        self.hold = Duration::ZERO;
        if std::mem::take(&mut self.forced) { SilenceAction::Release } else { SilenceAction::None }
    }

    /// Starts forced (see [`SilenceGate::resume_forced`]).
    fn force(&mut self) {
        self.forced = self.after.is_some();
        self.quiet_since = None;
        self.loud_since = None;
        self.released_at = None;
        self.hold = Duration::ZERO;
    }

    /// Whether the watch has the fallback forced.
    pub fn forced(&self) -> bool {
        self.forced
    }
}
