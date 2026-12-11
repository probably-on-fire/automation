//! The one-pass measurement of a file: length, cue points, loudness, peak and tags.

use std::path::Path;

use crate::cart::{CartTimers, read_wav_cues};
use crate::cue::{CueDetector, SILENCE_DBFS};
use crate::decode::{Decoder, MediaError, PROGRAM_RATE, Tags, read_tags_and_cues};
use crate::loudness::LoudnessMeter;

/// Frames read per step; fixed so the floating-point work is always done in the same order.
const CHUNK_FRAMES: usize = 4800;
/// Under 100 ms of sound, a file is not fit to play.
const MIN_SOUND_FRAMES: u64 = PROGRAM_RATE as u64 / 10;

/// Where the cue points came from. A file's own points are trusted in this order: its cart
/// chunk, its `cue ` chunk (points labelled as the cart timers are), its tags (`CUE_IN`,
/// `CUE_OUT`, `SEGUE`, `INTRO`, in seconds). The first of these that gives a usable set of
/// points is used alone (points it does not give are detected); the others are not mixed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueSource {
    /// At least one point is the file's own cart-chunk timer; the rest are detected.
    Cart,
    /// At least one point is a labelled point of the file's `cue ` chunk; the rest are detected.
    CueChunk,
    /// At least one point is from the file's tags; the rest are detected.
    Tags,
    /// All points were detected from the audio.
    Detected,
}

/// A file's own cue points, by where they are kept (see [`CueSource`]).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct FileCues {
    /// Cart timers, in frames at the file's own rate.
    pub cart: Option<CartTimers>,
    /// Labelled `cue ` chunk points, in frames at the file's own rate.
    pub cue_chunk: Option<CartTimers>,
    /// Tag cue points, in 48 kHz frames.
    pub tags: Option<CartTimers>,
}

/// The file's own cue points and its title and artist.
pub(crate) fn read_file_cues(path: &Path) -> (FileCues, Tags) {
    let wav = read_wav_cues(path);
    let (tags, tag_cues) = read_tags_and_cues(path);
    (FileCues { cart: wav.cart, cue_chunk: wav.cue, tags: tag_cues }, tags)
}

/// What [`analyze`] measured. Positions are 48 kHz frames counted from the start of the
/// decoded file, with `cue_in < segue_at <= cue_out <= frames` and, when present,
/// `cue_in <= intro_end <= cue_out`.
#[derive(Debug, Clone, PartialEq)]
pub struct Analysis {
    /// 48 kHz frames in the whole file.
    pub frames: u64,
    pub cue_in: u64,
    /// Where the next item starts, under this one's tail.
    pub segue_at: u64,
    pub cue_out: u64,
    pub intro_end: Option<u64>,
    pub cue_source: CueSource,
    /// Integrated loudness in LUFS (ITU-R BS.1770), always finite. When the gated measurement
    /// has no value (no 400 ms block passes the -70 LUFS gate, as in a jingle under 400 ms),
    /// it is instead 10·log10 of the sum of the two channels' mean squares over
    /// `cue_in..cue_out`, unweighted, which reads the same as LUFS for a 1 kHz tone.
    pub loudness_lufs: f64,
    /// The largest absolute sample.
    pub peak: f32,
    pub tags: Tags,
}

/// Decodes the whole file once and measures it. A file that does not decode cleanly from end
/// to end (a damaged packet, shorter than its header says, or a NaN or infinite sample),
/// has no frame at or above
/// [`SILENCE_DBFS`], or has under 100 ms between its detected cue-in and cue-out is
/// [`MediaError::Rejected`]. A file that cannot be opened is an `Io` or `Unsupported` error.
pub fn analyze(path: &Path) -> Result<Analysis, MediaError> {
    let mut decoder = Decoder::open(path)?;
    let source_rate = decoder.source_rate();
    let mut stream = StreamAnalyzer::new()?;
    let mut buf = Vec::with_capacity(CHUNK_FRAMES * 2);
    loop {
        buf.clear();
        let n = decoder.read(&mut buf, CHUNK_FRAMES).map_err(reject_decode_error)?;
        if n == 0 {
            break;
        }
        stream.push(&buf)?;
    }
    if let Some(reason) = decoder.incomplete() {
        return Err(MediaError::Rejected(format!("decode error: {reason}")));
    }
    let (cues, tags) = read_file_cues(path);
    stream.finish(&cues, source_rate, tags)
}

/// The measurement behind [`analyze`], fed 48 kHz stereo frames in order, so the same code
/// can run over any stream of samples (the store writer feeds it the samples it stores).
pub(crate) struct StreamAnalyzer {
    meter: LoudnessMeter,
    cues: CueDetector,
    frames: u64,
    peak: f32,
}

