//! A file's own cue points besides the cart chunk: a WAV `cue ` chunk whose points are
//! labelled as the cart timers are, and tags (`CUE_IN`, `CUE_OUT`, `SEGUE`, `INTRO`, in
//! seconds). Trusted in this order: cart chunk, `cue ` chunk, tags, then detection.

use std::fs;
use std::path::{Path, PathBuf};

use aired_media::{CueSource, PROGRAM_RATE, Shape, analyze, tone, write_store_file, write_wav_i16, write_wav_with_cart};

const RATE: u32 = PROGRAM_RATE;
/// 1 ms at 48 kHz.
const MS: u64 = 48;

/// 0.5 s of silence, 3 s of tone, a 1 s fade, 0.5 s of silence: detection finds cue-in near
/// 500 ms, cue-out near 4.5 s, and a segue in the fade, so a point the file gives is easy to
/// tell from a detected one.
fn samples(rate: u32) -> Vec<f32> {
    tone(rate, 2, Shape { lead_silence_ms: 500, body_ms: 3000, fade_out_ms: 1000, tail_silence_ms: 500, freq_hz: 1000.0, level_dbfs: -6.0 })
}

fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut c = id.to_vec();
    c.extend_from_slice(&(data.len() as u32).to_le_bytes());
    c.extend_from_slice(data);
    if data.len() % 2 == 1 {
        c.push(0);
    }
    c
}

/// A `cue ` chunk and its `LIST`/`adtl` chunk of labels: (cue id, sample offset, label).
fn cue_chunks(points: &[(u32, u32, &str)]) -> Vec<u8> {
    let full: Vec<Point> = points.iter().map(|&(id, offset, label)| (id, offset, label, *b"data", 0, 0)).collect();
    cue_chunks_full(&full)
}

/// A cue point with every field: id, sample offset, label, chunk id, chunk start, block start.
type Point<'a> = (u32, u32, &'a str, [u8; 4], u32, u32);

fn cue_chunks_full(points: &[Point]) -> Vec<u8> {
    let mut cue = (points.len() as u32).to_le_bytes().to_vec();
    for &(id, offset, _, fcc, chunk_start, block_start) in points {
        for word in [id, offset] {
            cue.extend_from_slice(&word.to_le_bytes());
        }
        cue.extend_from_slice(&fcc);
        for word in [chunk_start, block_start, offset] {
            cue.extend_from_slice(&word.to_le_bytes());
        }
    }
    let mut adtl = b"adtl".to_vec();
    for &(id, _, label, ..) in points {
        let mut l = id.to_le_bytes().to_vec();
        l.extend_from_slice(label.as_bytes());
        l.push(0);
        adtl.extend(chunk(b"labl", &l));
    }
    [chunk(b"cue ", &cue), chunk(b"LIST", &adtl)].concat()
}

/// Appends chunks to a RIFF file and corrects its size field.
fn append_chunks(path: &Path, extra: &[u8]) {
    let mut bytes = fs::read(path).unwrap();
    bytes.extend_from_slice(extra);
    let riff_size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
    fs::write(path, bytes).unwrap();
}

fn plain_wav(dir: &Path, name: &str, rate: u32) -> PathBuf {
    let path = dir.join(name);
    write_wav_i16(&path, rate, 2, &samples(rate)).unwrap();
    path
}

