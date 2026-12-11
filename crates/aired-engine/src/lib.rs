//! Aired's engine process: wraps the block renderer in a process that keeps the station's ring
//! filled ahead of the output's playhead and keeps going whatever happens on disk.
//!
//! Two identical engines (roles a and b) run per station. They never talk to each other; they
//! stay identical because [`aired_render::Renderer::render_block`] is a pure function of files
//! on disk. Nothing here feeds the wall clock into the audio: the wall clock only stamps
//! events and crash records, and stands in for the block number of a crash decision when no
//! output has published a playhead within a second of start-up.
//!
//! At start-up: open the ring, wait up to 1 s for a playhead, run the crash check ([`crash`]),
//! write the status record ([`aired_ring::engine_status`]), then the main loop, every 5 ms:
//!
//! 1. Heartbeat the ring; read the furthest playhead of the station's outputs
//!    ([`aired_ring::Playheads`]: a helper thread finds, opens and re-checks the control files;
//!    the loop only reads the ones already open, which never blocks).
//! 2. Once a second, look at the station and state directories (see "Disk trouble" below), and
//!    check that the ring, the in-flight record and the status record are still the files at
//!    their paths; when a path now names another file or none (the runtime or state folder was
//!    removed and made again), open it again (`mapping_reopened`) and render the look-ahead
//!    again from the playhead into the new ring.
//! 3. Look at the state lists (published logs, skips, stops; [`Renderer::refresh_state`]: one
//!    `stat` each, a read only when one grew). Then decode one slice for the window
//!    (`prepare(first block, look-ahead)`), and render and write the blocks
//!    [`aired_ring::plan_render`] names: from `max(playhead, next unrendered)` to playhead +
//!    look-ahead, so never a block below one already written, and after a stall straight from
//!    the playhead, not from blocks already in the past. The state lists are looked at again
//!    before every block. Only when the ring no longer holds the playhead's block (an output
//!    restarted far back) does the engine start again from the playhead (`playhead_reset`). A
//!    block the renderer declines (`Ok(false)`) or fails (`Err`) is not written, never filled
//!    with silence; the output then takes the other engine or the fallback player.
//! 4. When the window needed no more decoding, one slice of `prepare(playhead, 1000)` so files
//!    are read ahead.
//! 5. About every 100 ms, update the status record (run id, pid, next unrendered block,
//!    heartbeat, whether the playhead's block is stopped).
//! 6. Hand what happened to the logger ([`aired_proc::log`]), whose own thread appends it to
//!    `state/engine-<role>.events.jsonl`: the loop never waits on stderr or on the disk.
//!
//! **A record that comes too late.** Every record that changes what plays (a published version,
//! a skip, a stop or resume) carries a `from_block` meant to lie past anything an engine has
//! rendered. When one read can change a block the engine has rendered at or past the playhead
//! (the first block it changes, its `from_block`, or for a stop or resume, which can change the
//! fade just before it, its `from_block` minus the hard fade, lies below the engine's next
//! unrendered block, and so does the playhead), the engine logs `late_state` (the
//! record's kind and `from_block`: the supervisor treats it as an alarm) and renders again from
//! `max(first block it changes, playhead)`, overwriting those ring slots
//! (a reader never takes a torn block: [`aired_ring::RingWriter::write_block`]). Blocks the
//! output has already taken may then differ between the engines; nothing else does.
//!
//! The in-flight record (`state/inflight-<role>.bin`) is kept by the renderer's decode observer:
//! it names the item whose file is inside a store-file call at this moment, so a crash is
//! pinned on the item being read, whether that is the one on air or the next one being read
//! ahead.
//!
//! **Reading ahead is sliced by time.** Every `prepare` call stops after about 5 ms of
//! wall-clock work ([`aired_render::DEFAULT_PREPARE_BUDGET`]) and says whether it has more to
//! do; a render needs no catch-up (it reads store files at computed offsets: starting mid-file
//! is one seek), so it never holds the loop for long either. When a slice stopped with more to
//! do, the loop comes round again after 1 ms instead of 5. The clock decides only how much is
//! read ahead per call, never what a block holds. No thread other than the main one touches the
//! renderer, and there is no separate heartbeat thread: a heartbeat must mean the loop itself
//! is alive.
//!
//! **Disk trouble.** The state directory is `<station-dir>/state/`, created when missing, but
//! only inside a station directory that exists (a missing station directory may be a share or
//! disk not mounted yet; the engine does not create it). While either is missing or not
//! writable, the engine keeps rendering whatever it can, its events stay queued in the logger
//! (which retries every second), it reports the trouble on stderr and as an event once a
//! minute, and treats crash recording as unavailable.
//! The crash check runs once, at start or as soon as the state directory is usable; until it has
//! run, the in-flight record is not touched (it still holds what the last run left).

