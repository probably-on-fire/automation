//! Aired's engine process: wraps the block renderer in a process that keeps the station's ring
//! filled ahead of the output's playhead and keeps going whatever happens on disk.
//!
//! Two identical engines (roles a and b) run per station. They never talk to each other; they
//! stay identical because [`aired_render::Renderer::render_block`] is a pure function of files
//! on disk. Nothing here feeds the wall clock into the audio: the wall clock only stamps
//! events and crash records, and stands in for the block number of a crash decision when no
//! output has published a playhead.
//!
//! The main loop, every 5 ms:
//!
//! 1. Heartbeat the ring; read the furthest playhead of the station's outputs.
//! 2. Once a second, look at the station and state directories (see "Disk trouble" below).
//! 3. Render and write the blocks from `max(playhead, next unrendered)` to playhead +
//!    look-ahead ([`aired_ring::blocks_to_render`]): never a block below one already written,
//!    and after a stall straight from the playhead, not from blocks already in the past. A
//!    block the renderer declines (`Ok(false)`) or fails (`Err`) is not written, never filled
//!    with silence; the output then takes the other engine or the fallback player.
//! 4. Rewrite `inflight-<role>.json` when the items sounding at the newest written block change
//!    ([`crash`]); call `prepare(playhead, 1000)` so files are decoded ahead.
//! 5. Append what happened to `state/engine-<role>.events.jsonl`.
//!
//! **Catch-up.** An engine (re)started in the middle of an item must decode that file from its
//! first frame before it can give the frame it needs (seconds of work for a long MP3). Before
//! rendering, the loop calls `prepare` for the first block it is about to write; `prepare` does
//! at most about 2 s of audio's worth of decoding per call and says whether it has more to do.
//! While it has, the loop does no rendering but goes round again at once: heartbeat, playhead,
//! another slice. So no single call does the whole catch-up, and the heartbeat goes out between
//! slices. A slice is bounded by `prepare`'s budget (96 000 frames decoded or passed over, 2 s
//! of audio): well under 100 ms for WAV, more for compressed files on a slow machine or in an
//! unoptimised build, where the 100 ms heartbeat aim can be missed during catch-up. (A block
//! after the catch-up costs one render.) No thread other than the main one touches
//! the renderer, and there is no separate heartbeat thread: a heartbeat must mean the loop
//! itself is alive.
//!
//! **Disk trouble.** The state directory is `<station-dir>/state/`, created when missing, but
//! only inside a station directory that exists (a missing station directory may be a share or
//! disk not mounted yet; the engine does not create it). While either is missing or not
//! writable, the engine keeps rendering whatever it can, buffers its events, reports the
//! trouble on stderr and as an event once a minute, and treats crash recording as unavailable.
//! The crash check runs once, at start or as soon as the state directory is usable, and always
//! before this run writes a marker of its own.

mod crash;

pub use crash::*;

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aired_render::{RenderEvent, Renderer, Settings};
use aired_ring::{Geometry, PlayheadWatcher, RingWriter, Role, blocks_to_render, ring_path, wall_ns};
use serde_json::{Map, Value, json};
use time::Date;

/// The fewest and most blocks an engine renders ahead of the playhead (`--lookahead-blocks`).
pub const MIN_LOOKAHEAD_BLOCKS: u64 = 10;
pub const MAX_LOOKAHEAD_BLOCKS: u64 = 50;
/// The default look-ahead: 300 ms.
pub const DEFAULT_LOOKAHEAD_BLOCKS: u64 = 30;
/// The events file is rotated to `.1` when it would grow past this.
pub const EVENTS_MAX_BYTES: u64 = 10 * 1024 * 1024;

const LOOP_EVERY: Duration = Duration::from_millis(5);
/// How often the station and state directories are looked at.
const STATE_CHECK_EVERY: Duration = Duration::from_secs(1);
/// The same trouble is reported at most this often.
const REPORT_EVERY: Duration = Duration::from_secs(60);
/// How far ahead `prepare` is asked to decode (it caps this at 2 s itself).
const PREPARE_AHEAD_BLOCKS: u64 = 1_000;
/// Events kept while they cannot be written; older ones are dropped and counted.
const MAX_PENDING_EVENTS: usize = 10_000;
const SAMPLE_RATE: u32 = 48_000;