#[test]
fn cue_chunk_labels_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = plain_wav(dir.path(), "cue.wav", RATE);
    // An unlabelled point and one with another label are passed over; the labels are matched
    // whatever their case.
    append_chunks(
        &path,
        &cue_chunks(&[
            (1, 100, "Marker 1"),
            (2, 4_800, "AUDs"),
            (3, 96_000, "segs"),
            (4, 9_000, ""),
            (5, 192_000, "AUDe"),
            (6, 48_000, "INTe"),
        ]),
    );
    let a = analyze(&path).unwrap();
    assert_eq!(a.cue_source, CueSource::CueChunk);
    assert_eq!((a.cue_in, a.segue_at, a.cue_out, a.intro_end), (4_800, 96_000, 192_000, Some(48_000)));

    // Positions count frames at the file's own rate: at 44.1 kHz, 44 100 is one second.
    let path = plain_wav(dir.path(), "cue44.wav", 44_100);
    append_chunks(&path, &cue_chunks(&[(1, 22_050, "AUDs"), (2, 176_400, "EOD ")]));
    let a = analyze(&path).unwrap();
    assert_eq!(a.cue_source, CueSource::CueChunk);
    assert_eq!((a.cue_in, a.cue_out, a.segue_at), (500 * MS, 4_000 * MS, 4_000 * MS));

    // No point labelled as a timer: detection, as before.
    let path = plain_wav(dir.path(), "none.wav", RATE);
    append_chunks(&path, &cue_chunks(&[(1, 4_800, "Verse"), (2, 96_000, "Chorus")]));
    let a = analyze(&path).unwrap();
    assert_eq!(a.cue_source, CueSource::Detected);
    assert!(a.cue_in.abs_diff(500 * MS) <= MS, "cue_in {}", a.cue_in);

    // A damaged cue chunk (a count it cannot hold, labels for points it does not have) is
    // read as far as it goes, and never panics.
    let path = plain_wav(dir.path(), "odd.wav", RATE);
    let mut cue = 1_000_000u32.to_le_bytes().to_vec();
    cue.extend_from_slice(&[7, 0, 0, 0, 0x40, 0x1f, 0, 0]);
    cue.extend_from_slice(b"data");
    cue.extend_from_slice(&[0; 8]);
    cue.extend_from_slice(&9_600u32.to_le_bytes());
    let mut adtl = b"adtl".to_vec();
    adtl.extend(chunk(b"labl", &[7, 0, 0, 0, b'A', b'U', b'D', b's', 0]));
    adtl.extend(chunk(b"labl", &[99, 0, 0, 0, b'A', b'U', b'D', b'e', 0]));
    append_chunks(&path, &[chunk(b"cue ", &cue), chunk(b"LIST", &adtl)].concat());
    let a = analyze(&path).unwrap();
    assert_eq!((a.cue_source, a.cue_in), (CueSource::CueChunk, 9_600));
}

