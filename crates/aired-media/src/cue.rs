//! Detecting where a file's sound starts and ends, and where the next item may start under
//! its tail, from one streaming pass over the 48 kHz stereo frames.

use std::collections::VecDeque;

use crate::decode::PROGRAM_RATE;

/// A frame is sound when either channel's absolute sample reaches this level.
pub const SILENCE_DBFS: f32 = -60.0;
/// A segue window is quiet when its RMS is more than this far below the file's loudness.
pub const SEGUE_BELOW_LOUDNESS_DB: f32 = 15.0;
/// A detected segue is never further than this before the end of the sound.
pub const SEGUE_MAX_BEFORE_END_MS: u32 = 10_000;

/// Segue windows: 50 ms, non-overlapping, aligned so the last one ends at `cue_out`.
const SEGUE_WINDOW_FRAMES: usize = (PROGRAM_RATE / 20) as usize;
/// How far back from `cue_out` segue windows reach: exactly 200 windows.
const SEGUE_REACH_FRAMES: usize = (PROGRAM_RATE as usize / 1000) * SEGUE_MAX_BEFORE_END_MS as usize;

/// Where sound starts and ends: the first frame at or above [`SILENCE_DBFS`] and one past
/// the last such frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SoundSpan {
    pub cue_in: u64,
    pub cue_out: u64,
}

/// Fed every frame of a file in order; finds its sound span and its segue point.
pub(crate) struct CueDetector {
    /// Linear amplitude of [`SILENCE_DBFS`].
    threshold: f32,
    frames: u64,
    first_sound: Option<u64>,
    /// Sum of frame energies from the first sound frame on, and its value just after the
    /// last sound frame so far (so it covers the sound span).
    energy_from_first_sound: f64,
    span_energy: f64,
    tail: EnergyTail,
}

impl CueDetector {
    pub fn new() -> CueDetector {
        CueDetector {
            threshold: 10f32.powf(SILENCE_DBFS / 20.0),
            frames: 0,
            first_sound: None,
            energy_from_first_sound: 0.0,
            span_energy: 0.0,
            tail: EnergyTail::new(SEGUE_REACH_FRAMES),
        }
    }

    /// Takes interleaved stereo frames.
    pub fn push(&mut self, stereo: &[f32]) {
        for frame in stereo.chunks_exact(2) {
            let (l, r) = (frame[0], frame[1]);
            let sound = l.abs().max(r.abs()) >= self.threshold;
            if sound && self.first_sound.is_none() {
                self.first_sound = Some(self.frames);
            }
            let (l, r) = (f64::from(l), f64::from(r));
            let energy = l * l + r * r;
            if self.first_sound.is_some() {
                self.energy_from_first_sound += energy;
                if sound {
                    self.span_energy = self.energy_from_first_sound;
                }
            }
            self.tail.push(energy, sound);
            self.frames += 1;
        }
    }

    /// The sound span, or `None` when no frame reached [`SILENCE_DBFS`].
    pub fn span(&self) -> Option<SoundSpan> {
        self.first_sound.map(|cue_in| SoundSpan { cue_in, cue_out: self.tail.end })
    }

    /// The level of the sound span in dB: 10·log10 of the sum of the two channels' mean
    /// squares over `cue_in..cue_out` (the scale of the segue windows). `span` must come from
    /// [`span`](Self::span).
    pub fn span_level_db(&self, span: SoundSpan) -> f64 {
        10.0 * (self.span_energy / (span.cue_out - span.cue_in) as f64).log10()
    }

    /// The detected segue for `span` (from [`span`](Self::span)) given the file's integrated
    /// loudness: the start of the final run of quiet windows, or `cue_out` when the last
    /// window is not quiet. Always in `cue_in + 1 ..= cue_out`.
    pub fn segue_at(&self, span: SoundSpan, loudness_lufs: f64) -> u64 {
        // A window's level is the sum of the two channels' mean squares, in dB: the BS.1770
        // convention, so a 1 kHz sine on both channels reads the same as its LUFS value. Apart
        // from that, LUFS (K-weighted) and this unweighted level are treated as one scale: this
        // only has to find "clearly quieter than the body of the file".
        let quiet_below_db = loudness_lufs - f64::from(SEGUE_BELOW_LOUDNESS_DB);
        segue_in(&self.tail.region(), span, SEGUE_WINDOW_FRAMES, quiet_below_db)
    }
}

/// `region` holds the energies (L² + R²) of the frames that end at `span.cue_out`.
fn segue_in(region: &[f64], span: SoundSpan, window: usize, quiet_below_db: f64) -> u64 {
    let mut segue = span.cue_out;
    for w in region.rchunks_exact(window) {
        let start = segue - window as u64;
        // A window that would start at or before cue_in is never part of the segue run.
        if start <= span.cue_in {
            break;
        }
        // Summed front to back every time, so the result never varies.
        let energy: f64 = w.iter().sum();
        let level_db = 10.0 * (energy / window as f64).log10();
        if !(level_db < quiet_below_db) {
            break;
        }
        segue = start;
    }
    segue
}