/// What one engine process is to do.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where the shared-memory rings and control files live.
    pub runtime_dir: PathBuf,
    pub station: String,
    /// `Role::EngineA` or `Role::EngineB`.
    pub role: Role,
    /// The station's content: audio/, logs/, library.sqlite, state/.
    pub station_dir: PathBuf,
    pub lookahead_blocks: u64,
    pub target_lufs: f64,
}

impl Config {
    /// "a" or "b": the role as file names and records spell it.
    pub fn role_name(&self) -> &'static str {
        match self.role {
            Role::EngineB => "b",
            _ => "a",
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        self.station_dir.join("state")
    }
}

// --- events -------------------------------------------------------------------------------

/// The engine's events file: one JSON object per line, `{"wall_ns","block","kind",…}`.
/// Events are queued in memory and written in one go by [`EventLog::flush`], which the loop
/// calls after its blocks are written; while the file cannot be written they stay queued (the
/// oldest dropped past 10 000, and counted).
pub struct EventLog {
    path: PathBuf,
    max_bytes: u64,
    pending: VecDeque<String>,
    dropped: u64,
}

impl EventLog {
    pub fn new(path: PathBuf, max_bytes: u64) -> EventLog {
        EventLog { path, max_bytes, pending: VecDeque::new(), dropped: 0 }
    }

    /// Queues one event; `fields` (a JSON object) adds to `wall_ns`, `block` and `kind`.
    pub fn push(&mut self, block: u64, kind: &str, fields: Value) {
        let mut line = Map::new();
        line.insert("wall_ns".into(), json!(wall_ns()));
        line.insert("block".into(), json!(block));
        line.insert("kind".into(), json!(kind));
        if let Value::Object(more) = fields {
            line.extend(more);
        }
        if self.pending.len() >= MAX_PENDING_EVENTS {
            self.pending.pop_front();
            self.dropped += 1;
        }
        self.pending.push_back(Value::Object(line).to_string());
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.dropped == 0
    }

    /// Writes every queued event, rotating the file to `.1` first when it would pass the cap.
    /// On error the events stay queued for the next call.
    pub fn flush(&mut self) -> io::Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        if self.dropped > 0 {
            let note = json!({"wall_ns": wall_ns(), "block": 0, "kind": "events_dropped", "count": self.dropped});
            self.pending.push_front(note.to_string());
            self.dropped = 0;
        }
        let mut bytes = Vec::new();
        for line in &self.pending {
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        let len = fs::metadata(&self.path).map_or(0, |m| m.len());
        if len > 0 && len + bytes.len() as u64 > self.max_bytes {
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            fs::rename(&self.path, PathBuf::from(old))?;
        }
        let mut file = OpenOptions::new().create(true).append(true).read(true).open(&self.path)?;
        if crash::ends_unfinished(&mut file)? {
            bytes.insert(0, b'\n');
        }
        file.write_all(&bytes)?;
        self.pending.clear();
        Ok(())
    }
}

/// The JSON form of a renderer event: (block, kind, fields).
fn render_event(e: &RenderEvent) -> (u64, &'static str, Value) {
    let d = |d: &Date| crash::format_date(*d).unwrap_or_default();
    match e {
        RenderEvent::NoLog { block } => (*block, "no_log", json!({})),
        RenderEvent::Gap { block, long } => (*block, "gap", json!({ "long": long })),
        RenderEvent::ItemStart { block, log_date, item_id } => {
            (*block, "item_start", json!({ "log_date": d(log_date), "item_id": item_id }))
        }
        RenderEvent::ItemEnd { block, log_date, item_id } => {
            (*block, "item_end", json!({ "log_date": d(log_date), "item_id": item_id }))
        }
        RenderEvent::StandIn { block, log_date, item_id, path } => (
            *block,
            "stand_in",
            json!({ "log_date": d(log_date), "item_id": item_id, "path": path }),
        ),
        RenderEvent::DecodeFailed { block, log_date, item_id, path, reason } => (
            *block,
            "decode_failed",
            json!({ "log_date": d(log_date), "item_id": item_id, "path": path, "reason": reason }),
        ),
        RenderEvent::FileMismatch { block, log_date, item_id, path } => (
            *block,
            "file_mismatch",
            json!({ "log_date": d(log_date), "item_id": item_id, "path": path }),
        ),
        RenderEvent::LogUnreadable { block, log_date, reason } => {
            (*block, "log_unreadable", json!({ "log_date": d(log_date), "reason": reason }))
        }
    }
}

