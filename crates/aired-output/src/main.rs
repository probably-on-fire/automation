//! The output process: owns one sound device and plays block k from engine A, else engine B,
//! else the fallback, else silence, on the wall clock.
//!
//! It never exits because of a device problem: any failure to open goes round the open loop
//! again (every second), and a lost device is dropped and reopened on clock. The block to start
//! at is chosen in the stream's first audio callback, not before the device is opened, so the
//! time a device takes to open and start is skipped, not added as lasting lag. The audio
//! callback never allocates, locks, does I/O or panics; everything else (tap file, events file,
//! heartbeat) happens on the main thread.
//!
//! Once a second the main thread checks that the control file, the four rings, the tap file
//! and the events file are still the files at their paths, and opens a ring that is missing
//! again. When a path names another file or none (the runtime folder was removed and made
//! again), it opens it anew (`mapping_reopened`) and hands the new mapping to the audio
//! callback through [`aired_output::Live`], which swaps it without a lock on the audio path.
//! The output keeps its playhead on the computer's clock (see [`aired_output::clock`]): every
//! audio callback publishes the programme position of its first frame with the wall time of
//! its entry; once a second the main thread feeds that to a [`DriftEstimator`] and hands the
//! resulting ratio to the callback's resampler, or asks the callback to jump. Events:
//! `clock` once a minute, `{"offset_ms", "ppm", "card_ppm"}`: the smoothed offset (programme
//! ahead of the clock positive; measured at callback entry, so the device's own output
//! latency, a constant, is not in it), the correction in force (exactly 0 when the resampler
//! is bypassed) and the card's estimated clock error; `clock_jump {"from_block", "to_block"}`
//! when the offset was over 5 s and the output restarted on the clock. Each observation's
//! offset and correction also go to the control block (`publish_clock`), for a live view.
//!
//! Which source played is kept as runs: `{"wall_ns", "kind":"source", "block":N,
//! "source":"a|b|fallback|silence"}` is written when a block starts a run, that is the first
//! block of each stream (so a restarted process, or a reopened device, begins its own record),
//! every block whose source differs from the block before, and a block that does not follow the
//! one before (a clock jump). A run lasts until the block before the next `source` event's
//! block. The audio callback hands those starts to the main thread over a small wait-free
//! queue; if it was ever full, `{"kind":"source_unknown", "block":N, "lost":n}` comes before the
//! next `source` event (what played between the previous event and block N is not known), or
//! `{"kind":"source_unknown", "lost":n}` without a block when the stream ended first. Every
//! fetched block's peak level and source also go to the control block (`publish_levels`), and
//! the callback reads the control block's force-fallback flag for every block. The per-block
//! tap file is written only with `--tap` (tests and measurements).
//!
//! The events file is rotated once, to `<name>.1` (replacing the previous `.1`), when it would
//! grow past 50 MB, so the last 50 to 100 MB of events are kept.
//!
//! It prints only through aired-proc's logger (never the std print macros, which panic on a
//! closed pipe), and stops cleanly on the shared stop signals (a Windows log-off is ignored).

use aired_output::clock::{self, ClockLink, Correction, DriftEstimator, Resampler};
use aired_output::{
    Cursor, Live, SourceChange, SourceRuns, TAP_RECORD_BYTES, TapRecord, checksum, on_clock, select_block,
    start_position,
};
use aired_proc::say;
use aired_ring::{
    BlockSource, ControlBlock, FileId, Geometry, RingError, RingReader, Role, ctl_path, events_path, ring_path,
    still_at, tap_path, wall_ns,
};
use aired_sound::{
    Backend, BackendKind, NullOptions, OutputStream, SoundError, StreamConfig, StreamEvent,
    choose_device,
};
use clap::Parser;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// Tap queue capacity in blocks (82 s of audio at 10 ms per block).
const TAP_CAPACITY: usize = 8192;
/// Source-run queue capacity: 10 s of a new run every block; drained every 50 ms.
const SOURCE_QUEUE_CAPACITY: usize = 1024;
/// The events file is rotated to `.1` when it would grow past this.
const EVENTS_MAX_BYTES: u64 = 50 * 1024 * 1024;
/// After a failed rotation (Windows: a viewer holds the file), the wait before trying again.
const EVENTS_ROTATE_RETRY: Duration = Duration::from_secs(60);
/// Main-thread housekeeping period.
const TICK: Duration = Duration::from_millis(50);
/// Wait between failed open attempts.
const RETRY: Duration = Duration::from_secs(1);
/// Consecutive open failures before switching to the fallback backend (and back again).
const FAILURES_PER_BACKEND: u32 = 3;
/// At most one `stream_error` event this often; the ones in between are counted in the next.
const STREAM_ERROR_EVERY: Duration = Duration::from_secs(1);

/// How often the mapped and appended files are checked against their paths.
const FILE_CHECK_EVERY: Duration = Duration::from_secs(1);
/// How often the clock is observed, and the test clock file re-read.
const CLOCK_EVERY: Duration = Duration::from_secs(1);
/// How often a `clock` event is logged.
const CLOCK_REPORT_EVERY: Duration = Duration::from_secs(60);
/// Programme frames resampled per step of the audio callback (its stereo scratch).
const PROGRAM_FRAMES: usize = 512;

/// The sources, in `Live` slot order.
const ROLES: [Role; 4] = [Role::EngineA, Role::EngineB, Role::Fallback, Role::Live];

/// Set by a stop signal or console event (see `aired_proc::install_stop_handlers`).
fn stopping() -> bool {
    aired_proc::install_stop_handlers().load(Ordering::SeqCst)
}

#[derive(Parser)]
#[command(about = "Aired output process: plays the station's program feed on one sound device")]
struct Args {
    #[arg(long)]
    runtime_dir: PathBuf,
    #[arg(long)]
    station: String,
    /// Output name (same rules as a station id).
    #[arg(long)]
    name: String,
    #[arg(long)]
    backend: BackendKind,
    /// Backend to alternate with after every 3 consecutive open failures.
    #[arg(long)]
    backend_fallback: Option<BackendKind>,
    #[arg(long)]
    host_api: Option<String>,
    /// Device name: an exact (case-insensitive) match wins, else the first device whose name
    /// contains it; a name that matches several devices is logged as `device_ambiguous`.
    #[arg(long)]
    device: String,
    /// 1-based channel for left; right goes to the next one.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..i64::from(u16::MAX)))]
    first_channel: u16,
    #[arg(long, default_value_t = 48_000, value_parser = clap::value_parser!(u32).range(100..))]
    sample_rate: u32,
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..))]
    period_frames: u32,
    #[arg(long)]
    exclusive: bool,
    /// Null backend: supported sample rates.
    #[arg(long, value_delimiter = ',')]
    null_rates: Vec<u32>,
    /// Null backend: callback sizes in frames, cycled.
    #[arg(long, value_delimiter = ',')]
    null_chunks: Vec<u32>,
    /// Null backend: lose the device this long after the first stream starts.
    #[arg(long)]
    null_lose_device_after_ms: Option<u64>,
    /// Null backend: how long the device stays lost (0 = the backend's default).
    #[arg(long, default_value_t = 0)]
    null_lose_device_for_ms: u64,
    /// Null backend: refuse every channel count but this one.
    #[arg(long)]
    null_only_channels: Option<u16>,
    /// Leave crash dumps on (core files, and the system's crash reporter). Off by default: a
    /// crashed process must be gone at once so it is restarted at once.
    #[arg(long)]
    crash_dumps: bool,
    /// Also write every played block to `output-<name>.tap` (32 bytes per 10 ms block, never
    /// trimmed: 276 MB a day). For tests and measurements; the `source` events are the
    /// production record.
    #[arg(long)]
    tap: bool,
    /// TEST ONLY: null backend: its pretend card runs this many parts per million fast
    /// (negative: slow), at most 100 000 either way. Never set in production.
    #[arg(long, hide = true, allow_hyphen_values = true, value_parser = parse_ppm)]
    test_rate_ppm: Option<f64>,
    /// TEST ONLY: a file holding a signed number of nanoseconds added to the wall clock the
    /// output reads, re-read once a second (missing or not a number: 0). Used to step the
    /// clock in tests. Never set in production.
    #[arg(long, hide = true)]
    test_clock_file: Option<PathBuf>,
}

