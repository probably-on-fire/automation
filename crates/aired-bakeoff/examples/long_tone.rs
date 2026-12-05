//! Writes the 25 s test tone that `scripts/make-fixtures.sh` encodes into the two long
//! compressed fixtures the generated content plays in every segment (`tone-long-44k.mp3`,
//! `tone-long-44k.m4a`). It is `aired_media::tone`, so it carries the tone's position marker (a
//! 10 % sawtooth of period 1.0007 s): audio from the wrong place in the file does not match.
//!
//! Usage: `cargo run -p aired-bakeoff --example long_tone -- <out.wav> <rate> <channels>`

use aired_media::{Shape, tone, write_wav_i16};
use std::path::Path;

/// 250 ms of silence, 24.74 s of tone, a 10 ms fade: 25 s in all, under the bake-off's 30 s
/// fault interval. `content::LONG_SECONDS` must match.
const SHAPE: Shape = Shape {
    lead_silence_ms: 250,
    body_ms: 24_740,
    fade_out_ms: 10,
    tail_silence_ms: 0,
    freq_hz: 523.0,
    level_dbfs: -9.0,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: long_tone <out.wav> <rate> <channels>");
        std::process::exit(2);
    }
    let rate: u32 = args[2].parse().expect("rate must be a whole number");
    let channels: u16 = args[3].parse().expect("channels must be a whole number");
    let samples = tone(rate, channels, SHAPE);
    write_wav_i16(Path::new(&args[1]), rate, channels, &samples).expect("writing the WAV failed");
}
