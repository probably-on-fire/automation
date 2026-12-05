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
//! then the main loop, every 5 ms:
//!
//! 1. Heartbeat the ring; read the furthest playhead of the station's outputs. The control
//!    files are found and opened by a separate thread (opening one another process is still
//!    setting up can wait about a second); the loop only reads the ones already open, which
//!    never blocks.
//! 2. Once a second, look at the station and state directories (see "Disk trouble" below).
//! 3. Render and write the blocks from `max(playhead, next unrendered)` to playhead +
//!    look-ahead ([`aired_ring::blocks_to_render`]): never a block below one already written,
//!    and after a stall straight from the playhead, not from blocks already in the past. Only
//!    when the playhead is more than the ring's slot count behind what was written (an output
//!    restarted far back) does the engine start again from the playhead (`playhead_reset`). A
//!    block the renderer declines (`Ok(false)`) or fails (`Err`) is not written, never filled
//!    with silence; the output then takes the other engine or the fallback player.
//! 4. Call `prepare(playhead, 1000)` so files are decoded ahead.
//! 5. Append what happened to `state/engine-<role>.events.jsonl`.
//!
//! The in-flight record (`state/inflight-<role>.bin`) is kept by the renderer's decode observer:
//! it names the item whose file is inside a decoder call at this moment, so a crash is pinned on
//! the item being decoded, whether that is the one on air, one being caught up after a restart,
//! or the next one being decoded ahead.
//!
//! **Catch-up.** An engine (re)started in the middle of an item must decode that file from its
//! first frame before it can give the frame it needs (seconds of work for a long MP3). Before
//! rendering, the loop calls `prepare` for the first block it is about to write; `prepare` does
//! at most about 2 s of audio's worth of decoding per call and says whether it has more to do.
//! While it has, the loop does no rendering but goes round again after a 1 ms pause:
//! heartbeat, playhead, another slice. So no single call does the whole catch-up, and the
//! heartbeat goes out between slices. A slice is bounded by `prepare`'s budget (96 000 frames
//! decoded or passed over, 2 s of audio): well under 100 ms for WAV, more for compressed files
//! on a slow machine or in an unoptimised build, where the 100 ms heartbeat aim can be missed
//! during catch-up. No thread other than the main one touches the renderer, and there is no
//! separate heartbeat thread: a heartbeat must mean the loop itself is alive.
//!
//! **Disk trouble.** The state directory is `<station-dir>/state/`, created when missing, but
//! only inside a station directory that exists (a missing station directory may be a share or
//! disk not mounted yet; the engine does not create it). While either is missing or not
//! writable, the engine keeps rendering whatever it can, buffers its events, reports the
//! trouble on stderr and as an event once a minute, and treats crash recording as unavailable.
//! The crash check runs once, at start or as soon as the state directory is usable; until it has
//! run, the in-flight record is not touched (it still holds what the last run left).

mod crash;

pub use crash::*;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use aired_render::{DecodePhase, RenderEvent, Renderer, Settings};
use aired_ring::{
    ControlBlock, Geometry, RingWriter, Role, blocks_to_render, ring_path, station_dir, wall_ns,
};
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
/// The pause between catch-up slices, so the other engine and the output are not starved.
const CATCH_UP_PAUSE: Duration = Duration::from_millis(1);
/// How often the station and state directories are looked at.
const STATE_CHECK_EVERY: Duration = Duration::from_secs(1);
/// The same trouble is reported at most this often.
const REPORT_EVERY: Duration = Duration::from_secs(60);
/// A failed rotation of the events file is tried again after this.
const ROTATE_RETRY: Duration = Duration::from_secs(60);
/// How long start-up waits for a published playhead before using the wall clock's block.
const FIRST_PLAYHEAD_WAIT: Duration = Duration::from_secs(1);
/// How often the control-file thread looks for new control files.
const CONTROL_RELIST_EVERY: Duration = Duration::from_millis(500);
/// How far ahead `prepare` is asked to decode (it caps this at 2 s itself).
const PREPARE_AHEAD_BLOCKS: u64 = 1_000;
/// Events kept while they cannot be written; older ones are dropped and counted.
const MAX_PENDING_EVENTS: usize = 10_000;
const SAMPLE_RATE: u32 = 48_000;