mod crash;

pub use crash::*;
pub use aired_ring::engine_status::{EngineStatus, STATUS_SIZE, read_status, status_path, try_read_status};

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aired_proc::log::{EventFile, json_str};
use aired_render::{DecodePhase, RenderEvent, Renderer, Settings};
use aired_ring::engine_status::StatusWriter;
use aired_ring::{
    ControlBlock, Geometry, PlayheadNote, Playheads, RingWriter, Role, plan_render, ring_path, station_dir,
    wall_ns,
};
use serde_json::{Map, Value, json};
use time::Date;

/// The look-ahead limits (`--lookahead-blocks`), shared by every ring writer.
pub use aired_ring::{DEFAULT_LOOKAHEAD_BLOCKS, MAX_LOOKAHEAD_BLOCKS, MIN_LOOKAHEAD_BLOCKS};
/// Writes one line to stderr without blocking or panicking (see [`aired_proc::log`]).
pub use aired_proc::say;
/// Opens one output's control file; the engine uses `ControlBlock::open`, tests a slow one.
pub use aired_ring::ControlOpener;
/// The events file is rotated to `.1` when it would grow past this.
pub const EVENTS_MAX_BYTES: u64 = 10 * 1024 * 1024;

const LOOP_EVERY: Duration = Duration::from_millis(5);
/// The pause after a `prepare` slice that had more to do, so the other engine and the output
/// are not starved.
const CATCH_UP_PAUSE: Duration = Duration::from_millis(1);
/// How often the status record is updated.
const STATUS_EVERY: Duration = Duration::from_millis(100);
/// How often the station and state directories are looked at.
const STATE_CHECK_EVERY: Duration = Duration::from_secs(1);
/// The same trouble is reported at most this often.
const REPORT_EVERY: Duration = Duration::from_secs(60);
/// How long start-up waits for a published playhead before using the wall clock's block.
const FIRST_PLAYHEAD_WAIT: Duration = Duration::from_secs(1);
/// How often the mapped files are checked against their paths.
const MAPPING_CHECK_EVERY: Duration = Duration::from_secs(1);
/// How far ahead `prepare` is asked to read (it caps this at 2 s itself; each call is a slice
/// of about 5 ms of work, [`aired_render::DEFAULT_PREPARE_BUDGET`]).
const PREPARE_AHEAD_BLOCKS: u64 = 1_000;
const SAMPLE_RATE: u32 = 48_000;

/// What one engine process is to do.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where the shared-memory rings and control files live.
    pub runtime_dir: PathBuf,
    pub station: String,
    /// `Role::EngineA` or `Role::EngineB`.
    pub role: Role,
    /// The station's content: store/, library.sqlite, state/ (the published logs are there).
    pub station_dir: PathBuf,
    pub lookahead_blocks: u64,
    pub target_lufs: f64,
    /// Test only (`--test-abort-on-item`): abort the process as a decoder crash would, the
    /// moment a decoder call for this item id begins (after the in-flight record names it).
    pub abort_on_item: Option<String>,
    /// Test only (`--test-decode-delay-us`): every decoder call (an open or a read) is made
    /// this much slower, as on a slow machine. It changes timing, never samples.
    pub decode_delay: Option<Duration>,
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

