//! `aired-render`: the fault-free render of a station's program, offline.
//!
//! It plays what an engine would: the published log versions in `state/` (never `logs/`),
//! under the same takeover rule ([`aired_render::Planner`]).
//!
//! Blocks are rendered strictly in order, as an engine would, so a 24-hour render needs no
//! more memory than one block. `--checksums` writes one little-endian u64 per block: the
//! block's checksum ([`aired_ring::checksum`]) when it was written, 0 when it was not (a gap
//! or no log). `--wav` writes 16-bit stereo PCM at 48 kHz with silence for blocks not written.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use aired_render::{FRAMES_PER_BLOCK, Renderer, Settings};
use clap::Parser;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Blocks prepared ahead of the one being rendered: an engine's default look-ahead.
const PREPARE_AHEAD: u64 = 30;
const BLOCK_SAMPLES: usize = 2 * FRAMES_PER_BLOCK as usize;

#[derive(Parser)]
#[command(about = "Render a station's program offline, block by block")]
struct Args {
    /// The station directory (store/, library.sqlite, state/ with the published logs).
    #[arg(long)]
    station_dir: PathBuf,
    /// Where to start, RFC 3339 (rounded down to a 10 ms block).
    #[arg(long, value_parser = parse_time)]
    from: OffsetDateTime,
    /// How many seconds to render.
    #[arg(long)]
    seconds: u64,
    /// Write the audio to this WAV file (16-bit; silence where a block was not written).
    #[arg(long)]
    wav: Option<PathBuf>,
    /// Write one little-endian u64 per block to this file (0 for a block not written).
    #[arg(long)]
    checksums: Option<PathBuf>,
}

fn parse_time(s: &str) -> Result<OffsetDateTime, String> {
    OffsetDateTime::parse(s, &Rfc3339).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("aired-render: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let ns = args.from.unix_timestamp_nanos();
    let first = u64::try_from(ns.div_euclid(10_000_000)).map_err(|_| "--from is before 1970")?;
    let blocks = args.seconds.checked_mul(100).ok_or("--seconds is too large")?;
    let end = first.checked_add(blocks).ok_or("--from + --seconds is too far in the future")?;
    let at = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
    let mut wav = match &args.wav {
        Some(path) => Some(WavWriter::create(path, blocks).map_err(|e| at(path, e))?),
        None => None,
    };
    let mut sums = match &args.checksums {
        Some(path) => Some(BufWriter::new(File::create(path).map_err(|e| at(path, e))?)),
        None => None,
    };
    let mut renderer =
        Renderer::new(&args.station_dir, Settings::default()).map_err(|e| e.to_string())?;
    // Offline: every block a render can give is written, however far a voice has to catch up.
    renderer.set_render_decode_limit(None);
    let mut out = vec![0.0f32; BLOCK_SAMPLES];
    let mut unwritten = 0u64;
    for k in first..end {
        renderer.prepare(k, PREPARE_AHEAD);
        let written = renderer.render_block(k, &mut out).map_err(|e| format!("block {k}: {e}"))?;
        if !written {
            out.fill(0.0);
            unwritten += 1;
        }
        for event in renderer.take_events() {
            eprintln!("{event:?}");
        }
        if let Some(w) = &mut sums {
            let sum = if written { aired_ring::checksum(&out) } else { 0 };
            w.write_all(&sum.to_le_bytes()).map_err(|e| e.to_string())?;
        }
        if let Some(w) = &mut wav {
            w.write_block(&out).map_err(|e| e.to_string())?;
        }
    }
    if let Some(mut w) = sums {
        w.flush().map_err(|e| e.to_string())?;
    }
    if let Some(mut w) = wav {
        w.out.flush().map_err(|e| e.to_string())?;
    }
    eprintln!("{blocks} blocks rendered, {unwritten} not written");
    Ok(())
}

/// A 16-bit stereo 48 kHz WAV written block by block; its length is known up front.
struct WavWriter {
    out: BufWriter<File>,
}

impl WavWriter {
    fn create(path: &Path, blocks: u64) -> io::Result<WavWriter> {
        let too_long = || io::Error::new(io::ErrorKind::InvalidInput, "too long for a WAV file");
        let data_len = blocks
            .checked_mul(BLOCK_SAMPLES as u64 * 2)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| n.checked_add(36).is_some())
            .ok_or_else(too_long)?;
        let mut out = BufWriter::new(File::create(path)?);
        let (rate, channels, bits) = (48_000u32, 2u16, 16u16);
        let block_align = channels * bits / 8;
        out.write_all(b"RIFF")?;
        out.write_all(&(36 + data_len).to_le_bytes())?;
        out.write_all(b"WAVEfmt ")?;
        out.write_all(&16u32.to_le_bytes())?;
        out.write_all(&1u16.to_le_bytes())?;
        out.write_all(&channels.to_le_bytes())?;
        out.write_all(&rate.to_le_bytes())?;
        out.write_all(&(rate * u32::from(block_align)).to_le_bytes())?;
        out.write_all(&block_align.to_le_bytes())?;
        out.write_all(&bits.to_le_bytes())?;
        out.write_all(b"data")?;
        out.write_all(&data_len.to_le_bytes())?;
        Ok(WavWriter { out })
    }

    /// Same conversion as `aired_media::write_wav_i16`.
    fn write_block(&mut self, samples: &[f32]) -> io::Result<()> {
        for &s in samples {
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            self.out.write_all(&v.to_le_bytes())?;
        }
        Ok(())
    }
}
