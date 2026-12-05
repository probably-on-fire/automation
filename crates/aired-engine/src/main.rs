//! `aired-engine`: one of a station's two engine processes. See the library docs for what the
//! loop does. Exit codes: 2 for bad arguments, 0 for a clean stop (Ctrl-C, SIGTERM, console
//! close). Trouble while running is reported, never a reason to exit.

use aired_engine::{Config, DEFAULT_LOOKAHEAD_BLOCKS, MAX_LOOKAHEAD_BLOCKS, MIN_LOOKAHEAD_BLOCKS};
use aired_ring::{Role, ring_path};
use clap::{Parser, ValueEnum};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by Ctrl-C / SIGTERM / console close.
static STOP: AtomicBool = AtomicBool::new(false);
/// Set once the clean stop's work (marker deleted, last event written) is done.
static STOPPED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, ValueEnum)]
enum RoleArg {
    A,
    B,
}

#[derive(Parser)]
#[command(about = "Aired engine: renders the station's programme ahead of the output's playhead")]
struct Args {
    /// Where the shared-memory rings and control files live.
    #[arg(long)]
    runtime_dir: PathBuf,
    #[arg(long)]
    station: String,
    #[arg(long, value_enum)]
    role: RoleArg,
    /// The station's content: audio/, logs/, library.sqlite, state/.
    #[arg(long)]
    station_dir: PathBuf,
    /// Blocks (10 ms) rendered ahead of the playhead, 10 to 50.
    #[arg(long, default_value_t = DEFAULT_LOOKAHEAD_BLOCKS)]
    lookahead_blocks: u64,
    /// The loudness every file is evened out to, in LUFS.
    #[arg(long, default_value_t = -18.0, allow_negative_numbers = true)]
    target_lufs: f64,
}

fn main() -> ExitCode {
    // clap exits with code 2 on bad arguments.
    let args = Args::parse();
    let role = match args.role {
        RoleArg::A => Role::EngineA,
        RoleArg::B => Role::EngineB,
    };
    if !(MIN_LOOKAHEAD_BLOCKS..=MAX_LOOKAHEAD_BLOCKS).contains(&args.lookahead_blocks) {
        eprintln!(
            "aired-engine: --lookahead-blocks must be between {MIN_LOOKAHEAD_BLOCKS} and {MAX_LOOKAHEAD_BLOCKS}"
        );
        return ExitCode::from(2);
    }
    if !args.target_lufs.is_finite() {
        eprintln!("aired-engine: --target-lufs must be a number");
        return ExitCode::from(2);
    }
    if let Err(e) = ring_path(&args.runtime_dir, &args.station, role) {
        eprintln!("aired-engine: {e}");
        return ExitCode::from(2);
    }
    install_stop_handlers();
    let priority = aired_proc::raise_priority().describe();
    let cfg = Config {
        runtime_dir: args.runtime_dir,
        station: args.station,
        role,
        station_dir: args.station_dir,
        lookahead_blocks: args.lookahead_blocks,
        target_lufs: args.target_lufs,
    };
    aired_engine::run(&cfg, &STOP, &priority);
    STOPPED.store(true, Ordering::SeqCst);
    ExitCode::SUCCESS
}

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
            eprintln!("aired-engine: cannot install handler for signal {sig}");
        }
    }
}

#[cfg(windows)]
fn install_stop_handlers() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::core::BOOL;
    unsafe extern "system" fn on_ctrl(ctrl_type: u32) -> BOOL {
        STOP.store(true, Ordering::SeqCst);
        // Close, log-off and shutdown (2, 5, 6) end the process as soon as this returns, so
        // wait (on this handler's own thread) for the main loop to finish its clean stop.
        if ctrl_type >= 2 {
            for _ in 0..150 {
                if STOPPED.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        BOOL(1)
    }
    // SAFETY: registers a handler that only touches static atomics and sleeps, and lives for
    // the whole program.
    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) } {
        eprintln!("aired-engine: cannot install the Ctrl-C handler: {e}");
    }
}

#[cfg(not(any(unix, windows)))]
fn install_stop_handlers() {}
