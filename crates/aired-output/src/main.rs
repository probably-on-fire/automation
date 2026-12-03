//! The output process: owns one sound device and plays block k from engine A, else engine B,
//! else the fallback, else silence, on the wall clock.
//!
//! It never exits because of a device problem: any failure to open goes round the open loop
//! again (every second), and a lost device is dropped and reopened on clock. The block to start
//! at is chosen in the stream's first audio callback, not before the device is opened, so the
//! time a device takes to open and start is skipped, not added as lasting lag. The audio
//! callback never allocates, locks, does I/O or panics; everything else (tap file, events file,
//! heartbeat) happens on the main thread.

use aired_output::{Cursor, TAP_RECORD_BYTES, TapRecord, checksum, select_block, start_block};
use aired_ring::{
    BlockSource, ControlBlock, Geometry, RingError, RingReader, Role, ctl_path, events_path, ring_path,
    tap_path, wall_ns,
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// Tap queue capacity in blocks (82 s of audio at 10 ms per block).
const TAP_CAPACITY: usize = 8192;
/// Main-thread housekeeping period.
const TICK: Duration = Duration::from_millis(50);
/// Wait between failed open attempts.
const RETRY: Duration = Duration::from_secs(1);
/// Consecutive open failures before switching to the fallback backend (and back again).
const FAILURES_PER_BACKEND: u32 = 3;
/// At most one `stream_error` event this often; the ones in between are counted in the next.
const STREAM_ERROR_EVERY: Duration = Duration::from_secs(1);

/// Set by Ctrl-C / SIGTERM.
static STOP: AtomicBool = AtomicBool::new(false);

fn stopping() -> bool {
    STOP.load(Ordering::SeqCst)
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
}

fn main() -> ExitCode {
    // clap exits with code 2 on bad arguments.
    let args = Args::parse();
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
            eprintln!("aired-output: {e}");
            return ExitCode::from(2);
        }
    };

    raise_priority();
    install_stop_handlers();

    // Losing the events or tap file must not stop the audio: warn and carry on without it.
    if let Some(dir) = events.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut events = Events::open(events);
    let Some(control) = open_control(&ctl, &mut events) else {
        events.log("stopped", "stop requested before the control block was open");
        return ExitCode::SUCCESS;
    };
    let control = Arc::new(control);
    control.set_pid(std::process::id());
    control.heartbeat();

    let geometry = Geometry::program(args.sample_rate);
    let sources = open_sources(&args, geometry, &mut events);
    let mut out = Output {
        null: NullOptions {
            rates: args.null_rates.clone(),
            chunks: args.null_chunks.clone(),
            lose_device_after_ms: args.null_lose_device_after_ms,
            lose_device_for_ms: args.null_lose_device_for_ms,
            only_channels: args.null_only_channels,
        },
        args,
        geometry,
        control,
        sources,
        events,
        tap: TapFile::open(tap),
        taps: Vec::new(),
        xruns: Arc::new(AtomicU64::new(0)),
        overflow: Arc::new(AtomicU64::new(0)),
        last_xruns: 0,
        last_overflow: 0,
        backends: Vec::new(),
        first: None,
        warned_ambiguous: false,
        stream_errors: StreamErrors::default(),
    };
    out.run();
    ExitCode::SUCCESS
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

/// Opens the four rings once. A ring that fails is absent for the life of the process.
fn open_sources(args: &Args, g: Geometry, events: &mut Events) -> [Option<Arc<RingReader>>; 4] {
    [Role::EngineA, Role::EngineB, Role::Fallback, Role::Live].map(|role| {
        let opened = ring_path(&args.runtime_dir, &args.station, role)
            .map_err(|e| e.to_string())
            .and_then(|path| {
                RingReader::open(&path, g).map_err(|e| format!("{e} ({})", path.display()))
            });
        match opened {
            Ok(r) => Some(Arc::new(r)),
            Err(e) => {
                events.log("source_unavailable", &format!("{}: {e}", role.file_stem()));
                None
            }
        }
    })
}