/// Per-frame energies for the `reach` frames before the last sound frame, in bounded
/// memory however long the file or its trailing silence.
///
/// `ring` keeps the most recent `2 × reach` frames. When it is about to drop a frame the final
/// answer could still need (one of the `reach` frames before the last sound so far), those
/// frames are copied aside once into `frozen`; a later sound frame discards the copy. With
/// room for twice the reach, a copy is only made after `reach` frames of silence, so copies
/// are at least `reach` frames apart and cost O(1) per frame overall.
struct EnergyTail {
    reach: usize,
    ring: VecDeque<f64>,
    /// Frame number of `ring[0]`.
    ring_start: u64,
    /// One past the last sound frame so far; 0 before any.
    end: u64,
    /// The `reach` (or fewer) frames ending at `end`, once the ring has moved past them.
    frozen: Option<Vec<f64>>,
}

impl EnergyTail {
    fn new(reach: usize) -> EnergyTail {
        EnergyTail { reach, ring: VecDeque::with_capacity(2 * reach + 1), ring_start: 0, end: 0, frozen: None }
    }

    fn push(&mut self, energy: f64, sound: bool) {
        let frame = self.ring_start + self.ring.len() as u64;
        self.ring.push_back(energy);
        if sound {
            self.end = frame + 1;
            self.frozen = None;
        }
        if self.ring.len() > 2 * self.reach {
            let needed_from = self.end.saturating_sub(self.reach as u64);
            if self.frozen.is_none() && self.ring_start >= needed_from && self.ring_start < self.end {
                // ring_start == needed_from here: the ring holds all of needed_from..end.
                let to = (self.end - self.ring_start) as usize;
                self.frozen = Some(self.ring.range(..to).copied().collect());
            }
            self.ring.pop_front();
            self.ring_start += 1;
        }
    }

    /// The energies of the frames `end - min(reach, end) .. end`.
    fn region(&self) -> Vec<f64> {
        if let Some(f) = &self.frozen {
            return f.clone();
        }
        let from = self.end.saturating_sub(self.reach as u64).max(self.ring_start);
        let (a, b) = ((from - self.ring_start) as usize, (self.end.saturating_sub(self.ring_start)) as usize);
        self.ring.range(a..b.max(a)).copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pattern of sound and silence runs, some longer than the reach.
    fn pattern(seed: u32, len: usize) -> Vec<(f64, bool)> {
        let mut x = seed;
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let run = (x % 90) as usize + 1;
            let sound = x & 0x100 != 0;
            for i in 0..run {
                out.push((f64::from(x % 1000) + i as f64, sound));
            }
        }
        out.truncate(len);
        out
    }

    #[test]
    fn tail_region_matches_brute_force() {
        for seed in 1..200u32 {
            for reach in [1usize, 7, 40] {
                let frames = pattern(seed, 600);
                let mut tail = EnergyTail::new(reach);
                for (n, &(e, s)) in frames.iter().enumerate() {
                    tail.push(e, s);
                    let end = frames[..=n].iter().rposition(|f| f.1).map_or(0, |p| p + 1);
                    let want: Vec<f64> = frames[end.saturating_sub(reach)..end].iter().map(|f| f.0).collect();
                    assert_eq!(tail.region(), want, "seed {seed} reach {reach} after frame {n}");
                    assert!(tail.ring.len() <= 2 * reach);
                    assert!(tail.frozen.as_ref().is_none_or(|f| f.len() <= reach));
                }
            }
        }
    }

    #[test]
    fn music_with_zero_crossings_never_copies() {
        // A 1 kHz sine at 48 kHz hits an exact zero every 24 frames: short silences, over and
        // over. Copying the tail on each one made analysis quadratic.
        let reach = 1000;
        let mut tail = EnergyTail::new(reach);
        for n in 0..50 * reach {
            tail.push(1.0, n % 24 != 0);
            assert!(tail.frozen.is_none(), "copied at frame {n}");
        }
        assert_eq!(tail.region().len(), reach);
    }

    fn span(cue_in: u64, cue_out: u64) -> SoundSpan {
        SoundSpan { cue_in, cue_out }
    }

    #[test]
    fn segue_is_start_of_final_quiet_run() {
        // Window of 2 frames, energy per frame; quiet = under -9 dB (mean energy < 0.126).
        // Windows (back from the end): [0,0] quiet, [0.1,0.1] quiet, [4,4] loud.
        let region = [4.0, 4.0, 0.1, 0.1, 0.0, 0.0];
        assert_eq!(segue_in(&region, span(0, 100), 2, -9.0), 96);
        // The last window loud: no run, the segue is cue_out.
        assert_eq!(segue_in(&[0.0, 0.0, 4.0, 4.0], span(0, 100), 2, -9.0), 100);
        // A run reaching back to cue_in stops one window short of it.
        assert_eq!(segue_in(&[0.0; 6], span(94, 100), 2, -9.0), 96);
        // Fewer frames than a window: nothing to measure.
        assert_eq!(segue_in(&[0.0], span(0, 1), 2, -9.0), 1);
        // An undefined loudness (-inf) makes nothing quiet.
        assert_eq!(segue_in(&[0.0; 6], span(0, 100), 2, f64::NEG_INFINITY), 100);
    }

    #[test]
    fn detector_finds_span() {
        let mut d = CueDetector::new();
        assert_eq!(d.span(), None);
        d.push(&[0.0, 0.0, 0.0, 0.0005, 0.0, -0.001, 0.5, 0.0, 0.0, 0.0]);
        assert_eq!(d.span(), Some(span(2, 4)));
        // Mean over the span of L² + R²: (0.001² + 0.5²) / 2.
        let want = 10.0 * ((1e-6f64 + 0.25) / 2.0).log10();
        assert!((d.span_level_db(span(2, 4)) - want).abs() < 1e-6);
    }
}
