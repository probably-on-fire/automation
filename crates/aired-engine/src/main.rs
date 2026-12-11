//! `aired-engine`: one of a station's two engine processes. See the library docs for what the
//! loop does. Exit codes: 2 for bad arguments, 0 for a clean stop (Ctrl-C, SIGTERM, SIGHUP, or
//! on Windows Ctrl-C, Ctrl-Break, console close or shutdown). Trouble while running is
//! reported, never a reason to exit. Nothing here prints with the std print macros, which panic when
//! stderr is a closed pipe and block when it is full; [`aired_engine::say`] does neither. A user
//! logging off (Windows) does not stop it.

use aired_engine::{Config, DEFAULT_LOOKAHEAD_BLOCKS, MAX_LOOKAHEAD_BLOCKS, MIN_LOOKAHEAD_BLOCKS, say};
use aired_ring::{Role, ring_path};
use clap::{Parser, ValueEnum};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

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
    /// The station's content: store/, library.sqlite, state/ (the published logs are there).
    #[arg(long)]
    station_dir: PathBuf,
    /// Blocks (10 ms) rendered ahead of the playhead, 10 to 50.
    #[arg(long, default_value_t = DEFAULT_LOOKAHEAD_BLOCKS)]
    lookahead_blocks: u64,
    /// The loudness every file is evened out to, in LUFS.
    #[arg(long, default_value_t = -18.0, allow_negative_numbers = true)]
    target_lufs: f64,
    /// Leave crash dumps on (core files, and the system's crash reporter). Off by default: a
    /// crashed process must be gone at once so it is restarted at once.
    #[arg(long)]
    crash_dumps: bool,
    /// TEST ONLY: abort the process, as a crashing decoder would, when a decoder call for this
    /// item id begins. Used by the tests (and the fault-injection harness) to reproduce a file
    /// that crashes both engines. Never set in production.
    #[arg(long, hide = true)]
    test_abort_on_item: Option<String>,
    /// TEST ONLY: make every decoder call this many microseconds slower, as on a slow machine.
    /// Changes timing, never samples. Never set in production.
    #[arg(long, hide = true)]
    test_decode_delay_us: Option<u64>,
}

fn main() -> ExitCode {
    // Panics (caught ones too) become one non-blocking log line, never a stderr write.
    aired_proc::install_panic_hook();
    // clap exits with code 2 on bad arguments.
    let args = Args::parse();
    let role = match args.role {
        RoleArg::A => Role::EngineA,
        RoleArg::B => Role::EngineB,
    };
    if !(MIN_LOOKAHEAD_BLOCKS..=MAX_LOOKAHEAD_BLOCKS).contains(&args.lookahead_blocks) {
        say(format_args!(
            "aired-engine: --lookahead-blocks must be between {MIN_LOOKAHEAD_BLOCKS} and {MAX_LOOKAHEAD_BLOCKS}"
        ));
        aired_proc::log::flush(Duration::from_secs(1));
        return ExitCode::from(2);
    }
    if !args.target_lufs.is_finite() {
        say(format_args!("aired-engine: --target-lufs must be a number"));
        aired_proc::log::flush(Duration::from_secs(1));
        return ExitCode::from(2);
    }
    if let Err(e) = ring_path(&args.runtime_dir, &args.station, role) {
        say(format_args!("aired-engine: {e}"));
        aired_proc::log::flush(Duration::from_secs(1));
        return ExitCode::from(2);
    }
    aired_proc::suppress_crash_dialogs();
    if !args.crash_dumps {
        aired_proc::disable_crash_dumps();
    }
    let stop = aired_proc::install_stop_handlers();
    let priority = aired_proc::raise_priority().describe();
    let cfg = Config {
        runtime_dir: args.runtime_dir,
        station: args.station,
        role,
        station_dir: args.station_dir,
        lookahead_blocks: args.lookahead_blocks,
        target_lufs: args.target_lufs,
        abort_on_item: args.test_abort_on_item,
        decode_delay: args.test_decode_delay_us.map(Duration::from_micros),
    };
    aired_engine::run(&cfg, stop, &priority);
    // The last events (`stopped`) reach the disk before the process ends.
    aired_proc::log::flush(Duration::from_secs(2));
    aired_proc::stop_finished();
    ExitCode::SUCCESS
}
