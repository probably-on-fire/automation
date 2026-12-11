//! Keeping the output's playhead on the computer's clock.
//!
//! A sound card's clock runs a little fast or slow against the computer's clock (tens of parts
//! per million is usual), so a playhead driven by the card alone drifts seconds per day from
//! wall time. The output measures that drift and resamples the programme by the few parts per
//! million that cancel it.
//!
//! - **Measurement.** At the entry of every audio callback the output reads the wall clock
//!   once ([`now_ns`]) and publishes it, through a [`ClockLink`], with the exact programme
//!   position (in frames since the Unix epoch, fraction included) of the first frame that
//!   callback produces. The callback's entry is not when that frame reaches the loudspeaker:
//!   the device's output latency is a constant the measurement cannot see, so "on the clock"
//!   means "the callback asks for programme time t at wall time t".
//! - **Estimation** ([`DriftEstimator`], main thread, once a second). The offset is programme
//!   time minus wall time. The card's rate error is fitted by least squares over up to two
//!   minutes of observations, with the corrections already applied added back in, so the fit
//!   sees the card alone. The smoothed offset is the fitted line's value now (with a slope
//!   that is not significant taken as 0, so on a card that keeps time it is the plain mean).
//!   A clock step (or a stall) must not be fitted as a rate: an observation further off the
//!   line than 4 times the fit's RMS residual (at least 1.5 ms) is held back; if the next one
//!   is off by about the same, the step is taken out of the fit and kept in the offset, and
//!   the rate estimate is untouched; a lone one (a late callback) is dropped. So a correction
//!   starts one observation (a second) after a step. While the smoothed offset stays inside
//!   [`DEADBAND_NS`] on a card that keeps time, the answer is [`Correction::None`] and the
//!   resampler is bit-exact. Otherwise the ratio cancels the card's rate error and removes
//!   the offset at a steady rate that would clear it in 60 s, never beyond [`MAX_PPM`]: a 1 s
//!   step is gone in 200 s. An offset over [`STEP_JUMP_NS`] is a [`Correction::Jump`].
//!
//!   Accepted deviation from "inside the deadband, ratio 1": once correcting, the estimator
//!   returns to ratio 1 only when the offset is under half the deadband **and** the card is
//!   estimated under 20 ppm. A card estimated at 20 ppm or more therefore stays corrected
//!   (resampled) even inside the 2 ms deadband, which is what keeps it on the clock; a card
//!   between about 1 and 20 ppm alternates slowly between bit-exact pass-through (drifting
//!   out to 2 ms, which takes 100 s or more) and a correction that brings it back.
//! - **Resampling** ([`Resampler`], audio callback). A 32-tap Kaiser-windowed sinc with 512
//!   phases and linear interpolation between them, on interleaved stereo programme frames,
//!   before they are routed to the device's channels. It reads [`RESAMPLER_LOOKAHEAD`]
//!   (16) programme frames ahead of the frame it outputs: blocks are fetched 16 frames
//!   (0.33 ms at 48 kHz) earlier than they were without it. That lead is constant, and at
//!   ratio 1 with a whole-frame phase the output is the input, bit for bit, with no delay in
//!   the stream: there is no mode switch, so starting or ending a correction cannot click.
//!   When a correction ends, the phase is steered (at 100 ppm) to the nearest whole frame
//!   and then held there exactly.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering, fence};

/// The largest correction: 0.5 %.
pub const MAX_PPM: f64 = 5_000.0;
/// An offset bigger than this (5 s) is not slewed: the output jumps to the clock.
pub const STEP_JUMP_NS: i64 = 5_000_000_000;
/// A smoothed offset under this (2 ms) on a card that keeps time needs no correction: ratio 1,
/// the resampler bit-exact.
pub const DEADBAND_NS: i64 = 2_000_000;
/// One block of programme (10 ms).
pub const BLOCK_NS: u64 = 10_000_000;
/// Taps of the resampler's windowed-sinc filter.
pub const RESAMPLER_TAPS: usize = 32;
/// Programme frames the resampler reads ahead of the frame it outputs (half its filter).
pub const RESAMPLER_LOOKAHEAD: usize = RESAMPLER_TAPS / 2;

/// Seconds over which an offset is removed (at a steady rate).
const SLEW_SECONDS: f64 = 60.0;
/// Observations in the rate fit (one a second: two minutes).
const FIT_WINDOW: usize = 120;
/// Observations before the fit's slope is trusted; until then the last estimate (or 0) holds.
const MIN_FIT: usize = 10;
/// An observation further off the fitted line than this many times the fit's RMS residual
/// (and at least `STEP_FLOOR_S`) may be a step of the clock...
const STEP_RMS_FACTOR: f64 = 4.0;
/// ...and never under 1.5 ms.
const STEP_FLOOR_S: f64 = 0.0015;
/// A slope is used for the smoothed offset only when it is this many standard errors from 0.
const SLOPE_SIGNIFICANT: f64 = 3.0;
/// A card whose rate error is under this (20 ppm) may go back to ratio 1 once the offset is
/// under half the deadband; a faster or slower one stays corrected all the time.
const CARD_BYPASS: f64 = 20e-6;

// --- the wall clock ----------------------------------------------------------------------

static TEST_CLOCK_OFFSET_NS: AtomicI64 = AtomicI64::new(0);

/// The wall clock the output reads everywhere: Unix time in nanoseconds, plus the test offset
/// (`--test-clock-file`, 0 in production). Wait-free; safe in the audio callback.
pub fn now_ns() -> u64 {
    let w = i128::from(aired_ring::wall_ns()) + i128::from(TEST_CLOCK_OFFSET_NS.load(Ordering::Relaxed));
    u64::try_from(w.max(0)).unwrap_or(u64::MAX)
}

/// Main thread: sets the test offset added by [`now_ns`].
pub fn set_test_clock_offset_ns(ns: i64) {
    TEST_CLOCK_OFFSET_NS.store(ns, Ordering::Relaxed);
}

/// The text of a test clock file: a signed number of nanoseconds; anything else means 0.
pub fn parse_test_clock_offset(text: &str) -> i64 {
    text.trim().parse().unwrap_or(0)
}

