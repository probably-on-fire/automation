use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use aired_media::{
    Decoder, MediaError, PROGRAM_RATE, Shape, decode_all, read_tags, tone, write_wav_i16, write_wav_with_cart,
};

/// The tone in every fixture; must match `examples/fixture_tone.rs`.
const SHAPE: Shape = Shape {
    lead_silence_ms: 250,
    body_ms: 1740,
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

/// First frame where either channel's magnitude exceeds `threshold`.
fn onset(samples: &[f32], channels: usize, threshold: f32) -> usize {
    samples
        .chunks_exact(channels)
        .position(|f| f.iter().any(|x| x.abs() > threshold))
        .expect("no onset")
}

/// Encoder delay and resampler delay are trimmed so the tone starts on the right 48 kHz frame.
/// The reference is the same tone generated at 48 kHz. The threshold is -20 dBFS (14 dB under
/// the tone's peak), which sits above lossy pre-echo and resampler ringing; a missed trim
/// would be off by hundreds of frames (codec delays are 528 to 2112 frames, rubato's about
/// 128). Tolerance: 1 frame where the path is PCM (lossless, or a sinc resampler that
/// interpolates the onset's first sample), 1 ms where a lossy codec smears the attack.
#[test]
fn onset_lands_on_the_right_frame() {
    let fx = Fixtures::new();
    let want = onset(&tone(PROGRAM_RATE, 1, SHAPE), 1, 0.1);
    assert_eq!(want, 12_002, "reference tone changed");
    for (name, tolerance) in [
        ("tone-48k-stereo.flac", 1),
        ("tone-44k-mono.wav", 1),
        ("tone-96k-stereo.wav", 1),
        ("tone-8bit.wav", 1),
        ("tone-44k-stereo.mp3", 48),
        ("tone-44k-stereo.m4a", 48),
        ("tone-48k-stereo.ogg", 48),
    ] {
        let got = onset(&decode(fx.path(name)), 2, 0.1);
        assert!(got.abs_diff(want) <= tolerance, "{name}: onset at frame {got}, want {want} ± {tolerance}");
    }
}

#[test]
fn broadcast_wav_with_cart_chunk_decodes() {
    let dir = tempfile::tempdir().unwrap();
    let samples = tone(44_100, 2, SHAPE);
    let plain = dir.path().join("plain.wav");
    let cart = dir.path().join("cart.wav");
    write_wav_i16(&plain, 44_100, 2, &samples).unwrap();
    write_wav_with_cart(&cart, 44_100, 2, &samples, &[(*b"SEGs", 80_000), (*b"INTe", 4410)]).unwrap();
    let (a, b) = (decode(plain), decode(cart));
    assert!(!a.is_empty());
    assert!(a == b, "the cart chunk changed the decoded audio");
}

/// Ogg CRC-32 (polynomial 0x04C11DB7, not reflected, initial value 0).
fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

/// One Ogg page holding one packet of under 255 bytes.
fn ogg_page(header_type: u8, granule: u64, sequence: u32, packet: &[u8]) -> Vec<u8> {
    let mut page = b"OggS\0".to_vec();
    page.push(header_type);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&0x4149_5244u32.to_le_bytes()); // serial
    page.extend_from_slice(&sequence.to_le_bytes());
    page.extend_from_slice(&[0; 4]); // CRC, filled below
    page.push(1);
    page.push(u8::try_from(packet.len()).unwrap());
    page.extend_from_slice(packet);
    let crc = ogg_crc(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

/// An Ogg Opus stream whose identification header names channel mapping family 1 (surround):
/// refused as unsupported, never played as something else.
#[test]
fn surround_opus_is_unsupported() {
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, 6]); // version, channels
    head.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&[0, 0, 1]); // output gain, mapping family 1
    head.extend_from_slice(&[4, 2, 0, 4, 1, 2, 3, 5]); // streams, coupled, channel mapping
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&5u32.to_le_bytes());
    tags.extend_from_slice(b"aired");
    tags.extend_from_slice(&0u32.to_le_bytes());
    let bytes = [
        ogg_page(0x02, 0, 0, &head),
        ogg_page(0x00, 0, 1, &tags),
        ogg_page(0x04, 960, 2, &[0xFC, 0xFF, 0xFE]),
    ]
    .concat();
    let dir = tempfile::tempdir().unwrap();
    for name in ["surround.opus", "surround.ogg"] {
        let path = dir.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        let result = within_10s(move || decode_all(&path));
        assert!(matches!(&result, Err(MediaError::Unsupported(why)) if why.contains("mapping family 1")), "{name}: {result:?}");
    }
}

