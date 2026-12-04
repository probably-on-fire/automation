//! Audio file handling for Aired: deterministic decoding of every supported format to the
//! program format (48 kHz stereo `f32`), and a deterministic test-content generator (WAV writer
//! and tone generator). Cue-point detection and loudness arrive in later tasks.

mod decode;
mod mp4_edit;
mod resample;
mod synth;
mod wav_write;

pub use decode::{Decoder, MediaError, PROGRAM_RATE, Tags, decode_all, read_tags};
pub use synth::{Shape, tone};
pub use wav_write::{write_wav_i16, write_wav_with_cart};