// --- the estimator -----------------------------------------------------------------------

/// What the main thread does with the output's speed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Correction {
    /// Ratio exactly 1: the resampler copies the programme through.
    None,
    /// Card frames consumed per programme frame wanted, within 1 ± `MAX_PPM`. Above 1 the
    /// programme is slowed (it was ahead of the clock, or the card is fast).
    Ratio(f64),
    /// The offset is over `STEP_JUMP_NS`: restart on the clock (the wall clock's block is
    /// `to_block`). The estimator has started afresh.
    Jump { to_block: u64 },
}

/// A least-squares line: mean t and y, and from `MIN_FIT` points the slope, the RMS residual
/// and the slope's standard error.
struct Fit {
    mt: f64,
    my: f64,
    slope: Option<f64>,
    rms: Option<f64>,
    slope_se: f64,
}

/// Turns (programme position, wall time) observations into a [`Correction`]. A pure struct:
/// no clock, no I/O.
pub struct DriftEstimator {
    sample_rate: u32,
    /// Wall time of the fit's t = 0.
    origin_wall: u64,
    last_wall: Option<u64>,
    /// The ratio in force since the last observation.
    last_ratio: f64,
    /// Offset the corrections removed since `origin_wall` (seconds): added back, the fit sees
    /// the card alone.
    removed: f64,
    fit_t: [f64; FIT_WINDOW],
    fit_y: [f64; FIT_WINDOW],
    fit_n: usize,
    fit_next: usize,
    /// The card's rate error (0.0005 = 500 ppm fast).
    card: f64,
    /// Smoothed offset (seconds), programme ahead positive.
    offset: f64,
    correcting: bool,
    /// Steps of the clock seen (tests read it).
    steps: u64,
    /// The clock steps seen since `origin_wall` (seconds, summed): taken out of the fit, so a
    /// step never looks like a rate, and put back into the offset.
    stepped: f64,
    /// An observation off the line, held back until the next one says whether it was a step
    /// (both off by about the same) or a lone late callback (dropped): (t, y, deviation).
    candidate: Option<(f64, f64, f64)>,
    /// The planned removal rate (seconds of offset per second).
    slew: f64,
}

impl Default for DriftEstimator {
    fn default() -> Self {
        Self::new()
    }
}

impl DriftEstimator {
    /// An estimator for 48 kHz programme.
    pub fn new() -> DriftEstimator {
        DriftEstimator::for_rate(48_000)
    }

    /// An estimator for programme at `sample_rate` (0 counts as 48 kHz).
    pub fn for_rate(sample_rate: u32) -> DriftEstimator {
        DriftEstimator {
            sample_rate: if sample_rate == 0 { 48_000 } else { sample_rate },
            origin_wall: 0,
            last_wall: None,
            last_ratio: 1.0,
            removed: 0.0,
            fit_t: [0.0; FIT_WINDOW],
            fit_y: [0.0; FIT_WINDOW],
            fit_n: 0,
            fit_next: 0,
            card: 0.0,
            offset: 0.0,
            correcting: false,
            steps: 0,
            stepped: 0.0,
            candidate: None,
            slew: 0.0,
        }
    }

    /// The smoothed offset in milliseconds (programme ahead of the clock positive).
    pub fn offset_ms(&self) -> f64 {
        self.offset * 1e3
    }

    /// The correction in force, in ppm (0 exactly when bypassed).
    pub fn ppm(&self) -> f64 {
        (self.last_ratio - 1.0) * 1e6
    }

    /// The card's estimated rate error in ppm (fast positive).
    pub fn card_ppm(&self) -> f64 {
        self.card * 1e6
    }

    /// Programme time minus wall time, in seconds, computed without losing the nanoseconds a
    /// plain f64 of Unix time would. None for a position that is not a finite, non-negative
    /// number.
    fn offset_of(&self, frame: f64, wall_ns: u64) -> Option<f64> {
        if !frame.is_finite() || frame < 0.0 {
            return None;
        }
        let whole = frame.floor();
        let frac = frame - whole;
        let whole = whole as u64; // saturates
        let rate = u64::from(self.sample_rate);
        let secs = i128::from(whole / rate);
        let rem = (whole % rate) as f64 + frac;
        let ns_in_sec = (rem * 1e9 / rate as f64) as i128;
        let prog_ns = secs * 1_000_000_000 + ns_in_sec;
        Some((prog_ns - i128::from(wall_ns)) as f64 * 1e-9)
    }

    fn restart_fit(&mut self, wall_ns: u64) {
        self.origin_wall = wall_ns;
        self.removed = 0.0;
        self.stepped = 0.0;
        self.candidate = None;
        self.fit_n = 0;
        self.fit_next = 0;
    }

    /// The least-squares line through the fit's points, None while it is empty.
    fn fit(&self) -> Option<Fit> {
        let n = self.fit_n.min(FIT_WINDOW);
        if n == 0 {
            return None;
        }
        let ts = self.fit_t.get(..n)?;
        let ys = self.fit_y.get(..n)?;
        let mt = ts.iter().sum::<f64>() / n as f64;
        let my = ys.iter().sum::<f64>() / n as f64;
        let mut fit = Fit { mt, my, slope: None, rms: None, slope_se: f64::INFINITY };
        if n < MIN_FIT {
            return Some(fit);
        }
        let (mut sxy, mut sxx) = (0.0, 0.0);
        for (t, y) in ts.iter().zip(ys) {
            sxy += (t - mt) * (y - my);
            sxx += (t - mt) * (t - mt);
        }
        if !(sxx > 0.0) {
            return Some(fit);
        }
        let slope = sxy / sxx;
        let sse: f64 = ts.iter().zip(ys).map(|(t, y)| (y - my - slope * (t - mt)).powi(2)).sum();
        let rms = (sse / (n - 2) as f64).sqrt();
        fit.slope = Some(slope);
        fit.rms = Some(rms);
        fit.slope_se = rms / sxx.sqrt();
        Some(fit)
    }