fn parse_ppm(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if v.is_finite() && v.abs() <= 100_000.0 => Ok(v),
        _ => Err(format!("{s:?} is not a number of ppm between -100000 and 100000")),
    }
}

/// Reads the test clock file, if there is one, into the output's clock.
fn read_test_clock(path: Option<&Path>) {
    if let Some(p) = path {
        let ns = std::fs::read_to_string(p).map(|t| clock::parse_test_clock_offset(&t)).unwrap_or(0);
        clock::set_test_clock_offset_ns(ns);
    }
}

fn main() -> ExitCode {
    // Panics (caught ones too) become one non-blocking log line, never a stderr write.
    aired_proc::install_panic_hook();
    // clap exits with code 2 on bad arguments.
    let args = Args::parse();
    read_test_clock(args.test_clock_file.as_deref());
    let paths = ctl_path(&args.runtime_dir, &args.station, &args.name).and_then(|ctl| {
        Ok((
            ctl,
            tap_path(&args.runtime_dir, &args.station, &args.name)?,
            events_path(&args.runtime_dir, &args.station, &args.name)?,
        ))
    });
    let (ctl, tap, events) = match paths {
        Ok(p) => p,
        Err(e) => {
            say(format_args!("aired-output: {e}"));
            aired_proc::log::flush(Duration::from_secs(1));
            return ExitCode::from(2);
        }
    };

    aired_proc::suppress_crash_dialogs();
    if !args.crash_dumps {
        aired_proc::disable_crash_dumps();
    }
    let priority = aired_proc::raise_priority();
    aired_proc::install_stop_handlers();

    // Losing the events or tap file must not stop the audio: warn and carry on without it.
    if let Some(dir) = events.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut events = Events::open(events);
    events.log("priority", &priority.describe());
    let Some(control) = open_control(&ctl, &mut events) else {
        events.log("stopped", "stop requested before the control block was open");
        finish_process();
        return ExitCode::SUCCESS;
    };
    control.set_pid(std::process::id());
    control.heartbeat();

    let geometry = Geometry::program(args.sample_rate);
    let ring_paths = ROLES.map(|role| ring_path(&args.runtime_dir, &args.station, role).ok());
    let (sources, down) = open_sources(&ring_paths, geometry, &mut events);
    let live = Arc::new(Live::new(sources, control));
    let out_tap = args.tap.then(|| TapFile::open(tap));
    let mut out = Output {
        null: NullOptions {
            rates: args.null_rates.clone(),
            chunks: args.null_chunks.clone(),
            lose_device_after_ms: args.null_lose_device_after_ms,
            lose_device_for_ms: args.null_lose_device_for_ms,
            only_channels: args.null_only_channels,
            rate_ppm: args.test_rate_ppm.unwrap_or(0.0),
        },
        args,
        geometry,
        live,
        ctl_path: ctl,
        ring_paths,
        sources_down: down,
        control_down: false,
        files_checked_at: Instant::now(),
        events,
        tap: out_tap,
        taps: Vec::new(),
        source_queues: Vec::new(),
        xruns: Arc::new(AtomicU64::new(0)),
        overflow: Arc::new(AtomicU64::new(0)),
        last_xruns: 0,
        last_overflow: 0,
        backends: Vec::new(),
        first: None,
        warned_ambiguous: false,
        stream_errors: StreamErrors::default(),
        clock: None,
        clock_file_read_at: Instant::now(),
    };
    out.run();
    finish_process();
    ExitCode::SUCCESS
}

/// The last lines reach stderr before the process ends; then a waiting Windows close or
/// shutdown handler may let it go.
fn finish_process() {
    aired_proc::log::flush(Duration::from_secs(2));
    aired_proc::stop_finished();
}

fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// Cuts `path` back to `want` bytes and returns the length kept. If the file is now shorter
/// than `want` (or `want` is None: nothing known yet) — deleted, replaced or fresh — it is cut
/// to its own length rounded down to whole `unit`s instead, never extended.
///
/// Goes through a separate plain write handle: on Windows a handle opened with only
/// `append(true)` lacks FILE_WRITE_DATA and `set_len` on it always fails.
fn cut_back(path: &Path, want: Option<u64>, unit: u64) -> std::io::Result<u64> {
    let f = OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
    let len = f.metadata()?.len();
    let keep = match want {
        Some(w) if w <= len => w,
        _ => len - len % unit.max(1),
    };
    if keep != len {
        f.set_len(keep)?;
    }
    Ok(keep)
}

/// True if the file is non-empty and its last byte is not a newline.
fn ends_mid_line(path: &Path) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path)?;
    if f.metadata()?.len() == 0 {
        return Ok(false);
    }
    f.seek(SeekFrom::End(-1))?;
    let mut b = [0u8; 1];
    f.read_exact(&mut b)?;
    Ok(b[0] != b'\n')
}

/// Stale control files kept beside the live one; older ones are deleted.
const STALE_CONTROL_KEEP: usize = 3;
/// A control file is moved aside at most this often.
const STALE_CONTROL_EVERY: Duration = Duration::from_secs(60);

/// Deletes the oldest `<ctl>.stale-<wall_ns>` files so that at most `keep` remain.
fn prune_stale(path: &Path, keep: usize) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let prefix = format!("{name}.stale-");
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut stale: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let n = e.file_name();
            let stamp = n.to_str()?.strip_prefix(&prefix)?.parse::<u64>().ok()?;
            Some((stamp, e.path()))
        })
        .collect();
    stale.sort();
    let excess = stale.len().saturating_sub(keep);
    for (_, p) in stale.into_iter().take(excess) {
        let _ = std::fs::remove_file(p);
    }
}

/// Opens the control block. Only this output writes its control file, so a stale one (another
/// version, size or magic) is renamed to `<name>.stale-<wall_ns>` (at most once a minute,
/// keeping the newest `STALE_CONTROL_KEEP`) and a fresh one created. Every failure is logged
/// as `open_failed` ("control block: …") and retried every second; never exits. Returns None
/// only if stop was requested.
fn open_control(path: &Path, events: &mut Events) -> Option<ControlBlock> {
    let mut last_rename: Option<Instant> = None;
    loop {
        if stopping() {
            return None;
        }
        let err = match ControlBlock::open(path) {
            Ok(c) => return Some(c),
            Err(e) => e,
        };
        let may_rename = !matches!(err, RingError::Io(_))
            && last_rename.is_none_or(|t| t.elapsed() >= STALE_CONTROL_EVERY);
        if may_rename {
            last_rename = Some(Instant::now());
            prune_stale(path, STALE_CONTROL_KEEP - 1);
            let mut aside = path.as_os_str().to_owned();
            aside.push(format!(".stale-{}", wall_ns()));
            let aside = PathBuf::from(aside);
            match std::fs::rename(path, &aside) {
                Ok(()) => {
                    events.log(
                        "open_failed",
                        &format!(
                            "control block: {}: {err}; moved aside to {}, creating a fresh one",
                            path.display(),
                            aside.display()
                        ),
                    );
                    continue;
                }
                Err(e) => events.log(
                    "open_failed",
                    &format!("control block: {}: {err}; cannot move it aside: {e}", path.display()),
                ),
            }
        } else {
            events.log("open_failed", &format!("control block: {}: {err}", path.display()));
        }
        let until = Instant::now() + RETRY;
        while !stopping() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(TICK));
        }
    }
}

