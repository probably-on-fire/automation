//! The output process: owns one sound device and plays block k from engine A, else engine B,
//! else the fallback, else silence, on the wall clock.
//!
//! It never exits because of a device problem: any failure to open goes round the open loop
//! again (every second), and a lost device is dropped and reopened on clock. The audio callback
//! never allocates, locks, does I/O or panics; everything else (tap file, events file,
//! heartbeat) happens on the main thread.

use aired_output::{Cursor, TapRecord, checksum, select_block, start_block};
use aired_ring::{
    BlockSource, ControlBlock, Geometry, RingReader, Role, ctl_path, events_path, ring_path,
    tap_path, wall_ns,
};
use aired_sound::{
    Backend, BackendKind, NullOptions, OutputStream, StreamConfig, StreamEvent, find_device,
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
    /// Case-insensitive substring of the device name.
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

    let control = match ControlBlock::open(&ctl) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("aired-output: cannot open control file {}: {e}", ctl.display());
            return ExitCode::FAILURE;
        }
    };
    control.set_pid(std::process::id());
    control.heartbeat();

    // Losing the events or tap file must not stop the audio: warn and carry on without it.
    let mut events = Events { file: open_append(&events, "events") };
    let geometry = Geometry::program(args.sample_rate);
    let sources = open_sources(&args, geometry, &mut events);
    let mut out = Output {
        null: NullOptions {
            rates: args.null_rates.clone(),
            chunks: args.null_chunks.clone(),
            lose_device_after_ms: args.null_lose_device_after_ms,
            lose_device_for_ms: args.null_lose_device_for_ms,
        },
        args,
        geometry,
        control,
        sources,
        events,
        tap_file: open_append(&tap, "tap"),
        tap_write_failed: false,
        tap_bytes: Vec::with_capacity(TAP_CAPACITY * aired_output::TAP_RECORD_BYTES),
        taps: Vec::new(),
        xruns: Arc::new(AtomicU64::new(0)),
        overflow: Arc::new(AtomicU64::new(0)),
        last_xruns: 0,
        last_overflow: 0,
        backends: Vec::new(),
    };
    out.run();
    ExitCode::SUCCESS
}

