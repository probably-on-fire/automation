//! MPEG audio inside a RIFF/WAVE file (format tag 0x0050, MPEG layer 1 or 2, and 0x0055, MPEG
//! layer 3), common in broadcast libraries. Symphonia's WAV reader does not take these, so the
//! chunk list is walked here, and the `data` chunk's bytes are handed to Symphonia's MPEG audio
//! reader through a [`MediaSource`] windowed onto that byte range: the file is read in place,
//! never copied.
//!
//! The walk is like the cart chunk's: seeks only, every size checked against the real file
//! length with checked arithmetic, every step strictly forward. `bext`, `mext`, `cart`, `LIST`
//! and any other chunk are passed over.
//!
//! Length: the `fact` chunk's sample count, when present and non-zero, is the most samples kept
//! after the decoder's own delay is dropped (see `decode.rs`): what an encoder was given, or
//! whole frames when a remuxer or broadcast tool wrote it. Without it the decoded length is
//! used. A `data` chunk whose size is 0 or 0xFFFFFFFF (unknown when written) runs to the end of
//! the file; one whose size runs past the end does too, and the file is reported cut short.
//!
//! The same walk gives the `fact` chunk of an ADPCM WAV file ([`read`]): Symphonia counts an
//! ADPCM file's length in whole blocks, and the `fact` chunk says how many samples of the last
//! block are real.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use symphonia::core::io::MediaSource;

use crate::decode::MediaError;

pub(crate) const WAVE_FORMAT_MPEG: u16 = 0x0050;
pub(crate) const WAVE_FORMAT_MPEGLAYER3: u16 = 0x0055;

/// What the chunk list of a WAV file says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WavChunks {
    /// The `fmt` chunk's format tag: [`WAVE_FORMAT_MPEG`], [`WAVE_FORMAT_MPEGLAYER3`], ...
    pub tag: u16,
    pub channels: u16,
    /// The `fmt` chunk's sample rate: the rate cart-chunk timers count in.
    pub rate: u32,
    /// The `fact` chunk's sample count, when there is one and it is not 0.
    pub fact: Option<u32>,
    /// The audio's bytes: `[start, end)` in the file.
    pub data: (u64, u64),
    /// When the data chunk's size is a real one (not 0 or 0xFFFFFFFF) but runs past the end of
    /// the file: (bytes it says, bytes the file holds). The file was cut short.
    pub data_cut: Option<(u64, u64)>,
}

/// `Ok(None)` when the file is not a RIFF/WAVE file whose `fmt` chunk names MPEG audio (it is
/// then Symphonia's to read). `Rejected` when it is one but its chunk list is malformed before
/// the `data` chunk.
pub(crate) fn find(path: &Path) -> Result<Option<WavChunks>, MediaError> {
    Ok(read(path)?.filter(|w| is_mpeg(w.tag)))
}

/// The chunks of any RIFF/WAVE file; `Ok(None)` when it is not one, or (not being MPEG) its
/// chunk list is malformed before `data`: Symphonia and the pre-flight checks then decide.
pub(crate) fn read(path: &Path) -> Result<Option<WavChunks>, MediaError> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    find_in(&mut file, len)
}

fn reject(why: &str) -> MediaError {
    MediaError::Rejected(format!("malformed MPEG-in-WAV file: {why}"))
}

fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool, MediaError> {
    match r.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(MediaError::Io(e)),
    }
}