/// Opens one ring for reading.
fn open_ring(path: Option<&Path>, g: Geometry) -> Result<RingReader, String> {
    let path = path.ok_or_else(|| "bad station id".to_string())?;
    RingReader::open(path, g).map_err(|e| format!("{e} ({})", path.display()))
}

/// Opens the four rings. One that fails is absent (and marked down) until a later try opens it
/// (`Output::check_files`, once a second).
fn open_sources(paths: &[Option<PathBuf>; 4], g: Geometry, events: &mut Events) -> ([Option<RingReader>; 4], [bool; 4]) {
    let mut down = [false; 4];
    let sources = std::array::from_fn(|i| match open_ring(paths[i].as_deref(), g) {
        Ok(r) => Some(r),
        Err(e) => {
            events.log("source_unavailable", &format!("{}: {e}", ROLES[i].file_stem()));
            down[i] = true;
            None
        }
    });
    (sources, down)
}

/// Appends one JSON object per line to the events file. Main thread only.
///
/// A failed write never stops the process: the handle is dropped, and on the next event the
/// file is cut back to the last complete line (via `cut_back`) and reopened; events logged
/// while the disk is failing are lost, later ones resume. A file that ends mid-line when
/// opened (an earlier crash) gets a newline first, so the JSONL stays parseable.
///
/// When a line would take the file past `max_bytes`, the file is first renamed to `<name>.1`
/// (replacing the one there) and a fresh one started, so the previous file's events are kept.
/// A failed rename is noted in the file (`events_rotate_failed`), appending carries on, and it
/// is tried again after `EVENTS_ROTATE_RETRY`.
struct Events {
    path: PathBuf,
    max_bytes: u64,
    /// After a failed rotation: no new try before this.
    rotate_after: Option<Instant>,
    file: Option<File>,
    /// Which file `file` is, to notice the path naming another one.
    id: Option<FileId>,
    /// Bytes known to be complete lines (None until the file has been opened once).
    good_len: Option<u64>,
    /// A write failed: cut the file back to `good_len` before the next append.
    dirty: bool,
    warned: bool,
}

impl Events {
    fn open(path: PathBuf) -> Events {
        Events::with_cap(path, EVENTS_MAX_BYTES)
    }

    fn with_cap(path: PathBuf, max_bytes: u64) -> Events {
        let mut ev = Events {
            path,
            max_bytes,
            rotate_after: None,
            file: None,
            id: None,
            good_len: None,
            dirty: false,
            warned: false,
        };
        ev.ensure_open();
        ev
    }

    /// If `add` more bytes would take the file past the cap, renames it to `<name>.1` (the
    /// next append starts a fresh file). On failure returns a note line to write first.
    fn rotate_if_full(&mut self, add: usize) -> Option<String> {
        let len = self.good_len?;
        if len == 0 || len.saturating_add(add as u64) <= self.max_bytes {
            return None;
        }
        if self.rotate_after.is_some_and(|t| Instant::now() < t) {
            return None;
        }
        let mut old = self.path.clone().into_os_string();
        old.push(".1");
        let old = PathBuf::from(old);
        // Closed first; `rename` replaces an existing `.1` on Unix, Windows needs it removed.
        self.file = None;
        let renamed = match std::fs::remove_file(&old) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => std::fs::rename(&self.path, &old),
        };
        match renamed {
            Ok(()) => {
                self.rotate_after = None;
                self.good_len = None;
                self.id = None;
                None
            }
            Err(e) => {
                self.rotate_after = Some(Instant::now() + EVENTS_ROTATE_RETRY);
                let detail = format!("{}: {e}", old.display());
                Some(Events::line("events_rotate_failed", &format!(",\"detail\":{}", serde_json::Value::from(detail))))
            }
        }
    }

    /// One line: wall_ns, kind, then `members` (already-formatted JSON members, each with its
    /// leading comma).
    fn line(kind: &str, members: &str) -> String {
        format!("{{\"wall_ns\":{},\"kind\":{}{members}}}\n", clock::now_ns(), serde_json::Value::from(kind))
    }

    fn warn(&mut self, what: &str, e: &std::io::Error) {
        if !self.warned {
            say(format_args!("aired-output: events file {}: {what}: {e}; will keep retrying", self.path.display()));
            self.warned = true;
        }
    }

    /// If the path names another file now (or none), start a fresh file there. True if so.
    fn check_path(&mut self) -> bool {
        if self.file.is_some() && !still_at(self.id, &self.path) {
            self.file = None;
            self.good_len = None;
            self.dirty = true;
            return true;
        }
        false
    }

    /// True when the file is open and ends on a complete line.
    fn ensure_open(&mut self) -> bool {
        if self.dirty {
            match cut_back(&self.path, self.good_len, 1) {
                Ok(len) => {
                    self.good_len = Some(len);
                    self.dirty = false;
                }
                Err(e) => {
                    self.warn("cannot cut back a partial line", &e);
                    return false;
                }
            }
        }
        if self.file.is_some() {
            return true;
        }
        let opened = open_append(&self.path).and_then(|mut f| {
            if ends_mid_line(&self.path)? {
                f.write_all(b"\n")?;
            }
            let len = f.metadata()?.len();
            Ok((f, len))
        });
        match opened {
            Ok((f, len)) => {
                self.id = FileId::of_file(&f).ok();
                self.file = Some(f);
                self.good_len = Some(len);
                true
            }
            Err(e) => {
                self.warn("cannot open", &e);
                false
            }
        }
    }

    fn log(&mut self, kind: &str, detail: &str) {
        // Written by hand so the fields keep the documented order: wall_ns, kind, detail.
        self.log_fields(kind, &format!(",\"detail\":{}", serde_json::Value::from(detail)));
    }

    /// An event whose fields follow `kind` directly: `members` is already-formatted JSON
    /// members, each with its leading comma (`,"block":5`).
    fn log_fields(&mut self, kind: &str, members: &str) {
        let mut line = Events::line(kind, members);
        if !self.ensure_open() {
            return;
        }
        if let Some(note) = self.rotate_if_full(line.len()) {
            line.insert_str(0, &note);
        }
        if !self.ensure_open() {
            return;
        }
        let Some(file) = &mut self.file else { return };
        match file.write_all(line.as_bytes()).and_then(|()| file.flush()) {
            Ok(()) => {
                self.good_len = self.good_len.map(|g| g + line.len() as u64);
                self.warned = false;
            }
            Err(e) => {
                self.warn("cannot write", &e);
                self.dirty = true;
                self.file = None;
            }
        }
    }
}

/// The tap file, kept aligned on whole records.
///
/// Records are drained into `pending` and only dropped from it once `write_all` succeeds, at
/// which point `good_len` (bytes known to be whole records) advances. If a write fails it may
/// have written part of `pending`, so the handle is dropped and, before the next append, the
/// file is cut back to `good_len` (via `cut_back`, through its own write handle) and reopened;
/// until that succeeds nothing is appended. The first open also cuts off a partial record left
/// by an earlier run. While the file cannot be written, `pending` holds up to `TAP_CAPACITY`
/// records; anything beyond that is discarded oldest-first and counted in the tap overflow
/// counter (reported as `tap_overflow`).
struct TapFile {
    path: PathBuf,
    file: Option<File>,
    /// Which file `file` is, to notice the path naming another one.
    id: Option<FileId>,
    /// Bytes known to be whole records (None until the first cut).
    good_len: Option<u64>,
    dirty: bool,
    pending: Vec<u8>,
    warned: bool,
}