/// `<state_dir>/engine-<role>.events.jsonl`: the events file of the engine with role `role`
/// (`a` or `b`); the previous one, after a rotation, is the same path with `.1` added.
pub fn engine_events_path(state_dir: &Path, role: &str) -> PathBuf {
    state_dir.join(format!("engine-{role}.events.jsonl"))
}

/// The engine's events file: one JSON object per line, `{"wall_ns","block","kind",…}`. Each
/// event is handed to the logger's thread at once ([`aired_proc::log::EventFile`]), which
/// appends it, rotates the file once past the cap, and keeps events queued (and retries) while
/// the file cannot be written.
pub struct EventLog {
    file: EventFile,
}

/// The engine's form of a note the logger adds itself (`events_dropped`, `events_rotate_failed`).
fn engine_note(kind: &str, members: &str) -> String {
    format!("{{\"wall_ns\":{},\"block\":0,\"kind\":{},{members}}}", wall_ns(), json_str(kind))
}

impl EventLog {
    pub fn new(path: PathBuf, max_bytes: u64) -> EventLog {
        EventLog { file: EventFile::new(path, max_bytes, engine_note) }
    }

    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// Hands one event to the logger; `fields` (a JSON object) adds to `wall_ns`, `block` and
    /// `kind`. Never blocks.
    pub fn push(&mut self, block: u64, kind: &str, fields: Value) {
        let mut line = Map::new();
        line.insert("wall_ns".into(), json!(wall_ns()));
        line.insert("block".into(), json!(block));
        line.insert("kind".into(), json!(kind));
        if let Value::Object(more) = fields {
            line.extend(more);
        }
        self.file.append(Value::Object(line).to_string());
    }
}

/// The JSON form of a renderer event: (block, kind, fields).
fn render_event(e: &RenderEvent) -> (u64, &'static str, Value) {
    let d = |d: &Date| date_str(*d);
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
        RenderEvent::LogUnreadable { block, log_date, version, reason } => (
            *block,
            "log_unreadable",
            json!({ "log_date": d(log_date), "version": version, "reason": reason }),
        ),
        RenderEvent::SkipsUnreadable { block, reason } => (*block, "skips_unreadable", json!({ "reason": reason })),
        RenderEvent::CommandsUnreadable { block, reason } => {
            (*block, "commands_unreadable", json!({ "reason": reason }))
        }
        RenderEvent::LogListUnreadable { block, reason } => {
            (*block, "log_list_unreadable", json!({ "reason": reason }))
        }
        RenderEvent::Stopped { block } => (*block, "stopped_on_air", json!({})),
        RenderEvent::Resumed { block } => (*block, "resumed_on_air", json!({})),
        RenderEvent::NoHardAnchor { block } => (*block, "no_hard_anchor", json!({})),
    }
}

fn date_str(d: Date) -> String {
    crash::format_date(d).unwrap_or_default()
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

/// The in-flight record, once the crash check has handed it to this run; the decode observer
/// writes it.
type RecordSlot = Rc<RefCell<Option<InflightRecord>>>;

struct Engine<'a> {
    cfg: &'a Config,
    g: Geometry,
    state_dir: PathBuf,
    run_id: u64,
    renderer: Renderer,
    playheads: Playheads,
    ring_path: PathBuf,
    events: EventLog,
    reports: Reports,
    record: RecordSlot,
    /// The status record, once the state directory is there.
    status: Option<StatusWriter>,
    status_written_at: Option<Instant>,
    playhead: Option<u64>,
    /// The first block not yet rendered (written or not).
    next: u64,
    /// The state directory exists (inside an existing station directory).
    state_ok: bool,
    crash_checked: bool,
    state_checked_at: Option<Instant>,
    mappings_checked_at: Instant,
}

/// Runs the engine until `stop` is set. See the crate docs.
pub fn run(cfg: &Config, stop: &AtomicBool, priority: &str) {
    let open: ControlOpener = Arc::new(|p: &Path| ControlBlock::open(p).ok());
    run_with_opener(cfg, stop, priority, open);
}

