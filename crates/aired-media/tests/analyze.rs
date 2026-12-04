use std::f64::consts::TAU;
use std::path::{Path, PathBuf};

use aired_media::{
    Analysis, CueSource, MediaError, PROGRAM_RATE, SEGUE_MAX_BEFORE_END_MS, Shape, analyze, decode_all, play_gain,
    tone, write_wav_i16, write_wav_with_cart,
};

const RATE: u32 = PROGRAM_RATE;
/// 1 ms at 48 kHz.
const MS: u64 = 48;

fn shape(lead_silence_ms: u32, body_ms: u32, fade_out_ms: u32, tail_silence_ms: u32) -> Shape {
    Shape { lead_silence_ms, body_ms, fade_out_ms, tail_silence_ms, freq_hz: 1000.0, level_dbfs: -6.0 }
}

fn committed(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio").join(name)
}

fn wav(dir: &Path, name: &str, rate: u32, samples: &[f32]) -> PathBuf {
    let path = dir.join(name);
    write_wav_i16(&path, rate, 2, samples).unwrap();
    path
}

fn cart_wav(dir: &Path, name: &str, rate: u32, samples: &[f32], timers: &[([u8; 4], u32)]) -> PathBuf {
    let path = dir.join(name);
    write_wav_with_cart(&path, rate, 2, samples, timers).unwrap();
    path
}

fn assert_invariants(a: &Analysis) {
    assert!(a.cue_in < a.segue_at, "cue_in {} < segue_at {}", a.cue_in, a.segue_at);
    assert!(a.segue_at <= a.cue_out, "segue_at {} <= cue_out {}", a.segue_at, a.cue_out);
    assert!(a.cue_out <= a.frames, "cue_out {} <= frames {}", a.cue_out, a.frames);
    assert!(a.loudness_lufs.is_finite(), "loudness {}", a.loudness_lufs);
    if let Some(intro) = a.intro_end {
        assert!(a.cue_in <= intro && intro <= a.cue_out, "intro_end {intro} outside cue_in..=cue_out");
    }
}

fn near(actual: u64, expected: u64, tolerance: u64) -> bool {
    actual.abs_diff(expected) <= tolerance
}

fn rejected(result: Result<Analysis, MediaError>) -> String {
    match result {
        Err(MediaError::Rejected(reason)) => reason,
        other => panic!("expected a rejection, got {other:?}"),
    }
}

#[test]
fn detects_cue_in_and_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(dir.path(), "a.wav", RATE, &tone(RATE, 2, shape(500, 3000, 0, 700)));
    let a = analyze(&path).unwrap();
    assert_eq!(a.frames, 4200 * MS);
    assert!(near(a.cue_in, 500 * MS, MS), "cue_in {}", a.cue_in);
    assert!(near(a.cue_out, 3500 * MS, MS), "cue_out {}", a.cue_out);
    assert_eq!(a.cue_source, CueSource::Detected);
    assert_eq!(a.intro_end, None);
    assert_invariants(&a);
}

#[test]
fn detects_segue_in_fade() {
    let dir = tempfile::tempdir().unwrap();
    let faded = analyze(&wav(dir.path(), "fade.wav", RATE, &tone(RATE, 2, shape(0, 5000, 4000, 0)))).unwrap();
    assert_invariants(&faded);
    assert!(faded.segue_at > 5000 * MS, "segue_at {} is before the fade", faded.segue_at);
    assert!(faded.segue_at < faded.cue_out, "segue_at {} not before cue_out {}", faded.segue_at, faded.cue_out);
    // 50 ms windows aligned to end at cue_out.
    assert_eq!((faded.cue_out - faded.segue_at) % 2400, 0);

    let hard = analyze(&wav(dir.path(), "hard.wav", RATE, &tone(RATE, 2, shape(0, 9000, 0, 0)))).unwrap();
    assert_invariants(&hard);
    assert_eq!(hard.segue_at, hard.cue_out);
}

#[test]
fn segue_is_capped_at_ten_seconds() {
    let cap = u64::from(SEGUE_MAX_BEFORE_END_MS) * MS;
    let dir = tempfile::tempdir().unwrap();

    // The brief's 30 s linear fade: only its last ~6.7 s are 15 dB under the body, so the
    // segue lands inside the fade and within the cap.
    let fade = analyze(&wav(dir.path(), "fade.wav", RATE, &tone(RATE, 2, shape(0, 5000, 30_000, 0)))).unwrap();
    assert_invariants(&fade);
    assert!(fade.segue_at > 5000 * MS && fade.segue_at < fade.cue_out);
    assert!(fade.cue_out - fade.segue_at <= cap);

    // A 30 s ending that is all 30 dB under the body: the quiet run is longer than the cap.
    let mut samples = tone(RATE, 2, shape(0, 5000, 0, 0));
    samples.extend(tone(RATE, 2, Shape { level_dbfs: -36.0, ..shape(0, 30_000, 0, 0) }));
    let quiet = analyze(&wav(dir.path(), "quiet.wav", RATE, &samples)).unwrap();
    assert_invariants(&quiet);
    assert_eq!(quiet.cue_out - quiet.segue_at, cap);
}

