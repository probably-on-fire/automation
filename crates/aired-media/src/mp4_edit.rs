//! The encoder delay and padding of an MP4/M4A audio track, from its edit list (`elst`).
//!
//! Symphonia 0.5 parses but does not apply MP4 edit lists, so an AAC file decodes with the
//! encoder's priming frames in front and padding at the end. This reads the one edit an
//! encoder writes for that (ISO/IEC 14496-12, 8.6.6) and says which source frames to keep.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Source frames to keep: drop `skip` from the front, then keep at most `frames` (if known).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EditWindow {
    pub skip: u64,
    pub frames: Option<u64>,
}

/// The window for the first sound track's edit list, or `None` when the file is not MP4, has
/// no edit list, or uses edits beyond a single delay-and-length window.
pub(crate) fn edit_window(path: &Path, sample_rate: u32) -> Option<EditWindow> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut head = [0u8; 8];
    file.read_exact(&mut head).ok()?;
    if &head[4..8] != b"ftyp" {
        return None;
    }
    let moov = find_top_level(&mut file, len, b"moov")?;
    let movie_timescale = timescale(child(&moov, b"mvhd")?, 12, 20)?;
    let trak = children(&moov, b"trak")
        .find(|t| child(t, b"mdia").and_then(|m| child(m, b"hdlr")).is_some_and(|h| h.get(8..12) == Some(b"soun")))?;
    let media_timescale = timescale(child(child(trak, b"mdia")?, b"mdhd")?, 12, 20)?;
    let elst = child(child(trak, b"edts")?, b"elst")?;
    let (segment, media_time) = single_edit(elst)?;
    let to_frames = |t: u64, scale: u64| -> Option<u64> {
        (u128::from(t) * u128::from(sample_rate) / u128::from(scale)).try_into().ok()
    };
    Some(EditWindow {
        skip: to_frames(media_time, media_timescale)?,
        frames: if segment == 0 { None } else { Some(to_frames(segment, movie_timescale)?) },
    })
}

/// Reads the body of the first top-level box of type `kind`, seeking over the others (`mdat`
/// can be large).
fn find_top_level(file: &mut File, len: u64, kind: &[u8; 4]) -> Option<Vec<u8>> {
    let mut at = 0u64;
    while at + 8 <= len {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 16];
        file.read_exact(&mut head[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes(head[..4].try_into().ok()?));
        let mut header = 8;
        if size == 1 {
            file.read_exact(&mut head[8..16]).ok()?;
            size = u64::from_be_bytes(head[8..16].try_into().ok()?);
            header = 16;
        } else if size == 0 {
            size = len - at;
        }
        if size < header || at + size > len {
            return None;
        }
        if &head[4..8] == kind {
            let mut body = vec![0u8; usize::try_from(size - header).ok()?];
            file.read_exact(&mut body).ok()?;
            return Some(body);
        }
        at += size;
    }
    None
}

/// The direct child boxes of a box body: (type, body). 64-bit and to-end sizes are handled;
/// a malformed size ends the walk.
fn boxes(body: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut rest = body;
    std::iter::from_fn(move || {
        if rest.len() < 8 {
            return None;
        }
        let (size, header) = match u32::from_be_bytes(rest[..4].try_into().ok()?) {
            0 => (rest.len(), 8),
            1 => (usize::try_from(u64::from_be_bytes(rest.get(8..16)?.try_into().ok()?)).ok()?, 16),
            n => (usize::try_from(n).ok()?, 8),
        };
        if size < header || size > rest.len() {
            return None;
        }
        let item = (&rest[4..8], &rest[header..size]);
        rest = &rest[size..];
        Some(item)
    })
}

fn children<'a>(body: &'a [u8], kind: &'a [u8; 4]) -> impl Iterator<Item = &'a [u8]> {
    boxes(body).filter(move |(k, _)| k == kind).map(|(_, b)| b)
}

fn child<'a>(body: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(body).find(|(k, _)| *k == kind).map(|(_, b)| b)
}

/// The timescale of an `mvhd` or `mdhd` body: at `v0_at` for version 0, `v1_at` for version 1.
fn timescale(body: &[u8], v0_at: usize, v1_at: usize) -> Option<u64> {
    let at = if *body.first()? == 1 { v1_at } else { v0_at };
    let scale = u32::from_be_bytes(body.get(at..at + 4)?.try_into().ok()?);
    (scale > 0).then_some(u64::from(scale))
}

/// (segment duration in the movie timescale, media time in the media timescale) of an edit
/// list holding exactly one edit, which must play media (not an empty edit).
fn single_edit(body: &[u8]) -> Option<(u64, u64)> {
    let version = *body.first()?;
    let count = u32::from_be_bytes(body.get(4..8)?.try_into().ok()?);
    if count != 1 {
        return None;
    }
    let e = &body[8..];
    let (segment, media_time) = if version == 1 {
        (u64::from_be_bytes(e.get(..8)?.try_into().ok()?), i64::from_be_bytes(e.get(8..16)?.try_into().ok()?))
    } else {
        (
            u64::from(u32::from_be_bytes(e.get(..4)?.try_into().ok()?)),
            i64::from(i32::from_be_bytes(e.get(4..8)?.try_into().ok()?)),
        )
    };
    Some((segment, u64::try_from(media_time).ok()?))
}
