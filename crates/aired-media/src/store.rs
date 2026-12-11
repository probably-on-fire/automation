//! Aired's standard audio file: 48 kHz stereo 16-bit PCM WAV with a cart chunk carrying the
//! title, artist and cue points. The library converts every audio file to this once; the
//! on-air engines read only these files, with plain file reads and no codec.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::analyze::{Analysis, StreamAnalyzer, read_file_cues};
use crate::cart::{CartTimers, read_cart_timers};
use crate::decode::{Decoder, MediaError, PROGRAM_RATE};
use crate::wav_write::wav_header;

/// The stored sample rate, in Hz. Stored files are always stereo, 16-bit.
pub const STORE_RATE: u32 = PROGRAM_RATE;
/// Frames converted per step: the writer's buffers are this size, whatever the file's length.
const STORE_CHUNK_FRAMES: usize = 4096;
const BYTES_PER_FRAME: u64 = 4;
/// Offsets inside the cart chunk's data (AES46-2002): Title, then Artist, 64 bytes each.
const CART_TITLE_AT: usize = 4;
const CART_ARTIST_AT: usize = 68;
const CART_FIELD_BYTES: usize = 64;

/// Cue points of a stored file, in frames from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreCues {
    pub cue_in: u64,
    pub segue_at: u64,
    pub cue_out: u64,
    pub intro_end: Option<u64>,
}

/// Title and artist held in a stored file's cart chunk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoreTags {
    pub title: Option<String>,
    pub artist: Option<String>,
}

/// What [`write_store_file`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreWritten {
    pub frames: u64,
    /// The gain applied before rounding: 1.0, or `1 / peak` when the decoded peak exceeded 1.0.
    pub scale: f32,
    /// Measured on the stored (rounded) samples, so the index and the file agree.
    pub analysis: Analysis,
}

/// Removes the half-written file unless told the write succeeded.
struct TmpGuard {
    path: PathBuf,
    keep: bool,
}

impl Drop for TmpGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Decodes `source` (any supported format) and writes `dest` as 48 kHz stereo 16-bit WAV with a
/// cart chunk. Never holds the whole file in memory. Writes `dest` + ".tmp", syncs, renames;
/// on any error neither file is left behind.
///
/// The source is decoded twice: the first pass finds the peak, the second applies the scale,
/// rounds (half away from zero, no dither), writes and measures the stored samples.
pub fn write_store_file(source: &Path, dest: &Path) -> Result<StoreWritten, MediaError> {
    write_store_file_with(source, dest, &mut || {})
}

/// [`write_store_file`], calling `working` after each chunk of about 100 ms of audio it reads
/// in either pass: a long file can take a minute or more to convert, and the caller (the
/// library's watch) uses this to show it is still alive. `working` must be cheap.
pub fn write_store_file_with(source: &Path, dest: &Path, working: &mut dyn FnMut()) -> Result<StoreWritten, MediaError> {
    let (scale, source_frames) = pass_one_scale(source, working)?;

    let mut tmp_name: OsString = dest.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    let mut guard = TmpGuard { path: tmp.clone(), keep: false };
    let written = write_pass(source, &tmp, scale, source_frames, working)?;
    std::fs::rename(&tmp, dest)?;
    guard.keep = true;
    // So the rename survives a power cut: the caller records the file as playable right after.
    if let Some(dir) = dest.parent() {
        sync_dir(dir);
    }
    Ok(written)
}

/// Best effort: Windows has no folder sync, and a failure does not undo a file in place (the
/// library looks for store files gone missing and converts them again).
#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

/// Pass one: the gain that keeps the decoded peak inside full scale, and the frames decoded.
fn pass_one_scale(source: &Path, working: &mut dyn FnMut()) -> Result<(f32, u64), MediaError> {
    let mut decoder = Decoder::open(source)?;
    let mut buf: Vec<f32> = Vec::with_capacity(STORE_CHUNK_FRAMES * 2);
    let mut peak = 0f32;
    let mut frames = 0u64;
    loop {
        buf.clear();
        let n = decoder.read(&mut buf, STORE_CHUNK_FRAMES).map_err(reject_decode_error)?;
        if n == 0 {
            break;
        }
        frames += n as u64;
        working();
        if buf.iter().any(|s| !s.is_finite()) {
            return Err(MediaError::Rejected("non-finite sample".into()));
        }
        peak = buf.iter().fold(peak, |m, s| m.max(s.abs()));
    }
    if let Some(reason) = decoder.incomplete() {
        return Err(MediaError::Rejected(format!("decode error: {reason}")));
    }
    Ok((if peak > 1.0 { 1.0 / peak } else { 1.0 }, frames))
}