impl TapFile {
    fn open(path: PathBuf) -> TapFile {
        let mut t = TapFile {
            path,
            file: None,
            id: None,
            good_len: None,
            dirty: true, // align a file left with a partial record by an earlier run
            pending: Vec::with_capacity(TAP_CAPACITY * TAP_RECORD_BYTES),
            warned: false,
        };
        t.ensure_open();
        t
    }

    fn warn(&mut self, what: &str, e: &std::io::Error) {
        if !self.warned {
            say(format_args!("aired-output: tap file {}: {what}: {e}; will keep retrying", self.path.display()));
            self.warned = true;
        }
    }

    /// If the path names another file now (or none), start a fresh file there. True if so.
    fn check_path(&mut self) -> bool {
        if self.file.is_some() && !still_at(self.id, &self.path) {
            self.file = None;
            self.good_len = None;
            self.dirty = true;
            return true;
        }
        false
    }

    fn ensure_open(&mut self) -> bool {
        if self.dirty {
            match cut_back(&self.path, self.good_len, TAP_RECORD_BYTES as u64) {
                Ok(len) => {
                    self.good_len = Some(len);
                    self.dirty = false;
                }
                Err(e) => {
                    self.warn("cannot cut back a partial record", &e);
                    return false;
                }
            }
        }
        if self.file.is_none() {
            match open_append(&self.path) {
                Ok(f) => {
                    self.id = FileId::of_file(&f).ok();
                    self.file = Some(f);
                }
                Err(e) => {
                    self.warn("cannot open", &e);
                    return false;
                }
            }
        }
        true
    }

    /// Writes everything pending; returns how many records had to be discarded.
    fn flush_pending(&mut self) -> u64 {
        let cap = TAP_CAPACITY * TAP_RECORD_BYTES;
        let mut discarded = 0;
        if self.pending.len() > cap {
            let excess = self.pending.len() - cap;
            self.pending.drain(..excess);
            discarded = (excess / TAP_RECORD_BYTES) as u64;
        }
        if self.pending.is_empty() || !self.ensure_open() {
            return discarded;
        }
        let Some(file) = &mut self.file else { return discarded };
        match file.write_all(&self.pending).and_then(|()| file.flush()) {
            Ok(()) => {
                self.good_len = self.good_len.map(|g| g + self.pending.len() as u64);
                self.pending.clear();
                self.warned = false;
            }
            Err(e) => {
                self.warn("cannot write", &e);
                self.dirty = true;
                self.file = None;
            }
        }
        discarded
    }
}

/// The start block chosen in a stream's first callback, for the main thread to log.
struct FirstCallback {
    block: AtomicU64,
    /// When it was chosen (wall ns); 0 until then.
    wall_ns: AtomicU64,
}

impl FirstCallback {
    fn new() -> FirstCallback {
        FirstCallback { block: AtomicU64::new(0), wall_ns: AtomicU64::new(0) }
    }

    /// Audio thread, once.
    fn set(&self, block: u64, wall_ns: u64) {
        self.block.store(block, Ordering::Relaxed);
        // Release: a reader that sees the time sees the block too.
        self.wall_ns.store(wall_ns.max(1), Ordering::Release);
    }

    /// The start block and when it was chosen, once the first callback has run.
    fn get(&self) -> Option<(u64, u64)> {
        let w = self.wall_ns.load(Ordering::Acquire);
        (w != 0).then(|| (self.block.load(Ordering::Relaxed), w))
    }
}

/// The main thread's end of one stream's source-run queue.
struct SourceQueue {
    rx: rtrb::Consumer<SourceChange>,
    /// Hand-overs the callback could not make (the queue was full).
    lost: Arc<AtomicU64>,
    /// How many of those were reported by a later `source_unknown` event.
    noted: u64,
}

/// Everything the audio callback owns. Built fresh for each stream.
struct Render {
    cursor: Cursor,
    /// True until the first callback has chosen the start block.
    pending_start: bool,
    geometry: Geometry,
    first: Arc<FirstCallback>,
    /// Engine A, engine B, fallback, live, and the control block.
    live: Arc<Live>,
    scratch: Vec<f32>,
    /// With `--tap` only.
    tap: Option<rtrb::Producer<TapRecord>>,
    overflow: Arc<AtomicU64>,
    /// Which fetched blocks start a run of one source.
    runs: SourceRuns,
    /// Run starts out to the main thread.
    source_tx: rtrb::Producer<SourceChange>,
    /// Run starts that did not fit in the queue.
    source_lost: Arc<AtomicU64>,
    /// Changes the programme's speed by a few ppm to keep it on the clock.
    resampler: Resampler,
    /// Stereo programme frames between the resampler and the device's channels.
    program: Vec<f32>,
    device_channels: usize,
    /// Programme frame (since the epoch) of the resampler's first frame since its reset.
    origin: u64,
    /// Position out to the main thread; ratio and jump requests in.
    link: Arc<ClockLink>,
}

impl Render {
    /// The audio callback. No allocation, no locks, no I/O, no panics: `Cursor`,
    /// `select_block`, `SourceRuns`, `Resampler::process` and `checksum` are allocation-free,
    /// the ring reads, the control-block publishes and force-fallback read and the clock link
    /// are plain atomics, `Live::enter` is two atomic counts, and the tap and source-run pushes
    /// are wait-free.
    ///
    /// It reads the clock once at entry. The first call chooses where to start from the last
    /// published playhead and that time (`start_position`: on the clock, part-way into the
    /// block of now, unless the previous playhead says another block), so the time spent
    /// opening and starting the device is skipped rather than played late; a jump requested by
    /// the main thread restarts on the clock the same way. Then it publishes the programme
    /// position of its first output frame with that time, and plays: blocks are fetched (and
    /// tapped, and published to the control block, exactly as before) as the resampler pulls
    /// programme frames, and the resampled stereo frames are routed to the device's channels.
    fn render(&mut self, out: &mut [f32]) {
        let Render {
            cursor,
            pending_start,
            geometry,
            first,
            live,
            scratch,
            tap,
            overflow,
            runs,
            source_tx,
            source_lost,
            resampler,
            program,
            device_channels,
            origin,
            link,
        } = self;
        let now = clock::now_ns();
        let live = live.enter();
        let control = live.control();
        let jump = link.jump_requested();
        if *pending_start || jump {
            let (block, skip) =
                if *pending_start { start_position(control.snapshot(), now, *geometry) } else { on_clock(now, *geometry) };
            cursor.restart_at_frame(block, skip);
            resampler.reset();
            *origin = block.saturating_mul(u64::from(geometry.block_frames)).saturating_add(skip as u64);
            if *pending_start {
                *pending_start = false;
                first.set(block, now);
            }
        }
        let (whole, frac) = resampler.position();
        link.publish_position(now, origin.saturating_add(whole) as f64 + frac);
        if jump {
            link.jump_done();
        }
        let ratio = link.ratio();
        let [a, b, fallback, live_src] = [0, 1, 2, 3].map(|i| src(live.source(i)));
        let mut next = |index: u64, block: &mut [f32]| {
            let sel = select_block(index, a, b, fallback, live_src, control.force_fallback(), block, scratch);
            let now = clock::now_ns();
            control.publish_levels(sel.peak_l, sel.peak_r, sel.source as u8);
            if !runs.fetched(index, sel.source, &mut |c| source_tx.push(c).is_ok()) {
                source_lost.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(tap) = tap.as_mut() {
                let rec = TapRecord { block_index: index, source: sel.source, checksum: checksum(block), wall_ns: now };
                if tap.push(rec).is_err() {
                    overflow.fetch_add(1, Ordering::Relaxed);
                }
            }
            // `index` is the block just fetched; the cursor's next_unfetched() only advances
            // after this closure returns, so the next fetch will ask for index + 1.
            control.publish(index.saturating_add(1), now);
        };
        let dc = (*device_channels).max(1);
        for piece in out.chunks_mut(dc.saturating_mul(PROGRAM_FRAMES)) {
            let Some(prog) = program.get_mut(..piece.len() / dc * 2) else { continue };
            resampler.process(ratio, prog, &mut |buf: &mut [f32]| cursor.fill_program(buf, &mut next));
            cursor.route(prog, piece);
        }
    }
}

fn src(s: Option<&RingReader>) -> Option<&dyn BlockSource> {
    s.map(|r| r as &dyn BlockSource)
}

/// Main-loop ticks without the playhead moving before a stream counts as stalled (3 s).
const STALL_TICKS: u32 = 60;

/// Stall watchdog: counts consecutive main-loop ticks in which the published playhead did not
/// change. Counting ticks rather than comparing wall-clock times means a process that was
/// frozen or suspended does not trip it on resume: only ticks the main thread actually ran
/// count, and on resume the audio callbacks move the playhead again.
struct StallWatch {
    last: Option<u64>,
    still: u32,
}

impl StallWatch {
    /// `playhead` is the value published when the stream started.
    fn new(playhead: Option<u64>) -> StallWatch {
        StallWatch { last: playhead, still: 0 }
    }