/// Writes one line to stderr. Unlike the std print macros, it does not panic when stderr is gone (a
/// closed pipe): a broken log channel must not take the station off the air.
pub fn say(args: std::fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr(), "{args}");
}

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
    /// Test only (`--test-abort-on-item`): abort the process as a decoder crash would, the
    /// moment a decoder call for this item id begins (after the in-flight record names it).
    pub abort_on_item: Option<String>,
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
    rotate_retry: Duration,
    /// After a failed rotation: no new try before this.
    rotate_after: Option<Instant>,
}

impl EventLog {
    pub fn new(path: PathBuf, max_bytes: u64) -> EventLog {
        EventLog::with_rotate_retry(path, max_bytes, ROTATE_RETRY)
    }

    /// As [`EventLog::new`], with another wait before a failed rotation is tried again.
    pub fn with_rotate_retry(path: PathBuf, max_bytes: u64, rotate_retry: Duration) -> EventLog {
        EventLog { path, max_bytes, pending: VecDeque::new(), dropped: 0, rotate_retry, rotate_after: None }
    }

    pub fn path(&self) -> &Path {
        &self.path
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
    /// A rotation that fails (on Windows, while a viewer holds the file open) is noted in the
    /// file, and events go on being appended to the current file; rotation is tried again a
    /// minute later. On a write error the events stay queued for the next call.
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
        let rotate_now = self.rotate_after.is_none_or(|t| Instant::now() >= t);
        if len > 0 && len + bytes.len() as u64 > self.max_bytes && rotate_now {
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            let old = PathBuf::from(old);
            // `rename` replaces an existing `.1` on Unix and Windows alike, but not a directory.
            match fs::remove_file(&old).or_else(ignore_missing).and_then(|()| fs::rename(&self.path, &old)) {
                Ok(()) => self.rotate_after = None,
                Err(e) => {
                    self.rotate_after = Some(Instant::now() + self.rotate_retry);
                    let note = json!({
                        "wall_ns": wall_ns(), "block": 0, "kind": "events_rotate_failed",
                        "error": e.to_string(),
                    });
                    let mut line = note.to_string().into_bytes();
                    line.push(b'\n');
                    bytes.splice(0..0, line);
                }
            }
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

fn ignore_missing(e: io::Error) -> io::Result<()> {
    if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }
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
        RenderEvent::LogUnreadable { block, log_date, reason } => {
            (*block, "log_unreadable", json!({ "log_date": d(log_date), "reason": reason }))
        }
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

// --- playheads ----------------------------------------------------------------------------

/// Opens one output's control file (None: not usable yet, tried again at the next listing).
/// The engine uses `ControlBlock::open`; tests put a slow one in its place.
pub type ControlOpener = Box<dyn Fn(&Path) -> Option<ControlBlock> + Send>;

/// The furthest playhead of the station's outputs, read without blocking. A thread lists the
/// station's runtime directory every 500 ms and opens new `output-*.ctl` files, which can wait
/// about a second for an output still setting one up; it hands each opened file over a
/// channel. The engine's loop reads only files already open.
struct Playheads {
    rx: Receiver<ControlBlock>,
    blocks: Vec<ControlBlock>,
    stop: Arc<AtomicBool>,
}

impl Playheads {
    fn start(dir: PathBuf, open: ControlOpener) -> Playheads {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let spawned = std::thread::Builder::new().name("control-files".into()).spawn(move || {
            let mut opened: HashSet<PathBuf> = HashSet::new();
            while !thread_stop.load(Ordering::SeqCst) {
                // A missing directory just means no output has started yet.
                let entries = fs::read_dir(&dir).into_iter().flatten().flatten();
                for path in entries.map(|e| e.path()) {
                    let is_ctl = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                        n.starts_with("output-") && n.ends_with(".ctl")
                    });
                    if !is_ctl || opened.contains(&path) {
                        continue;
                    }
                    if let Some(c) = open(&path) {
                        if tx.send(c).is_err() {
                            return;
                        }
                        opened.insert(path);
                    }
                }
                std::thread::sleep(CONTROL_RELIST_EVERY);
            }
        });
        if let Err(e) = spawned {
            say(format_args!("aired-engine: cannot start the control-file thread: {e}"));
        }
        Playheads { rx, blocks: Vec::new(), stop }
    }

    /// The highest published playhead block, or None if no output has published (or every
    /// one was busy publishing just now).
    fn latest(&mut self) -> Option<u64> {
        while let Ok(c) = self.rx.try_recv() {
            self.blocks.push(c);
        }
        self.blocks.iter().filter_map(|c| c.snapshot()).map(|s| s.playhead_block).max()
    }
}

impl Drop for Playheads {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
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
    events: EventLog,
    reports: Reports,
    record: RecordSlot,
    playhead: Option<u64>,
    /// The first block not yet rendered (written or not).
    next: u64,
    /// The state directory exists (inside an existing station directory).
    state_ok: bool,
    crash_checked: bool,
    state_checked_at: Option<Instant>,
}

/// Runs the engine until `stop` is set. See the crate docs.
pub fn run(cfg: &Config, stop: &AtomicBool, priority: &str) {
    let open: ControlOpener = Box::new(|p: &Path| ControlBlock::open(p).ok());
    run_with_opener(cfg, stop, priority, open);
}

/// [`run`] with another way of opening control files (a test hook).
#[doc(hidden)]
pub fn run_with_opener(cfg: &Config, stop: &AtomicBool, priority: &str, open: ControlOpener) {
    let settings = Settings { target_lufs: cfg.target_lufs, ..Settings::default() };
    let mut reports = Reports::default();
    let mut renderer = loop {
        // `Renderer::new` reads nothing from disk today; should that change, a failure is
        // reported and retried, never a reason to exit.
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
    let Ok(control_dir) = station_dir(&cfg.runtime_dir, &cfg.station) else {
        say(format_args!("aired-engine[{}]: bad station id {:?}", cfg.role_name(), cfg.station));
        return;
    };
    let record: RecordSlot = Rc::new(RefCell::new(None));
    renderer.set_decode_observer(decode_observer(record.clone(), cfg.abort_on_item.clone()));
    let state_dir = cfg.state_dir();
    let events_path = state_dir.join(format!("engine-{}.events.jsonl", cfg.role_name()));
    let mut engine = Engine {
        cfg,
        g: Geometry::program(SAMPLE_RATE),
        state_dir,
        run_id: new_run_id(),
        renderer,
        playheads: Playheads::start(control_dir, open),
        events: EventLog::new(events_path, EVENTS_MAX_BYTES),
        reports,
        record,
        playhead: None,
        next: 0,
        state_ok: false,
        crash_checked: false,
        state_checked_at: None,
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
        // The crash check comes before any rendering.
        engine.maintain_state();
        engine.flush_events();
        engine.main_loop(&mut writer, stop);
    }
    engine.stop();
}

/// The renderer's decode observer: keeps the in-flight record (once this run has it), and for
/// the test hook aborts the process when a decoder call for that item begins.
fn decode_observer(
    record: RecordSlot,
    abort_on_item: Option<String>,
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
    })
}