fn open_append(path: &Path, what: &str) -> Option<File> {
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!("aired-output: cannot open {what} file {}: {e}; continuing without it", path.display());
            None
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
struct Events {
    file: Option<File>,
}

impl Events {
    fn log(&mut self, kind: &str, detail: &str) {
        let Some(file) = &mut self.file else { return };
        // Written by hand so the fields keep the documented order: wall_ns, kind, detail.
        let line = format!(
            "{{\"wall_ns\":{},\"kind\":{},\"detail\":{}}}\n",
            wall_ns(),
            serde_json::Value::from(kind),
            serde_json::Value::from(detail)
        );
        if let Err(e) = file.write_all(line.as_bytes()).and_then(|()| file.flush()) {
            eprintln!("aired-output: cannot write events file: {e}; continuing without it");
            self.file = None;
        }
    }
}

/// Everything the audio callback owns. Built fresh for each stream.
struct Render {
    cursor: Cursor,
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
    fn render(&mut self, out: &mut [f32]) {
        let Render { cursor, sources, scratch, tap, overflow, control } = self;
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
    tap_file: Option<File>,
    tap_write_failed: bool,
    tap_bytes: Vec<u8>,
    /// One tap queue per opened stream, oldest first; a queue is dropped once its producer
    /// is gone and it is drained.
    taps: Vec<rtrb::Consumer<TapRecord>>,
    xruns: Arc<AtomicU64>,
    overflow: Arc<AtomicU64>,
    last_xruns: u64,
    last_overflow: u64,
    /// Backends are created once and kept, so their state survives reopens.
    backends: Vec<(BackendKind, Box<dyn Backend>)>,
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

    /// One attempt to find, open and start the device on backend `kind`.
    fn try_open(
        &mut self,
        kind: BackendKind,
    ) -> Result<(Box<dyn OutputStream>, Receiver<StreamEvent>, String), String> {
        let name = kind_name(kind);
        let backend = backend_for(&mut self.backends, kind, &self.null)
            .map_err(|e| format!("{name}: {e}"))?;
        let devices = backend.devices().map_err(|e| format!("{name}: listing devices: {e}"))?;
        let host_api = self.args.host_api.as_deref();
        let dev = find_device(&devices, host_api, &self.args.device).ok_or_else(|| {
            format!(
                "{name}: no such device: {:?}{}",
                self.args.device,
                host_api.map(|h| format!(" on host API {h:?}")).unwrap_or_default()
            )
        })?;
        let first_channel = self.args.first_channel; // 1-based, at most u16::MAX - 1
        let channels = 2.max(first_channel + 1);
        let cfg = StreamConfig {
            sample_rate: self.args.sample_rate,
            channels,
            period_frames: self.args.period_frames,
            exclusive: self.args.exclusive,
        };
        let first_block =
            start_block(self.control.snapshot(), wall_ns(), self.geometry.block_ns());
        let (producer, consumer) = rtrb::RingBuffer::new(TAP_CAPACITY);
        let mut render = Render {
            // Cannot panic: first_channel - 1 + 2 == channels.
            cursor: Cursor::new(first_block, self.geometry, channels, first_channel - 1),
            sources: self.sources.clone(),
            scratch: vec![0.0; self.geometry.block_samples()],
            tap: producer,
            overflow: self.overflow.clone(),
            control: self.control.clone(),
        };
        let (tx, rx) = mpsc::channel();
        let mut stream = backend
            .open_output(
                &dev.id,
                &cfg,
                Box::new(move |out: &mut [f32]| render.render(out)),
                // Runs on a backend thread; an unbounded send never blocks.
                Box::new(move |e| {
                    let _ = tx.send(e);
                }),
                self.xruns.clone(),
            )
            .map_err(|e| format!("{name}: {:?} on {:?}: {e}", dev.name, dev.host_api))?;
        self.taps.push(consumer);
        stream.start().map_err(|e| format!("{name}: starting {:?}: {e}", dev.name))?;
        let detail = serde_json::json!({
            "backend": name,
            "host_api": dev.host_api,
            "device": dev.name,
            "device_id": dev.id,
            "sample_rate": cfg.sample_rate,
            "channels": cfg.channels,
            "first_channel": first_channel,
            "period_frames": cfg.period_frames,
            "exclusive": cfg.exclusive,
            "latency_ms": stream.latency_ms(),
            "start_block": first_block,
        });
        Ok((stream, rx, detail.to_string()))
    }

    /// Runs the main loop while the stream plays.
    fn play(&mut self, mut stream: Box<dyn OutputStream>, rx: &Receiver<StreamEvent>) -> Ended {
        loop {
            if stopping() {
                self.finish(Some(stream));
                return Ended::Stopped;
            }
            std::thread::sleep(TICK);
            self.housekeeping();
            loop {
                let lost = match rx.try_recv() {
                    Ok(StreamEvent::DeviceLost(msg)) => msg,
                    Ok(StreamEvent::Error(msg)) => {
                        eprintln!("aired-output: stream error: {msg}");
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
        let bytes = &mut self.tap_bytes;
        bytes.clear();
        self.taps.retain_mut(|c| {
            // Checked before draining: once abandoned, nothing more can arrive.
            let abandoned = c.is_abandoned();
            while let Ok(rec) = c.pop() {
                bytes.extend_from_slice(&rec.to_bytes());
            }
            !(abandoned && c.is_empty())
        });
        if bytes.is_empty() {
            return;
        }
        let Some(file) = &mut self.tap_file else { return };
        if let Err(e) = file.write_all(bytes).and_then(|()| file.flush()) {
            if !self.tap_write_failed {
                eprintln!("aired-output: cannot write tap file: {e}");
                self.tap_write_failed = true;
            }
        }
    }

    fn finish(&mut self, stream: Option<Box<dyn OutputStream>>) {
        self.events.log("stopped", "stop requested");
        if let Some(mut s) = stream {
            s.stop();
        }
        self.drain_taps();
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