    /// One tick; true once `STALL_TICKS` consecutive ticks saw no change.
    fn tick(&mut self, playhead: Option<u64>) -> bool {
        if playhead != self.last {
            self.last = playhead;
            self.still = 0;
            return false;
        }
        self.still = self.still.saturating_add(1);
        self.still >= STALL_TICKS
    }
}

/// Rate limit for `stream_error` events.
#[derive(Default)]
struct StreamErrors {
    last: Option<Instant>,
    /// Errors since the last event that were not logged.
    held: u64,
}

impl StreamErrors {
    /// Whether to log this error now, and how many were held back before it.
    fn admit(&mut self, now: Instant) -> Option<u64> {
        if self.last.is_some_and(|t| now.duration_since(t) < STREAM_ERROR_EVERY) {
            self.held += 1;
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.held))
    }
}

/// The main thread's side of one stream's clock.
struct StreamClock {
    link: Arc<ClockLink>,
    estimator: DriftEstimator,
    /// Sequence of the last position observed.
    last_seq: u64,
    observed_at: Instant,
    reported_at: Instant,
}

impl StreamClock {
    fn new(link: Arc<ClockLink>, sample_rate: u32) -> StreamClock {
        StreamClock {
            link,
            estimator: DriftEstimator::for_rate(sample_rate),
            last_seq: 0,
            observed_at: Instant::now(),
            reported_at: Instant::now(),
        }
    }
}

/// Why `play` returned.
enum Ended {
    Lost,
    Stopped,
}

struct Output {
    args: Args,
    null: NullOptions,
    geometry: Geometry,
    /// The rings and control block the audio callback reads.
    live: Arc<Live>,
    ctl_path: PathBuf,
    ring_paths: [Option<PathBuf>; 4],
    /// Sources that could not be opened (reported once per outage).
    sources_down: [bool; 4],
    /// The control file could not be opened again (reported once per outage).
    control_down: bool,
    files_checked_at: Instant,
    events: Events,
    /// With `--tap` only.
    tap: Option<TapFile>,
    /// One tap queue per opened stream, oldest first; a queue is dropped once its producer
    /// is gone and it is drained.
    taps: Vec<rtrb::Consumer<TapRecord>>,
    /// One source-run queue per opened stream, oldest first, dropped as `taps` are.
    source_queues: Vec<SourceQueue>,
    xruns: Arc<AtomicU64>,
    overflow: Arc<AtomicU64>,
    last_xruns: u64,
    last_overflow: u64,
    /// Backends are created once and kept, so their state survives reopens.
    backends: Vec<(BackendKind, Box<dyn Backend>)>,
    /// The current stream's first-callback report, until it has been logged.
    first: Option<Arc<FirstCallback>>,
    /// `device_ambiguous` is logged once per process.
    warned_ambiguous: bool,
    stream_errors: StreamErrors,
    /// The current stream's clock (replaced with each stream).
    clock: Option<StreamClock>,
    clock_file_read_at: Instant,
}

impl Output {
    fn run(&mut self) {
        let mut kind = self.args.backend;
        let mut failures: u32 = 0;
        loop {
            if stopping() {
                self.finish(None);
                return;
            }
            match self.try_open(kind) {
                Ok((stream, rx, detail)) => {
                    failures = 0;
                    self.events.log("opened", &detail);
                    match self.play(stream, &rx) {
                        Ended::Stopped => return,
                        Ended::Lost => continue,
                    }
                }
                Err(msg) => {
                    self.events.log("open_failed", &msg);
                    failures = failures.saturating_add(1);
                    if failures % FAILURES_PER_BACKEND == 0 {
                        if let Some(fb) = self.args.backend_fallback {
                            let next = if kind == fb { self.args.backend } else { fb };
                            self.events.log(
                                "backend_fallback",
                                &format!(
                                    "{} failed {failures} times in a row; trying {}",
                                    kind_name(kind),
                                    kind_name(next)
                                ),
                            );
                            kind = next;
                        }
                    }
                    self.idle(RETRY);
                }
            }
        }
    }