/// Aborts so that the process is gone at once. A plain abort is not: where the kernel pipes
/// core dumps to a helper (Ubuntu's apport), the process stays a zombie, its exit unseen by
/// its supervisor, while the helper runs (1 to 2 s), whatever RLIMIT_CORE says. A run made to
/// die on purpose leaves no core dump.
fn abort_now() -> ! {
    #[cfg(target_os = "linux")]
    // SAFETY: only clears this process's dumpable flag.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
    #[cfg(unix)]
    // SAFETY: only lowers this process's own core-size limit.
    unsafe {
        let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::setrlimit(libc::RLIMIT_CORE, &none);
    }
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

    fn open_ring(&mut self, stop: &AtomicBool) -> Option<RingWriter> {
        let path = match ring_path(&self.cfg.runtime_dir, &self.cfg.station, self.cfg.role) {
            Ok(p) => p,
            Err(e) => {
                say(format_args!("aired-engine[{}]: {e}", self.role()));
                return None;
            }
        };
        while !stop.load(Ordering::SeqCst) {
            let opened = match path.parent().map(fs::create_dir_all) {
                Some(Err(e)) => Err(e.to_string()),
                _ => RingWriter::open(&path, self.g).map_err(|e| e.to_string()),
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
        let mut buf = vec![0.0f32; self.g.block_samples()];
        while !stop.load(Ordering::SeqCst) {
            writer.heartbeat();
            self.read_playhead();
            self.maintain_state();
            let mut catching_up = false;
            if let Some(p) = self.playhead {
                self.reset_if_far_behind(p);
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
                    // Decoding ahead starts from the playhead as it is now, not as it was
                    // before the renders.
                    self.read_playhead();
                    let now = self.playhead.map_or(p, |q| q.max(p));
                    self.renderer.prepare(now, PREPARE_AHEAD_BLOCKS);
                }
            }
            for e in self.renderer.take_events() {
                let (block, kind, fields) = render_event(&e);
                self.events.push(block, kind, fields);
            }
            self.flush_events();
            std::thread::sleep(if catching_up { CATCH_UP_PAUSE } else { LOOP_EVERY });
        }
    }

    /// An output that came back far behind (more than the ring holds) is followed from its
    /// playhead; closer than that, nothing below what was written is written again.
    fn reset_if_far_behind(&mut self, p: u64) {
        let last = self.next.saturating_sub(1);
        if self.next > 0 && last > p.saturating_add(u64::from(self.g.slots)) {
            self.events.push(p, "playhead_reset", json!({ "from_block": self.next }));
            self.next = p;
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

    fn flush_events(&mut self) {
        if !self.state_ok || self.events.is_empty() {
            return;
        }
        if let Err(e) = self.events.flush() {
            let msg = format!("cannot write events to {}: {e}", self.events.path().display());
            self.report("events", "events_write_failed", msg);
        }
    }

    /// A clean stop: the record is left idle, and a last event is written.
    fn stop(&mut self) {
        if let Some(rec) = self.record.borrow_mut().as_mut() {
            rec.end();
        }
        let block = self.event_block();
        self.events.push(block, "stopped", json!({}));
        self.flush_events();
    }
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
    fn failed_rotation_keeps_writing_and_retries_later() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engine-a.events.jsonl");
        let old = dir.path().join("engine-a.events.jsonl.1");
        // A non-empty directory where `.1` should go: the rotation cannot happen.
        fs::create_dir_all(old.join("x")).unwrap();
        let mut ev = EventLog::with_rotate_retry(path.clone(), 1_000, Duration::from_millis(200));
        let batch = |ev: &mut EventLog, round: u64| {
            for i in 0..8 {
                ev.push(round * 100 + i, "item_start", json!({"item_id": "x".repeat(40)}));
            }
            ev.flush().unwrap();
        };
        for round in 0..3 {
            batch(&mut ev, round);
        }
        let kinds: Vec<Value> = lines(&path).iter().map(|v| v["kind"].clone()).collect();
        // Everything was written, past the cap, with one note of the failure (no retry yet).
        assert_eq!(kinds.iter().filter(|k| *k == "item_start").count(), 24);
        assert_eq!(kinds.iter().filter(|k| *k == "events_rotate_failed").count(), 1);
        // Once the cause is gone and the retry time has passed, the file rotates.
        fs::remove_dir_all(&old).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        batch(&mut ev, 3);
        assert_eq!(lines(&path).first().unwrap()["block"], 300);
        assert!(old.is_file());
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