/// Lets the same report through at most once per [`REPORT_EVERY`].
#[derive(Default)]
struct Reports {
    last: HashMap<String, Instant>,
}

impl Reports {
    fn due(&mut self, key: &str) -> bool {
        let now = Instant::now();
        if self.last.len() > 256 {
            self.last.retain(|_, t| now.duration_since(*t) < REPORT_EVERY);
        }
        match self.last.get(key) {
            Some(t) if now.duration_since(*t) < REPORT_EVERY => false,
            _ => {
                self.last.insert(key.to_string(), now);
                true
            }
        }
    }
}

// --- the engine ---------------------------------------------------------------------------

struct Engine<'a> {
    cfg: &'a Config,
    state_dir: PathBuf,
    renderer: Renderer,
    watcher: PlayheadWatcher,
    events: EventLog,
    reports: Reports,
    playhead: Option<u64>,
    /// The first block not yet rendered (written or not).
    next: u64,
    newest_written: Option<u64>,
    /// The block and the item set the marker was last brought up to date for.
    marker_block: Option<u64>,
    marker_items: Option<Vec<(Date, String)>>,
    /// The state directory exists (inside an existing station directory).
    state_ok: bool,
    crash_checked: bool,
    state_checked_at: Option<Instant>,
}

/// Runs the engine until `stop` is set: opens the ring (retrying every second until it can),
/// then runs the main loop. On stop it deletes the in-flight marker and writes a last event.
///
/// The station id must already have been checked (`aired_ring::ring_path`); with a bad one this
/// returns at once.
pub fn run(cfg: &Config, stop: &AtomicBool, priority: &str) {
    let settings = Settings { target_lufs: cfg.target_lufs, ..Settings::default() };
    let mut reports = Reports::default();
    let renderer = loop {
        // `Renderer::new` reads nothing from disk today; should that change, a failure is
        // reported and retried, never a reason to exit.
        match Renderer::new(&cfg.station_dir, settings.clone()) {
            Ok(r) => break r,
            Err(e) => {
                if reports.due("renderer") {
                    eprintln!("aired-engine[{}]: cannot start the renderer: {e}; retrying", cfg.role_name());
                }
                sleep_unless_stopped(Duration::from_secs(1), stop);
                if stop.load(Ordering::SeqCst) {
                    return;
                }
            }
        }
    };
    let Ok(watcher) = PlayheadWatcher::new(&cfg.runtime_dir, &cfg.station) else {
        eprintln!("aired-engine[{}]: bad station id {:?}", cfg.role_name(), cfg.station);
        return;
    };
    let state_dir = cfg.state_dir();
    let events_path = state_dir.join(format!("engine-{}.events.jsonl", cfg.role_name()));
    let mut engine = Engine {
        cfg,
        state_dir,
        renderer,
        watcher,
        events: EventLog::new(events_path, EVENTS_MAX_BYTES),
        reports,
        playhead: None,
        next: 0,
        newest_written: None,
        marker_block: None,
        marker_items: None,
        state_ok: false,
        crash_checked: false,
        state_checked_at: None,
    };
    engine.read_playhead();
    let block = engine.event_block();
    engine.events.push(
        block,
        "started",
        json!({
            "pid": std::process::id(),
            "role": cfg.role_name(),
            "lookahead_blocks": cfg.lookahead_blocks,
            "target_lufs": cfg.target_lufs,
            "priority": priority,
        }),
    );
    // The crash check comes before any rendering.
    engine.maintain_state();
    engine.flush_events();
    if let Some(mut writer) = engine.open_ring(stop) {
        engine.main_loop(&mut writer, stop);
    }
    engine.stop();
}