/// Appends one JSON object per line to the events file. Main thread only.
///
/// A failed write never stops the process: the handle is dropped, and on the next event the
/// file is cut back to the last complete line (via `cut_back`) and reopened; events logged
/// while the disk is failing are lost, later ones resume. A file that ends mid-line when
/// opened (an earlier crash) gets a newline first, so the JSONL stays parseable.
struct Events {
    path: PathBuf,
    file: Option<File>,
    /// Bytes known to be complete lines (None until the file has been opened once).
    good_len: Option<u64>,
    /// A write failed: cut the file back to `good_len` before the next append.
    dirty: bool,
    warned: bool,
}

impl Events {
    fn open(path: PathBuf) -> Events {
        let mut ev = Events { path, file: None, good_len: None, dirty: false, warned: false };
        ev.ensure_open();
        ev
    }

    fn warn(&mut self, what: &str, e: &std::io::Error) {
        if !self.warned {
            eprintln!("aired-output: events file {}: {what}: {e}; will keep retrying", self.path.display());
            self.warned = true;
        }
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
        if !self.ensure_open() {
            return;
        }
        let Some(file) = &mut self.file else { return };
        // Written by hand so the fields keep the documented order: wall_ns, kind, detail.
        let line = format!(
            "{{\"wall_ns\":{},\"kind\":{},\"detail\":{}}}\n",
            wall_ns(),
            serde_json::Value::from(kind),
            serde_json::Value::from(detail)
        );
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
            eprintln!("aired-output: tap file {}: {what}: {e}; will keep retrying", self.path.display());
            self.warned = true;
        }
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
                Ok(f) => self.file = Some(f),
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

/// Everything the audio callback owns. Built fresh for each stream.
struct Render {
    cursor: Cursor,
    /// True until the first callback has chosen the start block.
    pending_start: bool,
    block_ns: u64,
    first: Arc<FirstCallback>,
    /// Engine A, engine B, fallback, live.
    sources: [Option<Arc<RingReader>>; 4],
    scratch: Vec<f32>,
    tap: rtrb::Producer<TapRecord>,
    overflow: Arc<AtomicU64>,
    control: Arc<ControlBlock>,
}

impl Render {
    /// The audio callback. No allocation, no locks, no I/O, no panics: `Cursor::fill`,
    /// `select_block` and `checksum` are allocation-free, the ring reads and the control-block
    /// publish are plain atomics on mapped memory, and the tap push is wait-free.
    ///
    /// The first call chooses the start block from the last published playhead and the wall
    /// clock now (`start_block`: one bounded snapshot of the control block and a clock read), so
    /// the time spent opening and starting the device is skipped rather than played late.
    fn render(&mut self, out: &mut [f32]) {
        let Render { cursor, pending_start, block_ns, first, sources, scratch, tap, overflow, control } =
            self;
        if *pending_start {
            *pending_start = false;
            let now = wall_ns();
            let start = start_block(control.snapshot(), now, *block_ns);
            cursor.restart_at(start);
            first.set(start, now);
        }
        let [a, b, fallback, live] = sources;
        cursor.fill(out, &mut |index, block| {
            let source =
                select_block(index, src(a), src(b), src(fallback), src(live), block, scratch);
            let now = wall_ns();
            let rec = TapRecord { block_index: index, source, checksum: checksum(block), wall_ns: now };
            if tap.push(rec).is_err() {
                overflow.fetch_add(1, Ordering::Relaxed);
            }
            // `index` is the block just fetched; the cursor's next_unfetched() only advances
            // after this closure returns, so the next fetch will ask for index + 1.
            control.publish(index.saturating_add(1), now);
        });
    }
}

fn src(s: &Option<Arc<RingReader>>) -> Option<&dyn BlockSource> {
    s.as_deref().map(|r| r as &dyn BlockSource)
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

/// Why `play` returned.
enum Ended {
    Lost,
    Stopped,
}

struct Output {
    args: Args,
    null: NullOptions,
    geometry: Geometry,
    control: Arc<ControlBlock>,
    sources: [Option<Arc<RingReader>>; 4],
    events: Events,
    tap: TapFile,
    /// One tap queue per opened stream, oldest first; a queue is dropped once its producer
    /// is gone and it is drained.
    taps: Vec<rtrb::Consumer<TapRecord>>,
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
            let (producer, consumer) = rtrb::RingBuffer::new(TAP_CAPACITY);
            let mut render = Render {
                // The start block is chosen in the first callback. Cannot panic:
                // first_channel - 1 + 2 <= wanted <= channels.
                cursor: Cursor::new(0, self.geometry, channels, first_channel - 1),
                pending_start: true,
                block_ns: self.geometry.block_ns(),
                first: first.clone(),
                sources: self.sources.clone(),
                scratch: vec![0.0; self.geometry.block_samples()],
                tap: producer,
                overflow: self.overflow.clone(),
                control: self.control.clone(),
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
            self.taps.push(consumer);
            stream.start().map_err(|e| format!("{name}: starting {:?}: {e}", dev.name))?;
            self.first = Some(first);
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
        self.control.snapshot().map(|s| s.playhead_block)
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
        self.drain_taps();
        if let Some((block, at)) = self.first.as_ref().and_then(|f| f.get()) {
            self.first = None;
            self.events.log("first_callback", &format!("{{\"start_block\":{block},\"wall_ns\":{at}}}"));
        }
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
        self.control.heartbeat();
    }

    fn drain_taps(&mut self) {
        let bytes = &mut self.tap.pending;
        self.taps.retain_mut(|c| {
            // Checked before draining: once abandoned, nothing more can arrive.
            let abandoned = c.is_abandoned();
            while let Ok(rec) = c.pop() {
                bytes.extend_from_slice(&rec.to_bytes());
            }
            !(abandoned && c.is_empty())
        });
        let discarded = self.tap.flush_pending();
        if discarded > 0 {
            self.overflow.fetch_add(discarded, Ordering::Relaxed);
        }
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

#[cfg(unix)]
fn raise_priority() {
    // SAFETY: setpriority takes plain integers and touches no memory of ours. Without
    // privilege it fails with EPERM; that is expected and ignored on purpose.
    let _ = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -10) };
}

#[cfg(windows)]
fn raise_priority() {
    use windows::Win32::System::Threading::{GetCurrentProcess, HIGH_PRIORITY_CLASS, SetPriorityClass};
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing; SetPriorityClass
    // only changes this process's scheduling class. Failure is ignored.
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS) };
}

