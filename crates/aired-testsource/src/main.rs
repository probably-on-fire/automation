use aired_ring::{Geometry, PlayheadWatcher, RingWriter, Role, ring_path};
use aired_testsource::{Signal, blocks_to_render, render_block};
use clap::{Parser, ValueEnum};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

/// Upper limit for `--lookahead-blocks` (500 ms).
const MAX_LOOKAHEAD_BLOCKS: u64 = 50;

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
    #[arg(long, default_value_t = 30)]
    lookahead_blocks: u64,
}

fn main() -> ExitCode {
    // clap exits with code 2 on bad arguments.
    let args = Args::parse();
    let role = match args.role {
        RoleArg::A => Role::EngineA,
        RoleArg::B => Role::EngineB,
        RoleArg::Fallback => Role::Fallback,
        RoleArg::Live => Role::Live,
    };
    if args.sample_rate < 100 {
        eprintln!("aired-testsource: --sample-rate must be at least 100");
        return ExitCode::from(2);
    }
    let g = Geometry::program(args.sample_rate);
    let max_lookahead = MAX_LOOKAHEAD_BLOCKS.min(u64::from(g.slots) - 1);
    if args.lookahead_blocks == 0 || args.lookahead_blocks > max_lookahead {
        eprintln!("aired-testsource: --lookahead-blocks must be between 1 and {max_lookahead}");
        return ExitCode::from(2);
    }
    eprintln!("aired-testsource: priority {}", aired_proc::raise_priority().describe());
    let path = match ring_path(&args.runtime_dir, &args.station, role) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("aired-testsource: {e}");
            return ExitCode::from(2);
        }
    };
    let mut watcher = match PlayheadWatcher::new(&args.runtime_dir, &args.station) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("aired-testsource: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(dir) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            eprintln!("aired-testsource: cannot create {}: {e}", dir.display());
            return ExitCode::FAILURE;
        }
    }
    let mut writer = match RingWriter::open(&path, g) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("aired-testsource: cannot open ring {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };

    let mut buf = vec![0.0f32; g.block_samples()];
    let mut playhead: Option<u64> = None;
    let mut next_unrendered = 0u64;
    loop {
        writer.heartbeat();
        // None means no new information (no output yet, or momentarily busy): keep the last one.
        if let Some(s) = watcher.max_playhead() {
            playhead = Some(s.playhead_block);
        }
        if let Some(p) = playhead {
            for index in blocks_to_render(p, next_unrendered, args.lookahead_blocks) {
                render_block(args.signal, index, g, &mut buf);
                writer.write_block(index, &buf);
                next_unrendered = index + 1;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