    /// One attempt to find, open and start the device on backend `kind`. If the device refuses
    /// the channel count (the smallest that holds the chosen pair) as unsupported, it is tried
    /// once more with all of the device's channels: shared-mode hosts often offer only their mix
    /// format's count. The cursor zero-fills every channel but the pair.
    fn try_open(
        &mut self,
        kind: BackendKind,
    ) -> Result<(Box<dyn OutputStream>, Receiver<StreamEvent>, String), String> {
        let name = kind_name(kind);
        let backend = backend_for(&mut self.backends, kind, &self.null)
            .map_err(|e| format!("{name}: {e}"))?;
        let devices = backend.devices().map_err(|e| format!("{name}: listing devices: {e}"))?;
        let host_api = self.args.host_api.as_deref();
        let choice = choose_device(&devices, host_api, &self.args.device).ok_or_else(|| {
            format!(
                "{name}: no such device: {:?}{}",
                self.args.device,
                host_api.map(|h| format!(" on host API {h:?}")).unwrap_or_default()
            )
        })?;
        if !choice.also_matched.is_empty() && !self.warned_ambiguous {
            self.warned_ambiguous = true;
            self.events.log(
                "device_ambiguous",
                &format!(
                    "{name}: --device {:?} is part of {} device names; playing the first, {:?}, \
                     not {:?} (give the whole name to choose another)",
                    self.args.device,
                    choice.also_matched.len() + 1,
                    choice.device.name,
                    choice.also_matched
                ),
            );
        }
        let dev = choice.device;
        let first_channel = self.args.first_channel; // 1-based, at most u16::MAX - 1
        let wanted = 2.max(first_channel + 1);
        let mut tries = vec![wanted];
        if dev.max_output_channels > wanted {
            tries.push(dev.max_output_channels);
        }
        let mut refused: Vec<String> = Vec::new();
        for channels in tries {
            let cfg = StreamConfig {
                sample_rate: self.args.sample_rate,
                channels,
                period_frames: self.args.period_frames,
                exclusive: self.args.exclusive,
            };
            let first = Arc::new(FirstCallback::new());
            let (producer, consumer) = if self.tap.is_some() {
                let (p, c) = rtrb::RingBuffer::new(TAP_CAPACITY);
                (Some(p), Some(c))
            } else {
                (None, None)
            };
            let (source_tx, source_rx) = rtrb::RingBuffer::new(SOURCE_QUEUE_CAPACITY);
            let source_lost = Arc::new(AtomicU64::new(0));
            let link = Arc::new(ClockLink::new());
            let mut render = Render {
                // The start block is chosen in the first callback. Cannot panic:
                // first_channel - 1 + 2 <= wanted <= channels.
                cursor: Cursor::new(0, self.geometry, channels, first_channel - 1),
                pending_start: true,
                geometry: self.geometry,
                first: first.clone(),
                live: self.live.clone(),
                scratch: vec![0.0; self.geometry.block_samples()],
                tap: producer,
                overflow: self.overflow.clone(),
                runs: SourceRuns::new(),
                source_tx,
                source_lost: source_lost.clone(),
                resampler: Resampler::new(),
                program: vec![0.0; PROGRAM_FRAMES * 2],
                device_channels: usize::from(channels),
                origin: 0,
                link: link.clone(),
            };
            let (tx, rx) = mpsc::channel();
            let opened = backend.open_output(
                &dev.id,
                &cfg,
                Box::new(move |out: &mut [f32]| render.render(out)),
                // Runs on a backend thread; an unbounded send never blocks.
                Box::new(move |e| {
                    let _ = tx.send(e);
                }),
                self.xruns.clone(),
            );
            let mut stream = match opened {
                Ok(s) => s,
                Err(SoundError::UnsupportedConfig(m)) => {
                    refused.push(format!("{channels} channels: {m}"));
                    continue;
                }
                Err(e) => return Err(format!("{name}: {:?} on {:?}: {e}", dev.name, dev.host_api)),
            };
            self.taps.extend(consumer);
            self.source_queues.push(SourceQueue { rx: source_rx, lost: source_lost, noted: 0 });
            stream.start().map_err(|e| format!("{name}: starting {:?}: {e}", dev.name))?;
            self.first = Some(first);
            self.clock = Some(StreamClock::new(link, self.args.sample_rate));
            let detail = serde_json::json!({
                "backend": name,
                "host_api": dev.host_api,
                "device": dev.name,
                "device_id": dev.id,
                "device_name_exact": choice.exact,
                "sample_rate": cfg.sample_rate,
                "channels": cfg.channels,
                "channels_asked": wanted,
                "first_channel": first_channel,
                "period_frames": cfg.period_frames,
                "exclusive": cfg.exclusive,
                "latency_ms": stream.latency_ms(),
            });
            return Ok((stream, rx, detail.to_string()));
        }
        Err(format!(
            "{name}: {:?} on {:?}: unsupported configuration: {}",
            dev.name,
            dev.host_api,
            refused.join("; ")
        ))
    }

    /// Runs the main loop while the stream plays.
    fn play(&mut self, mut stream: Box<dyn OutputStream>, rx: &Receiver<StreamEvent>) -> Ended {
        let mut watch = StallWatch::new(self.playhead());
        loop {
            if stopping() {
                self.finish(Some(stream));
                return Ended::Stopped;
            }
            std::thread::sleep(TICK);
            self.housekeeping();
            if watch.tick(self.playhead()) {
                self.events.log("device_lost", "stalled: no audio callbacks for 3 s");
                stream.stop();
                drop(stream);
                self.housekeeping();
                return Ended::Lost;
            }
            loop {
                let lost = match rx.try_recv() {
                    Ok(StreamEvent::DeviceLost(msg)) => msg,
                    Ok(StreamEvent::Error(msg)) => {
                        if let Some(held) = self.stream_errors.admit(Instant::now()) {
                            let more = if held > 0 {
                                format!(" ({held} more since the last stream_error event)")
                            } else {
                                String::new()
                            };
                            self.events.log("stream_error", &format!("{msg}{more}"));
                        }
                        continue;
                    }
                    Err(TryRecvError::Empty) => break,
                    // The backend dropped its event callback while the stream is ours:
                    // the stream is dead, treat it as lost.
                    Err(TryRecvError::Disconnected) => "stream event channel closed".to_owned(),
                };
                self.events.log("device_lost", &lost);
                stream.stop();
                drop(stream);
                self.housekeeping();
                return Ended::Lost;
            }
        }
    }

    fn playhead(&self) -> Option<u64> {
        self.live.control().snapshot().map(|s| s.playhead_block)
    }