#[test]
fn cart_timers_win_over_detection() {
    let dir = tempfile::tempdir().unwrap();
    let samples = tone(RATE, 2, shape(500, 3000, 1000, 500));
    let timers = [(*b"AUDs", 12_000), (*b"INTe", 60_000), (*b"SEGs", 150_000), (*b"AUDe", 180_000)];
    let a = analyze(&cart_wav(dir.path(), "cart.wav", RATE, &samples, &timers)).unwrap();
    assert_eq!(a.frames, 5000 * MS);
    assert_eq!((a.cue_in, a.intro_end, a.segue_at, a.cue_out), (12_000, Some(60_000), 150_000, 180_000));
    assert_eq!(a.cue_source, CueSource::Cart);
    assert_invariants(&a);

    // `EOD ` stands in for `AUDe`.
    let timers = [(*b"AUDs", 12_000), (*b"SEGs", 150_000), (*b"EOD ", 181_000)];
    let a = analyze(&cart_wav(dir.path(), "eod.wav", RATE, &samples, &timers)).unwrap();
    assert_eq!(a.cue_out, 181_000);
}

#[test]
fn bad_cart_timer_falls_back_for_that_point_only() {
    let dir = tempfile::tempdir().unwrap();
    let samples = tone(RATE, 2, shape(500, 3000, 1000, 500));
    let detected = analyze(&wav(dir.path(), "plain.wav", RATE, &samples)).unwrap();
    assert_eq!(detected.cue_source, CueSource::Detected);

    // The detected segue lies in the fade, ~4.28 s in; the cart ends below put it in range.
    assert!(detected.segue_at > 4200 * MS && detected.segue_at < 210_000, "segue_at {}", detected.segue_at);

    // Segue after the end: segue alone falls back.
    let timers = [(*b"AUDs", 12_000), (*b"SEGs", 220_000), (*b"AUDe", 210_000)];
    let a = analyze(&cart_wav(dir.path(), "seg.wav", RATE, &samples, &timers)).unwrap();
    assert_invariants(&a);
    assert_eq!((a.cue_in, a.cue_out), (12_000, 210_000));
    assert_eq!(a.segue_at, detected.segue_at);
    assert_eq!(a.cue_source, CueSource::Cart);

    // End past the file's last frame: the end alone falls back.
    let timers = [(*b"AUDs", 12_000), (*b"SEGs", 150_000), (*b"AUDe", 5000 * MS as u32 + 1)];
    let a = analyze(&cart_wav(dir.path(), "end.wav", RATE, &samples, &timers)).unwrap();
    assert_invariants(&a);
    assert_eq!((a.cue_in, a.segue_at, a.cue_out), (12_000, 150_000, detected.cue_out));

    // Intro end before the start: the intro alone is dropped (nothing is detected for it).
    let timers = [(*b"AUDs", 12_000), (*b"INTe", 6_000), (*b"AUDe", 210_000)];
    let a = analyze(&cart_wav(dir.path(), "intro.wav", RATE, &samples, &timers)).unwrap();
    assert_invariants(&a);
    assert_eq!((a.cue_in, a.intro_end, a.segue_at, a.cue_out), (12_000, None, detected.segue_at, 210_000));

    // A cart end before the detected segue: the segue has nothing valid to fall back to but
    // the end itself.
    let timers = [(*b"AUDe", 190_000)];
    let a = analyze(&cart_wav(dir.path(), "early.wav", RATE, &samples, &timers)).unwrap();
    assert_invariants(&a);
    // ...and the missing start falls back to the detected start.
    assert_eq!((a.cue_in, a.segue_at, a.cue_out), (detected.cue_in, 190_000, 190_000));
}

#[test]
fn cart_span_under_100ms_falls_back_to_detection() {
    let dir = tempfile::tempdir().unwrap();
    let samples = tone(RATE, 2, shape(500, 3000, 1000, 500));
    let detected = analyze(&wav(dir.path(), "plain.wav", RATE, &samples)).unwrap();
    let frames = detected.frames as u32;
    // In order, but 10 frames long and wholly in the trailing silence.
    let timers = [(*b"AUDs", frames - 10), (*b"AUDe", frames)];
    let a = analyze(&cart_wav(dir.path(), "short.wav", RATE, &samples, &timers)).unwrap();
    assert_eq!(a, detected);
    // 4799 frames is still too short; 4800 is enough.
    let timers = [(*b"AUDs", 100_000), (*b"AUDe", 104_799)];
    let a = analyze(&cart_wav(dir.path(), "4799.wav", RATE, &samples, &timers)).unwrap();
    assert_eq!(a, detected);
    let timers = [(*b"AUDs", 100_000), (*b"AUDe", 104_800)];
    let a = analyze(&cart_wav(dir.path(), "4800.wav", RATE, &samples, &timers)).unwrap();
    assert_eq!((a.cue_in, a.cue_out, a.cue_source), (100_000, 104_800, CueSource::Cart));
}

