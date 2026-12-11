//! The subcommands, and what they share: the stop flag, the common arguments, the results
//! directory and result file, device lookup and prompts.

pub mod devices;
pub mod failover;
pub mod interactive;
pub mod measure;
pub mod soak;
pub mod station;

use aired_bakeoff::results;
use aired_bakeoff::content::{self, Content};
use aired_bakeoff::station::{Engines, OutputSpec, RunDir};
use aired_ring::wall_ns;
use aired_sound::{BackendKind, DeviceInfo, NullOptions, find_device};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by Ctrl-C / SIGTERM / SIGHUP.
static STOP: AtomicBool = AtomicBool::new(false);

pub fn stopping() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Which device to measure.
#[derive(clap::Args, Clone, Debug)]
pub struct Target {
    #[arg(long, value_parser = ["cpal", "portaudio", "null"])]
    pub backend: String,
    #[arg(long)]
    pub host_api: Option<String>,
    /// Device name: an exact case-insensitive match wins, else the first name containing it.
    #[arg(long)]
    pub device: String,
    #[arg(long)]
    pub exclusive: bool,
}

impl Target {
    pub fn spec(&self, period_frames: u32, first_channel: u16) -> OutputSpec {
        OutputSpec {
            backend: self.backend.clone(),
            host_api: self.host_api.clone(),
            device: self.device.clone(),
            period_frames,
            first_channel,
            exclusive: self.exclusive,
        }
    }

    /// Looks the device up in this process (to learn its channel count).
    pub fn device_info(&self) -> Result<DeviceInfo, String> {
        let kind: BackendKind = self.backend.parse()?;
        let b = aired_sound::backend(kind, NullOptions::default()).map_err(|e| format!("{}: {e}", self.backend))?;
        let devs = b.devices().map_err(|e| format!("{}: listing devices: {e}", self.backend))?;
        find_device(&devs, self.host_api.as_deref(), &self.device).ok_or_else(|| {
            format!(
                "{}: no such device: {:?}{}",
                self.backend,
                self.device,
                self.host_api.as_deref().map(|h| format!(" on host API {h:?}")).unwrap_or_default()
            )
        })
    }
}

/// `--engines`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnginesArg {
    /// `aired-testsource` plays a known signal for A, B and the fallback.
    StandIn,
    /// `aired-engine` A and B and `aired-fallback` over generated content.
    Real,
}

/// The engines a run uses, and the content real engines play.
#[derive(clap::Args, Clone, Debug)]
pub struct EnginesOpts {
    /// stand-in: test signals; real: the real engines and fallback player over content the
    /// harness generates into the run directory (see docs/bakeoff/README.md).
    #[arg(long, value_enum, default_value = "stand-in")]
    pub engines: EnginesArg,
    /// Minutes of generated content (real engines only). Default: depends on the subcommand.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub content_minutes: Option<u32>,
    /// Seed for the generated content (real engines only).
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
}

impl EnginesOpts {
    /// `--content-minutes`, else the subcommand's `default`.
    pub fn minutes_or(&self, default: u32) -> u32 {
        self.content_minutes.unwrap_or(default)
    }

    /// Stand-in engines, or real ones over `minutes` of content generated into `station_dir`
    /// (it must not exist or be empty) whose log starts [`content::LEAD`] from now. `crash_item`: both engines
    /// abort on the content's crasher item (see [`Engines::Real`]).
    pub fn engines(
        &self,
        station_dir: &Path,
        minutes: u32,
        crash_item: bool,
    ) -> Result<(Engines, Option<Content>), String> {
        if self.engines == EnginesArg::StandIn {
            return Ok((Engines::StandIn, None));
        }
        let start = content::start_after(content::LEAD);
        println!("aired-bakeoff: generating {minutes} min of content (seed {}) in {}", self.seed, station_dir.display());
        let c = content::generate(station_dir, start, minutes, self.seed, &stopping)?;
        let engines = Engines::Real {
            station_dir: station_dir.to_path_buf(),
            program_from_ns: c.start_ns(),
            abort_on_item: crash_item.then(|| c.crasher_item.clone()),
        };
        Ok((engines, Some(c)))
    }
}

/// `make-content`.
#[derive(clap::Args, Clone, Debug)]
pub struct MakeContentArgs {
    /// A new (or empty) folder for the station.
    #[arg(long)]
    pub station_dir: PathBuf,
    /// When the log starts: RFC 3339, e.g. 2026-12-04T15:00:00Z.
    #[arg(long)]
    pub start: String,
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub minutes: u32,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
}

/// Generates a station's content (see `aired_bakeoff::content`) and says what it made.
pub fn make_content(a: &MakeContentArgs) -> Result<bool, String> {
    use time::format_description::well_known::Rfc3339;
    let start = time::OffsetDateTime::parse(&a.start, &Rfc3339).map_err(|e| format!("--start {:?}: {e}", a.start))?;
    let c = content::generate(&a.station_dir, start, a.minutes, a.seed, &stopping)?;
    println!(
        "aired-bakeoff make-content: {} items from {} ({} min, seed {}), {:.1} MB of audio and {:.1} MB of fallback in {}",
        c.items,
        a.start,
        c.minutes,
        c.seed,
        c.audio_bytes as f64 / content::MB as f64,
        c.fallback_bytes as f64 / content::MB as f64,
        a.station_dir.display()
    );
    println!(
        "aired-bakeoff make-content: crasher item {:?}, a 5 s hole at item {:?}, a stand-in for item {:?}",
        c.crasher_item, c.gap_item, c.missing_item
    );
    Ok(true)
}