    /// Waits `d` in small slices, doing housekeeping; returns early on stop.
    fn idle(&mut self, d: Duration) {
        let until = Instant::now() + d;
        loop {
            if stopping() {
                return;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(left.min(TICK));
            self.housekeeping();
        }
    }

    fn housekeeping(&mut self) {
        if self.files_checked_at.elapsed() >= FILE_CHECK_EVERY {
            self.files_checked_at = Instant::now();
            self.check_files();
        }
        self.live.reclaim();
        self.drain_taps();
        if let Some((block, at)) = self.first.as_ref().and_then(|f| f.get()) {
            self.first = None;
            self.events.log("first_callback", &format!("{{\"start_block\":{block},\"wall_ns\":{at}}}"));
        }
        self.drain_sources();
        let x = self.xruns.load(Ordering::Relaxed);
        if x != self.last_xruns {
            let d = x.wrapping_sub(self.last_xruns);
            self.events.log("xruns", &format!("{{\"delta\":{d},\"total\":{x}}}"));
            self.last_xruns = x;
        }
        let o = self.overflow.load(Ordering::Relaxed);
        if o != self.last_overflow {
            let d = o.wrapping_sub(self.last_overflow);
            self.events.log("tap_overflow", &format!("{{\"delta\":{d},\"total\":{o}}}"));
            self.last_overflow = o;
        }
        if self.clock_file_read_at.elapsed() >= CLOCK_EVERY {
            self.clock_file_read_at = Instant::now();
            read_test_clock(self.args.test_clock_file.as_deref());
        }
        self.clock_tick();
        self.live.control().heartbeat();
    }

    /// Once a second: the callback's last position into the estimator, and its answer to
    /// the callback (a ratio, or a jump, logged as `clock_jump`); once a minute a `clock`
    /// event.
    fn clock_tick(&mut self) {
        let block_frames = f64::from(self.geometry.block_frames.max(1));
        let Output { clock, events, live, .. } = self;
        let Some(c) = clock.as_mut() else { return };
        if c.observed_at.elapsed() < CLOCK_EVERY {
            return;
        }
        c.observed_at = Instant::now();
        // A jump not yet made: the position is from before it.
        if c.link.jump_requested() {
            return;
        }
        // Nothing new (no callback since the last look): no observation.
        let Some((seq, wall, frame)) = c.link.position() else { return };
        if seq == c.last_seq {
            return;
        }
        c.last_seq = seq;
        match c.estimator.observe(frame, wall) {
            Correction::None => c.link.set_ratio(1.0),
            Correction::Ratio(r) => c.link.set_ratio(r),
            Correction::Jump { to_block } => {
                c.link.set_ratio(1.0);
                c.link.request_jump();
                let from_block = (frame / block_frames) as u64;
                events.log("clock_jump", &serde_json::json!({ "from_block": from_block, "to_block": to_block }).to_string());
            }
        }
        // Every observation, for a live view (the `clock` event below is once a minute).
        live.control().publish_clock((c.estimator.offset_ms() * 1e6) as i64, c.estimator.ppm() as f32);
        if c.reported_at.elapsed() >= CLOCK_REPORT_EVERY {
            c.reported_at = Instant::now();
            let round = |x: f64| (x * 1000.0).round() / 1000.0;
            let detail = serde_json::json!({
                "offset_ms": round(c.estimator.offset_ms()),
                "ppm": round(c.estimator.ppm()),
                "card_ppm": round(c.estimator.card_ppm()),
            });
            events.log("clock", &detail.to_string());
        }
    }

    /// Once a second: the control file and the rings still at their paths (else opened anew
    /// and handed to the audio callback), missing rings tried again, and the tap and events
    /// files started afresh where their path names another file now.
    fn check_files(&mut self) {
        // The events file first, so what follows is logged to the file now at its path.
        if self.events.check_path() | self.tap.as_mut().is_some_and(TapFile::check_path) {
            if let Some(dir) = self.ctl_path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
        }
        if !self.live.control().still_at(&self.ctl_path) {
            match ControlBlock::open(&self.ctl_path) {
                Ok(c) => {
                    c.set_pid(std::process::id());
                    // Carry the playhead over, so readers of the new file see it at once.
                    if let Some(s) = self.live.control().snapshot() {
                        c.publish(s.playhead_block, s.playhead_wall_ns);
                    }
                    c.heartbeat();
                    self.live.set_control(c);
                    self.control_down = false;
                    self.events.log("mapping_reopened", &format!("control block: {}", self.ctl_path.display()));
                }
                Err(e) => {
                    if !self.control_down {
                        self.control_down = true;
                        self.events.log("open_failed", &format!("control block: {}: {e}", self.ctl_path.display()));
                    }
                }
            }
        }
        for i in 0..ROLES.len() {
            let path = self.ring_paths[i].clone();
            let stale = match self.live.source(i) {
                None => false,
                Some(r) => path.as_deref().is_some_and(|p| !r.still_at(p)),
            };
            let missing = self.live.source(i).is_none();
            if !(stale || missing) {
                continue;
            }
            match open_ring(path.as_deref(), self.geometry) {
                Ok(r) => {
                    self.live.set_source(i, Some(r));
                    let what = if stale { "mapping_reopened" } else { "source_available" };
                    self.events.log(what, &format!("{} ring: {}", ROLES[i].file_stem(), path.map(|p| p.display().to_string()).unwrap_or_default()));
                    self.sources_down[i] = false;
                }
                Err(e) => {
                    if !self.sources_down[i] {
                        self.sources_down[i] = true;
                        self.events.log("source_unavailable", &format!("{}: {e}", ROLES[i].file_stem()));
                    }
                }
            }
        }
    }

    fn drain_taps(&mut self) {
        let Some(tap) = self.tap.as_mut() else { return };
        let bytes = &mut tap.pending;
        self.taps.retain_mut(|c| {
            // Checked before draining: once abandoned, nothing more can arrive.
            let abandoned = c.is_abandoned();
            while let Ok(rec) = c.pop() {
                bytes.extend_from_slice(&rec.to_bytes());
            }
            !(abandoned && c.is_empty())
        });
        let discarded = tap.flush_pending();
        if discarded > 0 {
            self.overflow.fetch_add(discarded, Ordering::Relaxed);
        }
    }

    /// Writes the run starts the audio callbacks handed over as `source` events, oldest stream
    /// first, with a `source_unknown` event wherever hand-overs were lost.
    fn drain_sources(&mut self) {
        let events = &mut self.events;
        self.source_queues.retain_mut(|q| {
            let abandoned = q.rx.is_abandoned();
            while let Ok(c) = q.rx.pop() {
                if c.lost_before > 0 {
                    q.noted = q.noted.saturating_add(c.lost_before);
                    events.log_fields("source_unknown", &format!(",\"block\":{},\"lost\":{}", c.block, c.lost_before));
                }
                events.log_fields("source", &format!(",\"block\":{},\"source\":\"{}\"", c.block, c.source.name()));
            }
            if abandoned && q.rx.is_empty() {
                // The stream ended with hand-overs lost after its last event.
                let lost = q.lost.load(Ordering::Relaxed).saturating_sub(q.noted);
                if lost > 0 {
                    events.log_fields("source_unknown", &format!(",\"lost\":{lost}"));
                }
                return false;
            }
            true
        });
    }

    /// Stops and drops the stream, then a last housekeeping pass (drains the tap, logs the
    /// remaining xrun and tap-overflow counts), then logs `stopped`.
    fn finish(&mut self, stream: Option<Box<dyn OutputStream>>) {
        if let Some(mut s) = stream {
            s.stop();
            drop(s);
        }
        self.housekeeping();
        self.events.log("stopped", "stop requested");
    }
}

fn kind_name(kind: BackendKind) -> &'static str {
    match kind {
        BackendKind::Cpal => "cpal",
        BackendKind::PortAudio => "portaudio",
        BackendKind::Null => "null",
    }
}

fn backend_for<'a>(
    cache: &'a mut Vec<(BackendKind, Box<dyn Backend>)>,
    kind: BackendKind,
    null: &NullOptions,
) -> Result<&'a dyn Backend, String> {
    let i = match cache.iter().position(|(k, _)| *k == kind) {
        Some(i) => i,
        None => {
            let b = aired_sound::backend(kind, null.clone()).map_err(|e| e.to_string())?;
            cache.push((kind, b));
            cache.len() - 1
        }
    };
    Ok(cache[i].1.as_ref())
}