impl Engine<'_> {
    fn role(&self) -> &'static str {
        self.cfg.role_name()
    }

    /// The block engine events are stamped with: the playhead, else the wall clock's block.
    fn event_block(&self) -> u64 {
        self.playhead.unwrap_or_else(|| wall_ns() / 10_000_000)
    }

    fn read_playhead(&mut self) {
        // None means no new information (no output yet, or momentarily busy): keep the last one.
        if let Some(s) = self.watcher.max_playhead() {
            self.playhead = Some(s.playhead_block);
        }
    }

    /// Reports trouble on stderr and as an event, at most once a minute per `key`.
    fn report(&mut self, key: &str, kind: &str, message: String) {
        if !self.reports.due(key) {
            return;
        }
        eprintln!("aired-engine[{}]: {message}", self.role());
        let block = self.event_block();
        self.events.push(block, kind, json!({ "message": message }));
    }

    fn open_ring(&mut self, stop: &AtomicBool) -> Option<RingWriter> {
        let path = match ring_path(&self.cfg.runtime_dir, &self.cfg.station, self.cfg.role) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("aired-engine[{}]: {e}", self.role());
                return None;
            }
        };
        let g = Geometry::program(SAMPLE_RATE);
        while !stop.load(Ordering::SeqCst) {
            let opened = match path.parent().map(fs::create_dir_all) {
                Some(Err(e)) => Err(e.to_string()),
                _ => RingWriter::open(&path, g).map_err(|e| e.to_string()),
            };
            match opened {
                Ok(w) => return Some(w),
                Err(e) => {
                    let msg = format!("cannot open ring {}: {e}; retrying", path.display());
                    self.report("ring", "ring_unavailable", msg);
                    self.flush_events();
                }
            }
            sleep_unless_stopped(Duration::from_secs(1), stop);
        }
        None
    }

    fn main_loop(&mut self, writer: &mut RingWriter, stop: &AtomicBool) {
        let mut buf = vec![0.0f32; Geometry::program(SAMPLE_RATE).block_samples()];
        while !stop.load(Ordering::SeqCst) {
            writer.heartbeat();
            self.read_playhead();
            self.maintain_state();
            let mut catching_up = false;
            if let Some(p) = self.playhead {
                let window = blocks_to_render(p, self.next, self.cfg.lookahead_blocks);
                if !window.is_empty() {
                    // A slice of catch-up decoding; render only once there is none left.
                    catching_up = self.renderer.prepare(window.start, self.cfg.lookahead_blocks);
                }
                if !catching_up {
                    for k in window {
                        writer.heartbeat();
                        self.render_one(writer, k, &mut buf);
                    }
                    self.update_marker();
                    self.renderer.prepare(p, PREPARE_AHEAD_BLOCKS);
                }
            }
            for e in self.renderer.take_events() {
                let (block, kind, fields) = render_event(&e);
                self.events.push(block, kind, fields);
            }
            self.flush_events();
            if !catching_up {
                std::thread::sleep(LOOP_EVERY);
            }
        }
    }

    /// Renders block `k` and writes it if the renderer gave it.
    fn render_one(&mut self, writer: &mut RingWriter, k: u64, buf: &mut [f32]) {
        match self.renderer.render_block(k, buf) {
            Ok(true) => {
                writer.write_block(k, buf);
                self.newest_written = Some(k);
            }
            Ok(false) => {}
            Err(e) => {
                let text = e.to_string();
                if self.reports.due(&format!("render_error:{text}")) {
                    eprintln!("aired-engine[{}]: block {k}: {text}", self.role());
                    self.events.push(k, "render_error", json!({ "error": text }));
                }
            }
        }
        self.next = k + 1;
    }

    /// Once a second: is there a station directory, and a state directory inside it? Runs the
    /// crash check the first time there is.
    fn maintain_state(&mut self) {
        if self.state_checked_at.is_some_and(|t| t.elapsed() < STATE_CHECK_EVERY) {
            return;
        }
        self.state_checked_at = Some(Instant::now());
        if !self.cfg.station_dir.is_dir() {
            self.state_ok = false;
            let msg = format!(
                "station dir {} is missing or not a directory; waiting for it",
                self.cfg.station_dir.display()
            );
            self.report("station_dir", "station_dir_unavailable", msg);
            return;
        }
        if let Err(e) = fs::create_dir(&self.state_dir) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                let msg = format!("cannot create state dir {}: {e}", self.state_dir.display());
                self.report("state_dir", "state_dir_unavailable", msg);
            }
        }
        self.state_ok = self.state_dir.is_dir();
        if self.state_ok && !self.crash_checked {
            self.check_crashes();
        }
    }

    fn check_crashes(&mut self) {
        let now_block = self.event_block();
        match crash::check_crashes(&self.state_dir, self.role(), now_block) {
            Ok(c) => {
                self.crash_checked = true;
                if !c.recorded.is_empty() {
                    let items: Vec<Value> = c
                        .recorded
                        .iter()
                        .map(|r| json!({ "log_date": format_date_or_empty(r.log_date), "item_id": r.item_id }))
                        .collect();
                    self.events.push(now_block, "crash_recorded", json!({ "items": items }));
                }
                for s in c.skips {
                    let fields = json!({
                        "log_date": format_date_or_empty(s.log_date),
                        "item_id": s.item_id,
                        "from_block": s.from_block,
                    });
                    self.events.push(now_block, "skip_decided", fields);
                }
            }
            Err(e) => {
                let msg = format!("crash check failed in {}: {e}; retrying", self.state_dir.display());
                self.report("crash_check", "crash_check_failed", msg);
            }
        }
    }

    /// Brings the in-flight marker up to date with the items sounding at the newest written
    /// block. Only after the crash check: before it, the marker on disk is the last run's.
    fn update_marker(&mut self) {
        let Some(k) = self.newest_written else { return };
        if !(self.state_ok && self.crash_checked) || self.marker_block == Some(k) {
            return;
        }
        self.marker_block = Some(k);
        let items = self.renderer.sounding(k);
        if self.marker_items.as_ref() == Some(&items) {
            return;
        }
        match crash::write_inflight(&self.state_dir, self.role(), &items, wall_ns()) {
            Ok(()) => self.marker_items = Some(items),
            Err(e) => {
                let msg = format!("cannot write the in-flight marker in {}: {e}", self.state_dir.display());
                self.report("marker", "marker_write_failed", msg);
            }
        }
    }

    fn flush_events(&mut self) {
        if !self.state_ok || self.events.is_empty() {
            return;
        }
        if let Err(e) = self.events.flush() {
            let msg = format!("cannot write events to {}: {e}", self.events.path.display());
            self.report("events", "events_write_failed", msg);
        }
    }

    /// A clean stop: the marker goes (this run did not crash), and a last event is written.
    fn stop(&mut self) {
        if self.state_ok && self.crash_checked {
            if let Err(e) = crash::clear_inflight(&self.state_dir, self.role()) {
                eprintln!("aired-engine[{}]: cannot delete the in-flight marker: {e}", self.role());
            }
        }
        let block = self.event_block();
        self.events.push(block, "stopped", json!({}));
        self.flush_events();
    }
}