impl StreamAnalyzer {
    pub fn new() -> Result<StreamAnalyzer, MediaError> {
        Ok(StreamAnalyzer { meter: LoudnessMeter::new()?, cues: CueDetector::new(), frames: 0, peak: 0.0 })
    }

    /// Takes interleaved stereo frames; a non-finite sample is rejected.
    pub fn push(&mut self, stereo: &[f32]) -> Result<(), MediaError> {
        if stereo.iter().any(|s| !s.is_finite()) {
            return Err(MediaError::Rejected("non-finite sample".into()));
        }
        self.frames += (stereo.len() / 2) as u64;
        self.peak = stereo.iter().fold(self.peak, |m, s| m.max(s.abs()));
        self.meter.push(stereo)?;
        self.cues.push(stereo);
        Ok(())
    }

    /// Ends the stream. `cues` holds the source file's own cue points ([`read_file_cues`]),
    /// cart and `cue ` chunk points in frames at `source_rate`.
    pub fn finish(self, cues_given: &FileCues, source_rate: u32, tags: Tags) -> Result<Analysis, MediaError> {
        let StreamAnalyzer { meter, cues, frames, peak } = self;
        let span = cues
            .span()
            .ok_or_else(|| MediaError::Rejected(format!("no sound at or above {SILENCE_DBFS} dBFS")))?;
        if span.cue_out - span.cue_in < MIN_SOUND_FRAMES {
            return Err(MediaError::Rejected(format!(
                "only {} ms of sound",
                (span.cue_out - span.cue_in) * 1000 / u64::from(PROGRAM_RATE)
            )));
        }
        let loudness_lufs = meter.integrated().unwrap_or_else(|| cues.span_level_db(span));
        let detected = Cues {
            cue_in: span.cue_in,
            segue_at: cues.segue_at(span, loudness_lufs),
            cue_out: span.cue_out,
            intro_end: None,
        };
        let (cues, cue_source) = resolve_all(detected, cues_given, source_rate, frames);
        Ok(Analysis {
            frames,
            cue_in: cues.cue_in,
            segue_at: cues.segue_at,
            cue_out: cues.cue_out,
            intro_end: cues.intro_end,
            cue_source,
            loudness_lufs,
            peak,
            tags,
        })
    }
}

