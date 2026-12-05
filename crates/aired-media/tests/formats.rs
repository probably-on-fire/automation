//! The formats added on 2026-12-05 (Task 13): MPEG audio inside WAV, plain MPEG layer II,
//! AIFF and AIFF-C, Apple Lossless in MP4 and CAF, Microsoft and IMA ADPCM, and Ogg Opus. Each
//! gets what `tests/decode.rs` and `tests/analyze.rs` check of the older formats, plus what is
//! particular to it. The fixtures are made by `scripts/make-fixtures.sh` from the same tone.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use aired_media::{CueSource, Decoder, MediaError, PROGRAM_RATE, Shape, analyze, decode_all, tone};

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
/// The tone's first frame over -20 dBFS at 48 kHz (see `onset_lands_on_the_right_frame` in
/// `tests/decode.rs`).
const ONSET: usize = 12_002;
/// An MP3 encoder's own delay (LAME: 576 samples at 44.1 kHz, 627 frames at 48 kHz). An MP3
/// inside a WAV file has no LAME tag to say so, so it stays: the tone starts this much late.
const LAME_DELAY_AT_48K: usize = 627;

struct Format {
    name: &'static str,
    rate: u32,
    channels: u16,
    /// Where the tone starts at 48 kHz, and how far off it may be: 1 frame where the path is
    /// lossless, 1 ms where a lossy codec smears the attack.
    onset: usize,
    tolerance: usize,
}

const fn format(name: &'static str, rate: u32, channels: u16, onset: usize, tolerance: usize) -> Format {
    Format { name, rate, channels, onset, tolerance }
}

const FORMATS: [Format; 11] = [
    format("tone-48k-stereo-mp2.wav", 48_000, 2, ONSET, 48),
    format("tone-48k-stereo-mp2-cart.wav", 48_000, 2, ONSET, 48),
    format("tone-44k-stereo-mp3.wav", 44_100, 2, ONSET + LAME_DELAY_AT_48K, 48),
    format("tone-48k-stereo.mp2", 48_000, 2, ONSET, 48),
    format("tone-22k-mono.aiff", 22_050, 1, ONSET, 1),
    format("tone-16k-mono-sowt.aifc", 16_000, 1, ONSET, 1),
    format("tone-22k-stereo-alac.m4a", 22_050, 2, ONSET, 1),
    format("tone-22k-mono-alac.caf", 22_050, 1, ONSET, 1),
    format("tone-22k-stereo-msadpcm.wav", 22_050, 2, ONSET, 48),
    format("tone-22k-stereo-imaadpcm.wav", 22_050, 2, ONSET, 48),
    format("tone-48k-stereo.opus", 48_000, 2, ONSET, 48),
];

fn committed(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio").join(name)
}

/// Runs `f` on its own thread and fails the test if it takes longer than 10 s or panics.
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

/// Amplitude at `freq` (Goertzel) of one channel of interleaved samples.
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