#[test]
fn segue_threshold_is_15_db_below_loudness() {
    // A 6 s body, then 3 s held 14 dB (not quiet enough) or 16 dB (quiet) below it. The body
    // sets the integrated loudness; the relative gate leaves the tail out of it.
    let dir = tempfile::tempdir().unwrap();
    let tail_start = 6000 * MS;
    for (below_db, quiet) in [(14.0, false), (16.0, true)] {
        let mut samples = tone(RATE, 2, shape(0, 6000, 0, 0));
        samples.extend(tone(RATE, 2, Shape { level_dbfs: -6.0 - below_db, ..shape(0, 3000, 0, 0) }));
        let a = analyze(&wav(dir.path(), &format!("tail{below_db}.wav"), RATE, &samples)).unwrap();
        assert_invariants(&a);
        if quiet {
            assert!(a.segue_at >= tail_start && a.segue_at < tail_start + 2400, "{below_db} dB: segue_at {}", a.segue_at);
        } else {
            assert_eq!(a.segue_at, a.cue_out, "{below_db} dB");
        }
    }
}

#[test]
fn short_jingle_has_finite_loudness() {
    // 200 ms is under one 400 ms gating block: the loudness falls back to the mean square.
    let dir = tempfile::tempdir().unwrap();
    let jingle = analyze(&wav(dir.path(), "jingle.wav", RATE, &tone(RATE, 2, shape(0, 200, 0, 0)))).unwrap();
    let long = analyze(&wav(dir.path(), "long.wav", RATE, &tone(RATE, 2, shape(0, 5000, 0, 0)))).unwrap();
    assert_invariants(&jingle);
    assert!((jingle.loudness_lufs - long.loudness_lufs).abs() <= 1.0, "{} vs {}", jingle.loudness_lufs, long.loudness_lufs);
    let (gj, gl) = (play_gain(jingle.loudness_lufs, jingle.peak, -18.0), play_gain(long.loudness_lufs, long.peak, -18.0));
    assert!(gj < 0.5 / jingle.peak, "gain {gj} is near 1/peak");
    assert!((20.0 * (gj / gl).log10()).abs() <= 1.0, "gains {gj} vs {gl}");
}

/// A 32-bit float stereo WAV, written by hand.
fn float_wav(path: &Path, samples: &[f32]) {
    let data_len = (samples.len() * 4) as u32;
    let mut f = b"RIFF".to_vec();
    f.extend_from_slice(&(36 + data_len).to_le_bytes());
    f.extend_from_slice(b"WAVEfmt ");
    f.extend_from_slice(&16u32.to_le_bytes());
    f.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    f.extend_from_slice(&2u16.to_le_bytes());
    f.extend_from_slice(&RATE.to_le_bytes());
    f.extend_from_slice(&(RATE * 8).to_le_bytes());
    f.extend_from_slice(&8u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(b"data");
    f.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        f.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, f).unwrap();
}

#[test]
fn non_finite_sample_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let good = tone(RATE, 2, shape(0, 1000, 0, 0));
    let ok = dir.path().join("ok.wav");
    float_wav(&ok, &good);
    analyze(&ok).unwrap();
    for (name, bad) in [("nan", f32::NAN), ("inf", f32::INFINITY), ("-inf", f32::NEG_INFINITY)] {
        let mut samples = good.clone();
        samples[24_001] = bad;
        let path = dir.path().join(format!("{name}.wav"));
        float_wav(&path, &samples);
        let reason = rejected(analyze(&path));
        assert!(reason.contains("non-finite sample"), "{name}: {reason}");
    }
}

#[test]
fn cart_positions_scale_from_44k() {
    let dir = tempfile::tempdir().unwrap();
    let samples = tone(44_100, 2, shape(500, 3000, 1000, 500));
    let timers = [(*b"AUDs", 22_050), (*b"INTe", 44_100), (*b"SEGs", 132_300), (*b"AUDe", 176_400)];
    let a = analyze(&cart_wav(dir.path(), "44k.wav", 44_100, &samples, &timers)).unwrap();
    assert_eq!((a.cue_in, a.intro_end, a.segue_at, a.cue_out), (24_000, Some(48_000), 144_000, 192_000));
    assert_eq!(a.cue_source, CueSource::Cart);
    assert_invariants(&a);
}