fn reject_decode_error(e: MediaError) -> MediaError {
    match e {
        MediaError::Decode(reason) => MediaError::Rejected(format!("decode error: {reason}")),
        other => other,
    }
}

/// Pass two: writes `tmp` and measures what it stores. `pass_one_frames` is what pass one
/// decoded: a different count means the source changed between the passes (it is being
/// replaced as we read it), which is not the file's fault: an I/O error, tried again later.
fn write_pass(
    source: &Path,
    tmp: &Path,
    scale: f32,
    pass_one_frames: u64,
    working: &mut dyn FnMut(),
) -> Result<StoreWritten, MediaError> {
    let mut decoder = Decoder::open(source)?;
    let source_rate = decoder.source_rate();
    let mut file = File::create(tmp)?;
    // The cart chunk makes the header the same length whatever it holds, so a placeholder is
    // written now and the real header (final length, cues) over it at the end.
    let placeholder = header(0, "", "", None)?;
    file.write_all(&placeholder)?;

    let mut analyzer = StreamAnalyzer::new()?;
    let mut buf: Vec<f32> = Vec::with_capacity(STORE_CHUNK_FRAMES * 2);
    let mut bytes: Vec<u8> = Vec::with_capacity(STORE_CHUNK_FRAMES * 2 * 2);
    let mut stored: Vec<f32> = Vec::with_capacity(STORE_CHUNK_FRAMES * 2);
    let low = if scale < 1.0 { -32767.0 } else { -32768.0 };
    let mut frames = 0u64;
    loop {
        buf.clear();
        bytes.clear();
        stored.clear();
        if decoder.read(&mut buf, STORE_CHUNK_FRAMES).map_err(reject_decode_error)? == 0 {
            break;
        }
        for &x in &buf {
            // f32::round is half away from zero. The clamp only matters at full scale; a file
            // that was turned down is kept symmetric, inside +-32767.
            let q = (x * scale * 32768.0).round().clamp(low, 32767.0) as i16;
            bytes.extend_from_slice(&q.to_le_bytes());
            stored.push(f32::from(q) / 32768.0);
        }
        frames += (buf.len() / 2) as u64;
        file.write_all(&bytes)?;
        analyzer.push(&stored)?;
        working();
    }
    if let Some(reason) = decoder.incomplete() {
        return Err(MediaError::Rejected(format!("decode error: {reason}")));
    }
    if frames != pass_one_frames {
        return Err(MediaError::Io(std::io::Error::other(format!(
            "the file changed while it was being converted ({pass_one_frames} then {frames} frames); it is tried again"
        ))));
    }
    let (source_cues, tags) = read_file_cues(source);
    let analysis = analyzer.finish(&source_cues, source_rate, tags)?;
    debug_assert_eq!(analysis.frames, frames);

    let data_len = u32::try_from(frames * BYTES_PER_FRAME)
        .map_err(|_| MediaError::Rejected("too long for a WAV file".into()))?;
    let timers = timers_for(&analysis)?;
    let title = analysis.tags.title.clone().unwrap_or_default();
    let artist = analysis.tags.artist.clone().unwrap_or_default();
    let real = header(data_len, &title, &artist, Some(&timers))?;
    debug_assert_eq!(real.len(), placeholder.len());
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&real)?;
    file.sync_all()?;
    Ok(StoreWritten { frames, scale, analysis })
}

fn header(data_len: u32, title: &str, artist: &str, timers: Option<&[([u8; 4], u32)]>) -> Result<Vec<u8>, MediaError> {
    Ok(wav_header(STORE_RATE, 2, data_len, Some((title, artist, timers.unwrap_or(&[]))))?)
}

fn timers_for(a: &Analysis) -> Result<Vec<([u8; 4], u32)>, MediaError> {
    let at = |p: u64| u32::try_from(p).map_err(|_| MediaError::Rejected("too long for a WAV file".into()));
    let mut t = vec![(*b"AUDs", at(a.cue_in)?), (*b"SEGs", at(a.segue_at)?), (*b"AUDe", at(a.cue_out)?)];
    if let Some(i) = a.intro_end {
        t.push((*b"INTe", at(i)?));
    }
    Ok(t)
}