/// Frames handed out before the first error, reading `size` frames at a time.
fn frames_before_error(path: &Path, size: usize) -> (u64, bool) {
    let mut d = Decoder::open(path).unwrap();
    let (mut n, mut out) = (0u64, Vec::new());
    loop {
        out.clear();
        match d.read(&mut out, size) {
            Ok(0) => return (n, false),
            Ok(k) => n += k as u64,
            Err(_) => return (n, true),
        }
    }
}

#[test]
fn frames_before_a_decode_error_do_not_depend_on_read_size() {
    // 200 bytes of 0xff in the middle of the AAC stream: the codec fails there (it does not
    // just drop a damaged packet).
    let tmp = tempfile::tempdir().unwrap();
    let mut bytes = std::fs::read(committed("tone-44k-stereo.m4a")).unwrap();
    let at = bytes.len() * 2 / 5;
    bytes[at..at + 200].fill(0xff);
    let path = tmp.path().join("damaged.m4a");
    std::fs::write(&path, &bytes).unwrap();
    let counts: Vec<(u64, bool)> = [1, 480, 4096].iter().map(|&s| frames_before_error(&path, s)).collect();
    assert!(counts.iter().all(|&(_, failed)| failed), "{counts:?}");
    assert!(counts[0].0 > 0 && counts[0].0 < 96_000, "{counts:?}");
    assert!(counts.iter().all(|c| c.0 == counts[0].0), "{counts:?}");
    // The error repeats on later reads, and the whole file still counts as undecodable.
    let mut d = Decoder::open(&path).unwrap();
    let mut out = Vec::new();
    while d.read(&mut out, 4096).is_ok_and(|n| n > 0) {}
    assert!(d.read(&mut out, 4096).is_err());
    assert!(decode_all(&path).is_err());
    assert!(Decoder::open(&path).unwrap().skip_to(90_000).is_err());
}

/// RIFF INFO strings keep their terminating NUL and may be padded: tag strings come back with
/// trailing NULs and whitespace trimmed, and a tag that is nothing else counts as absent.
#[test]
fn tag_strings_are_trimmed() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain.wav");
    write_wav_i16(&plain, 44_100, 1, &tone(44_100, 1, SHAPE)).unwrap();
    let wav = std::fs::read(&plain).unwrap();
    let info_entry = |id: &[u8; 4], text: &[u8]| {
        let mut e = id.to_vec();
        e.extend_from_slice(&(text.len() as u32).to_le_bytes());
        e.extend_from_slice(text);
        if text.len() % 2 == 1 {
            e.push(0);
        }
        e
    };
    let body = [b"INFO".to_vec(), info_entry(b"INAM", b"Aired Test Tone \0\0"), info_entry(b"IART", b"Aired\0")].concat();
    let list = [b"LIST".to_vec(), (body.len() as u32).to_le_bytes().to_vec(), body].concat();
    let data = wav.windows(4).position(|w| w == b"data").unwrap();
    let mut tagged = [&wav[..data], &list, &wav[data..]].concat();
    let riff = (tagged.len() - 8) as u32;
    tagged[4..8].copy_from_slice(&riff.to_le_bytes());
    let path = dir.path().join("tagged.wav");
    std::fs::write(&path, &tagged).unwrap();
    let tags = read_tags(&path);
    assert_eq!(tags.title.as_deref(), Some("Aired Test Tone"));
    assert_eq!(tags.artist.as_deref(), Some("Aired"));
    // The tags change nothing in the audio.
    assert!(decode(path) == decode(plain));
}
