use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use aired_media::{Decoder, MediaError, PROGRAM_RATE, Shape, decode_all, read_tags, tone, write_wav_i16};

/// The tone in every fixture; must match `examples/fixture_tone.rs`.
const SHAPE: Shape = Shape {
    lead_silence_ms: 0,
    body_ms: 1990,
    fade_out_ms: 10,
    tail_silence_ms: 0,
    freq_hz: 1000.0,
    level_dbfs: -6.0,
};
const FRAMES_2S: usize = 2 * PROGRAM_RATE as usize;
const FRAMES_30MS: usize = 30 * PROGRAM_RATE as usize / 1000;

fn committed(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio").join(name)
}

/// The fixtures: committed encoder outputs, plus the 16-bit WAVs written here with the crate's
/// own writer (at 2 s they are too large to commit; see scripts/make-fixtures.sh).
struct Fixtures {
    dir: tempfile::TempDir,
}

impl Fixtures {
    fn new() -> Fixtures {
        let dir = tempfile::tempdir().unwrap();
        for (name, rate, channels) in [("tone-44k-mono.wav", 44_100, 1), ("tone-96k-stereo.wav", 96_000, 2)] {
            write_wav_i16(&dir.path().join(name), rate, channels, &tone(rate, channels, SHAPE)).unwrap();
        }
        Fixtures { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        let local = self.dir.path().join(name);
        if local.exists() { local } else { committed(name) }
    }
}

const GOOD: [&str; 7] = [
    "tone-44k-stereo.mp3",
    "tone-48k-stereo.flac",
    "tone-44k-stereo.m4a",
    "tone-48k-stereo.ogg",
    "tone-44k-mono.wav",
    "tone-96k-stereo.wav",
    "tone-8bit.wav",
];

/// Runs `f` on its own thread and fails the test if it takes longer than 10 s.
fn within_10s<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(v) => v,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("took longer than 10 s"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("panicked"),
    }
}