pub(crate) fn find_in<R: Read + Seek>(r: &mut R, len: u64) -> Result<Option<WavChunks>, MediaError> {
    let mut head = [0u8; 12];
    r.seek(SeekFrom::Start(0))?;
    if !read_full(r, &mut head)? || &head[..4] != b"RIFF" || &head[8..] != b"WAVE" {
        return Ok(None);
    }
    let mut fmt: Option<(u16, u16, u32)> = None;
    let mut fact = None;
    let mut pos: u64 = 12;
    loop {
        let Some(body) = pos.checked_add(8).filter(|&b| b <= len) else {
            return match fmt {
                Some((tag, ..)) if is_mpeg(tag) => Err(reject("no data chunk")),
                _ => Ok(None),
            };
        };
        let mut chunk = [0u8; 8];
        r.seek(SeekFrom::Start(pos))?;
        if !read_full(r, &mut chunk)? {
            return Ok(None);
        }
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let id = &chunk[..4];
        if id == b"data" {
            let Some((tag, channels, rate)) = fmt else {
                return Ok(None);
            };
            // A size that cannot be the real one (unknown when written, or past the end) runs
            // to the end of the file.
            let known = size != 0 && size != u64::from(u32::MAX);
            let end = match body.checked_add(size) {
                Some(end) if known && end <= len => end,
                _ => len,
            };
            let data_cut = (known && body.saturating_add(size) > len).then(|| (size, len - body));
            return Ok(Some(WavChunks { tag, channels, rate, fact, data: (body, end), data_cut }));
        }
        let end = body.checked_add(size).filter(|&e| e <= len);
        let Some(end) = end else {
            return match fmt {
                Some((tag, ..)) if is_mpeg(tag) => Err(reject(&format!(
                    "the {:?} chunk runs past the end of the file",
                    String::from_utf8_lossy(id)
                ))),
                // Not MPEG (or not known yet): Symphonia and the pre-flight checks decide.
                _ => Ok(None),
            };
        };
        if id == b"fmt " && fmt.is_none() {
            if size < 16 {
                // Symphonia refuses a short fmt chunk too; only MPEG is known to be ours here.
                let mut tag = [0u8; 2];
                let mpeg = read_full(r, &mut tag)? && is_mpeg(u16::from_le_bytes(tag));
                return if mpeg { Err(reject("the fmt chunk is shorter than 16 bytes")) } else { Ok(None) };
            }
            let mut f = [0u8; 8];
            if !read_full(r, &mut f)? {
                return Ok(None);
            }
            let tag = u16::from_le_bytes([f[0], f[1]]);
            let channels = u16::from_le_bytes([f[2], f[3]]);
            let rate = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
            fmt = Some((tag, channels, rate));
        } else if id == b"fact" && size >= 4 {
            let mut n = [0u8; 4];
            if !read_full(r, &mut n)? {
                return Ok(None);
            }
            fact = Some(u32::from_le_bytes(n)).filter(|&n| n > 0);
        }
        // Word alignment: an odd-sized chunk is followed by a pad byte; at least 8 bytes on.
        pos = end + (size & 1);
    }
}

fn is_mpeg(tag: u16) -> bool {
    tag == WAVE_FORMAT_MPEG || tag == WAVE_FORMAT_MPEGLAYER3
}

/// The bytes `[start, end)` of a file, as a seekable stream of their own.
pub(crate) struct Window {
    file: File,
    start: u64,
    len: u64,
    pos: u64,
}

impl Window {
    pub(crate) fn open(path: &Path, (start, end): (u64, u64)) -> io::Result<Window> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(start))?;
        Ok(Window { file, start, len: end.saturating_sub(start), pos: 0 })
    }
}

impl Read for Window {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = usize::try_from(self.len.saturating_sub(self.pos)).unwrap_or(usize::MAX);
        let want = buf.len().min(left);
        if want == 0 {
            return Ok(0);
        }
        let n = self.file.read(&mut buf[..want])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Window {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        let target = target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        // Past the end is allowed, as for a file; reads there return nothing.
        let at = self.start.checked_add(target).ok_or_else(|| io::Error::other("seek overflows"))?;
        self.file.seek(SeekFrom::Start(at))?;
        self.pos = target;
        Ok(target)
    }
}

impl MediaSource for Window {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn chunk(id: &[u8; 4], size: u32, data: &[u8]) -> Vec<u8> {
        let mut c = id.to_vec();
        c.extend_from_slice(&size.to_le_bytes());
        c.extend_from_slice(data);
        c
    }

