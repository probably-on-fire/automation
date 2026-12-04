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
        self.0.add_frames_f32(stereo).map_err(|e| MediaError::Rejected(format!("loudness meter: {e}")))
    }

    /// Integrated loudness in LUFS; `None` when it is not a finite number, as when no 400 ms
    /// block passes the -70 LUFS gate (for example under 400 ms of sound).
    pub fn integrated(&self) -> Option<f64> {
        self.0.loudness_global().ok().filter(|l| l.is_finite())
    }
}

/// The linear gain that brings a file measured at `loudness_lufs` to `target_lufs`, lowered
/// as far as needed so `peak × gain ≤ 1.0`: it never clips and never compresses.
///
/// Defined for every input. A peak that is not a positive normal number gives 1.0. A loudness
/// or target that is not finite, or a wanted gain that overflows, gives 1.0, lowered to
/// `1/peak` if that is less.
pub fn play_gain(loudness_lufs: f64, peak: f32, target_lufs: f64) -> f32 {
    if !(peak.is_normal() && peak > 0.0) {
        return 1.0;
    }
    let wanted = 10f64.powf((target_lufs - loudness_lufs) / 20.0);
    let wanted = if loudness_lufs.is_finite() && target_lufs.is_finite() && wanted.is_finite() { wanted } else { 1.0 };
    // f32::MAX keeps a tiny normal peak's 1/peak finite.
    let mut gain = wanted.min(1.0 / f64::from(peak)).min(f64::from(f32::MAX)) as f32;
    // Rounding to f32 can leave peak × gain a hair over 1.0; step down until it is not.
    while peak * gain > 1.0 {
        gain = gain.next_down();
    }
    gain
}