    /// The fitted line at `t`, with the fitted slope or else the card estimate.
    fn line_at(&self, t: f64) -> Option<f64> {
        let f = self.fit()?;
        Some(f.my + f.slope.unwrap_or(self.card) * (t - f.mt))
    }

    /// The smoothed offset's line at `t`: as `line_at`, but a fitted slope that is not
    /// significant (within `SLOPE_SIGNIFICANT` standard errors of 0) counts as 0, so on a card
    /// that keeps time the smoothed offset is the plain mean, four times steadier than the
    /// line's end.
    fn smoothed_at(&self, t: f64) -> Option<f64> {
        let f = self.fit()?;
        let slope = match f.slope {
            Some(s) if s.abs() > SLOPE_SIGNIFICANT * f.slope_se => s,
            Some(_) => 0.0,
            None => self.card,
        };
        Some(f.my + slope * (t - f.mt))
    }

    fn push(&mut self, t: f64, y: f64) {
        if let (Some(ft), Some(fy)) = (self.fit_t.get_mut(self.fit_next), self.fit_y.get_mut(self.fit_next)) {
            *ft = t;
            *fy = y;
        }
        self.fit_next = (self.fit_next + 1) % FIT_WINDOW;
        self.fit_n = self.fit_n.saturating_add(1);
    }

    fn current(&self) -> Correction {
        if self.correcting { Correction::Ratio(self.last_ratio) } else { Correction::None }
    }

    /// One observation, about once a second: `programme_frame` is the programme position
    /// (frames since the Unix epoch at the programme's rate, fraction included) the output
    /// produced at wall time `wall_ns`. An observation that is not a finite, non-negative
    /// position changes nothing.
    pub fn observe(&mut self, programme_frame: f64, wall_ns: u64) -> Correction {
        let Some(raw) = self.offset_of(programme_frame, wall_ns) else { return self.current() };
        if raw.abs() > STEP_JUMP_NS as f64 * 1e-9 {
            *self = DriftEstimator::for_rate(self.sample_rate);
            return Correction::Jump { to_block: wall_ns / BLOCK_NS };
        }
        match self.last_wall {
            Some(lw) => {
                let dt = (i128::from(wall_ns) - i128::from(lw)) as f64 * 1e-9;
                // d(offset)/dt = (1 + card) / ratio - 1: the ratio removed (1 - 1/ratio) per second.
                self.removed += (1.0 - 1.0 / self.last_ratio) * dt;
            }
            None => self.restart_fit(wall_ns),
        }
        self.last_wall = Some(wall_ns);
        let t = (i128::from(wall_ns) - i128::from(self.origin_wall)) as f64 * 1e-9;
        let y = raw + self.removed - self.stepped;
        // Step detection, once the fit has a slope and a residual spread: an observation off
        // the line by more than the jitter explains is held back; if the next one is off by
        // about the same, the clock stepped, and the step is taken out of the fit (both points
        // go in less the step; the rate estimate is untouched); otherwise it was a lone late
        // callback and is dropped.
        let spread = self.fit().and_then(|f| f.rms).map(|rms| (STEP_RMS_FACTOR * rms).max(STEP_FLOOR_S));
        match (spread, self.line_at(t)) {
            (Some(thr), Some(pred)) if (y - pred).abs() > thr => {
                let d = y - pred;
                match self.candidate.take() {
                    Some((ct, cy, cd)) if cd.signum() == d.signum() && (d - cd).abs() < thr => {
                        let step = (d + cd) / 2.0;
                        self.stepped += step;
                        self.steps += 1;
                        self.push(ct, cy - step);
                        self.push(t, y - step);
                    }
                    _ => {
                        self.candidate = Some((t, y, d));
                        return self.current();
                    }
                }
            }
            _ => {
                self.candidate = None;
                self.push(t, y);
            }
        }
        let max = MAX_PPM * 1e-6;
        if let Some(slope) = self.fit().and_then(|f| f.slope) {
            if slope.is_finite() {
                self.card = slope.clamp(-max, max);
            }
        }
        self.offset = self.smoothed_at(t).unwrap_or(y) + self.stepped - self.removed;
        self.decide()
    }

    fn decide(&mut self) -> Correction {
        let off = self.offset;
        let deadband = DEADBAND_NS as f64 * 1e-9;
        if !self.correcting {
            if off.abs() < deadband {
                self.last_ratio = 1.0;
                return Correction::None;
            }
            self.correcting = true;
            self.slew = 0.0;
        } else if off.abs() < deadband / 2.0 && self.card.abs() < CARD_BYPASS {
            self.correcting = false;
            self.slew = 0.0;
            self.last_ratio = 1.0;
            return Correction::None;
        }
        let max = MAX_PPM * 1e-6;
        // Remove the offset at a steady rate that would clear it in 60 s: keep the planned
        // rate while it is enough, so the removal is linear (not an exponential tail).
        let want = off / SLEW_SECONDS;
        if self.slew == 0.0
            || want.signum() != self.slew.signum()
            || want.abs() > self.slew.abs()
            || off.abs() < deadband / 2.0
        {
            self.slew = want;
        }
        // Bounded only to keep the division sane: the ratio's clamp is what limits it.
        self.slew = self.slew.clamp(-0.1, 0.1);
        // Programme speed (1 + card) / ratio = 1 - slew.
        let r = ((1.0 + self.card) / (1.0 - self.slew)).clamp(1.0 - max, 1.0 + max);
        self.last_ratio = if r.is_finite() { r } else { 1.0 };
        Correction::Ratio(self.last_ratio)
    }
}

// --- the resampler -----------------------------------------------------------------------

/// Phases in the filter table (plus one: the row for a whole frame later).
const PHASES: usize = 512;
/// Kaiser window shape.
const KAISER_BETA: f64 = 9.0;
/// Frames before the output frame that the filter reads.
const HISTORY: usize = RESAMPLER_TAPS / 2 - 1;
/// Programme frames the resampler can hold.
const CAPACITY: usize = 1024;
/// Rate at which the phase is steered back to a whole frame once the ratio is 1 again.
const STEER: f64 = 1e-4;