fn format_date_or_empty(d: Date) -> String {
    crash::format_date(d).unwrap_or_default()
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let end = Instant::now() + total;
    while !stop.load(Ordering::SeqCst) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn lines(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn events_have_the_common_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engine-a.events.jsonl");
        let mut ev = EventLog::new(path.clone(), EVENTS_MAX_BYTES);
        ev.push(42, "gap", json!({"long": true}));
        ev.flush().unwrap();
        let got = lines(&path);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0]["block"].as_u64(), got[0]["kind"].as_str()), (Some(42), Some("gap")));
        assert_eq!(got[0]["long"], true);
        assert!(got[0]["wall_ns"].as_u64().is_some_and(|n| n > 0));
    }

    #[test]
    fn events_rotate_once_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engine-a.events.jsonl");
        let old = dir.path().join("engine-a.events.jsonl.1");
        let mut ev = EventLog::new(path.clone(), 1_000);
        for round in 0..3u64 {
            for i in 0..8 {
                ev.push(round * 100 + i, "item_start", json!({"item_id": "x".repeat(40)}));
            }
            ev.flush().unwrap();
            assert!(fs::metadata(&path).unwrap().len() <= 1_000);
        }
        // Three batches of ~900 bytes: the newest in the file, the one before it in `.1`.
        assert_eq!(lines(&path).first().unwrap()["block"], 200);
        assert_eq!(lines(&old).first().unwrap()["block"], 100);
        assert!(!dir.path().join("engine-a.events.jsonl.1.1").exists());
    }

    #[test]
    fn unwritable_events_stay_queued() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("engine-a.events.jsonl");
        let mut ev = EventLog::new(path.clone(), EVENTS_MAX_BYTES);
        ev.push(1, "started", json!({}));
        assert!(ev.flush().is_err());
        fs::create_dir(dir.path().join("missing")).unwrap();
        ev.push(2, "no_log", json!({}));
        ev.flush().unwrap();
        let kinds: Vec<Value> = lines(&path).into_iter().map(|v| v["kind"].clone()).collect();
        assert_eq!(kinds, vec![json!("started"), json!("no_log")]);
    }

    #[test]
    fn reports_are_once_a_minute_per_key() {
        let mut r = Reports::default();
        assert!(r.due("a"));
        assert!(!r.due("a"));
        assert!(r.due("b"));
        r.last.insert("a".into(), Instant::now() - REPORT_EVERY);
        assert!(r.due("a"));
    }
}