/// An MP3 file with an ID3v2.3 tag holding the given TXXX frames (description, value).
fn mp3_with_txxx(dir: &Path, name: &str, frames: &[(&str, &str)]) -> PathBuf {
    let mut body = Vec::new();
    for (desc, value) in frames {
        let mut data = vec![0u8];
        data.extend_from_slice(desc.as_bytes());
        data.push(0);
        data.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"TXXX");
        body.extend_from_slice(&(data.len() as u32).to_be_bytes());
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(&data);
    }
    let n = body.len() as u32;
    let syncsafe = [(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f];
    let mut bytes = b"ID3\x03\x00\x00".to_vec();
    bytes.extend_from_slice(&syncsafe);
    bytes.extend_from_slice(&body);
    bytes.extend(fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio/tone-44k-stereo.mp3")).unwrap());
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn tag_cue_points_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let plain = analyze(&mp3_with_txxx(dir.path(), "plain.mp3", &[("COMMENT", "no cue points")])).unwrap();
    assert_eq!(plain.cue_source, CueSource::Detected);
    // Whole milliseconds well inside the file, so each lands on an exact 48 kHz frame.
    let ms = |part: u64| plain.frames * part / 10 / MS;
    let secs = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
    let (cin, intro, seg, cout) = (ms(1), ms(2), ms(6), ms(8));
    let path = mp3_with_txxx(
        dir.path(),
        "tagged.mp3",
        &[("CUE_IN", &secs(cin)), ("INTRO", &secs(intro)), ("segue", &secs(seg)), ("CUE_OUT", &secs(cout)), ("MOOD", "calm")],
    );
    let a = analyze(&path).unwrap();
    assert_eq!(a.cue_source, CueSource::Tags);
    assert_eq!((a.cue_in, a.intro_end, a.segue_at, a.cue_out), (cin * MS, Some(intro * MS), seg * MS, cout * MS));

    // A value that is not a time in seconds is not a cue point; the others still count.
    let path = mp3_with_txxx(dir.path(), "bad.mp3", &[("CUE_IN", "soon"), ("CUE_OUT", "-1"), ("SEGUE", &secs(seg))]);
    let a = analyze(&path).unwrap();
    assert_eq!((a.cue_source, a.segue_at), (CueSource::Tags, seg * MS));
    assert_eq!((a.cue_in, a.cue_out), (plain.cue_in, plain.cue_out));

    // The converted file keeps them (its own cart chunk then says so).
    let stored = dir.path().join("stored.wav");
    let w = write_store_file(&mp3_with_txxx(dir.path(), "t2.mp3", &[("CUE_IN", &secs(cin))]), &stored).unwrap();
    assert_eq!((w.analysis.cue_source, w.analysis.cue_in), (CueSource::Tags, cin * MS));
}

#[test]
fn cart_chunk_beats_cue_chunk_beats_tags() {
    let dir = tempfile::tempdir().unwrap();
    let cue = cue_chunks(&[(1, 9_600, "AUDs"), (2, 200_000, "AUDe")]);
    // Cart and cue chunk: the cart chunk's points are used, the cue chunk's are not mixed in.
    let path = dir.path().join("both.wav");
    write_wav_with_cart(&path, RATE, 2, &samples(RATE), &[(*b"AUDs", 4_800)]).unwrap();
    append_chunks(&path, &cue);
    let a = analyze(&path).unwrap();
    assert_eq!((a.cue_source, a.cue_in), (CueSource::Cart, 4_800));
    assert!(a.cue_out.abs_diff(4_500 * MS) <= 10 * MS, "cue_out {} is detected, not the cue chunk's", a.cue_out);

    // A cart chunk whose timers cannot be used (an end before its start) gives way to the
    // cue chunk.
    let path = dir.path().join("bad-cart.wav");
    write_wav_with_cart(&path, RATE, 2, &samples(RATE), &[(*b"AUDs", 100_000), (*b"AUDe", 50_000)]).unwrap();
    append_chunks(&path, &cue);
    let a = analyze(&path).unwrap();
    assert_eq!((a.cue_source, a.cue_in, a.cue_out), (CueSource::CueChunk, 9_600, 200_000));

    // A cart chunk with no timers at all gives way too.
    let path = dir.path().join("empty-cart.wav");
    write_wav_with_cart(&path, RATE, 2, &samples(RATE), &[]).unwrap();
    append_chunks(&path, &cue);
    assert_eq!(analyze(&path).unwrap().cue_source, CueSource::CueChunk);
}

#[test]
fn cue_points_not_counted_from_the_start_of_the_data_are_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    // A point counted from a block (compressed data), from a chunk start, or in another chunk
    // (`slnt`) does not say a frame of the audio: each is passed over, and with no usable
    // point left the next source (here detection) is used.
    for (name, fcc, chunk_start, block_start) in
        [("block.wav", *b"data", 0, 4_096), ("chunk.wav", *b"data", 44, 0), ("slnt.wav", *b"slnt", 0, 0)]
    {
        let path = plain_wav(dir.path(), name, RATE);
        append_chunks(
            &path,
            &cue_chunks_full(&[(1, 4_800, "AUDs", fcc, chunk_start, block_start), (2, 192_000, "AUDe", fcc, chunk_start, block_start)]),
        );
        let a = analyze(&path).unwrap();
        assert_eq!(a.cue_source, CueSource::Detected, "{name}");
        assert_ne!(a.cue_in, 4_800, "{name}");
    }

    // A usable point next to one that is not: only the usable one counts.
    let path = plain_wav(dir.path(), "mixed.wav", RATE);
    append_chunks(
        &path,
        &cue_chunks_full(&[(1, 4_800, "AUDs", *b"data", 0, 4_096), (2, 192_000, "AUDe", *b"data", 0, 0)]),
    );
    let a = analyze(&path).unwrap();
    assert_eq!(a.cue_source, CueSource::CueChunk);
    assert_eq!(a.cue_out, 192_000);
    assert_ne!(a.cue_in, 4_800);
}
