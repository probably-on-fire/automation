//! The subcommands, and what they share: the stop flag, the common arguments, the results
//! directory and result file, device lookup and prompts.

pub mod devices;
pub mod failover;
pub mod interactive;
pub mod measure;

use aired_bakeoff::results;
use aired_bakeoff::station::{OutputSpec, RunDir};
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