    fn fmt(tag: u16, channels: u16, rate: u32) -> Vec<u8> {
        let mut f = tag.to_le_bytes().to_vec();
        f.extend_from_slice(&channels.to_le_bytes());
        f.extend_from_slice(&rate.to_le_bytes());
        f.extend_from_slice(&[0u8; 8]);
        chunk(b"fmt ", 16, &f)
    }

    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body = chunks.concat();
        let mut f = b"RIFF".to_vec();
        f.extend_from_slice(&(4 + body.len() as u32).to_le_bytes());
        f.extend_from_slice(b"WAVE");
        f.extend_from_slice(&body);
        f
    }

    fn run(bytes: &[u8]) -> Result<Option<WavChunks>, MediaError> {
        Ok(find_in(&mut Cursor::new(bytes), bytes.len() as u64)?.filter(|w| is_mpeg(w.tag)))
    }

    #[test]
    fn finds_fmt_fact_and_data_past_other_chunks() {
        let f = riff(&[
            fmt(0x55, 2, 44_100),
            chunk(b"bext", 3, &[1, 2, 3, 0]),
            chunk(b"mext", 12, &[0; 12]),
            chunk(b"fact", 4, &89_305u32.to_le_bytes()),
            chunk(b"data", 6, &[0xff, 0xfb, 0, 0, 0, 0]),
        ]);
        let w = run(&f).unwrap().unwrap();
        assert_eq!((w.tag, w.channels, w.rate, w.fact), (0x55, 2, 44_100, Some(89_305)));
        assert_eq!(w.data, (f.len() as u64 - 6, f.len() as u64));
    }

    #[test]
    fn pcm_and_other_files_are_not_taken() {
        assert_eq!(run(&riff(&[fmt(1, 2, 48_000), chunk(b"data", 2, &[0, 0])])).unwrap(), None);
        assert_eq!(run(&riff(&[fmt(2, 2, 48_000), chunk(b"data", 2, &[0, 0])])).unwrap(), None);
        assert_eq!(run(b"ID3 not a wav").unwrap(), None);
        assert_eq!(run(b"").unwrap(), None);
        // ...but their chunks are read: an ADPCM file's fact chunk.
        let f = riff(&[fmt(2, 2, 22_050), chunk(b"fact", 4, &44_099u32.to_le_bytes()), chunk(b"data", 2, &[0, 0])]);
        let w = find_in(&mut Cursor::new(&f), f.len() as u64).unwrap().unwrap();
        assert_eq!((w.tag, w.fact), (2, Some(44_099)));
    }

    #[test]
    fn hostile_sizes_are_bounded() {
        // A data chunk saying more than the file holds, or the "unknown" sizes, runs to the end.
        for (size, cut) in [(0, None), (1_000_000, Some((1_000_000, 4))), (u32::MAX, None)] {
            let f = riff(&[fmt(0x50, 2, 48_000), chunk(b"data", size, &[1, 2, 3, 4])]);
            let w = run(&f).unwrap().unwrap();
            assert_eq!((w.data, w.data_cut), ((f.len() as u64 - 4, f.len() as u64), cut), "{size}");
        }
        // A chunk before data running past the end, once the fmt chunk says MPEG.
        let f = riff(&[fmt(0x50, 2, 48_000), chunk(b"bext", u32::MAX, &[0; 4])]);
        assert!(matches!(run(&f), Err(MediaError::Rejected(_))));
        // No data chunk at all.
        assert!(matches!(run(&riff(&[fmt(0x55, 2, 48_000)])), Err(MediaError::Rejected(_))));
        // A fact of 0 is no fact; a short fmt is refused.
        let f = riff(&[fmt(0x55, 1, 32_000), chunk(b"fact", 4, &[0; 4]), chunk(b"data", 2, &[0, 0])]);
        assert_eq!(run(&f).unwrap().unwrap().fact, None);
        let f = riff(&[chunk(b"fmt ", 8, &[0x55, 0, 1, 0, 0, 0, 0, 0]), chunk(b"data", 2, &[0, 0])]);
        assert!(matches!(run(&f), Err(MediaError::Rejected(_))));
    }

    #[test]
    fn garbage_never_panics() {
        let mut x: u32 = 0x9e37_79b9;
        for _ in 0..500 {
            let mut f = riff(&[fmt(0x55, 2, 44_100)]);
            for _ in 0..64 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                f.push(x as u8);
            }
            let _ = run(&f);
        }
    }

    #[test]
    fn window_reads_and_seeks_inside_its_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("w.bin");
        std::fs::write(&path, (0u8..100).collect::<Vec<u8>>()).unwrap();
        let mut w = Window::open(&path, (10, 20)).unwrap();
        let mut all = Vec::new();
        w.read_to_end(&mut all).unwrap();
        assert_eq!(all, (10u8..20).collect::<Vec<u8>>());
        assert_eq!(w.seek(SeekFrom::End(-3)).unwrap(), 7);
        let mut three = [0u8; 8];
        assert_eq!(w.read(&mut three).unwrap(), 3);
        assert_eq!(&three[..3], &[17, 18, 19]);
        assert_eq!(w.seek(SeekFrom::Start(2)).unwrap(), 2);
        assert_eq!(w.read(&mut three[..1]).unwrap(), 1);
        assert_eq!(three[0], 12);
        assert!(w.seek(SeekFrom::Current(-10)).is_err());
        assert_eq!(w.byte_len(), Some(10));
    }
}