#[cfg(not(any(unix, windows)))]
fn raise_priority() {}

#[cfg(unix)]
fn install_stop_handlers() {
    extern "C" fn on_signal(_sig: libc::c_int) {
        // Async-signal-safe: a single atomic store.
        STOP.store(true, Ordering::SeqCst);
    }
    for sig in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: an all-zero sigaction is a valid value (no flags, default mask) that we then
        // fill in; sigemptyset initialises the mask it is given; the handler only stores to a
        // static atomic and lives for the whole program.
        let rc = unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESTART;
            libc::sigaction(sig, &sa, std::ptr::null_mut())
        };
        if rc != 0 {
            eprintln!("aired-output: cannot install handler for signal {sig}");
        }
    }
}

#[cfg(windows)]
fn install_stop_handlers() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::core::BOOL;
    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> BOOL {
        STOP.store(true, Ordering::SeqCst);
        BOOL(1)
    }
    // SAFETY: registers a handler that only stores to a static atomic and lives for the whole
    // program.
    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) } {
        eprintln!("aired-output: cannot install the Ctrl-C handler: {e}");
    }
}

#[cfg(not(any(unix, windows)))]
fn install_stop_handlers() {}

#[cfg(test)]
mod tests {
    use super::{
        Events, FirstCallback, STALE_CONTROL_KEEP, STALL_TICKS, STREAM_ERROR_EVERY, StallWatch,
        StreamErrors, TAP_RECORD_BYTES, TapFile, prune_stale,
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
