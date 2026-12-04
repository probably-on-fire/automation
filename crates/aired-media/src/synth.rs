//! Deterministic test tones with a position marker.

use std::f64::consts::TAU;

/// Layout of a generated test file: silence, tone body, linear fade-out, silence.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub lead_silence_ms: u32,
    pub body_ms: u32,
    pub fade_out_ms: u32,
    pub tail_silence_ms: u32,
    pub freq_hz: f32,
    /// Peak level of the body, in dBFS.
    pub level_dbfs: f32,
}

fn frames(rate: u32, ms: u32) -> usize {
    (u64::from(rate) * u64::from(ms) / 1000) as usize
}

/// Interleaved f32 samples: `lead` zeros, then a sine at `freq_hz` for body + fade, then `tail`
/// zeros. The sine is multiplied by a 1 Hz downward sawtooth (1.0 falling to 0.9 each second,
/// counted from the start of the body) so any two positions differ and a misplaced block shows.
/// The last `fade_out_ms` of the tone is scaled linearly, reaching exactly zero on its final
/// frame. Every channel carries the same value. Total length = lead + body + fade + tail.
pub fn tone(rate: u32, channels: u16, shape: Shape) -> Vec<f32> {
    let ch = usize::from(channels);
    let lead = frames(rate, shape.lead_silence_ms);
    let body = frames(rate, shape.body_ms);
    let fade = frames(rate, shape.fade_out_ms);
    let tail = frames(rate, shape.tail_silence_ms);
    let amp = 10f64.powf(f64::from(shape.level_dbfs) / 20.0);
    let (rate_f, freq) = (f64::from(rate), f64::from(shape.freq_hz));

    let mut out = vec![0.0f32; (lead + body + fade + tail) * ch];
    for i in 0..body + fade {
        let saw = 1.0 - 0.1 * ((i as f64 / rate_f).fract());
        let mut v = amp * saw * (TAU * freq * i as f64 / rate_f).sin();
        if i >= body {
            v *= 1.0 - ((i - body + 1) as f64 / fade as f64);
        }
        let v = v as f32;
        let at = (lead + i) * ch;
        out[at..at + ch].fill(v);
    }
    out
}