#[test]
fn loudness_of_reference_tone() {
    // EBU Tech 3341 case 1: 20 s of 1 kHz sine at -23 dBFS on both channels reads -23.0 LUFS.
    // Measured here: -22.9936 LUFS (after 16-bit WAV quantisation).
    let dir = tempfile::tempdir().unwrap();
    let amp = 10f64.powf(-23.0 / 20.0);
    let samples: Vec<f32> = (0..20 * RATE as usize)
        .flat_map(|i| {
            let v = (amp * (TAU * 1000.0 * i as f64 / f64::from(RATE)).sin()) as f32;
            [v, v]
        })
        .collect();
    let a = analyze(&wav(dir.path(), "ref.wav", RATE, &samples)).unwrap();
    assert!((a.loudness_lufs - -23.0).abs() <= 0.2, "loudness {} LUFS", a.loudness_lufs);
    assert!((a.peak - amp as f32).abs() < 1e-3, "peak {}", a.peak);
}

#[test]
fn play_gain_never_clips() {
    let gain = play_gain(-30.0, 0.9, -18.0);
    assert!(gain <= 1.0 / 0.9, "gain {gain}");
    assert!(gain * 0.9 <= 1.0);
    // Without the peak limit it would have been +12 dB.
    assert!(gain > 1.0);
    // Turning down is never limited.
    let down = play_gain(-12.0, 0.99, -18.0);
    assert!((down - 10f32.powf(-6.0 / 20.0)).abs() < 1e-6, "gain {down}");
}

#[test]
fn play_gain_is_total() {
    // Unusable peak: unity.
    for peak in [0.0, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e-40] {
        assert_eq!(play_gain(-30.0, peak, -18.0), 1.0, "peak {peak}");
    }
    // Unusable loudness or target: unity, but never over 1/peak.
    for loudness in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(play_gain(loudness, 0.5, -18.0), 1.0, "loudness {loudness}");
        let g = play_gain(loudness, 2.0, -18.0);
        assert!(g <= 0.5 && g * 2.0 <= 1.0, "loudness {loudness}: gain {g}");
    }
    assert_eq!(play_gain(-20.0, 0.5, f64::NAN), 1.0);
    // A huge wanted gain is still capped by the peak.
    let g = play_gain(-1000.0, 0.25, -18.0);
    assert!(g <= 4.0 && g * 0.25 <= 1.0 && g > 3.99, "gain {g}");
}

#[test]
fn analysis_matches_the_decode() {
    let path = committed("tone-44k-stereo.mp3");
    let samples = decode_all(&path).unwrap();
    let a = analyze(&path).unwrap();
    assert_invariants(&a);
    assert_eq!(a.frames, (samples.len() / 2) as u64);
    let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
    assert_eq!(a.peak, peak);
    assert_eq!(a.tags.title.as_deref(), Some("Aired Test Tone"));
    assert!(near(a.cue_in, 250 * MS, 2 * MS), "cue_in {}", a.cue_in);
}

#[test]
fn every_good_fixture_analyses() {
    for name in ["tone-44k-stereo.mp3", "tone-48k-stereo.flac", "tone-44k-stereo.m4a", "tone-48k-stereo.ogg", "tone-8bit.wav"]
    {
        let a = analyze(&committed(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_invariants(&a);
        assert!(a.loudness_lufs.is_finite(), "{name}: loudness {}", a.loudness_lufs);
    }
}

#[test]
fn silent_file_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let zeros = wav(dir.path(), "zeros.wav", RATE, &vec![0.0; 2 * RATE as usize * 2]);
    rejected(analyze(&zeros));
    // Sound, but all of it under -60 dBFS.
    let faint = tone(RATE, 2, Shape { level_dbfs: -70.0, ..shape(0, 2000, 0, 0) });
    rejected(analyze(&wav(dir.path(), "faint.wav", RATE, &faint)));
}

#[test]
fn one_frame_file_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    rejected(analyze(&wav(dir.path(), "one.wav", RATE, &[0.5, 0.5])));
    // 99 ms of sound is still too short; 100 ms is enough.
    rejected(analyze(&wav(dir.path(), "99ms.wav", RATE, &vec![0.5; 2 * 99 * MS as usize])));
    analyze(&wav(dir.path(), "100ms.wav", RATE, &vec![0.5; 2 * 100 * MS as usize])).unwrap();
}

#[test]
fn truncated_file_is_rejected() {
    rejected(analyze(&committed("truncated.mp3")));

    let dir = tempfile::tempdir().unwrap();
    let path = wav(dir.path(), "cut.wav", RATE, &tone(RATE, 2, shape(0, 2000, 0, 0)));
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, &bytes[..bytes.len() * 6 / 10]).unwrap();
    rejected(analyze(&path));
}

#[test]
fn missing_file_is_an_io_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(analyze(&dir.path().join("nope.wav")), Err(MediaError::Io(_))));
}