#[cfg(test)]
mod tests {
    use super::{
        Events, FirstCallback, STALE_CONTROL_KEEP, STALL_TICKS, STREAM_ERROR_EVERY, StallWatch,
        StreamErrors, TAP_RECORD_BYTES, TapFile, open_control, prune_stale,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn stream_errors_are_rate_limited_and_counted() {
        let mut e = StreamErrors::default();
        let t0 = Instant::now();
        assert_eq!(e.admit(t0), Some(0));
        assert_eq!(e.admit(t0 + Duration::from_millis(10)), None);
        assert_eq!(e.admit(t0 + Duration::from_millis(500)), None);
        assert_eq!(e.admit(t0 + STREAM_ERROR_EVERY), Some(2));
        assert_eq!(e.admit(t0 + 3 * STREAM_ERROR_EVERY), Some(0));
    }

    #[test]
    fn first_callback_is_seen_once_set() {
        let f = FirstCallback::new();
        assert_eq!(f.get(), None);
        f.set(1234, 99);
        assert_eq!(f.get(), Some((1234, 99)));
        // A zero clock still reads as set.
        let f = FirstCallback::new();
        f.set(7, 0);
        assert_eq!(f.get(), Some((7, 1)));
    }
    use aired_output::{Source, TapRecord, read_taps};

    /// A private temp directory removed on drop (aired-output has no tempfile dev-dependency).
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            use std::sync::atomic::{AtomicU32, Ordering};
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "aired-output-test-{}-{}-{}",
                std::process::id(),
                aired_ring::wall_ns(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn rec(i: u64) -> TapRecord {
        TapRecord { block_index: i, source: Source::EngineA, checksum: i * 7, wall_ns: i * 11 }
    }

    #[test]
    fn tap_file_cuts_partial_record_then_appends() {
        let dir = TempDir::new();
        let path = dir.path().join("output-main.tap");
        // 2.5 records: two whole ones and half of a third.
        let mut bytes = Vec::new();
        for i in 0..3 {
            bytes.extend_from_slice(&rec(i).to_bytes());
        }
        bytes.truncate(TAP_RECORD_BYTES * 5 / 2);
        std::fs::write(&path, &bytes).unwrap();
        let mut tap = TapFile::open(path.clone());
        tap.pending.extend_from_slice(&rec(9).to_bytes());
        assert_eq!(tap.flush_pending(), 0);
        let back = std::fs::read(&path).unwrap();
        assert_eq!(back.len(), 3 * TAP_RECORD_BYTES);
        assert_eq!(read_taps(&back), vec![rec(0), rec(1), rec(9)]);
    }

    #[test]
    fn tap_file_recovers_after_failed_write() {
        let dir = TempDir::new();
        let path = dir.path().join("output-main.tap");
        let mut tap = TapFile::open(path.clone());
        tap.pending.extend_from_slice(&rec(1).to_bytes());
        tap.flush_pending();
        // Simulate a write that failed half-way: half a record on disk, handle dropped.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut f, &rec(2).to_bytes()[..10]).unwrap();
        drop(f);
        tap.dirty = true;
        tap.file = None;
        tap.pending.extend_from_slice(&rec(2).to_bytes());
        tap.flush_pending();
        assert_eq!(read_taps(&std::fs::read(&path).unwrap()), vec![rec(1), rec(2)]);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 2 * TAP_RECORD_BYTES as u64);
    }

    #[test]
    fn events_file_with_partial_line_gets_newline() {
        let dir = TempDir::new();
        let path = dir.path().join("output-main.events.jsonl");
        std::fs::write(&path, "{\"wall_ns\":1,\"kind\":\"opened\",\"det").unwrap();
        let mut ev = Events::open(path.clone());
        ev.log("stopped", "x");
        let text = std::fs::read_to_string(&path).unwrap();
        let last = text.lines().last().unwrap();
        let v: serde_json::Value = serde_json::from_str(last).unwrap();
        assert_eq!(v["kind"], "stopped");
    }

    #[test]
    fn events_file_cut_back_after_failed_write() {
        let dir = TempDir::new();
        let path = dir.path().join("output-main.events.jsonl");
        let mut ev = Events::open(path.clone());
        ev.log("opened", "a");
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut f, b"{\"wall_ns\":2,\"ki").unwrap();
        drop(f);
        ev.dirty = true;
        ev.file = None;
        ev.log("stopped", "b");
        let text = std::fs::read_to_string(&path).unwrap();
        let kinds: Vec<String> = text
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["kind"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(kinds, ["opened", "stopped"]);
    }

    #[test]
    fn v1_control_file_is_recreated() {
        let dir = TempDir::new();
        let ctl = aired_ring::ctl_path(dir.path(), "s1", "main").unwrap();
        std::fs::create_dir_all(ctl.parent().unwrap()).unwrap();
        // A version 1 file: 64 bytes, magic, version 1, a playhead at 777.
        let mut v1 = vec![0u8; 64];
        v1[0..8].copy_from_slice(b"AIREDCTL");
        v1[8..12].copy_from_slice(&1u32.to_le_bytes());
        v1[16..24].copy_from_slice(&2u64.to_le_bytes());
        v1[24..32].copy_from_slice(&777u64.to_le_bytes());
        std::fs::write(&ctl, &v1).unwrap();
        // A reader that had the old file open keeps a consistent (stale) copy of it.
        let old = std::fs::File::open(&ctl).unwrap();
        let mut events = Events::open(dir.path().join("events.jsonl"));
        let c = open_control(&ctl, &mut events).unwrap();
        // A fresh version 2 file: 128 bytes, nothing misread from the old one.
        let bytes = std::fs::read(&ctl).unwrap();
        assert_eq!(bytes.len(), 128);
        assert_eq!(&bytes[8..12], &2u32.to_le_bytes());
        assert_eq!(c.snapshot(), None);
        c.publish_levels(0.5, 0.5, 1);
        assert_eq!(aired_ring::ControlBlock::open_existing(&ctl).unwrap().levels(), (0.5, 0.5, 1));
        assert_eq!(old.metadata().unwrap().len(), 64, "the old file was moved, not rewritten");
        let stale: Vec<_> = std::fs::read_dir(ctl.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("output-main.ctl.stale-"))
            .collect();
        assert_eq!(stale.len(), 1);
        assert_eq!(std::fs::read(stale[0].path()).unwrap(), v1);
        let log = std::fs::read_to_string(dir.path().join("events.jsonl")).unwrap();
        assert!(log.contains("moved aside"), "{log}");
    }

    #[test]
    fn events_file_rotates_keeping_the_previous_one() {
        let dir = TempDir::new();
        let path = dir.path().join("output-main.events.jsonl");
        let old = dir.path().join("output-main.events.jsonl.1");
        let mut ev = Events::with_cap(path.clone(), 1_000);
        let mut kept = Vec::new();
        for i in 0..60u64 {
            ev.log_fields("source", &format!(",\"block\":{i},\"source\":\"a\""));
            kept.push(i);
        }
        let lines = |p: &std::path::Path| -> Vec<serde_json::Value> {
            std::fs::read_to_string(p).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
        };
        let (now, prev) = (lines(&path), lines(&old));
        assert!(std::fs::metadata(&path).unwrap().len() <= 1_000);
        assert!(std::fs::metadata(&old).unwrap().len() <= 1_000);
        assert!(!prev.is_empty());
        // The two files hold the newest events, in order, with no gap between them.
        let blocks: Vec<u64> = prev.iter().chain(&now).map(|v| v["block"].as_u64().unwrap()).collect();
        let first = blocks[0];
        assert_eq!(blocks, (first..60).collect::<Vec<_>>());
        assert_eq!(now.last().unwrap()["kind"], "source");
        assert_eq!(now.last().unwrap()["source"], "a");
        // Only one previous file is kept.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn prune_stale_keeps_newest() {
        let dir = TempDir::new();
        let ctl = dir.path().join("output-main.ctl");
        for stamp in [5, 1, 9, 3] {
            std::fs::write(dir.path().join(format!("output-main.ctl.stale-{stamp}")), b"x").unwrap();
        }
        std::fs::write(dir.path().join("output-other.ctl.stale-0"), b"x").unwrap();
        prune_stale(&ctl, STALE_CONTROL_KEEP - 1);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["output-main.ctl.stale-5", "output-main.ctl.stale-9", "output-other.ctl.stale-0"]);
    }

    #[test]
    fn stall_watch_trips_after_consecutive_still_ticks() {
        let mut w = StallWatch::new(Some(10));
        for _ in 0..STALL_TICKS - 1 {
            assert!(!w.tick(Some(10)));
        }
        assert!(w.tick(Some(10)));
    }

    #[test]
    fn stall_watch_resets_on_any_movement() {
        let mut w = StallWatch::new(Some(10));
        for _ in 0..STALL_TICKS - 1 {
            assert!(!w.tick(Some(10)));
        }
        assert!(!w.tick(Some(11)), "movement resets the count");
        for _ in 0..STALL_TICKS - 1 {
            assert!(!w.tick(Some(11)));
        }
        assert!(w.tick(Some(11)));
    }

    #[test]
    fn stall_watch_counts_never_published_as_still() {
        let mut w = StallWatch::new(None);
        for _ in 0..STALL_TICKS - 1 {
            assert!(!w.tick(None));
        }
        assert!(w.tick(None));
        let mut w = StallWatch::new(None);
        assert!(!w.tick(Some(5)), "first publish is movement");
    }

    #[test]
    fn stall_watch_moving_playhead_never_trips() {
        let mut w = StallWatch::new(Some(0));
        for i in 1..10 * u64::from(STALL_TICKS) {
            assert!(!w.tick(Some(i)));
        }
    }
}