/// [`run`] with another way of opening control files (a test hook).
#[doc(hidden)]
pub fn run_with_opener(cfg: &Config, stop: &AtomicBool, priority: &str, open: ControlOpener) {
    let settings = Settings { target_lufs: cfg.target_lufs, ..Settings::default() };
    let mut reports = Reports::default();
    let mut renderer = loop {
        // `Renderer::new` only looks at what is on disk (nothing has to exist) and does not
        // fail today; should that change, a failure is reported and retried, never a reason
        // to exit.
        match Renderer::new(&cfg.station_dir, settings.clone()) {
            Ok(r) => break r,
            Err(e) => {
                if reports.due("renderer") {
                    say(format_args!("aired-engine[{}]: cannot start the renderer: {e}; retrying", cfg.role_name()));
                }
                sleep_unless_stopped(Duration::from_secs(1), stop);
                if stop.load(Ordering::SeqCst) {
                    return;
                }
            }
        }
    };
    let (Ok(control_dir), Ok(ring_path)) =
        (station_dir(&cfg.runtime_dir, &cfg.station), ring_path(&cfg.runtime_dir, &cfg.station, cfg.role))
    else {
        say(format_args!("aired-engine[{}]: bad station id {:?}", cfg.role_name(), cfg.station));
        return;
    };
    let record: RecordSlot = Rc::new(RefCell::new(None));
    renderer.set_decode_observer(decode_observer(record.clone(), cfg.abort_on_item.clone(), cfg.decode_delay));
    let state_dir = cfg.state_dir();
    let events_path = engine_events_path(&state_dir, cfg.role_name());
    let mut engine = Engine {
        cfg,
        g: Geometry::program(SAMPLE_RATE),
        state_dir,
        run_id: new_run_id(),
        renderer,
        playheads: Playheads::with_opener(control_dir, open),
        ring_path,
        events: EventLog::new(events_path, EVENTS_MAX_BYTES),
        reports,
        record,
        status: None,
        status_written_at: None,
        playhead: None,
        next: 0,
        state_ok: false,
        crash_checked: false,
        state_checked_at: None,
        mappings_checked_at: Instant::now(),
    };
    if let Some(mut writer) = engine.open_ring(stop) {
        engine.wait_for_playhead(&writer, stop);
        let block = engine.event_block();
        engine.events.push(
            block,
            "started",
            json!({
                "pid": std::process::id(),
                "role": cfg.role_name(),
                "run_id": engine.run_id,
                "lookahead_blocks": cfg.lookahead_blocks,
                "target_lufs": cfg.target_lufs,
                "priority": priority,
            }),
        );
        // The crash check comes before any rendering, the first status record right after.
        engine.maintain_state();
        engine.write_status();
        engine.main_loop(&mut writer, stop);
    }
    engine.stop();
}

/// The renderer's decode observer: keeps the in-flight record (once this run has it), and for
/// the test hooks aborts the process when a decoder call for that item begins, or makes every
/// decoder call slower.
fn decode_observer(
    record: RecordSlot,
    abort_on_item: Option<String>,
    delay: Option<Duration>,
) -> Box<dyn FnMut(DecodePhase, Date, &str)> {
    Box::new(move |phase, log_date, item_id| {
        if let Some(rec) = record.borrow_mut().as_mut() {
            match phase {
                DecodePhase::Begin => rec.begin(log_date, item_id),
                DecodePhase::End => rec.end(),
            }
        }
        if phase == DecodePhase::Begin && abort_on_item.as_deref() == Some(item_id) {
            // Test hook: stands in for a decoder that crashes on this item's file.
            abort_now();
        }
        if let (DecodePhase::Begin, Some(d)) = (phase, delay) {
            // Test hook: a slow machine's decoder.
            std::thread::sleep(d);
        }
    })
}

