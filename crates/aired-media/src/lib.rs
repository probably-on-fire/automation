//! Audio file handling for Aired: a deterministic test-content generator (WAV writer and tone
//! generator). Decoding, cue-point detection and loudness arrive in later tasks.

mod synth;
mod wav_write;

pub use synth::{Shape, tone};
pub use wav_write::{write_wav_i16, write_wav_with_cart};