/// First frame where either channel's magnitude exceeds `threshold`.
fn onset(samples: &[f32], channels: usize, threshold: f32) -> usize {
    samples.chunks_exact(channels).position(|f| f.iter().any(|x| x.abs() > threshold)).expect("no onset")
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

/// 480 frames from `n` on, reading after `skip_to(n)`.
fn after_skip(path: PathBuf, n: u64) -> Vec<f32> {
    within_10s(move || {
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
    })
}

#[test]
fn every_format_decodes_to_48k_stereo_at_the_right_length_and_level() {
    let rate = PROGRAM_RATE as usize;
    let source = tone(PROGRAM_RATE, 1, SHAPE);
    let want = goertzel(middle_second(&source, 1, rate), 1, 0, rate as f64, 1000.0);
    for f in FORMATS {
        let d = Decoder::open(&committed(f.name)).unwrap_or_else(|e| panic!("{}: {e}", f.name));
        assert_eq!((d.source_rate(), d.source_channels()), (f.rate, f.channels), "{}", f.name);
        let out = decode(committed(f.name));
        assert_eq!(out.len() % 2, 0, "{}: not whole stereo frames", f.name);
        let frames = out.len() / 2;
        assert!(frames.abs_diff(FRAMES_2S) <= FRAMES_30MS, "{}: {frames} frames, want 2 s ± 30 ms", f.name);
        for ch in 0..2 {
            let got = goertzel(middle_second(&out, 2, rate), 2, ch, rate as f64, 1000.0);
            let db = 20.0 * (got / want).log10();
            assert!(db.abs() <= 1.0, "{} channel {ch}: {db:+.2} dB from the source", f.name);
        }
        if f.channels == 1 {
            assert!(out.chunks_exact(2).all(|p| p[0] == p[1]), "{}: mono is not on both channels alike", f.name);
        }
    }
}

/// The containers that say exactly how long the audio is are taken at their word: the WAV
/// `fact` chunk (MPEG, ADPCM), the AIFF sound chunk, the MP4 track, the Ogg last granule.
#[test]
fn exact_lengths() {
    for (name, frames) in [
        ("tone-48k-stereo-mp2.wav", 96_000),
        // The fact chunk counts the encoder's delay too: 89 305 frames at 44.1 kHz.
        ("tone-44k-stereo-mp3.wav", 97_203),
        // 44 099 frames at 22.05 kHz (the tone rounds to whole frames at each rate).
        ("tone-22k-mono.aiff", 95_998),
        ("tone-16k-mono-sowt.aifc", 96_000),
        ("tone-22k-stereo-alac.m4a", 95_998),
        ("tone-22k-mono-alac.caf", 95_998),
        ("tone-22k-stereo-msadpcm.wav", 95_998),
        ("tone-22k-stereo-imaadpcm.wav", 95_998),
        ("tone-48k-stereo.opus", 96_000),
    ] {
        assert_eq!(decode(committed(name)).len() / 2, frames, "{name}");
    }
}

#[test]
fn onset_lands_on_the_right_frame() {
    for f in FORMATS {
        let got = onset(&decode(committed(f.name)), 2, 0.1);
        assert!(got.abs_diff(f.onset) <= f.tolerance, "{}: onset at frame {got}, want {} ± {}", f.name, f.onset, f.tolerance);
    }
}

#[test]
fn read_sizes_and_skip_to_are_bit_exact() {
    for f in FORMATS {
        let whole = decode(committed(f.name));
        let pieces = read_in_rotation(committed(f.name), &[1, 441, 480, 4096]);
        assert!(whole == pieces, "{}: read sizes changed the output", f.name);
        let last = (whole.len() / 2) as u64;
        for n in [0, 1, 479, 48_000, last - 1] {
            let from = n as usize * 2;
            let want = &whole[from..(from + 480 * 2).min(whole.len())];
            assert!(after_skip(committed(f.name), n) == want, "{}: 480 frames after skip_to({n}) differ", f.name);
        }
    }
}

#[test]
fn analysis_accepts_and_counts_what_the_decoder_delivers() {
    for f in FORMATS {
        let samples = decode(committed(f.name));
        let a = analyze(&committed(f.name)).unwrap_or_else(|e| panic!("{}: {e}", f.name));
        assert_eq!(a.frames, (samples.len() / 2) as u64, "{}", f.name);
        assert!(a.cue_in <= a.segue_at && a.segue_at <= a.cue_out && a.cue_out <= a.frames, "{}: {a:?}", f.name);
        assert!(a.loudness_lufs.is_finite(), "{}", f.name);
    }
}

/// A file cut to 60 % of its bytes, and one with 200 bytes of 0xff in the middle: never a
/// panic or a hang, and a cut file is never accepted (but a plain MP2 file, which says nothing
/// of its length: it decodes to what is there).
#[test]
fn cut_or_damaged_files_never_panic_or_hang() {
    let dir = tempfile::tempdir().unwrap();
    for f in FORMATS {
        let bytes = std::fs::read(committed(f.name)).unwrap();
        let cut = dir.path().join(format!("cut-{}", f.name));
        std::fs::write(&cut, &bytes[..bytes.len() * 6 / 10]).unwrap();
        let (c1, c2) = (cut.clone(), cut.clone());
        let decoded = within_10s(move || decode_all(&c1));
        let analysed = within_10s(move || analyze(&c2));
        if f.name.ends_with(".mp2") {
            assert!(decoded.unwrap().len() / 2 < FRAMES_2S * 7 / 10, "{}", f.name);
        } else {
            assert!(analysed.is_err(), "{}: a cut file was accepted", f.name);
        }

        let mut damaged = bytes.clone();
        let at = damaged.len() * 2 / 5;
        damaged[at..at + 200].fill(0xff);
        let path = dir.path().join(format!("damaged-{}", f.name));
        std::fs::write(&path, &damaged).unwrap();
        let (p1, p2, p3) = (path.clone(), path.clone(), path);
        let _ = within_10s(move || decode_all(&p1));
        let _ = within_10s(move || analyze(&p2));
        // Reading in odd sizes reaches the same end (or error) without a panic.
        let _ = within_10s(move || {
            let Ok(mut d) = Decoder::open(&p3) else { return };
            let mut out = Vec::new();
            for n in [1, 441, 4096].iter().cycle().take(10_000) {
                out.clear();
                if !d.read(&mut out, *n).is_ok_and(|k| k > 0) {
                    break;
                }
            }
        });
    }
}

/// Byte offset of a RIFF chunk's header.
fn chunk_at(bytes: &[u8], id: &[u8; 4]) -> usize {
    let mut pos = 12;
    loop {
        if &bytes[pos..pos + 4] == id {
            return pos;
        }
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8 + size + (size & 1);
    }
}

fn set_u32(bytes: &mut [u8], at: usize, v: u32) {
    bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// An AES46 cart chunk (2 048 bytes) carrying `timers`, put in just before `data`.
fn with_cart(wav: &[u8], timers: &[(&[u8; 4], u32)]) -> Vec<u8> {
    let mut cart = vec![0u8; 2048];
    cart[..4].copy_from_slice(b"0101");
    for (i, (id, v)) in timers.iter().enumerate() {
        cart[684 + i * 8..688 + i * 8].copy_from_slice(*id);
        cart[688 + i * 8..692 + i * 8].copy_from_slice(&v.to_le_bytes());
    }
    let at = chunk_at(wav, b"data");
    let mut out = wav[..at].to_vec();
    out.extend_from_slice(b"cart");
    out.extend_from_slice(&2048u32.to_le_bytes());
    out.extend_from_slice(&cart);
    out.extend_from_slice(&wav[at..]);
    let riff = (out.len() - 8) as u32;
    set_u32(&mut out, 4, riff);
    out
}

#[test]
fn mpeg_in_wav_cart_timers_are_honoured() {
    let a = analyze(&committed("tone-48k-stereo-mp2-cart.wav")).unwrap();
    assert_eq!((a.cue_source, a.segue_at, a.intro_end), (CueSource::Cart, 80_000, Some(24_000)));
    // The cart chunk changes nothing in the audio.
    assert!(decode(committed("tone-48k-stereo-mp2-cart.wav")) == decode(committed("tone-48k-stereo-mp2.wav")));
}

/// Cart timers count frames at the fmt chunk's rate (44.1 kHz here), and are scaled to 48 kHz.
#[test]
fn mpeg_in_wav_cart_timers_scale_from_the_fmt_rate() {
    let dir = tempfile::tempdir().unwrap();
    let wav = std::fs::read(committed("tone-44k-stereo-mp3.wav")).unwrap();
    let path = dir.path().join("cart.wav");
    std::fs::write(&path, with_cart(&wav, &[(b"SEGs", 66_150), (b"INTe", 22_050)])).unwrap();
    let a = analyze(&path).unwrap();
    assert_eq!((a.cue_source, a.segue_at, a.intro_end), (CueSource::Cart, 72_000, Some(24_000)));
    assert!(decode(path) == decode(committed("tone-44k-stereo-mp3.wav")));
}

#[test]
fn mpeg_in_wav_hostile_sizes() {
    let dir = tempfile::tempdir().unwrap();
    let good = std::fs::read(committed("tone-48k-stereo-mp2.wav")).unwrap();
    let whole = decode(committed("tone-48k-stereo-mp2.wav"));
    let data = chunk_at(&good, b"data");
    let fact = chunk_at(&good, b"fact");
    let fmt = chunk_at(&good, b"fmt ");
    let write = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };

    // A data size of 0 or 0xFFFFFFFF (unknown when written): to the end of the file.
    for size in [0, u32::MAX] {
        let mut b = good.clone();
        set_u32(&mut b, data + 4, size);
        let path = write("size.wav", &b);
        assert!(decode(path.clone()) == whole, "data size {size}");
        analyze(&path).unwrap_or_else(|e| panic!("data size {size}: {e}"));
    }
    // A data size past the end: what is there plays, but the file is not accepted.
    let mut b = good.clone();
    set_u32(&mut b, data + 4, 10_000_000);
    let path = write("size.wav", &b);
    assert!(decode(path.clone()) == whole);
    let why = analyze(&path).unwrap_err().to_string();
    assert!(why.contains("truncated"), "{why}");

    // A fact of 0 is no fact: everything decoded is kept (the encoder's padding too). A fact
    // saying more than there is, as a remuxer writes it (whole frames, here far more), keeps
    // the same; the file is whole, and accepted.
    let mut b = good.clone();
    set_u32(&mut b, fact + 8, 0);
    let longer = decode(write("fact-0.wav", &b));
    assert!(longer.len() > whole.len() && longer[..whole.len()] == whole[..]);
    for n in [96_768, u32::MAX] {
        let mut b = good.clone();
        set_u32(&mut b, fact + 8, n);
        let path = write("fact-big.wav", &b);
        assert!(decode(path.clone()) == longer, "fact {n}");
        assert_eq!(analyze(&path).unwrap().frames, (longer.len() / 2) as u64, "fact {n}");
    }

    // The fmt chunk naming another rate, channel count or layer than the stream holds.
    for (what, at, bytes) in [
        ("rate", fmt + 12, 44_100u32.to_le_bytes().to_vec()),
        ("channels", fmt + 10, 1u16.to_le_bytes().to_vec()),
        ("layer", fmt + 8, 0x55u16.to_le_bytes().to_vec()),
    ] {
        let mut b = good.clone();
        b[at..at + bytes.len()].copy_from_slice(&bytes);
        let path = write("fmt.wav", &b);
        let result = within_10s(move || decode_all(&path));
        assert!(matches!(result, Err(MediaError::Rejected(_))), "{what}: {result:?}");
    }

    // A chunk before data running past the end of the file.
    let mut b = good.clone();
    set_u32(&mut b, fact + 4, u32::MAX - 16);
    let path = write("fact-size.wav", &b);
    assert!(matches!(Decoder::open(&path), Err(MediaError::Rejected(_))));

    // Garbage where the MPEG frames should be.
    let mut b = good.clone();
    b[data + 8..].iter_mut().enumerate().for_each(|(i, x)| *x = (i * 7 % 251) as u8);
    let path = write("garbage.wav", &b);
    let result = within_10s(move || analyze(&path));
    assert!(result.is_err(), "{result:?}");
}

/// Opus decoding is libopus's float decoder: the same packets give the same samples every
/// time, whatever the read sizes, and under either file name.
#[test]
fn opus_decodes_the_same_every_time() {
    let first = decode(committed("tone-48k-stereo.opus"));
    let second = decode(committed("tone-48k-stereo.opus"));
    assert!(first == second, "two decodes differ");
    assert!(read_in_rotation(committed("tone-48k-stereo.opus"), &[7, 960, 1, 5000]) == first);
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("tone.ogg");
    std::fs::copy(committed("tone-48k-stereo.opus"), &ogg).unwrap();
    assert!(decode(ogg) == first, "Opus under an .ogg name decodes differently");
}

/// Vorbis under an .opus name: the content decides, not the name.
#[test]
fn vorbis_under_an_opus_name_decodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.opus");
    std::fs::copy(committed("tone-48k-stereo.ogg"), &path).unwrap();
    assert!(decode(path) == decode(committed("tone-48k-stereo.ogg")));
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

/// The length in bytes of the Ogg page at `at`.
fn ogg_page_len(bytes: &[u8], at: usize) -> usize {
    let segments = bytes[at + 26] as usize;
    27 + segments + bytes[at + 27..at + 27 + segments].iter().map(|&s| s as usize).sum::<usize>()
}

fn refresh_crc(bytes: &mut [u8], at: usize) {
    let len = ogg_page_len(bytes, at);
    bytes[at + 22..at + 26].fill(0);
    let crc = ogg_crc(&bytes[at..at + len]);
    bytes[at + 22..at + 26].copy_from_slice(&crc.to_le_bytes());
}

/// The pre-skip comes off the front: 480 more of it give the same samples, 480 frames on.
#[test]
fn opus_pre_skip_is_trimmed() {
    let mut bytes = std::fs::read(committed("tone-48k-stereo.opus")).unwrap();
    let head = bytes.windows(8).position(|w| w == b"OpusHead").unwrap();
    let pre_skip = u16::from_le_bytes([bytes[head + 10], bytes[head + 11]]);
    assert!(pre_skip > 0, "the encoder wrote no pre-skip");
    bytes[head + 10..head + 12].copy_from_slice(&(pre_skip + 480).to_le_bytes());
    refresh_crc(&mut bytes, 0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("skip.opus");
    std::fs::write(&path, &bytes).unwrap();
    let whole = decode(committed("tone-48k-stereo.opus"));
    let later = decode(path.clone());
    assert_eq!(later.len(), whole.len() - 480 * 2);
    assert!(later[..] == whole[480 * 2..], "a longer pre-skip changed more than the start");
    assert_eq!(analyze(&path).unwrap().frames, 96_000 - 480);
}

/// A page whose checksum fails is skipped by the Ogg reader; the stream then comes out shorter
/// than its last granule says, and is not accepted. A file without its last page cannot say
/// where it ends, and is not accepted either.
#[test]
fn opus_with_a_bad_page_or_no_last_page_is_rejected() {
    let good = std::fs::read(committed("tone-48k-stereo.opus")).unwrap();
    let mut pages = vec![0];
    while let Some(&at) = pages.last().filter(|&&at| at < good.len()) {
        pages.push(at + ogg_page_len(&good, at));
    }
    assert!(pages.len() > 4, "{} pages", pages.len());
    let dir = tempfile::tempdir().unwrap();

    let mut bad = good.clone();
    let middle = pages[pages.len() / 2];
    let last_byte = middle + ogg_page_len(&bad, middle) - 1;
    bad[last_byte] ^= 0x55;
    let path = dir.path().join("crc.opus");
    std::fs::write(&path, &bad).unwrap();
    let why = analyze(&path).unwrap_err().to_string();
    assert!(why.contains("truncated"), "{why}");

    let cut = dir.path().join("cut.opus");
    std::fs::write(&cut, &good[..pages[pages.len() - 2]]).unwrap();
    let why = analyze(&cut).unwrap_err().to_string();
    assert!(why.contains("end is unknown"), "{why}");
    // The decoder still plays what is there.
    assert!(decode(cut).len() / 2 > FRAMES_2S / 2);
}

/// Symphonia's ALAC decoder allocates the configuration's frame length before checking it.
#[test]
fn alac_with_a_huge_frame_length_is_rejected() {
    let mut bytes = std::fs::read(committed("tone-22k-mono-alac.caf")).unwrap();
    let kuki = bytes.windows(4).position(|w| w == b"kuki").unwrap();
    // The cookie: 'frma' atom (12 bytes), 'alac' atom header (12), then the configuration,
    // whose first field is the frame length.
    let config = kuki + 12 + 24;
    assert_eq!(u32::from_be_bytes(bytes[config..config + 4].try_into().unwrap()), 4096);
    bytes[config..config + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge.caf");
    std::fs::write(&path, &bytes).unwrap();
    assert!(matches!(Decoder::open(&path), Err(MediaError::Rejected(why)) if why.contains("frame length")));
}

/// A CAF magic cookie or packet table saying it is bigger than the file: refused before
/// Symphonia allocates for it.
#[test]
fn caf_with_hostile_chunk_sizes_is_rejected() {
    let good = std::fs::read(committed("tone-22k-mono-alac.caf")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (chunk, size) in [(b"kuki", 1u64 << 40), (b"pakt", 1 << 40)] {
        let at = good.windows(4).position(|w| w == chunk).unwrap();
        let mut b = good.clone();
        b[at + 4..at + 12].copy_from_slice(&size.to_be_bytes());
        let path = dir.path().join("hostile.caf");
        std::fs::write(&path, &b).unwrap();
        let why = analyze(&path).unwrap_err().to_string();
        assert!(why.contains("malformed file"), "{}: {why}", String::from_utf8_lossy(chunk));
    }
    // A packet table listing more packets than it has room for.
    let at = good.windows(4).position(|w| w == b"pakt").unwrap();
    let mut b = good.clone();
    b[at + 12..at + 20].copy_from_slice(&(1i64 << 40).to_be_bytes());
    let path = dir.path().join("packets.caf");
    std::fs::write(&path, &b).unwrap();
    assert!(matches!(Decoder::open(&path), Err(MediaError::Rejected(_))));
}

/// Writes `bytes` to `name` in `dir` and gives the path.
fn write_in(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// An ALAC element header claiming a partial frame of 2³² - 1 samples, stored uncompressed:
/// Symphonia's ALAC decoder slices its 4 096-sample output to that count and panics. The panic
/// is caught: the decoder fails at that frame (here the first), the error repeats on every
/// later read, and analysis rejects the file.
#[test]
fn alac_partial_frame_longer_than_the_frame_fails_the_decoder_without_a_panic() {
    let mut bytes = std::fs::read(committed("tone-22k-mono-alac.caf")).unwrap();
    // 'data', its i64 size and the 4-byte edit count, then the first packet.
    let first = bytes.windows(4).position(|w| w == b"data").unwrap() + 16;
    // Bits, most significant first: element tag SCE (3 bits, 0), instance (4), unused (12),
    // partial frame 1, shift 00, uncompressed 1, then the partial frame's 32-bit sample count.
    let element = [0x00, 0x00, 0b0001_0011, 0xff, 0xff, 0xff, 0xfe];
    bytes[first..first + element.len()].copy_from_slice(&element);
    let dir = tempfile::tempdir().unwrap();
    let path = write_in(&dir, "partial.caf", &bytes);

    let p = path.clone();
    let (first_read, second_read, samples) = within_10s(move || {
        let mut d = Decoder::open(&p).unwrap();
        let mut out = Vec::new();
        let first = d.read(&mut out, 4096);
        let second = d.read(&mut out, 4096);
        (first.map_err(|e| e.to_string()), second.map_err(|e| e.to_string()), out.len())
    });
    assert_eq!(samples, 0, "samples came out of a packet that failed");
    let why = first_read.unwrap_err();
    assert!(why.contains("panicked"), "{why}");
    assert_eq!(second_read.unwrap_err(), why, "the failure does not repeat");
    let p = path.clone();
    let analysed = within_10s(move || analyze(&p)).map_err(|e| e.to_string());
    assert!(analysed.as_ref().is_err_and(|m| m.contains("panicked")), "{analysed:?}");
}

/// Every audio page of an Opus file overwritten with garbage, its checksum made valid again,
/// so the Ogg reader hands the garbage to libopus: no crash, the same result on every decode,
/// and analysis does not accept the file.
#[test]
fn opus_garbage_with_valid_page_checksums_is_handled_the_same_every_time() {
    let mut bytes = std::fs::read(committed("tone-48k-stereo.opus")).unwrap();
    let mut pages = vec![0];
    while let Some(&at) = pages.last().filter(|&&at| at < bytes.len()) {
        pages.push(at + ogg_page_len(&bytes, at));
    }
    pages.pop();
    // Pages 0 and 1 are the OpusHead and OpusTags headers.
    for &at in &pages[2..] {
        let segments = bytes[at + 26] as usize;
        let body = at + 27 + segments;
        let end = at + ogg_page_len(&bytes, at);
        for (i, b) in bytes[body..end].iter_mut().enumerate() {
            *b = (i * 7 % 251) as u8 ^ 0x5a;
        }
        refresh_crc(&mut bytes, at);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = write_in(&dir, "garbage.opus", &bytes);
    let run = |path: PathBuf| within_10s(move || format!("{:?}", decode_all(&path).map(|s| s.iter().map(|x| x.to_bits()).collect::<Vec<_>>())));
    let first = run(path.clone());
    assert_eq!(run(path.clone()), first, "two decodes of the same garbage differ");
    let p = path.clone();
    let analysed = within_10s(move || analyze(&p));
    assert!(analysed.is_err(), "garbage Opus was accepted: {analysed:?}");
}

/// MPEG audio in a WAV file whose data chunk starts with a LAME/Xing tag (a converter that
/// kept the MP3 file whole): Symphonia trims the encoder delay and padding from the tag, so
/// it plays exactly as the MP3 file does.
#[test]
fn mpeg_in_wav_with_a_lame_tag_plays_as_the_mp3_file() {
    let mp3 = std::fs::read(committed("tone-44k-stereo.mp3")).unwrap();
    // Leave out the ID3v2 tag in front (size: four 7-bit bytes, then the 10-byte header).
    let id3 = if &mp3[..3] == b"ID3" {
        10 + mp3[6..10].iter().fold(0usize, |n, &b| (n << 7) | usize::from(b & 0x7f))
    } else {
        0
    };
    let frames = &mp3[id3..];
    assert_eq!(frames[0], 0xff, "no frame sync after the ID3 tag");
    assert!(frames[..512].windows(4).any(|w| w == b"Xing" || w == b"Info"), "the fixture has no Xing/LAME tag");
    let mut wav = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&0x55u16.to_le_bytes()); // MPEGLAYER3
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&44_100u32.to_le_bytes());
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&0u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    wav.extend_from_slice(frames);
    if frames.len() % 2 == 1 {
        wav.push(0);
    }
    let riff = (wav.len() - 8) as u32;
    set_u32(&mut wav, 4, riff);
    let dir = tempfile::tempdir().unwrap();
    let path = write_in(&dir, "lame.wav", &wav);
    let want = decode(committed("tone-44k-stereo.mp3"));
    let got = decode(path.clone());
    assert_eq!(got.len(), want.len());
    assert!(got == want, "MPEG in WAV with a LAME tag decodes differently from the MP3 file");
    assert_eq!(analyze(&path).unwrap().frames, (want.len() / 2) as u64);
}

/// An ADPCM WAV file whose fact chunk says more samples than its blocks hold: what the blocks
/// hold plays (the last block's padding too, as nothing says where it ends; the resampler's
/// last few milliseconds differ, as more input follows them), and the file is not accepted,
/// since it is shorter than it says.
#[test]
fn adpcm_with_a_fact_larger_than_its_blocks() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["tone-22k-stereo-msadpcm.wav", "tone-22k-stereo-imaadpcm.wav"] {
        let good = std::fs::read(committed(name)).unwrap();
        let whole = decode(committed(name));
        let fact = chunk_at(&good, b"fact");
        let says = u32::from_le_bytes(good[fact + 8..fact + 12].try_into().unwrap());
        let mut b = good.clone();
        set_u32(&mut b, fact + 8, says + 100_000);
        let path = write_in(&dir, name, &b);
        let got = decode(path.clone());
        let same = whole.len() - 480 * 2;
        assert!(got.len() >= whole.len() && got[..same] == whole[..same], "{name}: the real samples changed");
        assert!(got.len() - whole.len() < 48 * 2 * 100, "{name}: {} frames more than the fact said", (got.len() - whole.len()) / 2);
        let p = path.clone();
        let analysed = within_10s(move || analyze(&p));
        assert!(analysed.is_err(), "{name}: a file shorter than its fact was accepted: {analysed:?}");
    }
}

/// Hostile AIFF headers through the decoder (pre-flight does not look at AIFF): sizes past the
/// end of the file, a chunk size of 0xFFFFFFFF, no channels. Never a panic or a hang, and
/// never accepted. A sample count of 2³² - 1 in the COMM chunk is not used: the sound chunk's
/// size says how much there is, so that file plays as the good one.
#[test]
fn hostile_aiff_through_the_decoder() {
    let good = std::fs::read(committed("tone-22k-mono.aiff")).unwrap();
    let at = |id: &[u8; 4]| good.windows(4).position(|w| w == id).unwrap();
    let (comm, ssnd) = (at(b"COMM"), at(b"SSND"));
    let dir = tempfile::tempdir().unwrap();
    let cases: [(&str, usize, Vec<u8>); 4] = [
        ("SSND size past the end", ssnd + 4, 0x7fff_fff0u32.to_be_bytes().to_vec()),
        ("SSND size 0xFFFFFFFF", ssnd + 4, u32::MAX.to_be_bytes().to_vec()),
        ("COMM size 0xFFFFFFFF", comm + 4, u32::MAX.to_be_bytes().to_vec()),
        ("COMM channels 0", comm + 8, 0u16.to_be_bytes().to_vec()),
    ];
    for (what, offset, value) in cases {
        let mut b = good.clone();
        b[offset..offset + value.len()].copy_from_slice(&value);
        let path = write_in(&dir, "hostile.aiff", &b);
        let p = path.clone();
        let _ = within_10s(move || decode_all(&p));
        let p = path.clone();
        let analysed = within_10s(move || analyze(&p));
        assert!(analysed.is_err(), "{what}: accepted: {analysed:?}");
    }
    let mut b = good.clone();
    b[comm + 10..comm + 14].copy_from_slice(&u32::MAX.to_be_bytes());
    let path = write_in(&dir, "count.aiff", &b);
    assert!(decode(path) == decode(committed("tone-22k-mono.aiff")));
}

/// RFC 7845 §4.5: a first audio page whose granule position is less than the samples it holds
/// says the stream starts that many samples into them, which is only valid on a page that ends
/// the stream (libopusfile refuses it on any other). Aired does not apply such a trim: the
/// audio plays as it is, the same every time, and the file is not accepted.
#[test]
fn opus_first_page_granule_short_of_its_samples_is_not_accepted() {
    let mut bytes = std::fs::read(committed("tone-48k-stereo.opus")).unwrap();
    let mut pages = vec![0];
    while let Some(&at) = pages.last().filter(|&&at| at < bytes.len()) {
        pages.push(at + ogg_page_len(&bytes, at));
    }
    pages.pop();
    let first_audio = pages[2];
    let granule = u64::from_le_bytes(bytes[first_audio + 6..first_audio + 14].try_into().unwrap());
    assert!(granule > 480);
    bytes[first_audio + 6..first_audio + 14].copy_from_slice(&(granule - 480).to_le_bytes());
    refresh_crc(&mut bytes, first_audio);
    let dir = tempfile::tempdir().unwrap();
    let path = write_in(&dir, "trimmed.opus", &bytes);
    assert!(decode(path.clone()) == decode(committed("tone-48k-stereo.opus")));
    let why = analyze(&path).unwrap_err().to_string();
    assert!(why.contains("starts 480 samples in"), "{why}");
    // The untouched file has no such start.
    analyze(&committed("tone-48k-stereo.opus")).unwrap();
}

/// The packets of an Ogg stream, in order (the stream must have one logical stream).
fn ogg_packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    let (mut packets, mut current, mut at) = (Vec::new(), Vec::new(), 0);
    while at < bytes.len() {
        let segments = bytes[at + 26] as usize;
        let mut body = at + 27 + segments;
        for &lace in &bytes[at + 27..at + 27 + segments] {
            current.extend_from_slice(&bytes[body..body + lace as usize]);
            body += lace as usize;
            if lace < 255 {
                packets.push(std::mem::take(&mut current));
            }
        }
        at += ogg_page_len(bytes, at);
    }
    packets
}

/// One Ogg page holding whole `packets`, its checksum set.
fn ogg_page(flags: u8, granule: u64, sequence: u32, packets: &[Vec<u8>]) -> Vec<u8> {
    let mut lacing = Vec::new();
    for p in packets {
        lacing.extend(std::iter::repeat_n(255u8, p.len() / 255));
        lacing.push((p.len() % 255) as u8);
    }
    assert!(lacing.len() <= 255, "too many segments for one page");
    let mut page = b"OggS\0".to_vec();
    page.push(flags);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&0x4149_5245u32.to_le_bytes());
    page.extend_from_slice(&sequence.to_le_bytes());
    page.extend_from_slice(&[0; 4]);
    page.push(lacing.len() as u8);
    page.extend_from_slice(&lacing);
    for p in packets {
        page.extend_from_slice(p);
    }
    refresh_crc(&mut page, 0);
    page
}

/// RFC 7845 §4.5: a stream whose only audio page ends it, with a granule short of the samples
/// on it, is end trimming and valid. A 0.5 s file built here from the fixture's packets: its
/// length is the granule less the pre-skip, analysis accepts it, and read sizes do not matter.
#[test]
fn single_page_opus_with_end_trimming_is_accepted() {
    let good = std::fs::read(committed("tone-48k-stereo.opus")).unwrap();
    let packets = ogg_packets(&good);
    let head = &packets[0];
    let pre_skip = u64::from(u16::from_le_bytes([head[10], head[11]]));
    // 25 packets of 20 ms: 24 000 samples on the page; the granule ends the stream 312 sooner.
    let audio = &packets[2..27];
    assert!(audio.iter().all(|p| p[0] >> 3 == 31 && p[0] & 3 == 0), "the fixture's packets are not single 20 ms CELT frames");
    let granule = 24_000 - 312;
    let mut file = ogg_page(0x02, 0, 0, &packets[..1]);
    file.extend(ogg_page(0, 0, 1, &packets[1..2]));
    file.extend(ogg_page(0x04, granule, 2, audio));
    let dir = tempfile::tempdir().unwrap();
    let path = write_in(&dir, "single.opus", &file);
    let want = (granule - pre_skip) as usize;
    let whole = decode(path.clone());
    assert_eq!(whole.len() / 2, want);
    let a = analyze(&path).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(a.frames, want as u64);
    assert!(read_in_rotation(path.clone(), &[1, 441, 960, 4096]) == whole, "read sizes changed the output");
    assert!(after_skip(path.clone(), 10_000) == whole[20_000..20_000 + 960], "skip_to changed the output");
    // The same audio as the fixture's start.
    let fixture = decode(committed("tone-48k-stereo.opus"));
    assert!(whole[..want * 2 - 960 * 2] == fixture[..want * 2 - 960 * 2]);
}
