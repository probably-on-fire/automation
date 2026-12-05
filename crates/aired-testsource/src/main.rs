//! `aired-testsource`: a stand-in engine that renders deterministic test tones ahead of the
//! output's playhead. It reads the playhead through [`aired_ring::Playheads`] (never blocking its
//! loop), logs through aired-proc's logger (never the std print macros), stops cleanly on the
//! shared stop signals, and opens its ring again when the path names another file.

use aired_ring::{
    Geometry, MAX_LOOKAHEAD_BLOCKS, MIN_LOOKAHEAD_BLOCKS, Playheads, RingWriter, Role, plan_render, ring_path,
};
use aired_proc::say;
use aired_testsource::{Signal, render_block};
use clap::{Parser, ValueEnum};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, ValueEnum)]
enum RoleArg {
    A,
    B,
    Fallback,
    Live,
}

#[derive(Parser)]
#[command(about = "Stand-in engine: renders deterministic test tones ahead of the output's playhead")]
struct Args {
    #[arg(long)]
    runtime_dir: PathBuf,
    #[arg(long)]
    station: String,
    #[arg(long, value_enum)]
    role: RoleArg,
    #[arg(long)]
    signal: Signal,
    #[arg(long, default_value_t = 48_000)]
    sample_rate: u32,
    #[arg(long, default_value_t = aired_ring::DEFAULT_LOOKAHEAD_BLOCKS)]
    lookahead_blocks: u64,
}

/// Says `line`, gives the logger a moment to write it, and returns `code`.
fn exit_with(code: u8, line: std::fmt::Arguments<'_>) -> ExitCode {
    say(line);
    aired_proc::log::flush(Duration::from_secs(1));
    ExitCode::from(code)
}

fn main() -> ExitCode {
    // Panics (caught ones too) become one non-blocking log line, never a stderr write.
    aired_proc::install_panic_hook();
    // clap exits with code 2 on bad arguments.
    let args = Args::parse();
    let role = match args.role {
        RoleArg::A => Role::EngineA,
        RoleArg::B => Role::EngineB,
        RoleArg::Fallback => Role::Fallback,
        RoleArg::Live => Role::Live,
    };
    if args.sample_rate < 100 {
        return exit_with(2, format_args!("aired-testsource: --sample-rate must be at least 100"));
    }
    let g = Geometry::program(args.sample_rate);
    if !(MIN_LOOKAHEAD_BLOCKS..=MAX_LOOKAHEAD_BLOCKS).contains(&args.lookahead_blocks) {
        return exit_with(
            2,
            format_args!("aired-testsource: --lookahead-blocks must be between {MIN_LOOKAHEAD_BLOCKS} and {MAX_LOOKAHEAD_BLOCKS}"),
        );
    }
    let path = match ring_path(&args.runtime_dir, &args.station, role) {
        Ok(p) => p,
        Err(e) => return exit_with(2, format_args!("aired-testsource: {e}")),
    };
    let mut playheads = match Playheads::new(&args.runtime_dir, &args.station) {
        Ok(p) => p,
        Err(e) => return exit_with(2, format_args!("aired-testsource: {e}")),
    };
    let stop = aired_proc::install_stop_handlers();
    say(format_args!("aired-testsource: priority {}", aired_proc::raise_priority().describe()));
    let open = |path: &std::path::Path| -> Result<RingWriter, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        RingWriter::open(path, g).map_err(|e| format!("cannot open ring {}: {e}", path.display()))
    };
    let mut writer = match open(&path) {
        Ok(w) => w,
        Err(e) => return exit_with(1, format_args!("aired-testsource: {e}")),
    };

    let mut buf = vec![0.0f32; g.block_samples()];
    let mut playhead: Option<u64> = None;
    let mut next_unrendered = 0u64;
    let mut checked_at = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        writer.heartbeat();
        // None means no new information (no output yet, or momentarily busy): keep the last one.
        if let Some(p) = playheads.latest() {
            playhead = Some(p);
        }
        if checked_at.elapsed() >= Duration::from_secs(1) {
            checked_at = Instant::now();
            if !writer.still_at(&path) {
                match open(&path) {
                    Ok(w) => {
                        writer = w;
                        next_unrendered = 0;
                        say(format_args!("aired-testsource: mapping_reopened {}", path.display()));
                    }
                    Err(e) => say(format_args!("aired-testsource: {e}")),
                }
            }
        }
        if let Some(p) = playhead {
            let plan = plan_render(p, next_unrendered, args.lookahead_blocks, g.slots);
            for index in plan.blocks {
                render_block(args.signal, index, g, &mut buf);
                writer.write_block(index, &buf);
                next_unrendered = index + 1;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    aired_proc::log::flush(Duration::from_secs(1));
    aired_proc::stop_finished();
    ExitCode::SUCCESS
}
