//! `aired-fallback`: plays the station's fallback loop into the FALLBACK ring. Exit codes: 2 for
//! bad arguments, 0 for a clean stop (Ctrl-C, SIGTERM, console close). Trouble while running is
//! reported, never a reason to exit.

use aired_fallback::{Config, Timing, say, DEFAULT_LOOKAHEAD_BLOCKS, DEFAULT_RESCAN_SECONDS, MAX_LOOKAHEAD_BLOCKS, MIN_LOOKAHEAD_BLOCKS};
use aired_ring::{Role, ring_path};
use clap::Parser;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Set by Ctrl-C / SIGTERM / console close.
static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Parser)]
#[command(about = "Aired fallback player: loops ready-made WAV files so the output never plays silence")]
struct Args {
    /// Where the shared-memory rings and control files live.
    #[arg(long)]
    runtime_dir: PathBuf,
    #[arg(long)]
    station: String,
    /// Folder of 0001.wav, 0002.wav, ... (48 kHz stereo 16-bit PCM).
    #[arg(long)]
    audio_dir: PathBuf,
    /// Blocks (10 ms) written ahead of the playhead, 10 to 50.
    #[arg(long, default_value_t = DEFAULT_LOOKAHEAD_BLOCKS)]
    lookahead_blocks: u64,
    /// Seconds between looks at the folder while it holds no usable audio.
    #[arg(long, default_value_t = DEFAULT_RESCAN_SECONDS, hide = true)]
    rescan_seconds: u64,
}

fn main() -> ExitCode {
    // clap exits with code 2 on bad arguments.
    let args = Args::parse();
    if !(MIN_LOOKAHEAD_BLOCKS..=MAX_LOOKAHEAD_BLOCKS).contains(&args.lookahead_blocks) {
        say(&format!(
            "aired-fallback: --lookahead-blocks must be between {MIN_LOOKAHEAD_BLOCKS} and {MAX_LOOKAHEAD_BLOCKS}"
        ));
        return ExitCode::from(2);
    }
    if args.rescan_seconds == 0 {
        say("aired-fallback: --rescan-seconds must be at least 1");
        return ExitCode::from(2);
    }
    if let Err(e) = ring_path(&args.runtime_dir, &args.station, Role::Fallback) {
        say(&format!("aired-fallback: {e}"));
        return ExitCode::from(2);
    }
    install_stop_handlers();
    say(&format!("aired-fallback: priority {}", aired_proc::raise_priority().describe()));
    let cfg = Config {
        runtime_dir: args.runtime_dir,
        station: args.station,
        audio_dir: args.audio_dir,
        lookahead_blocks: args.lookahead_blocks,
        rescan: Duration::from_secs(args.rescan_seconds),
        timing: Timing::default(),
    };
    aired_fallback::run(&cfg, &STOP);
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
            say(&format!("aired-fallback: cannot install handler for signal {sig}"));
        }
    }
}

#[cfg(windows)]
fn install_stop_handlers() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::core::BOOL;
    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> BOOL {
        // Nothing to clean up, so returning at once is fine even for console close.
        STOP.store(true, Ordering::SeqCst);
        BOOL(1)
    }
    // SAFETY: registers a handler that only stores to a static atomic and lives for the whole
    // program.
    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) } {
        say(&format!("aired-fallback: cannot install the Ctrl-C handler: {e}"));
    }
}

#[cfg(not(any(unix, windows)))]
fn install_stop_handlers() {}