/// Reads a stored file with plain file reads at computed offsets.
pub struct StoreReader {
    file: File,
    data_offset: u64,
    frames: u64,
    cues: StoreCues,
    tags: StoreTags,
}

fn not_standard(why: impl std::fmt::Display) -> MediaError {
    MediaError::Rejected(format!("not an Aired standard file: {why}"))
}

impl StoreReader {
    /// Opens a stored file; anything that is not 48 kHz stereo 16-bit PCM WAV, or whose chunk
    /// sizes do not fit the file, is refused.
    pub fn open(path: &Path) -> Result<StoreReader, MediaError> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut head = [0u8; 12];
        file.read_exact(&mut head).map_err(|_| not_standard("shorter than a WAV header"))?;
        if &head[..4] != b"RIFF" || &head[8..] != b"WAVE" {
            return Err(not_standard("not a RIFF/WAVE file"));
        }
        let mut fmt_ok = false;
        let mut data: Option<(u64, u64)> = None;
        let mut cart: Option<Vec<u8>> = None;
        let mut pos = 12u64;
        // The RIFF size field is not trusted; the real length bounds the walk, which always
        // moves forward at least 8 bytes.
        while pos + 8 <= len {
            let mut ch = [0u8; 8];
            file.seek(SeekFrom::Start(pos))?;
            file.read_exact(&mut ch)?;
            let size = u64::from(u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]));
            let body = pos + 8;
            let end = body + size;
            if end > len {
                // A chunk running past the end of the file; a data chunk that does is truncated.
                return Err(not_standard(format!("a {:?} chunk runs past the end of the file", String::from_utf8_lossy(&ch[..4]))));
            }
            match &ch[..4] {
                b"fmt " => {
                    if size < 16 {
                        return Err(not_standard("short fmt chunk"));
                    }
                    let mut f = [0u8; 16];
                    file.read_exact(&mut f)?;
                    let tag = u16::from_le_bytes([f[0], f[1]]);
                    let channels = u16::from_le_bytes([f[2], f[3]]);
                    let rate = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
                    let bits = u16::from_le_bytes([f[14], f[15]]);
                    if tag != 1 || channels != 2 || rate != STORE_RATE || bits != 16 {
                        return Err(not_standard(format!(
                            "format {tag}, {channels} channels, {rate} Hz, {bits} bits (need PCM, 2, {STORE_RATE}, 16)"
                        )));
                    }
                    fmt_ok = true;
                }
                b"data" if data.is_none() => data = Some((body, size)),
                b"cart" if cart.is_none() => {
                    let want = size.min((CART_ARTIST_AT + CART_FIELD_BYTES) as u64).max(0) as usize;
                    let mut c = vec![0u8; want];
                    file.read_exact(&mut c)?;
                    cart = Some(c);
                }
                _ => {}
            }
            pos = end + (size & 1);
        }
        let (data_offset, data_len) = data.filter(|_| fmt_ok).ok_or_else(|| not_standard("no fmt or data chunk"))?;
        let frames = data_len / BYTES_PER_FRAME;
        let cart_timers = read_cart_timers(path).unwrap_or_default();
        Ok(StoreReader {
            file,
            data_offset,
            frames,
            cues: cues_from(&cart_timers, frames),
            tags: tags_from(cart.as_deref().unwrap_or(&[])),
        })
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn cues(&self) -> StoreCues {
        self.cues
    }

    pub fn tags(&self) -> &StoreTags {
        &self.tags
    }

    /// Interleaved f32 (i16 / 32768.0) from `frame`; returns frames read; a short read at EOF.
    /// `out` holds whole frames: an odd last slot is left alone.
    pub fn read_at(&mut self, frame: u64, out: &mut [f32]) -> Result<usize, MediaError> {
        let want = ((out.len() / 2) as u64).min(self.frames.saturating_sub(frame)) as usize;
        if want == 0 {
            return Ok(0);
        }
        self.file.seek(SeekFrom::Start(self.data_offset + frame * BYTES_PER_FRAME))?;
        let mut raw = [0u8; 4 * 1024];
        let mut done = 0usize;
        while done < want {
            let n = (want - done).min(raw.len() / 4);
            self.file.read_exact(&mut raw[..n * 4])?;
            for (i, s) in raw[..n * 4].chunks_exact(2).enumerate() {
                out[done * 2 + i] = f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0;
            }
            done += n;
        }
        Ok(want)
    }
}