/// Changes programme speed by up to ±`MAX_PPM`, on interleaved stereo frames. Everything it
/// needs is allocated by `new`; `process` allocates nothing, takes no lock, makes no system
/// call and cannot panic.
pub struct Resampler {
    /// `PHASES + 1` rows of `RESAMPLER_TAPS` taps; row 0 and row `PHASES` are exact unit
    /// impulses.
    table: Box<[[f32; RESAMPLER_TAPS]]>,
    /// Programme frames, interleaved stereo, `CAPACITY` frames.
    buf: Box<[f32]>,
    /// Input index of `buf`'s first frame, and how many frames it holds.
    start: u64,
    len: usize,
    /// Input index of the next output frame, and its fraction in [0, 1).
    pos: u64,
    frac: f64,
}

impl Default for Resampler {
    fn default() -> Self {
        Self::new()
    }
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..200 {
        let q = x / (2.0 * f64::from(k));
        term *= q * q;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

impl Resampler {
    pub fn new() -> Resampler {
        let half = (RESAMPLER_TAPS / 2) as f64;
        let i0_beta = bessel_i0(KAISER_BETA);
        let mut table = vec![[0.0f32; RESAMPLER_TAPS]; PHASES + 1].into_boxed_slice();
        for (r, row) in table.iter_mut().enumerate() {
            if r == 0 || r == PHASES {
                row[HISTORY + r / PHASES] = 1.0;
                continue;
            }
            let frac = r as f64 / PHASES as f64;
            let mut h = [0.0f64; RESAMPLER_TAPS];
            for (j, v) in h.iter_mut().enumerate() {
                let x = j as f64 - HISTORY as f64 - frac;
                let sinc = if x == 0.0 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
                let w = (1.0 - (x / half) * (x / half)).max(0.0);
                *v = sinc * bessel_i0(KAISER_BETA * w.sqrt()) / i0_beta;
            }
            let sum: f64 = h.iter().sum();
            for (o, v) in row.iter_mut().zip(h) {
                *o = (v / sum) as f32;
            }
        }
        let mut r = Resampler { table, buf: vec![0.0; CAPACITY * 2].into_boxed_slice(), start: 0, len: 0, pos: 0, frac: 0.0 };
        r.reset();
        r
    }

    /// Forgets the programme: the next frame pulled is the next frame output (a restart).
    pub fn reset(&mut self) {
        if let Some(h) = self.buf.get_mut(..HISTORY * 2) {
            h.fill(0.0);
        }
        self.start = 0;
        self.len = HISTORY;
        self.pos = HISTORY as u64;
        self.frac = 0.0;
    }

    /// Programme frames since the last reset up to the next output frame: whole frames and
    /// the fraction.
    pub fn position(&self) -> (u64, f64) {
        (self.pos.saturating_sub(HISTORY as u64), self.frac)
    }

    /// The interpolated filter for fractional position `frac` in [0, 1).
    fn kernel(&self, frac: f64, k: &mut [f32; RESAMPLER_TAPS]) {
        let x = (frac * PHASES as f64).clamp(0.0, PHASES as f64);
        let i = (x.floor() as usize).min(PHASES - 1);
        let t = (x - i as f64) as f32;
        let (Some(a), Some(b)) = (self.table.get(i), self.table.get(i + 1)) else {
            k.fill(0.0);
            return;
        };
        for ((o, a), b) in k.iter_mut().zip(a).zip(b) {
            *o = a + t * (b - a);
        }
    }

    /// Makes sure `buf` holds input up to `need_end` (exclusive), pulling up to `hint_end`
    /// in one go if there is room. Moves the kept history to the front when full.
    fn fill(&mut self, need_end: u64, hint_end: u64, pull: &mut dyn FnMut(&mut [f32])) {
        if need_end.saturating_sub(self.start) > CAPACITY as u64 {
            let keep_from = self.pos.saturating_sub(HISTORY as u64).max(self.start);
            let drop = usize::try_from(keep_from - self.start).unwrap_or(usize::MAX).min(self.len);
            self.buf.copy_within(drop * 2..self.len * 2, 0);
            self.start += drop as u64;
            self.len -= drop;
        }
        let end = self.start + self.len as u64;
        let target = hint_end.max(need_end).min(self.start + CAPACITY as u64);
        let want = usize::try_from(target.saturating_sub(end)).unwrap_or(0);
        if let Some(dst) = self.buf.get_mut(self.len * 2..(self.len + want) * 2) {
            pull(dst);
            self.len += want;
        }
    }

    /// Fills `out` (interleaved stereo; a trailing odd sample is left alone) with the
    /// programme played at `ratio` card frames per programme frame, pulling programme frames
    /// from `pull` as needed. A ratio that is not finite counts as 1; it is clamped to
    /// 1 ± `MAX_PPM`. At ratio 1 with a whole-frame phase, output frames are the input
    /// frames, bit for bit.
    pub fn process(&mut self, ratio: f64, out: &mut [f32], pull: &mut dyn FnMut(&mut [f32])) {
        let max = MAX_PPM * 1e-6;
        let ratio = if ratio.is_finite() { ratio.clamp(1.0 - max, 1.0 + max) } else { 1.0 };
        let step = 1.0 / ratio;
        let frames = out.len() / 2;
        let mut k = [0.0f32; RESAMPLER_TAPS];
        for (n, frame) in out.chunks_exact_mut(2).enumerate() {
            let need_end = self.pos.saturating_add(RESAMPLER_LOOKAHEAD as u64 + 1);
            if need_end > self.start + self.len as u64 {
                let left = (frames - n) as f64 * step;
                let hint_end = need_end.saturating_add(left.ceil() as u64);
                self.fill(need_end, hint_end, pull);
            }
            let base = usize::try_from(self.pos.saturating_sub(HISTORY as u64).saturating_sub(self.start)).unwrap_or(usize::MAX);
            let Some(taps) = self.buf.get(base.saturating_mul(2)..base.saturating_add(RESAMPLER_TAPS).saturating_mul(2)) else {
                frame.fill(0.0);
                continue;
            };
            if self.frac == 0.0 {
                if let (Some(l), Some(r)) = (taps.get(HISTORY * 2), taps.get(HISTORY * 2 + 1)) {
                    frame[0] = *l;
                    frame[1] = *r;
                }
            } else {
                self.kernel(self.frac, &mut k);
                let (mut l, mut r) = (0.0f32, 0.0f32);
                for (h, x) in k.iter().zip(taps.chunks_exact(2)) {
                    l += h * x[0];
                    r += h * x[1];
                }
                frame[0] = if l.is_finite() { l.clamp(-1.0, 1.0) } else { 0.0 };
                frame[1] = if r.is_finite() { r.clamp(-1.0, 1.0) } else { 0.0 };
            }
            self.advance(ratio, step);
        }
    }

    fn advance(&mut self, ratio: f64, step: f64) {
        if ratio == 1.0 && self.frac != 0.0 {
            // Back to a whole frame, the nearer one, then exactly there.
            if self.frac >= 0.5 {
                let f = self.frac + STEER;
                if f >= 1.0 {
                    self.frac = 0.0;
                    self.pos = self.pos.saturating_add(2);
                } else {
                    self.frac = f;
                    self.pos = self.pos.saturating_add(1);
                }
            } else {
                let f = self.frac - STEER;
                self.frac = if f <= 0.0 { 0.0 } else { f };
                self.pos = self.pos.saturating_add(1);
            }
            return;
        }
        let f = self.frac + step;
        let whole = f.floor();
        self.pos = self.pos.saturating_add(whole as u64);
        self.frac = f - whole;
    }
}

// --- callback <-> main thread --------------------------------------------------------------

/// What the audio callback and the main thread share about the clock, one per stream: the
/// callback publishes its position (a seqlock: single writer), the main thread sets the ratio
/// and asks for a jump. All wait-free.
pub struct ClockLink {
    seq: AtomicU64,
    wall_ns: AtomicU64,
    frame_bits: AtomicU64,
    ratio_bits: AtomicU64,
    jump: AtomicBool,
}

impl Default for ClockLink {
    fn default() -> Self {
        Self::new()
    }
}

/// How many times `position` retries while a publish is in progress.
const POSITION_TRIES: u32 = 64;

impl ClockLink {
    pub fn new() -> ClockLink {
        ClockLink {
            seq: AtomicU64::new(0),
            wall_ns: AtomicU64::new(0),
            frame_bits: AtomicU64::new(0),
            ratio_bits: AtomicU64::new(1.0f64.to_bits()),
            jump: AtomicBool::new(false),
        }
    }

    /// Audio thread: the first frame of this callback is programme frame `frame`, at `wall_ns`.
    pub fn publish_position(&self, wall_ns: u64, frame: f64) {
        let odd = self.seq.load(Ordering::Relaxed) | 1;
        self.seq.store(odd, Ordering::Relaxed);
        fence(Ordering::Release);
        self.wall_ns.store(wall_ns, Ordering::Relaxed);
        self.frame_bits.store(frame.to_bits(), Ordering::Relaxed);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Main thread: (sequence, wall_ns, frame) of the last publish; None before the first or
    /// if every try met a publish in progress. A new sequence means a new observation.
    pub fn position(&self) -> Option<(u64, u64, f64)> {
        for _ in 0..POSITION_TRIES {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 == 0 {
                return None;
            }
            if s1 & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let wall = self.wall_ns.load(Ordering::Relaxed);
            let frame = f64::from_bits(self.frame_bits.load(Ordering::Relaxed));
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == s1 {
                return Some((s1, wall, frame));
            }
        }
        None
    }

    /// The ratio the callback plays at.
    pub fn ratio(&self) -> f64 {
        f64::from_bits(self.ratio_bits.load(Ordering::Relaxed))
    }

    /// Main thread.
    pub fn set_ratio(&self, r: f64) {
        self.ratio_bits.store(r.to_bits(), Ordering::Relaxed);
    }

    /// Main thread: restart on the clock at the next callback.
    pub fn request_jump(&self) {
        self.jump.store(true, Ordering::Release);
    }

    /// True from `request_jump` until the callback has restarted and published its new
    /// position.
    pub fn jump_requested(&self) -> bool {
        self.jump.load(Ordering::Acquire)
    }

    /// Audio thread: the jump is done and the new position published.
    pub fn jump_done(&self) {
        self.jump.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    /// Deterministic noise in [-1, 1).
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
        }
    }

    fn noise(frames: usize, seed: u64) -> Vec<f32> {
        let mut r = Lcg(seed);
        (0..frames * 2).map(|_| (r.next() * 0.9) as f32).collect()
    }

    /// Runs the resampler over `input` (stereo, zeros after its end), in callbacks of the
    /// cycled `chunks` sizes, with the ratio `ratio(output_frame)` per callback. Returns the
    /// output and how many input frames were pulled.
    fn run(
        res: &mut Resampler,
        input: &[f32],
        out_frames: usize,
        chunks: &[usize],
        ratio: impl Fn(usize) -> f64,
    ) -> (Vec<f32>, usize) {
        let mut out = vec![f32::NAN; out_frames * 2];
        let mut pulled = 0usize;
        let mut done = 0usize;
        let mut i = 0;
        while done < out_frames {
            let n = chunks[i % chunks.len()].min(out_frames - done);
            i += 1;
            let r = ratio(done);
            res.process(r, &mut out[done * 2..(done + n) * 2], &mut |buf: &mut [f32]| {
                for (j, frame) in buf.chunks_exact_mut(2).enumerate() {
                    let k = (pulled + j) * 2;
                    frame[0] = input.get(k).copied().unwrap_or(0.0);
                    frame[1] = input.get(k + 1).copied().unwrap_or(0.0);
                }
                pulled += buf.len() / 2;
            });
            done += n;
        }
        (out, pulled)
    }

    #[test]
    fn unity_is_bit_exact() {
        let frames = 10 * 48_000;
        let input = noise(frames, 1);
        let mut res = Resampler::new();
        let (out, _) = run(&mut res, &input, frames, &[1, 7, 256, 480, 1023, 2048, 33], |_| 1.0);
        let bad = out.iter().zip(&input).position(|(a, b)| a.to_bits() != b.to_bits());
        assert_eq!(bad, None, "output differs from input");
    }

    fn sine(frames: usize, freq: f64) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let v = (0.99 * (2.0 * std::f64::consts::PI * freq * i as f64 / RATE).sin()) as f32;
                [v, -v]
            })
            .collect()
    }

    /// Signal-to-error (dB) of the left channel from frame 64 on against the sine of `freq`
    /// at input positions n * step, and the level difference (dB).
    fn compare(out: &[f32], freq: f64, step: f64) -> (f64, f64) {
        let (mut sig, mut err, mut pow) = (0.0, 0.0, 0.0);
        for (n, frame) in out.chunks_exact(2).enumerate().skip(64) {
            let want = 0.99 * (2.0 * std::f64::consts::PI * freq * (n as f64 * step) / RATE).sin();
            let got = f64::from(frame[0]);
            sig += want * want;
            pow += got * got;
            err += (got - want) * (got - want);
            assert_eq!(frame[1], -frame[0], "right is the left inverted");
        }
        (10.0 * (sig / err.max(1e-300)).log10(), 10.0 * (pow / sig).log10())
    }

    #[test]
    fn sine_survives_resampling() {
        let ratio = 1.0005;
        for freq in [1_000.0, 15_000.0] {
            let input = sine(60_000, freq);
            let mut res = Resampler::new();
            let (out, pulled) = run(&mut res, &input, 48_000, &[256, 480, 1000], |_| ratio);
            assert!(out.iter().all(|x| x.abs() <= 1.0), "{freq} Hz: a sample over full scale");
            let (snr, level) = compare(&out, freq, 1.0 / ratio);
            eprintln!("{freq} Hz at ratio {ratio}: signal-to-error {snr:.1} dB, level {level:+.4} dB, pulled {pulled}");
            assert!(snr > 80.0, "{freq} Hz: signal-to-error {snr:.1} dB");
            assert!(level.abs() < 0.1, "{freq} Hz: level {level} dB");
            // The frequency really is scaled: against the unscaled sine the error is huge.
            let (unscaled, _) = compare(&out, freq, 1.0);
            assert!(unscaled < 20.0, "{freq} Hz: matches the unscaled sine ({unscaled:.1} dB)");
        }
    }

    #[test]
    fn passband_is_flat_to_20_khz() {
        let res = Resampler::new();
        let mut k = [0.0f32; RESAMPLER_TAPS];
        let mut worst: f64 = 0.0;
        for step in 0..=2048 {
            let frac = f64::from(step) / 2048.0;
            if frac >= 1.0 {
                break;
            }
            res.kernel(frac, &mut k);
            for freq in [100.0, 1_000.0, 10_000.0, 15_000.0, 20_000.0] {
                let w = 2.0 * std::f64::consts::PI * freq / RATE;
                let (mut re, mut im) = (0.0, 0.0);
                for (j, h) in k.iter().enumerate() {
                    re += f64::from(*h) * (w * j as f64).cos();
                    im -= f64::from(*h) * (w * j as f64).sin();
                }
                let db = 10.0 * (re * re + im * im).log10();
                worst = worst.max(db.abs());
            }
        }
        eprintln!("passband to 20 kHz: worst gain error {worst:.4} dB");
        assert!(worst < 0.1, "gain off by {worst} dB");
    }

    #[test]
    fn after_a_correction_the_output_is_bit_exact_again() {
        let frames = 3 * 48_000;
        let input = noise(frames + 2_000, 7);
        let mut res = Resampler::new();
        // Half a second at +500 ppm, then ratio 1: the phase is steered to a whole frame.
        let (out, _) = run(&mut res, &input, frames, &[256, 333], |n| if n < 24_000 { 1.0005 } else { 1.0 });
        assert_eq!(res.position().1, 0.0, "phase back to a whole frame");
        // Over the last second, output frame n is input frame n + d for one whole d.
        let first = 2 * 48_000;
        let d = (-64i64..64)
            .find(|d| {
                let k = (first as i64 + d) as usize * 2;
                out[first * 2] == input[k] && out[first * 2 + 1] == input[k + 1]
            })
            .expect("no whole-frame alignment found");
        for n in first..frames {
            let k = (n as i64 + d) as usize * 2;
            assert_eq!(out[n * 2].to_bits(), input[k].to_bits(), "frame {n}");
            assert_eq!(out[n * 2 + 1].to_bits(), input[k + 1].to_bits(), "frame {n}");
        }
        // 24 000 frames at 1/1.0005 fell about 12 frames behind; steering moved at most half one.
        assert!((-13..=-11).contains(&d), "offset {d}");
    }

    #[test]
    fn bad_ratios_are_tamed() {
        let input = noise(20_000, 3);
        // NaN and infinity count as 1.0: bit-exact.
        for r in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut res = Resampler::new();
            let (out, _) = run(&mut res, &input, 10_000, &[480], |_| r);
            assert!(out.iter().zip(&input).all(|(a, b)| a.to_bits() == b.to_bits()), "ratio {r}");
        }
        // Out of range: clamped to 1 +- MAX_PPM.
        for (r, want) in [(2.0, 1.0 + MAX_PPM * 1e-6), (0.0, 1.0 - MAX_PPM * 1e-6), (-3.0, 1.0 - MAX_PPM * 1e-6)] {
            let mut res = Resampler::new();
            run(&mut res, &input, 10_000, &[480], |_| r);
            let consumed = res.position().0 as f64 + res.position().1;
            let expect = 10_000.0 / want;
            assert!((consumed - expect).abs() < 1.0, "ratio {r}: consumed {consumed}, want {expect}");
        }
    }

    // --- the estimator, against a simulated card ------------------------------------------

    const T0: u64 = 1_765_000_000_000_000_000; // a wall clock in late 2025

    /// A card running `ppm` fast, played at the ratio the estimator asks for.
    struct Sim {
        card: f64,
        wall: u64,
        /// Programme frame (48 kHz) at the wall clock `wall`.
        prog: f64,
        ratio: f64,
        jitter_ns: f64,
        rng: Lcg,
    }

    impl Sim {
        fn new(ppm: f64, jitter_ns: f64) -> Sim {
            Sim { card: ppm * 1e-6, wall: T0, prog: T0 as f64 * RATE / 1e9, ratio: 1.0, jitter_ns, rng: Lcg(99) }
        }

        /// One second passes; returns the observation the output would make.
        fn second(&mut self) -> (f64, u64) {
            self.second_late(0.0)
        }

        /// One second passes; the callback's entry is late or early by OS jitter (plus
        /// `late_ns`), while the frame it reports is the one the card is at: the jitter shows
        /// in the offset, as on a real card.
        fn second_late(&mut self, late_ns: f64) -> (f64, u64) {
            self.wall += 1_000_000_000;
            self.prog += RATE * (1.0 + self.card) / self.ratio;
            let j = self.rng.next() * self.jitter_ns + late_ns;
            (self.prog, (self.wall as f64 + j) as u64)
        }

        fn apply(&mut self, c: Correction) {
            match c {
                Correction::None => self.ratio = 1.0,
                Correction::Ratio(r) => self.ratio = r,
                Correction::Jump { .. } => {
                    self.prog = self.wall as f64 * RATE / 1e9;
                    self.ratio = 1.0;
                }
            }
        }

        fn offset_ms(&self) -> f64 {
            (self.prog / RATE - self.wall as f64 / 1e9) * 1e3
        }

        fn step_clock(&mut self, ns: i64) {
            self.wall = self.wall.checked_add_signed(ns).unwrap();
        }
    }

    #[test]
    fn estimator_locks() {
        for ppm in [500.0, -500.0] {
            let mut sim = Sim::new(ppm, 2e6);
            let mut est = DriftEstimator::new();
            let mut worst_offset: f64 = 0.0;
            let mut worst_ppm: f64 = 0.0;
            for s in 1..=300 {
                let (frame, wall) = sim.second();
                let c = est.observe(frame, wall);
                assert!(!matches!(c, Correction::Jump { .. }), "{ppm} ppm: jumped at {s} s");
                sim.apply(c);
                if s >= 120 {
                    worst_offset = worst_offset.max(sim.offset_ms().abs());
                    worst_ppm = worst_ppm.max(((sim.ratio - (1.0 + ppm * 1e-6)) * 1e6).abs());
                }
            }
            eprintln!("{ppm} ppm card: from 120 s on, worst offset {worst_offset:.2} ms, worst ratio error {worst_ppm:.2} ppm");
            assert!(worst_offset < 20.0, "{ppm} ppm: offset {worst_offset} ms");
            assert!(worst_ppm < 20.0, "{ppm} ppm: ratio off by {worst_ppm} ppm");
        }
    }

    #[test]
    fn small_step_is_slewed() {
        let mut sim = Sim::new(0.0, 2e5);
        let mut est = DriftEstimator::new();
        for _ in 0..30 {
            let (f, w) = sim.second();
            let c = est.observe(f, w);
            assert_eq!(c, Correction::None);
            sim.apply(c);
        }
        sim.step_clock(1_000_000_000);
        let mut back_at = None;
        let mut last = Correction::None;
        for s in 1..=400 {
            let (f, w) = sim.second();
            let c = est.observe(f, w);
            assert!(!matches!(c, Correction::Jump { .. }), "jumped at {s} s");
            // The first observation off the line is held back until the next confirms a step;
            // then the correction starts at the clamp.
            if s == 1 {
                assert_eq!(c, Correction::None, "a lone observation is not yet a step");
            }
            if s == 2 {
                assert_eq!(c, Correction::Ratio(1.0 - MAX_PPM * 1e-6), "first correction at the clamp");
            }
            sim.apply(c);
            if back_at.is_none() && sim.offset_ms().abs() < 20.0 {
                back_at = Some(s);
            }
            if back_at.is_some() {
                assert!(sim.offset_ms().abs() < 20.0, "offset {} ms at {s} s", sim.offset_ms());
            }
            last = c;
        }
        eprintln!("1 s step: back within 20 ms after {back_at:?} s");
        assert!(back_at.is_some_and(|s| s <= 210), "back at {back_at:?}");
        assert_eq!(last, Correction::None, "the resampler is bypassed again");
    }

    #[test]
    fn medium_step_does_not_overshoot() {
        for step_ms in [10.0f64, 30.0, -10.0, -30.0] {
            let mut sim = Sim::new(0.0, 2e5);
            let mut est = DriftEstimator::new();
            for _ in 0..60 {
                let (f, w) = sim.second();
                sim.apply(est.observe(f, w));
            }
            sim.step_clock((step_ms * 1e6) as i64);
            let (mut worst, mut past, mut card) = (0.0f64, 0.0f64, 0.0f64);
            for _ in 0..300 {
                let (f, w) = sim.second();
                sim.apply(est.observe(f, w));
                worst = worst.max(sim.offset_ms().abs());
                // Past zero, the other way: an overshoot.
                past = past.max(sim.offset_ms() * step_ms.signum());
                card = card.max(est.card_ppm().abs());
            }
            eprintln!("{step_ms} ms step: worst |offset| {worst:.2} ms, overshoot past zero {past:.2} ms, card estimate up to {card:.1} ppm");
            assert!(worst <= step_ms.abs() + 0.5, "{step_ms} ms step: offset reached {worst} ms");
            assert!(past <= 2.0, "{step_ms} ms step: overshot to {past:.2} ms the other way");
            assert!(card <= 20.0, "{step_ms} ms step: card estimated at {card:.1} ppm");
        }
    }

    /// The card's real ratio at the clamp, as programme seconds removed per second.
    fn clamp_rate(card: f64, offset_ms: f64) -> f64 {
        let max = MAX_PPM * 1e-6;
        let r = if offset_ms > 0.0 { 1.0 + max } else { 1.0 - max };
        ((1.0 + card) / r - 1.0).abs()
    }

    #[test]
    fn steps_of_any_size_are_slewed_without_overshoot() {
        let steps_ms = [3.0f64, 10.0, 30.0, 45.0, 200.0, 1_000.0, 4_900.0];
        let mut worst_report = (0.0f64, 0.0f64, 0.0f64);
        for ppm in [0.0, 50.0, -500.0] {
            for step_ms in steps_ms.iter().flat_map(|s| [*s, -*s]) {
                let mut sim = Sim::new(ppm, 5e5);
                let mut est = DriftEstimator::new();
                for _ in 0..150 {
                    let (f, w) = sim.second();
                    sim.apply(est.observe(f, w));
                }
                let card_before = est.card_ppm();
                sim.step_clock((step_ms * 1e6) as i64);
                let offset_after = sim.offset_ms();
                let allowed = step_ms.abs() * 1e-3 / clamp_rate(ppm * 1e-6, offset_after) + 60.0;
                let (mut worst, mut card_moved, mut back) = (0.0f64, 0.0f64, None);
                for s in 1..=(allowed as u32 + 120) {
                    let (f, w) = sim.second();
                    let c = est.observe(f, w);
                    assert!(!matches!(c, Correction::Jump { .. }), "{ppm} ppm, {step_ms} ms: jumped");
                    sim.apply(c);
                    worst = worst.max(sim.offset_ms().abs());
                    card_moved = card_moved.max((est.card_ppm() - card_before).abs());
                    if back.is_none() && sim.offset_ms().abs() < 20.0 {
                        back = Some(s);
                    }
                }
                let back = back.unwrap_or(u32::MAX);
                assert!(
                    worst <= step_ms.abs() + 2.0,
                    "{ppm} ppm, {step_ms} ms step: |offset| reached {worst:.2} ms"
                );
                assert!(card_moved <= 20.0, "{ppm} ppm, {step_ms} ms step: card estimate moved {card_moved:.1} ppm");
                assert!(f64::from(back) <= allowed, "{ppm} ppm, {step_ms} ms step: back in {back} s, allowed {allowed:.0} s");
                worst_report.0 = worst_report.0.max(worst - step_ms.abs());
                worst_report.1 = worst_report.1.max(card_moved);
                worst_report.2 = worst_report.2.max(f64::from(back) / allowed);
            }
        }
        eprintln!(
            "steps 3 ms..4.9 s, cards 0/+50/-500 ppm: worst overshoot past the step {:.2} ms, worst card move {:.1} ppm, slowest return {:.0} % of the time allowed",
            worst_report.0,
            worst_report.1,
            worst_report.2 * 100.0
        );
    }

    #[test]
    fn ordinary_jitter_is_not_a_step() {
        let mut sim = Sim::new(0.0, 2e6);
        let mut est = DriftEstimator::new();
        for s in 1..=900 {
            // Now and then one callback is 8 ms late.
            let late = if s % 37 == 0 { 8e6 } else { 0.0 };
            let (f, w) = sim.second_late(late);
            let c = est.observe(f, w);
            assert_eq!(c, Correction::None, "at {s} s");
            sim.apply(c);
        }
        assert_eq!(est.steps, 0, "jitter taken for a step");
    }

    #[test]
    fn big_step_jumps() {
        for step in [6_000_000_000i64, -6_000_000_000] {
            let mut sim = Sim::new(0.0, 2e5);
            let mut est = DriftEstimator::new();
            for _ in 0..20 {
                let (f, w) = sim.second();
                sim.apply(est.observe(f, w));
            }
            sim.step_clock(step);
            let mut jumps = Vec::new();
            for _ in 0..60 {
                let (f, w) = sim.second();
                let c = est.observe(f, w);
                if let Correction::Jump { to_block } = c {
                    jumps.push((to_block, w / BLOCK_NS));
                }
                sim.apply(c);
            }
            assert_eq!(jumps.len(), 1, "step {step}: {jumps:?}");
            assert_eq!(jumps[0].0, jumps[0].1, "jumps to the wall clock's block");
            assert!(sim.offset_ms().abs() < 20.0, "step {step}: offset {} ms", sim.offset_ms());
        }
    }

    #[test]
    fn deadband_bypasses() {
        for off_ms in [-1.9, -1.0, 0.0, 0.5, 1.9] {
            let mut est = DriftEstimator::new();
            let mut wall = T0;
            for s in 0..200 {
                wall += 1_000_000_000;
                let frame = (wall as f64 / 1e9 + off_ms * 1e-3) * RATE;
                assert_eq!(est.observe(frame, wall), Correction::None, "{off_ms} ms at {s} s");
            }
        }
        // Outside the deadband: a correction.
        let mut est = DriftEstimator::new();
        let mut wall = T0;
        let mut corrected = false;
        for _ in 0..20 {
            wall += 1_000_000_000;
            let frame = (wall as f64 / 1e9 + 0.003) * RATE;
            corrected |= matches!(est.observe(frame, wall), Correction::Ratio(r) if r > 1.0);
        }
        assert!(corrected, "3 ms ahead is slowed down");
    }

    #[test]
    fn nonsense_observations_change_nothing() {
        let mut est = DriftEstimator::new();
        assert_eq!(est.observe(f64::NAN, T0), Correction::None);
        assert_eq!(est.observe(-1.0, T0), Correction::None);
        assert_eq!(est.observe(f64::INFINITY, T0), Correction::None);
    }

    #[test]
    fn clock_offset_file_text() {
        assert_eq!(parse_test_clock_offset("6000000000\n"), 6_000_000_000);
        assert_eq!(parse_test_clock_offset(" -42 "), -42);
        assert_eq!(parse_test_clock_offset("soon"), 0);
        assert_eq!(parse_test_clock_offset(""), 0);
    }

    #[test]
    fn clock_link_carries_the_position() {
        let link = ClockLink::new();
        assert_eq!(link.position(), None);
        link.publish_position(5, 123.25);
        let (seq, wall, frame) = link.position().unwrap();
        assert_eq!((wall, frame), (5, 123.25));
        link.publish_position(6, 124.0);
        let (seq2, wall, frame) = link.position().unwrap();
        assert!(seq2 > seq);
        assert_eq!((wall, frame), (6, 124.0));
        assert_eq!(link.ratio(), 1.0);
        link.set_ratio(1.0002);
        assert_eq!(link.ratio(), 1.0002);
        assert!(!link.jump_requested());
        link.request_jump();
        assert!(link.jump_requested());
        link.jump_done();
        assert!(!link.jump_requested());
    }
}