/// Aborts, as a crashing decoder would. With crash dumps off (the default, see
/// [`aired_proc::disable_crash_dumps`]) the process is gone at once; with `--crash-dumps` it
/// dumps core like any other crash.
fn abort_now() -> ! {
    std::process::abort();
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
        if let Some(p) = self.playheads.latest() {
            self.playhead = Some(p);
        }
        for note in self.playheads.take_notes() {
            let block = self.event_block();
            let (kind, fields) = match note {
                PlayheadNote::ControlReopened(p) => {
                    ("mapping_reopened", json!({ "file": "control", "path": p.display().to_string() }))
                }
                PlayheadNote::ControlGone(p) => ("control_gone", json!({ "path": p.display().to_string() })),
                PlayheadNote::HelperRestarted(why) => ("playhead_helper_restarted", json!({ "reason": why })),
                PlayheadNote::HelperUnavailable(e) => ("playhead_helper_unavailable", json!({ "error": e })),
            };
            self.events.push(block, kind, fields);
        }
    }

    /// Start-up: gives an output up to a second to be found, so the crash check's block comes
    /// from a playhead rather than the wall clock whenever an output is playing.
    fn wait_for_playhead(&mut self, writer: &RingWriter, stop: &AtomicBool) {
        let end = Instant::now() + FIRST_PLAYHEAD_WAIT;
        while self.playhead.is_none() && Instant::now() < end && !stop.load(Ordering::SeqCst) {
            writer.heartbeat();
            self.read_playhead();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Reports trouble on stderr and as an event, at most once a minute per `key`.
    fn report(&mut self, key: &str, kind: &str, message: String) {
        if !self.reports.due(key) {
            return;
        }
        say(format_args!("aired-engine[{}]: {message}", self.role()));
        let block = self.event_block();
        self.events.push(block, kind, json!({ "message": message }));
    }

    fn try_open_ring(&self) -> Result<RingWriter, String> {
        let path = &self.ring_path;
        match path.parent().map(fs::create_dir_all) {
            Some(Err(e)) => Err(e.to_string()),
            _ => RingWriter::open(path, self.g).map_err(|e| e.to_string()),
        }
    }

    fn open_ring(&mut self, stop: &AtomicBool) -> Option<RingWriter> {
        while !stop.load(Ordering::SeqCst) {
            match self.try_open_ring() {
                Ok(w) => return Some(w),
                Err(e) => {
                    let msg = format!("cannot open ring {}: {e}; retrying", self.ring_path.display());
                    self.report("ring", "ring_unavailable", msg);
                }
            }
            sleep_unless_stopped(Duration::from_secs(1), stop);
        }
        None
    }

    /// Once a second: are the ring and the in-flight record still the files at their paths?
    /// A path that names another file or none is opened again; the new ring gets the
    /// look-ahead again from the playhead.
    fn check_mappings(&mut self, writer: &mut RingWriter) {
        if self.mappings_checked_at.elapsed() < MAPPING_CHECK_EVERY {
            return;
        }
        self.mappings_checked_at = Instant::now();
        if !writer.still_at(&self.ring_path) {
            match self.try_open_ring() {
                Ok(w) => {
                    *writer = w;
                    // Nothing of what was written is in the new file.
                    self.next = 0;
                    let block = self.event_block();
                    let fields = json!({ "file": "ring", "path": self.ring_path.display().to_string() });
                    self.events.push(block, "mapping_reopened", fields);
                }
                Err(e) => {
                    let msg = format!("ring {} was replaced; cannot open it again: {e}", self.ring_path.display());
                    self.report("ring_reopen", "ring_unavailable", msg);
                }
            }
        }
        if !self.state_ok {
            return;
        }
        let stale = self.record.borrow().as_ref().is_some_and(|r| !r.still_at_path());
        if stale {
            let started = self.record.borrow().as_ref().map_or(0, InflightRecord::run_started_ns);
            match InflightRecord::open(&self.state_dir, self.role()) {
                Ok(mut rec) => {
                    rec.start_run_at(self.run_id, started);
                    *self.record.borrow_mut() = Some(rec);
                    let block = self.event_block();
                    let path = inflight_path(&self.state_dir, self.role()).display().to_string();
                    self.events.push(block, "mapping_reopened", json!({ "file": "inflight", "path": path }));
                }
                Err(e) => {
                    let msg = format!("in-flight record was replaced; cannot open it again: {e}");
                    self.report("inflight_reopen", "crash_check_failed", msg);
                }
            }
        }
        if self.status.as_ref().is_some_and(|w| !w.still_at_path()) {
            self.status = None;
            if self.open_status() {
                let block = self.event_block();
                let path = status_path(&self.state_dir, self.role()).display().to_string();
                self.events.push(block, "mapping_reopened", json!({ "file": "status", "path": path }));
                self.write_status();
            }
        }
    }

    /// Opens the status record (once the state directory is there). True when it is open now.
    fn open_status(&mut self) -> bool {
        if self.status.is_some() {
            return true;
        }
        if !self.state_ok {
            return false;
        }
        match StatusWriter::open(&self.state_dir, self.role()) {
            Ok(w) => {
                self.status = Some(w);
                true
            }
            Err(e) => {
                let msg = format!("cannot open the status record in {}: {e}", self.state_dir.display());
                self.report("status", "status_unavailable", msg);
                false
            }
        }
    }

    /// Updates the status record now.
    fn write_status(&mut self) {
        if !self.open_status() {
            return;
        }
        self.status_written_at = Some(Instant::now());
        let st = EngineStatus {
            run_id: self.run_id,
            pid: std::process::id(),
            next_unrendered: self.next,
            heartbeat_ms: wall_ns() / 1_000_000,
            stopped: self.playhead.is_some_and(|p| self.renderer.stopped(p)),
        };
        if let Some(w) = &self.status {
            w.write(&st);
        }
    }

    /// Looks at the state lists, and goes back to render again from a record that came in too
    /// late (see the crate docs). Returns the block rendering goes on from, when it went back.
    fn check_state(&mut self, playhead: u64) -> Option<u64> {
        self.renderer.refresh_state();
        let mut back = None;
        for rec in self.renderer.take_new_records() {
            // A stop or resume can change the fade just before its block, too.
            if let Some(target) = late_rewind(self.next, rec.changes_from, playhead) {
                let fields = json!({ "record": rec.kind.name(), "from_block": rec.from_block });
                self.events.push(playhead, "late_state", fields);
                self.next = target;
                back = Some(target);
            }
        }
        back
    }

    fn main_loop(&mut self, writer: &mut RingWriter, stop: &AtomicBool) {
        let mut buf = vec![0.0f32; self.g.block_samples()];
        while !stop.load(Ordering::SeqCst) {
            writer.heartbeat();
            self.read_playhead();
            self.maintain_state();
            self.check_mappings(writer);
            // A `prepare` slice stopped for its time budget with more to do: the loop comes
            // round again after a short pause instead of the usual 5 ms.
            let mut busy = false;
            if let Some(p) = self.playhead {
                self.check_state(p);
                let plan = plan_render(p, self.next, self.cfg.lookahead_blocks, self.g.slots);
                if let Some(from_block) = plan.reset_from {
                    // An output that came back further behind than the ring holds is followed
                    // from its playhead; closer than that, nothing below what was written is
                    // written again.
                    self.events.push(p, "playhead_reset", json!({ "from_block": from_block }));
                    self.next = p;
                }
                let window = plan.blocks;
                if !window.is_empty() {
                    // A slice (about 5 ms) of reading ahead for the window, then every block
                    // of it in order, the state lists looked at before each.
                    busy = self.renderer.prepare(window.start, self.cfg.lookahead_blocks);
                    let mut k = window.start;
                    while k < window.end {
                        writer.heartbeat();
                        if let Some(back) = self.check_state(p) {
                            k = k.min(back);
                        }
                        self.render_one(writer, k, &mut buf);
                        k += 1;
                    }
                }
                if !busy {
                    // Reading ahead starts from the playhead as it is now, not as it was
                    // before the renders; one slice per pass.
                    self.read_playhead();
                    let now = self.playhead.map_or(p, |q| q.max(p));
                    busy = self.renderer.prepare(now, PREPARE_AHEAD_BLOCKS);
                }
            }
            if self.status_written_at.is_none_or(|t| t.elapsed() >= STATUS_EVERY) {
                self.write_status();
            }
            for e in self.renderer.take_events() {
                let (block, kind, fields) = render_event(&e);
                self.events.push(block, kind, fields);
            }
            std::thread::sleep(if busy { CATCH_UP_PAUSE } else { LOOP_EVERY });
        }
    }

    /// Renders block `k` and writes it if the renderer gave it.
    fn render_one(&mut self, writer: &mut RingWriter, k: u64, buf: &mut [f32]) {
        match self.renderer.render_block(k, buf) {
            Ok(true) => writer.write_block(k, buf),
            Ok(false) => {}
            Err(e) => {
                let text = e.to_string();
                if self.reports.due(&format!("render_error:{text}")) {
                    say(format_args!("aired-engine[{}]: block {k}: {text}", self.role()));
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

    /// Records a crash the last run left in the in-flight record, decides skips, and hands the
    /// record to this run's decode observer.
    fn check_crashes(&mut self) {
        let now_block = self.event_block();
        let checked = InflightRecord::open(&self.state_dir, self.role()).and_then(|mut rec| {
            let c = crash::check_crashes(&self.state_dir, self.role(), &mut rec, self.run_id, now_block)?;
            Ok((rec, c))
        });
        match checked {
            Ok((rec, c)) => {
                *self.record.borrow_mut() = Some(rec);
                self.crash_checked = true;
                if let Some(r) = c.recorded {
                    let fields = json!({
                        "log_date": date_str(r.log_date),
                        "item_id": r.item_id,
                        "run_id": r.run_id,
                    });
                    self.events.push(now_block, "crash_recorded", fields);
                }
                for s in c.skips {
                    let fields = json!({
                        "log_date": date_str(s.log_date),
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

    /// A clean stop: the record is left idle, and a last event is written.
    fn stop(&mut self) {
        if let Some(rec) = self.record.borrow_mut().as_mut() {
            rec.end();
        }
        let block = self.event_block();
        self.events.push(block, "stopped", json!({}));
    }
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let end = Instant::now() + total;
    while !stop.load(Ordering::SeqCst) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Where rendering goes back to for a record that changes blocks from `changes_from` on, with
/// `next` the first block not yet rendered: None when it changes nothing rendered at or past
/// the playhead.
fn late_rewind(next: u64, changes_from: u64, playhead: u64) -> Option<u64> {
    let target = changes_from.max(playhead);
    (target < next).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A late record never sends rendering below the playhead, even when the engine fell behind
    /// it (a stall): blocks the output has passed are not rendered again.
    #[test]
    fn late_records_never_rewind_below_the_playhead() {
        // Caught up: back to the first changed block, or the playhead if that is past.
        assert_eq!(late_rewind(1_050, 1_020, 1_000), Some(1_020));
        assert_eq!(late_rewind(1_050, 990, 1_000), Some(1_000));
        // Not late: nothing rendered from there on.
        assert_eq!(late_rewind(1_050, 1_050, 1_000), None);
        // Behind after a stall (next 400, playhead 1_000): blocks from the playhead on are not
        // rendered yet, so whatever the record changes is rendered fresh; no rewind.
        assert_eq!(late_rewind(400, 300, 1_000), None);
        assert_eq!(late_rewind(400, 399, 1_000), None);
    }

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
        assert!(aired_proc::log::flush(Duration::from_secs(5)));
        let got = lines(&path);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0]["block"].as_u64(), got[0]["kind"].as_str()), (Some(42), Some("gap")));
        assert_eq!(got[0]["long"], true);
        assert!(got[0]["wall_ns"].as_u64().is_some_and(|n| n > 0));
    }

    #[test]
    fn notes_the_logger_adds_have_the_engine_fields() {
        let v: Value = serde_json::from_str(&engine_note("events_dropped", "\"count\":3")).unwrap();
        assert_eq!((v["block"].as_u64(), v["kind"].as_str(), v["count"].as_u64()), (Some(0), Some("events_dropped"), Some(3)));
        assert!(v["wall_ns"].as_u64().is_some_and(|n| n > 0));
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
