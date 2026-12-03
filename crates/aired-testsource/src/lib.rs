//! Stand-in engine: deterministic test tones for the output process and fault tests.

use aired_ring::Geometry;
use std::str::FromStr;

/// What a stand-in engine renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Program,
    Fallback,
    LiveTone,
    Silence,
}

impl FromStr for Signal {
    type Err = String;

    fn from_str(s: &str) -> Result<Signal, String> {
        match s {
            "program" => Ok(Signal::Program),
            "fallback" => Ok(Signal::Fallback),
            "live-tone" => Ok(Signal::LiveTone),
            "silence" => Ok(Signal::Silence),
            other => Err(format!(
                "unknown signal {other:?} (expected program, fallback, live-tone or silence)"
            )),
        }
    }
}

/// Frequency per channel (left, right) and amplitude; None for silence.
fn tone(signal: Signal) -> Option<([u64; 2], f64)> {
    match signal {
        Signal::Program => Some(([440, 660], 0.25)),
        Signal::Fallback => Some(([330, 330], 0.25)),
        Signal::LiveTone => Some(([1000, 1000], 0.05)),
        Signal::Silence => None,
    }
}

/// One sample of a tone at absolute sample number `n`. The phase uses an exact integer
/// remainder, so it never drifts and every process produces the same bits.
fn sample(n: u64, hz: u64, amplitude: f64, sample_rate: u32) -> f32 {
    let rate = u128::from(sample_rate);
    let rem = (u128::from(n) * u128::from(hz)) % rate;
    let phase = 2.0 * std::f64::consts::PI * (rem as f64) / f64::from(sample_rate);
    (phase.sin() * amplitude) as f32
}

/// Renders block `index` (interleaved) into `out`.
///
/// Panics if `out.len() != g.block_samples()` or the geometry has no channels.
pub fn render_block(signal: Signal, index: u64, g: Geometry, out: &mut [f32]) {
    assert_eq!(out.len(), g.block_samples(), "render_block: wrong buffer length");
    let Some((hz, amplitude)) = tone(signal) else {
        out.fill(0.0);
        return;
    };
    let channels = g.channels as usize;
    let first = index * u64::from(g.block_frames);
    for (i, frame) in out.chunks_exact_mut(channels).enumerate() {
        let n = first + i as u64;
        for (c, s) in frame.iter_mut().enumerate() {
            *s = sample(n, hz[c.min(1)], amplitude, g.sample_rate);
        }
    }
}

/// The blocks to render now: from `max(playhead, next_unrendered)` up to
/// `playhead + lookahead` (exclusive).
pub fn blocks_to_render(playhead: u64, next_unrendered: u64, lookahead: u64) -> std::ops::Range<u64> {
    playhead.max(next_unrendered)..playhead.saturating_add(lookahead)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g() -> Geometry {
        Geometry::program(48_000)
    }

    fn render(signal: Signal, index: u64) -> Vec<f32> {
        let mut v = vec![0.0; g().block_samples()];
        render_block(signal, index, g(), &mut v);
        v
    }

    #[test]
    fn same_block_same_bits() {
        let a = render(Signal::Program, 1_234_567);
        let b = render(Signal::Program, 1_234_567);
        assert!(a.iter().zip(&b).all(|(x, y)| x.to_bits() == y.to_bits()));
    }

    /// Independent reference: integer phase in u128, then f64, written out here on purpose.
    fn reference(n: u64, hz: u128, amplitude: f64) -> f32 {
        let rem = (u128::from(n) * hz) % 48_000;
        let phase = 2.0 * std::f64::consts::PI * rem as f64 / 48_000.0;
        (phase.sin() * amplitude) as f32
    }

    #[test]
    fn blocks_are_phase_continuous() {
        let k = 41u64;
        let a = render(Signal::Program, k);
        let b = render(Signal::Program, k + 1);
        let n = (k + 1) * 480;
        let last = a.len() - 2;
        for (c, hz) in [440u128, 660].into_iter().enumerate() {
            let want_last = reference(n - 1, hz, 0.25);
            let want_first = reference(n, hz, 0.25);
            assert!((a[last + c] - want_last).abs() < 1e-6);
            assert!((b[c] - want_first).abs() < 1e-6);
            assert_eq!(a[last + c].to_bits(), want_last.to_bits());
            assert_eq!(b[c].to_bits(), want_first.to_bits());
        }
    }

    #[test]
    fn fallback_and_live_tone_render_expected_tones() {
        for (signal, hz, amp) in [(Signal::Fallback, 330u128, 0.25), (Signal::LiveTone, 1000, 0.05)] {
            let v = render(signal, 3_000);
            for i in [0u64, 1, 100, 479] {
                let want = reference(3_000 * 480 + i, hz, amp);
                for c in 0..2 {
                    assert_eq!(v[i as usize * 2 + c].to_bits(), want.to_bits(), "{signal:?} i={i} c={c}");
                }
            }
        }
    }

    #[test]
    fn left_and_right_differ() {
        let v = render(Signal::Program, 7);
        assert!(v.chunks_exact(2).any(|f| f[0] != f[1]));
    }

    #[test]
    fn silence_is_zero() {
        assert!(render(Signal::Silence, 5).iter().all(|s| *s == 0.0));
    }

    #[test]
    fn huge_index_still_exact() {
        // 179e9 is about now / 10 ms; 1e14 makes n * hz exceed u64::MAX, so u64 arithmetic would wrap.
        for index in [179_000_000_000u64, 100_000_000_000_000] {
            let v = render(Signal::Program, index);
            for i in [0u64, 1, 239, 479] {
                let n = u128::from(index) * 480 + u128::from(i);
                for (c, hz) in [440u128, 660].into_iter().enumerate() {
                    let rem = (n * hz) % 48_000;
                    let phase = 2.0 * std::f64::consts::PI * rem as f64 / 48_000.0;
                    let want = (phase.sin() * 0.25) as f32;
                    assert_eq!(v[i as usize * 2 + c].to_bits(), want.to_bits(), "index={index} i={i} c={c}");
                }
            }
        }
    }

    #[test]
    fn signal_parses() {
        assert_eq!("live-tone".parse::<Signal>(), Ok(Signal::LiveTone));
        assert!("nope".parse::<Signal>().is_err());
    }

    #[test]
    fn render_window() {
        assert_eq!(blocks_to_render(100, 0, 10), 100..110);
        assert_eq!(blocks_to_render(100, 105, 10), 105..110);
        assert_eq!(blocks_to_render(100, 120, 10), 120..110);
    }
}