/// The file's own cue points, kept only if they are in order and inside the file; else the
/// whole file plays.
fn cues_from(t: &CartTimers, frames: u64) -> StoreCues {
    let whole = StoreCues { cue_in: 0, segue_at: frames, cue_out: frames, intro_end: None };
    let (Some(start), Some(end)) = (t.start, t.end) else { return whole };
    let (cue_in, cue_out) = (u64::from(start), u64::from(end));
    let segue_at = t.segue.map_or(cue_out, u64::from);
    let intro_end = t.intro_end.map(u64::from).filter(|&i| cue_in <= i && i <= cue_out);
    if cue_in < segue_at && segue_at <= cue_out && cue_out <= frames {
        StoreCues { cue_in, segue_at, cue_out, intro_end }
    } else {
        whole
    }
}

fn tags_from(cart: &[u8]) -> StoreTags {
    let field = |at: usize| {
        let bytes = cart.get(at..at + CART_FIELD_BYTES)?;
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        Some(String::from_utf8_lossy(&bytes[..end]).trim().to_string()).filter(|s| !s.is_empty())
    };
    StoreTags { title: field(CART_TITLE_AT), artist: field(CART_ARTIST_AT) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{Shape, tone};
    use crate::wav_write::{write_wav_i16, write_wav_with_cart};
    use crate::{analyze, decode_all};

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio").join(name)
    }

    const SHAPE: Shape =
        Shape { lead_silence_ms: 300, body_ms: 3000, fade_out_ms: 200, tail_silence_ms: 300, freq_hz: 440.0, level_dbfs: -12.0 };

    fn read_all(path: &Path) -> Vec<f32> {
        let mut r = StoreReader::open(path).unwrap();
        let mut out = vec![0f32; r.frames() as usize * 2];
        assert_eq!(r.read_at(0, &mut out).unwrap(), r.frames() as usize);
        out
    }

    /// A 32-bit float WAV, mono or stereo.
    fn write_f32_wav(path: &Path, rate: u32, channels: u16, samples: &[f32]) {
        let mut b = b"RIFF".to_vec();
        let data = (samples.len() * 4) as u32;
        b.extend_from_slice(&(36 + data).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&3u16.to_le_bytes());
        b.extend_from_slice(&channels.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * u32::from(channels) * 4).to_le_bytes());
        b.extend_from_slice(&(channels * 4).to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data.to_le_bytes());
        for s in samples {
            b.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn round_trip_wav_is_sample_exact() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.wav");
        // Samples that are exactly 16-bit values, so nothing needs rounding.
        let samples: Vec<f32> = tone(48_000, 2, SHAPE).iter().map(|x| (x * 32768.0).round().clamp(-32768.0, 32767.0) / 32768.0).collect();
        write_wav_i16(&src, 48_000, 2, &samples).unwrap();
        let expect = decode_all(&src).unwrap();
        let dest = dir.path().join("out.wav");
        let w = write_store_file(&src, &dest).unwrap();
        assert_eq!(w.scale, 1.0);
        assert_eq!(w.frames * 2, expect.len() as u64);
        assert_eq!(read_all(&dest), expect);
        assert!(!dir.path().join("out.wav.tmp").exists());
    }

    #[test]
    fn mp3_is_converted_and_analysed() {
        let dir = tempfile::tempdir().unwrap();
        let src = fixture("tone-44k-stereo.mp3");
        let dest = dir.path().join("out.wav");
        let w = write_store_file(&src, &dest).unwrap();
        let r = StoreReader::open(&dest).unwrap();
        assert_eq!(r.frames(), w.analysis.frames);
        let direct = analyze(&src).unwrap();
        assert!((w.analysis.loudness_lufs - direct.loudness_lufs).abs() < 0.5, "{} vs {}", w.analysis.loudness_lufs, direct.loudness_lufs);
        // The analysis describes the file: measuring the stored file again gives the same.
        let again = analyze(&dest).unwrap();
        assert_eq!((again.frames, again.cue_in, again.cue_out), (w.analysis.frames, w.analysis.cue_in, w.analysis.cue_out));
        assert!((again.loudness_lufs - w.analysis.loudness_lufs).abs() < 1e-9);
        assert_eq!(r.cues().cue_in, w.analysis.cue_in);
        assert_eq!(r.cues().cue_out, w.analysis.cue_out);
    }

    #[test]
    fn over_full_scale_is_turned_down() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("hot.wav");
        let samples: Vec<f32> = tone(48_000, 2, SHAPE).iter().map(|x| x * (1.5 / 0.251)).collect();
        write_f32_wav(&src, 48_000, 2, &samples);
        let dest = dir.path().join("out.wav");
        let w = write_store_file(&src, &dest).unwrap();
        assert!((w.scale - 1.0 / 1.5).abs() < 1e-3, "{}", w.scale);
        let stored = read_all(&dest);
        let peak = stored.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!(peak <= 32767.0 / 32768.0);
        assert!(peak > 0.99, "{peak}");
        // No flat run at full scale.
        let at_top = stored.iter().filter(|s| s.abs() >= 32766.0 / 32768.0).count();
        assert!(at_top < 100, "{at_top} samples at the rail");
        assert!((w.analysis.peak - peak).abs() < 1e-6);
    }

    #[test]
    fn seek_matches_sequential() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.wav");
        write_wav_i16(&src, 48_000, 2, &tone(48_000, 2, SHAPE)).unwrap();
        let dest = dir.path().join("out.wav");
        write_store_file(&src, &dest).unwrap();
        let all = read_all(&dest);
        let mut r = StoreReader::open(&dest).unwrap();
        let frames = r.frames();
        for n in [0, 1, 479, 480, frames - 1] {
            let mut out = vec![0f32; 1000];
            let got = r.read_at(n, &mut out).unwrap();
            let want = ((frames - n) as usize).min(500);
            assert_eq!(got, want, "at {n}");
            assert_eq!(out[..got * 2], all[n as usize * 2..n as usize * 2 + got * 2], "at {n}");
        }
        assert_eq!(r.read_at(frames, &mut [0f32; 8]).unwrap(), 0);
    }

    #[test]
    fn source_cart_cues_survive() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("cart.wav");
        let timers = [(*b"AUDs", 4800u32), (*b"SEGs", 96_000), (*b"AUDe", 150_000)];
        write_wav_with_cart(&src, 48_000, 2, &tone(48_000, 2, SHAPE), &timers).unwrap();
        let dest = dir.path().join("out.wav");
        write_store_file(&src, &dest).unwrap();
        let c = StoreReader::open(&dest).unwrap().cues();
        assert_eq!((c.cue_in, c.segue_at, c.cue_out), (4800, 96_000, 150_000));
    }

    #[test]
    fn tags_survive_in_the_cart_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.wav");
        let w = write_store_file(&fixture("tone-48k-stereo-mp2-cart.wav"), &dest).unwrap();
        let r = StoreReader::open(&dest).unwrap();
        assert_eq!(r.tags().title, w.analysis.tags.title);
        assert_eq!(r.tags().artist, w.analysis.tags.artist);
    }

    #[test]
    fn refuses_non_standard() {
        let dir = tempfile::tempdir().unwrap();
        let t = tone(44_100, 2, SHAPE);
        let p441 = dir.path().join("441.wav");
        write_wav_i16(&p441, 44_100, 2, &t).unwrap();
        let mono = dir.path().join("mono.wav");
        write_wav_i16(&mono, 48_000, 1, &t).unwrap();
        let good = dir.path().join("good.wav");
        write_wav_i16(&good, 48_000, 2, &t).unwrap();
        let bytes = std::fs::read(&good).unwrap();
        let trunc = dir.path().join("trunc.wav");
        std::fs::write(&trunc, &bytes[..30]).unwrap();
        let big = dir.path().join("big.wav");
        let mut b = bytes.clone();
        let data_size_at = b.windows(4).position(|w| w == b"data").unwrap() + 4;
        b[data_size_at..data_size_at + 4].copy_from_slice(&(bytes.len() as u32 * 2).to_le_bytes());
        std::fs::write(&big, b).unwrap();
        let empty = dir.path().join("empty.wav");
        std::fs::write(&empty, b"").unwrap();
        let junk = dir.path().join("junk.wav");
        std::fs::write(&junk, vec![0xffu8; 100]).unwrap();
        for p in [&p441, &mono, &trunc, &big, &empty, &junk, &dir.path().join("missing.wav")] {
            assert!(StoreReader::open(p).is_err(), "{}", p.display());
        }
        // The control: the same data at 48 kHz stereo opens.
        assert!(StoreReader::open(&good).is_ok());
    }

    #[test]
    fn no_partial_file_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.wav");
        let tmp = dir.path().join("out.wav.tmp");
        // Fails part-way through decoding.
        assert!(write_store_file(&fixture("truncated.mp3"), &dest).is_err());
        assert!(!dest.exists() && !tmp.exists());
        // Decodes cleanly and is fully written, then fails the analysis (no sound).
        let silent = dir.path().join("silent.wav");
        write_wav_i16(&silent, 48_000, 2, &vec![0.0; 48_000 * 2]).unwrap();
        assert!(matches!(write_store_file(&silent, &dest), Err(MediaError::Rejected(_))));
        assert!(!dest.exists() && !tmp.exists());
        // A source that is not there.
        assert!(write_store_file(&dir.path().join("none.wav"), &dest).is_err());
        assert!(!dest.exists() && !tmp.exists());
    }

    /// The converter's error paths after pass one has gone well: each leaves neither the file
    /// nor its temporary file, and says whether it is the file's fault.
    #[test]
    fn errors_after_pass_one_leave_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.wav");
        write_wav_i16(&src, 48_000, 2, &tone(48_000, 2, SHAPE)).unwrap();
        // Pass two cannot create its temporary file (the folder is not there): an I/O error.
        let nowhere = dir.path().join("no-such-folder").join("out.wav");
        assert!(matches!(write_store_file(&src, &nowhere), Err(MediaError::Io(_))));
        assert!(!nowhere.exists() && !dir.path().join("no-such-folder").exists());
        // The rename fails (a folder stands where the file goes): the temporary file is gone.
        let blocked = dir.path().join("blocked.wav");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join("keep"), b"x").unwrap();
        assert!(matches!(write_store_file(&src, &blocked), Err(MediaError::Io(_))));
        assert!(blocked.join("keep").exists());
        assert!(!dir.path().join("blocked.wav.tmp").exists());
    }

    /// A source that comes out a different length in pass two than in pass one was being
    /// replaced while it was read: not the file's fault (an I/O error, tried again later),
    /// never a stored file of the wrong length.
    #[test]
    fn a_source_that_changes_between_the_passes_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.wav");
        write_wav_i16(&src, 48_000, 2, &tone(48_000, 2, SHAPE)).unwrap();
        let (scale, frames) = pass_one_scale(&src, &mut || {}).unwrap();
        let tmp = dir.path().join("out.wav.tmp");
        match write_pass(&src, &tmp, scale, frames + 1, &mut || {}) {
            Err(MediaError::Io(e)) => assert!(e.to_string().contains("changed while it was being converted"), "{e}"),
            other => panic!("expected an I/O error, got {other:?}"),
        }
        // The same counts go through.
        assert!(write_pass(&src, &tmp, scale, frames, &mut || {}).is_ok());
    }

    /// The converter says it is working while it works: once per chunk of each pass.
    #[test]
    fn the_converter_says_it_is_working() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.wav");
        let samples = tone(48_000, 2, SHAPE);
        write_wav_i16(&src, 48_000, 2, &samples).unwrap();
        let mut calls = 0u64;
        let w = write_store_file_with(&src, &dir.path().join("out.wav"), &mut || calls += 1).unwrap();
        let chunks = w.frames.div_ceil(STORE_CHUNK_FRAMES as u64);
        assert!(calls >= 2 * chunks - 2 && calls <= 2 * chunks + 2, "{calls} calls for {chunks} chunks a pass");
    }

    #[test]
    fn existing_dest_is_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.wav");
        std::fs::write(&dest, b"old").unwrap();
        let src = dir.path().join("src.wav");
        write_wav_i16(&src, 48_000, 2, &tone(48_000, 2, SHAPE)).unwrap();
        write_store_file(&src, &dest).unwrap();
        assert!(StoreReader::open(&dest).is_ok());
    }
}
