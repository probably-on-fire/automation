//! Audio file handling for Aired: deterministic decoding of every supported format to the
//! program format (48 kHz stereo `f32`), and a deterministic test-content generator (WAV writer
//! and tone generator), and the one-pass analysis of a file: cue points (from its cart chunk
//! or detected), integrated loudness and peak.

mod aiff;
mod analyze;
mod caf;
mod cart;
mod cue;
mod decode;
mod loudness;
mod mp4_edit;
mod opus;
mod preflight;
mod resample;
mod store;
mod synth;
mod wav_mpeg;
mod wav_write;

pub use analyze::{Analysis, CueSource, analyze};
pub use cue::{SEGUE_BELOW_LOUDNESS_DB, SEGUE_MAX_BEFORE_END_MS, SILENCE_DBFS};
pub use decode::{Decoder, MediaError, PROGRAM_RATE, Tags, decode_all, read_tags};
pub use loudness::play_gain;
pub use store::{STORE_RATE, StoreCues, StoreReader, StoreTags, StoreWritten, write_store_file, write_store_file_with};
pub use synth::{Shape, tone};
pub use wav_write::{CART_TITLE_BYTES, write_wav_i16, write_wav_with_cart, write_wav_with_cart_title};
