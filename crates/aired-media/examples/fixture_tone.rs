//! Writes the 2 s test tone that `scripts/make-fixtures.sh` encodes into every fixture format.
//!
//! Usage: `cargo run -p aired-media --example fixture_tone -- <out.wav> <rate> <channels>`
//! The tests in `tests/decode.rs` use the same shape; keep the two in step.

use std::path::Path;

use aired_media::{Shape, tone, write_wav_i16};

const SHAPE: Shape = Shape {
    lead_silence_ms: 250,
    body_ms: 1740,
    fade_out_ms: 10,
    tail_silence_ms: 0,
    freq_hz: 1000.0,
    level_dbfs: -6.0,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: fixture_tone <out.wav> <rate> <channels>");
        std::process::exit(2);
    }
    let rate: u32 = args[2].parse().expect("rate must be a whole number");
    let channels: u16 = args[3].parse().expect("channels must be a whole number");
    let samples = tone(rate, channels, SHAPE);
    write_wav_i16(Path::new(&args[1]), rate, channels, &samples).expect("writing the WAV failed");
}
