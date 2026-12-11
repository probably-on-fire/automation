//! `aired-fallback`: plays the station's fallback loop into the FALLBACK ring. Exit codes: 2 for
//! bad arguments, 0 for a clean stop (Ctrl-C, SIGTERM, SIGHUP; on Windows Ctrl-C, Ctrl-Break,
//! console close or shutdown; a user logging off does not stop it). Trouble while running is
//! reported, never a reason to exit. It writes `<runtime-dir>/<station>/fallback.pid` at start
//! (see `aired_proc::PidFile`) and removes it on a clean stop.

use aired_fallback::{Config, Timing, say, DEFAULT_LOOKAHEAD_BLOCKS, DEFAULT_RESCAN_SECONDS, MAX_LOOKAHEAD_BLOCKS, MIN_LOOKAHEAD_BLOCKS};
use aired_ring::{Role, ring_path};
use clap::Parser;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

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
    /// Leave crash dumps on (core files, and the system's crash reporter). Off by default: a
    /// crashed process must be gone at once so it is restarted at once.
    #[arg(long)]
    crash_dumps: bool,
}

fn main() -> ExitCode {
    // Panics (caught ones too) become one non-blocking log line, never a stderr write.
    aired_proc::install_panic_hook();
    // clap exits with code 2 on bad arguments.
    let args = Args::parse();
    if !(MIN_LOOKAHEAD_BLOCKS..=MAX_LOOKAHEAD_BLOCKS).contains(&args.lookahead_blocks) {
        say(&format!(
            "aired-fallback: --lookahead-blocks must be between {MIN_LOOKAHEAD_BLOCKS} and {MAX_LOOKAHEAD_BLOCKS}"
        ));
        aired_proc::log::flush(Duration::from_secs(1));
        return ExitCode::from(2);
    }
    if args.rescan_seconds == 0 {
        say("aired-fallback: --rescan-seconds must be at least 1");
        aired_proc::log::flush(Duration::from_secs(1));
        return ExitCode::from(2);
    }
    if let Err(e) = ring_path(&args.runtime_dir, &args.station, Role::Fallback) {
        say(&format!("aired-fallback: {e}"));
        aired_proc::log::flush(Duration::from_secs(1));
        return ExitCode::from(2);
    }
    aired_proc::suppress_crash_dialogs();
    if !args.crash_dumps {
        aired_proc::disable_crash_dumps();
    }
    let stop = aired_proc::install_stop_handlers();
    // For a restarted supervisor to find (and adopt) this process; removed on a clean stop.
    let pid_path = aired_proc::pid_file_path(&args.runtime_dir, &args.station, "fallback");
    let _pid_file = match aired_proc::PidFile::write(&pid_path) {
        Ok(f) => Some(f),
        Err(e) => {
            say(format_args!("aired-fallback: cannot write {}: {e}", pid_path.display()));
            None
        }
    };
    say(format_args!("aired-fallback: priority {}", aired_proc::raise_priority().describe()));
    let cfg = Config {
        runtime_dir: args.runtime_dir,
        station: args.station,
        audio_dir: args.audio_dir,
        lookahead_blocks: args.lookahead_blocks,
        rescan: Duration::from_secs(args.rescan_seconds),
        timing: Timing::default(),
    };
    aired_fallback::run(&cfg, stop);
    aired_proc::log::flush(Duration::from_secs(2));
    aired_proc::stop_finished();
    ExitCode::SUCCESS
}