#[derive(clap::Args, Clone, Debug)]
pub struct ResultsArg {
    /// Default: bakeoff-results/<hostname>.
    #[arg(long)]
    pub results_dir: Option<PathBuf>,
}

/// One subcommand's run: where its results go and when it started.
pub struct Ctx {
    pub test: &'static str,
    pub host: String,
    pub results: PathBuf,
    pub started_ns: u64,
    pub stamp: String,
}

impl Ctx {
    /// Creates the results directory.
    pub fn new(test: &'static str, results_dir: Option<&Path>) -> Result<Ctx, String> {
        let results = results::results_dir(results_dir);
        std::fs::create_dir_all(&results).map_err(|e| format!("cannot create {}: {e}", results.display()))?;
        let started_ns = wall_ns();
        Ok(Ctx { test, host: results::host(), results, started_ns, stamp: results::timestamp(started_ns) })
    }

    /// A runtime directory under the results directory, removed when dropped.
    pub fn run_dir(&self) -> Result<RunDir, String> {
        RunDir::create(&self.results, &self.stamp)
    }

    /// The fields every result starts with.
    pub fn header(&self, target: &Target, settings: Value) -> Map<String, Value> {
        let mut s = json!({
            "backend": target.backend,
            "host_api": target.host_api,
            "exclusive": target.exclusive,
        });
        if let (Some(s), Value::Object(extra)) = (s.as_object_mut(), settings) {
            s.extend(extra);
        }
        let mut m = Map::new();
        m.insert("test".into(), json!(self.test));
        m.insert("host".into(), json!(self.host));
        m.insert("started_wall_ns".into(), json!(self.started_ns));
        m.insert("device".into(), json!(target.device));
        m.insert("settings".into(), s);
        m
    }

    /// Adds `ended_wall_ns` and `interrupted` and writes
    /// `<test>-<backend>-<host-api>-<timestamp>.json`.
    pub fn write(&self, backend: &str, host_api: Option<&str>, mut result: Map<String, Value>) -> Result<PathBuf, String> {
        result.insert("ended_wall_ns".into(), json!(wall_ns()));
        result.entry("interrupted").or_insert(json!(stopping()));
        let name = results::file_name(self.test, backend, host_api, &self.stamp);
        let path = results::write(&self.results, &name, &Value::Object(result))?;
        println!("aired-bakeoff {}: results in {}", self.test, path.display());
        Ok(path)
    }

    pub fn write_for(&self, target: &Target, result: Map<String, Value>) -> Result<PathBuf, String> {
        self.write(&target.backend, target.host_api.as_deref(), result)
    }
}

/// Lines typed on stdin, read by a background thread so that waiting for an answer can still
/// notice Ctrl-C. The thread blocks in `read_line` and ends with the process.
pub struct Prompter {
    lines: std::sync::mpsc::Receiver<String>,
}

impl Prompter {
    pub fn new() -> Prompter {
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("stdin".into()).spawn(move || {
            let stdin = std::io::stdin();
            loop {
                let mut line = String::new();
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        if let Err(e) = spawned {
            eprintln!("aired-bakeoff: cannot read the keyboard: {e}");
        }
        Prompter { lines: rx }
    }

    /// Asks `question` until the answer is y or n. None: end of input or Ctrl-C.
    pub fn yes_no(&self, question: &str) -> Option<bool> {
        loop {
            print!("{question} [y/n] ");
            use std::io::Write;
            let _ = std::io::stdout().flush();
            let line = self.line()?;
            match line.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" => return Some(true),
                "n" | "no" => return Some(false),
                _ => println!("Please answer y or n."),
            }
        }
    }

    /// The next line typed, or None at end of input or on Ctrl-C.
    fn line(&self) -> Option<String> {
        use std::sync::mpsc::RecvTimeoutError;
        loop {
            if stopping() {
                return None;
            }
            match self.lines.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(l) => return Some(l),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

#[cfg(unix)]
pub fn install_stop_handlers() {
    extern "C" fn on_signal(_sig: libc::c_int) {
        // Async-signal-safe: a single atomic store.
        STOP.store(true, Ordering::SeqCst);
    }
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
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
            eprintln!("aired-bakeoff: cannot install handler for signal {sig}");
        }
    }
}

#[cfg(windows)]
pub fn install_stop_handlers() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::core::BOOL;
    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> BOOL {
        STOP.store(true, Ordering::SeqCst);
        BOOL(1)
    }
    // SAFETY: registers a handler that only stores to a static atomic and lives for the whole
    // program.
    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) } {
        eprintln!("aired-bakeoff: cannot install the Ctrl-C handler: {e}");
    }
}

#[cfg(not(any(unix, windows)))]
pub fn install_stop_handlers() {}