fn decode(path: PathBuf) -> Vec<f32> {
    within_10s(move || decode_all(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
}

/// Amplitude at `freq` (Goertzel) of one channel of interleaved stereo or mono samples.
fn goertzel(samples: &[f32], channels: usize, channel: usize, rate: f64, freq: f64) -> f64 {
    let coeff = 2.0 * (std::f64::consts::TAU * freq / rate).cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    let mut n = 0usize;
    for frame in samples.chunks_exact(channels) {
        let s0 = f64::from(frame[channel]) + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
        n += 1;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    2.0 * power.max(0.0).sqrt() / n as f64
}

fn middle_second(samples: &[f32], channels: usize, rate: usize) -> &[f32] {
    &samples[rate / 2 * channels..(rate / 2 + rate) * channels]
}

#[test]
fn decodes_every_fixture_to_48k_stereo() {
    let fx = Fixtures::new();
    let rate = PROGRAM_RATE as usize;
    let source = tone(PROGRAM_RATE, 1, SHAPE);
    let want = goertzel(middle_second(&source, 1, rate), 1, 0, rate as f64, 1000.0);
    for name in GOOD {
        let out = decode(fx.path(name));
        assert_eq!(out.len() % 2, 0, "{name}: not whole stereo frames");
        let frames = out.len() / 2;
        assert!(frames.abs_diff(FRAMES_2S) <= FRAMES_30MS, "{name}: {frames} frames, want 2 s ± 30 ms");
        for ch in 0..2 {
            let got = goertzel(middle_second(&out, 2, rate), 2, ch, rate as f64, 1000.0);
            let db = 20.0 * (got / want).log10();
            assert!(db.abs() <= 1.0, "{name} channel {ch}: {db:+.2} dB from the source");
        }
    }
}

#[test]
fn source_format_is_reported() {
    let fx = Fixtures::new();
    for (name, rate, channels) in [
        ("tone-44k-stereo.mp3", 44_100, 2),
        ("tone-48k-stereo.flac", 48_000, 2),
        ("tone-44k-mono.wav", 44_100, 1),
        ("tone-96k-stereo.wav", 96_000, 2),
    ] {
        let d = Decoder::open(&fx.path(name)).unwrap();
        assert_eq!((d.source_rate(), d.source_channels()), (rate, channels), "{name}");
    }
}

/// Reads to the end with `read` calls of `sizes` frames in rotation.
fn read_in_rotation(path: PathBuf, sizes: &'static [usize]) -> Vec<f32> {
    within_10s(move || {
        let mut d = Decoder::open(&path).unwrap();
        let mut out = Vec::new();
        for &n in sizes.iter().cycle() {
            let before = out.len();
            let got = d.read(&mut out, n).unwrap();
            assert!(got <= n, "read returned {got} frames, asked for {n}");
            assert_eq!(out.len() - before, got * 2, "appended samples do not match the count");
            if got == 0 {
                break;
            }
        }
        out
    })
}

#[test]
fn read_sizes_do_not_change_output() {
    let fx = Fixtures::new();
    for name in ["tone-44k-stereo.mp3", "tone-44k-mono.wav"] {
        let whole = decode(fx.path(name));
        let pieces = read_in_rotation(fx.path(name), &[1, 441, 480, 4096]);
        assert!(whole == pieces, "{name}: read sizes changed the output");
    }
}

#[test]
fn skip_to_matches_decode_all() {
    let fx = Fixtures::new();
    for name in ["tone-44k-stereo.mp3", "tone-44k-stereo.m4a", "tone-96k-stereo.wav"] {
        let whole = decode(fx.path(name));
        let last = (whole.len() / 2) as u64;
        for n in [0, 1, 479, 48_000, last - 1] {
            let path = fx.path(name);
            let got = within_10s(move || {
                let mut d = Decoder::open(&path).unwrap();
                d.skip_to(n).unwrap();
                let mut out = Vec::new();
                while out.len() < 480 * 2 {
                    let want = 480 - out.len() / 2;
                    if d.read(&mut out, want).unwrap() == 0 {
                        break;
                    }
                }
                out
            });
            let from = n as usize * 2;
            let want = &whole[from..(from + 480 * 2).min(whole.len())];
            assert!(got == want, "{name}: 480 frames after skip_to({n}) differ from decode_all");
        }
    }
}

#[test]
fn skip_to_after_reading_still_counts_from_file_start() {
    let fx = Fixtures::new();
    let path = fx.path("tone-44k-stereo.mp3");
    let whole = decode(path.clone());
    let got = within_10s(move || {
        let mut d = Decoder::open(&path).unwrap();
        let mut scratch = Vec::new();
        d.read(&mut scratch, 30_000).unwrap();
        d.skip_to(1000).unwrap();
        let mut out = Vec::new();
        d.read(&mut out, 480).unwrap();
        out
    });
    assert!(got == whole[2000..2000 + 960], "skip_to after a read did not restart from frame 0");
}

#[test]
fn mono_goes_to_both_channels() {
    let fx = Fixtures::new();
    for name in ["tone-44k-mono.wav", "tone-8bit.wav"] {
        let out = decode(fx.path(name));
        assert!(out.iter().any(|&x| x != 0.0), "{name}: all silent");
        for frame in out.chunks_exact(2) {
            assert_eq!(frame[0], frame[1], "{name}: channels differ");
        }
    }
}

#[test]
fn truncated_file_errors_not_panics() {
    let path = committed("truncated.mp3");
    let result = within_10s(move || decode_all(&path));
    if let Ok(samples) = result {
        assert!(samples.len() / 2 < FRAMES_2S, "a truncated file decoded to full length");
    }
}

#[test]
fn opus_is_reported_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.opus");
    std::fs::copy(committed("tone-48k-stereo.ogg"), &path).unwrap();
    let result = within_10s(move || decode_all(&path));
    assert!(matches!(result, Err(MediaError::Unsupported(_))), "got {result:?}");
}

#[test]
fn missing_file_is_an_io_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = decode_all(&dir.path().join("nope.mp3"));
    assert!(matches!(result, Err(MediaError::Io(_))), "got {result:?}");
}

#[test]
fn reads_title_and_artist() {
    for name in ["tone-44k-stereo.mp3", "tone-48k-stereo.flac", "tone-44k-stereo.m4a", "tone-48k-stereo.ogg"] {
        let tags = read_tags(&committed(name));
        assert_eq!(tags.title.as_deref(), Some("Aired Test Tone"), "{name}");
        assert_eq!(tags.artist.as_deref(), Some("Aired"), "{name}");
    }
    assert_eq!(read_tags(&committed("tone-8bit.wav")), Default::default());
}