fn reject_decode_error(e: MediaError) -> MediaError {
    match e {
        MediaError::Decode(reason) => MediaError::Rejected(format!("decode error: {reason}")),
        other => other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Cues {
    cue_in: u64,
    segue_at: u64,
    cue_out: u64,
    intro_end: Option<u64>,
}

/// A cart position (frames at `rate`) as a 48 kHz frame, rounded to nearest.
fn to_program_rate(position: u32, rate: u32) -> u64 {
    let rate = u64::from(rate.max(1));
    (u64::from(position) * u64::from(PROGRAM_RATE) + rate / 2) / rate
}

/// The cue points of the most trusted of the file's own sets that gives a usable one
/// ([`CueSource`]), else the detected ones.
fn resolve_all(detected: Cues, given: &FileCues, source_rate: u32, frames: u64) -> (Cues, CueSource) {
    let sets = [
        (given.cart, source_rate, CueSource::Cart),
        (given.cue_chunk, source_rate, CueSource::CueChunk),
        (given.tags, PROGRAM_RATE, CueSource::Tags),
    ];
    for (timers, rate, source) in sets {
        if let Some(t) = timers {
            let (c, s) = resolve(detected, &t, rate, frames);
            if s != CueSource::Detected {
                return (c, source);
            }
        }
    }
    (detected, CueSource::Detected)
}

/// Takes each cart timer that is present and in order; every other point keeps its detected
/// value. If the result spans under 100 ms or breaks the invariants
/// (`cue_in < segue_at <= cue_out <= frames`), every point is the detected one. `detected`
/// must satisfy the invariants and span at least 100 ms.
fn resolve(detected: Cues, cart: &CartTimers, rate: u32, frames: u64) -> (Cues, CueSource) {
    let (c, source) = take_cart_timers(detected, cart, rate, frames);
    let ordered = c.cue_in < c.segue_at && c.segue_at <= c.cue_out && c.cue_out <= frames;
    let intro_ok = c.intro_end.is_none_or(|i| c.cue_in <= i && i <= c.cue_out);
    if ordered && intro_ok && c.cue_out - c.cue_in >= MIN_SOUND_FRAMES {
        (c, source)
    } else {
        (detected, CueSource::Detected)
    }
}

fn take_cart_timers(detected: Cues, cart: &CartTimers, rate: u32, frames: u64) -> (Cues, CueSource) {
    let at = |t: Option<u32>| t.map(|p| to_program_rate(p, rate));
    let mut start = at(cart.start).filter(|&s| s < frames);
    let mut end = at(cart.end).filter(|&e| e > 0 && e <= frames);
    // A start at or after the end: neither can be told to be the right one.
    if let (Some(s), Some(e)) = (start, end) {
        if s >= e {
            (start, end) = (None, None);
        }
    }
    // An end at or before the detected start is out of order.
    if start.is_none() {
        end = end.filter(|&e| e > detected.cue_in);
    }
    // A start at or after the detected end, with no cart end to go with it, is out of order.
    if end.is_none() {
        start = start.filter(|&s| s < detected.cue_out);
    }
    let cue_in = start.unwrap_or(detected.cue_in);
    let cue_out = end.unwrap_or(detected.cue_out);
    let in_range = |p: &u64| cue_in < *p && *p <= cue_out;
    let segue = at(cart.segue).filter(in_range);
    // The detected segue was found back from the detected end; it is used only if it still
    // lies inside the chosen span, else the segue is the end itself.
    let segue_at = segue.or(Some(detected.segue_at).filter(in_range)).unwrap_or(cue_out);
    let intro_end = at(cart.intro_end).filter(|&p| cue_in <= p && p <= cue_out);

    let from_cart = start.is_some() || end.is_some() || segue.is_some() || intro_end.is_some();
    let source = if from_cart { CueSource::Cart } else { CueSource::Detected };
    (Cues { cue_in, segue_at, cue_out, intro_end }, source)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETECTED: Cues = Cues { cue_in: 10_000, segue_at: 90_000, cue_out: 100_000, intro_end: None };
    const FRAMES: u64 = 120_000;

    fn cart(start: Option<u32>, segue: Option<u32>, end: Option<u32>, intro_end: Option<u32>) -> CartTimers {
        CartTimers { start, segue, end, intro_end }
    }

    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio").join(name)
    }

    /// The byte offset of an MPEG-1 Layer III frame header at or after `from` whose computed
    /// length lands exactly on the next frame header, with that frame's length.
    fn mp3_frame_at_or_after(bytes: &[u8], from: usize) -> (usize, usize) {
        const KBPS: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
        const RATES: [usize; 3] = [44_100, 48_000, 32_000];
        let frame_len = |at: usize| -> Option<usize> {
            let h = bytes.get(at..at + 4)?;
            if h[0] != 0xff || h[1] & 0xfe != 0xfa {
                return None;
            }
            let kbps = *KBPS.get(usize::from(h[2] >> 4)).filter(|&&k| k > 0)?;
            let rate = *RATES.get(usize::from((h[2] >> 2) & 3))?;
            Some(144_000 * kbps / rate + usize::from((h[2] >> 1) & 1))
        };
        (from..bytes.len())
            .find_map(|at| {
                let len = frame_len(at)?;
                frame_len(at + len).map(|_| (at, len))
            })
            .expect("an MP3 frame")
    }

    #[test]
    fn damaged_mp3_packet_is_rejected() {
        let mut bytes = std::fs::read(fixture("tone-44k-stereo.mp3")).unwrap();
        let (at, len) = mp3_frame_at_or_after(&bytes, bytes.len() / 2);
        // Keep the header (and so the sync and the frame length); spoil the side information
        // that tells the codec how to read the frame's main data.
        let crc = if bytes[at + 1] & 1 == 0 { 2 } else { 0 };
        bytes[at + 4 + crc..at + 4 + crc + 17].fill(0xff);
        assert!(len > 4 + crc + 17);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("damaged.mp3");
        std::fs::write(&path, &bytes).unwrap();

        // The decoder reads through to the end without an error...
        let mut d = Decoder::open(&path).unwrap();
        let mut out = Vec::new();
        while d.read(&mut out, 4096).unwrap() > 0 {}
        // ...but knows a packet was dropped, so the file is not taken as whole.
        let why = d.incomplete().expect("a dropped packet is reported");
        assert!(why.contains("damaged packets"), "{why}");
        match analyze(&path) {
            Err(MediaError::Rejected(reason)) => assert!(reason.contains("damaged packets"), "{reason}"),
            other => panic!("expected a rejection, got {other:?}"),
        }
    }

    fn resolved(c: CartTimers) -> (Cues, CueSource) {
        resolve(DETECTED, &c, PROGRAM_RATE, FRAMES)
    }

    fn assert_ordered(c: Cues) {
        assert!(c.cue_in < c.segue_at && c.segue_at <= c.cue_out && c.cue_out <= FRAMES, "{c:?}");
        assert!(c.cue_out - c.cue_in >= MIN_SOUND_FRAMES, "{c:?}");
        if let Some(i) = c.intro_end {
            assert!(c.cue_in <= i && i <= c.cue_out, "{c:?}");
        }
    }

    #[test]
    fn no_cart_keeps_detection() {
        assert_eq!(resolved(CartTimers::default()), (DETECTED, CueSource::Detected));
    }

    #[test]
    fn every_combination_stays_ordered() {
        let values = [
            None,
            Some(0),
            Some(5_000),
            Some(10_000),
            Some(50_000),
            Some(95_000),
            Some(97_000),
            Some(100_000),
            Some(110_000),
            Some(120_000),
            Some(120_001),
            Some(u32::MAX),
        ];
        for s in values {
            for g in values {
                for e in values {
                    for i in values {
                        let (c, _) = resolved(cart(s, g, e, i));
                        assert_ordered(c);
                    }
                }
            }
        }
    }

    #[test]
    fn start_after_end_drops_both() {
        let (c, source) = resolved(cart(Some(80_000), None, Some(70_000), None));
        assert_eq!((c.cue_in, c.cue_out, source), (10_000, 100_000, CueSource::Detected));
    }

    #[test]
    fn lone_start_past_detected_end_is_dropped() {
        let (c, _) = resolved(cart(Some(110_000), None, None, None));
        assert_eq!(c.cue_in, 10_000);
        // ...but kept when a cart end follows it.
        let (c, _) = resolved(cart(Some(110_000), None, Some(115_000), None));
        assert_eq!((c.cue_in, c.segue_at, c.cue_out), (110_000, 115_000, 115_000));
    }

    #[test]
    fn lone_end_before_detected_start_is_dropped() {
        let (c, _) = resolved(cart(None, None, Some(5_000), None));
        assert_eq!(c.cue_out, 100_000);
    }

    #[test]
    fn cart_span_under_100ms_gives_all_detected() {
        let c = cart(Some(110_000), Some(110_005), Some(110_010), Some(110_001));
        assert_eq!(resolved(c), (DETECTED, CueSource::Detected));
        let c = cart(Some(110_000), None, Some(110_000 + MIN_SOUND_FRAMES as u32), None);
        assert_eq!(resolved(c).1, CueSource::Cart);
    }

    #[test]
    fn cart_chunk_beats_cue_chunk_beats_tags() {
        // Each set names a different cue-in; tags are in 48 kHz frames, the others at 24 kHz.
        let all = FileCues {
            cart: Some(cart(Some(6_000), None, None, None)),
            cue_chunk: Some(cart(Some(7_000), None, None, None)),
            tags: Some(cart(Some(16_000), None, None, None)),
        };
        let at = |given: FileCues| {
            let (c, source) = resolve_all(DETECTED, &given, 24_000, FRAMES);
            (c.cue_in, source)
        };
        assert_eq!(at(all), (12_000, CueSource::Cart));
        assert_eq!(at(FileCues { cart: None, ..all }), (14_000, CueSource::CueChunk));
        assert_eq!(at(FileCues { cart: None, cue_chunk: None, ..all }), (16_000, CueSource::Tags));
        assert_eq!(at(FileCues::default()), (DETECTED.cue_in, CueSource::Detected));
        // A set that cannot be used (its start after its end) gives way to the next; the sets
        // are never mixed: the cue chunk's end does not join the cart's start.
        let unusable = Some(cart(Some(50_000), None, Some(20_000), None));
        assert_eq!(at(FileCues { cart: unusable, ..all }), (14_000, CueSource::CueChunk));
        assert_eq!(at(FileCues { cart: unusable, cue_chunk: unusable, ..all }), (16_000, CueSource::Tags));
        let with_end = FileCues { cue_chunk: Some(cart(None, None, Some(45_000), None)), ..all };
        let (c, source) = resolve_all(DETECTED, &with_end, 24_000, FRAMES);
        assert_eq!((c.cue_in, c.cue_out, source), (12_000, DETECTED.cue_out, CueSource::Cart));
    }

    #[test]
    fn positions_round_to_nearest() {
        assert_eq!(to_program_rate(44_100, 44_100), 48_000);
        assert_eq!(to_program_rate(1, 44_100), 1);
        assert_eq!(to_program_rate(u32::MAX, 8_000), u64::from(u32::MAX) * 6);
    }
}
