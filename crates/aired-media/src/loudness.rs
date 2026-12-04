//! Integrated loudness (ITU-R BS.1770 / EBU R128) and the play-time gain that evens it out.

use ebur128::{EbuR128, Mode};

use crate::decode::{MediaError, PROGRAM_RATE};

/// Measures the integrated loudness of 48 kHz stereo frames fed in order.
pub(crate) struct LoudnessMeter(EbuR128);

impl LoudnessMeter {
    pub fn new() -> Result<LoudnessMeter, MediaError> {
        EbuR128::new(2, PROGRAM_RATE, Mode::I)
            .map(LoudnessMeter)
            .map_err(|e| MediaError::Unsupported(format!("loudness meter: {e}")))
    }

    /// Takes interleaved stereo frames.
    pub fn push(&mut self, stereo: &[f32]) -> Result<(), MediaError> {
        self.0.add_frames_f32(stereo).map_err(|e| MediaError::Decode(format!("loudness meter: {e}")))
    }

    /// Integrated loudness in LUFS; `-inf` when no 400 ms block passes the -70 LUFS gate
    /// (for example under 400 ms of sound).
    pub fn integrated(&self) -> f64 {
        self.0.loudness_global().unwrap_or(f64::NEG_INFINITY)
    }
}

/// The linear gain that brings a file measured at `loudness_lufs` to `target_lufs`, lowered
/// as far as needed so `peak × gain ≤ 1.0`: it never clips and never compresses. A file whose
/// loudness is undefined (`-inf`) gets the largest gain that does not clip.
pub fn play_gain(loudness_lufs: f64, peak: f32, target_lufs: f64) -> f32 {
    let wanted = 10f64.powf((target_lufs - loudness_lufs) / 20.0);
    if !(peak > 0.0 && peak.is_finite()) {
        return if wanted.is_finite() { wanted as f32 } else { 1.0 };
    }
    let mut gain = wanted.min(1.0 / f64::from(peak)) as f32;
    // Rounding to f32 can leave peak × gain a hair over 1.0; step down until it is not.
    while peak * gain > 1.0 {
        gain = gain.next_down();
    }
    gain
}
