//! The encoder delay and padding of an MP4/M4A audio track, from its edit list (`elst`).
//!
//! Symphonia 0.5 parses but does not apply MP4 edit lists, so an AAC file decodes with the
//! encoder's priming frames in front and padding at the end. This reads the one edit an
//! encoder writes for that (ISO/IEC 14496-12, 8.6.6) and says which source frames to keep.
//!
//! The box sizes come from the file and are not trusted: every malformed box means "no edit
//! list" (`None`), never a panic, an endless loop or an allocation larger than the file.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Source frames to keep: drop `skip` from the front, then keep at most `frames` (if known).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EditWindow {
    pub skip: u64,
    pub frames: Option<u64>,
}

/// The `moov` box is metadata only; one larger than this is not worth reading for an edit list.
const MAX_MOOV: u64 = 64 << 20;

/// The window from the edit list of track `track_index` (the position of its `trak` in `moov`,
/// which is Symphonia's track id for MP4), or `None` when the file is not MP4, the track has
/// no edit list, uses edits beyond a single delay-and-length window, or anything is malformed.
pub(crate) fn edit_window(path: &Path, sample_rate: u32, track_index: usize) -> Option<EditWindow> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    window_from(&mut file, len, sample_rate, track_index)
}

fn window_from<R: Read + Seek>(r: &mut R, len: u64, sample_rate: u32, track_index: usize) -> Option<EditWindow> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head).ok()?;
    if &head[4..8] != b"ftyp" {
        return None;
    }
    let moov = find_top_level(r, len, b"moov")?;
    let movie_timescale = timescale(child(&moov, b"mvhd")?)?;
    let trak = children(&moov, b"trak").nth(track_index)?;
    let media_timescale = timescale(child(child(trak, b"mdia")?, b"mdhd")?)?;
    let (segment, media_time) = single_edit(child(child(trak, b"edts")?, b"elst")?)?;
    let to_frames = |t: u64, scale: u64| -> Option<u64> {
        (u128::from(t) * u128::from(sample_rate) / u128::from(scale)).try_into().ok()
    };
    Some(EditWindow {
        skip: to_frames(media_time, media_timescale)?,
        frames: if segment == 0 { None } else { Some(to_frames(segment, movie_timescale)?) },
    })
}

/// Reads the body of the first top-level box of type `kind` in a stream of `len` bytes,
/// seeking over the others (`mdat` can be large).
fn find_top_level<R: Read + Seek>(r: &mut R, len: u64, kind: &[u8; 4]) -> Option<Vec<u8>> {
    let mut at = 0u64;
    while at.checked_add(8)? <= len {
        r.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 16];
        r.read_exact(&mut head[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes(head[..4].try_into().ok()?));
        let mut header = 8;
        if size == 1 {
            r.read_exact(&mut head[8..16]).ok()?;
            size = u64::from_be_bytes(head[8..16].try_into().ok()?);
            header = 16;
        } else if size == 0 {
            size = len - at;
        }
        let end = at.checked_add(size)?;
        if size < header || end > len {
            return None;
        }
        if &head[4..8] == kind {
            let body_len = size - header;
            if body_len > MAX_MOOV {
                return None;
            }
            let mut body = vec![0u8; usize::try_from(body_len).ok()?];
            r.read_exact(&mut body).ok()?;
            return Some(body);
        }
        // size >= header >= 8, so `at` strictly moves forward.
        at = end;
    }
    None
}

/// The direct child boxes of a box body: (type, body). 64-bit and to-end sizes are handled;
/// a malformed size (smaller than its header, or past the parent's end) ends the walk.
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
            rest = &[];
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

/// The timescale of an `mvhd` or `mdhd` body: after version/flags and two times (32-bit for
/// version 0, 64-bit for version 1). Zero is malformed.
fn timescale(body: &[u8]) -> Option<u64> {
    let at = if *body.first()? == 1 { 20 } else { 12 };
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
    let e = body.get(8..)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn elst_v0(entries: &[(u32, i32)]) -> Vec<u8> {
        let mut b = vec![0u8; 4];
        b.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (seg, mt) in entries {
            b.extend_from_slice(&seg.to_be_bytes());
            b.extend_from_slice(&mt.to_be_bytes());
            b.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        }
        b
    }

    fn timescale_body(scale: u32) -> Vec<u8> {
        let mut b = vec![0u8; 12];
        b.extend_from_slice(&scale.to_be_bytes());
        b.extend_from_slice(&[0u8; 8]);
        b
    }

    /// A minimal M4A: ftyp, mdat, then moov with one sound trak carrying `elst`.
    fn m4a(elst: &[u8]) -> Vec<u8> {
        let mdia = bx(b"mdia", &bx(b"mdhd", &timescale_body(44_100)));
        let trak = bx(b"trak", &[bx(b"edts", &bx(b"elst", elst)), mdia].concat());
        let moov = bx(b"moov", &[bx(b"mvhd", &timescale_body(1000)), trak].concat());
        [bx(b"ftyp", b"M4A \0\0\0\0"), bx(b"mdat", &[0u8; 64]), moov].concat()
    }

    fn window(bytes: &[u8]) -> Option<EditWindow> {
        window_from(&mut Cursor::new(bytes), bytes.len() as u64, 44_100, 0)
    }

    #[test]
    fn well_formed_edit_list_gives_the_window() {
        let w = window(&m4a(&elst_v0(&[(2000, 1024)])));
        assert_eq!(w, Some(EditWindow { skip: 1024, frames: Some(88_200) }));
    }

    #[test]
    fn other_track_index_has_no_window() {
        let bytes = m4a(&elst_v0(&[(2000, 1024)]));
        assert_eq!(window_from(&mut Cursor::new(&bytes), bytes.len() as u64, 44_100, 1), None);
    }

    /// Replaces the 4-byte size field of the first box of type `kind` in `bytes`.
    fn with_size(mut bytes: Vec<u8>, kind: &[u8; 4], size: u32) -> Vec<u8> {
        let at = bytes.windows(4).position(|w| w == kind).unwrap() - 4;
        bytes[at..at + 4].copy_from_slice(&size.to_be_bytes());
        bytes
    }

    #[test]
    fn malformed_top_level_boxes_give_no_window() {
        let good = m4a(&elst_v0(&[(2000, 1024)]));
        // size 0 on mdat: "to end of file" swallows moov.
        assert_eq!(window(&with_size(good.clone(), b"mdat", 0)), None);
        // size smaller than the header.
        assert_eq!(window(&with_size(good.clone(), b"mdat", 4)), None);
        // size running past the end of the file.
        assert_eq!(window(&with_size(good.clone(), b"mdat", 1 << 30)), None);
        // size 1 with a 64-bit largesize of u64::MAX (and one that would wrap `at` back to 0).
        for large in [u64::MAX, u64::MAX - 15] {
            let mut bytes = bx(b"ftyp", b"M4A \0\0\0\0");
            bytes.extend_from_slice(&1u32.to_be_bytes());
            bytes.extend_from_slice(b"mdat");
            bytes.extend_from_slice(&large.to_be_bytes());
            bytes.extend_from_slice(&[0u8; 32]);
            assert_eq!(window(&bytes), None);
        }
        // Truncated file: moov's size says more than is there.
        assert_eq!(window(&good[..good.len() - 10]), None);
    }

    #[test]
    fn malformed_nested_boxes_give_no_window() {
        let good = m4a(&elst_v0(&[(2000, 1024)]));
        // A child (trak) larger than its parent (moov).
        assert_eq!(window(&with_size(good.clone(), b"trak", 10_000)), None);
        // A child smaller than its header.
        assert_eq!(window(&with_size(good.clone(), b"edts", 3)), None);
        // A child with size 1 and no room for a largesize.
        assert_eq!(window(&with_size(good, b"elst", 1)), None);
    }

    #[test]
    fn unusable_edit_lists_give_no_window() {
        // Truncated elst: count says one entry, no entry bytes.
        let mut truncated = elst_v0(&[(2000, 1024)]);
        truncated.truncate(10);
        assert_eq!(window(&m4a(&truncated)), None);
        // Absurd entry count.
        let mut absurd = elst_v0(&[(2000, 1024)]);
        absurd[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(window(&m4a(&absurd)), None);
        // No entries, two entries, an empty edit (media time -1).
        assert_eq!(window(&m4a(&elst_v0(&[]))), None);
        assert_eq!(window(&m4a(&elst_v0(&[(1000, 1024), (1000, 50_000)]))), None);
        assert_eq!(window(&m4a(&elst_v0(&[(2000, -1)]))), None);
        // Empty body.
        assert_eq!(window(&m4a(&[])), None);
    }

    #[test]
    fn zero_timescale_gives_no_window() {
        let mdia = bx(b"mdia", &bx(b"mdhd", &timescale_body(0)));
        let trak = bx(b"trak", &[bx(b"edts", &bx(b"elst", &elst_v0(&[(2000, 1024)]))), mdia].concat());
        let moov = bx(b"moov", &[bx(b"mvhd", &timescale_body(1000)), trak].concat());
        let bytes = [bx(b"ftyp", b"M4A \0\0\0\0"), moov].concat();
        assert_eq!(window(&bytes), None);
    }

    #[test]
    fn not_mp4_gives_no_window() {
        assert_eq!(window(b"ID3\x04\0\0\0\0\0\0rest of an mp3"), None);
        assert_eq!(window(b"abc"), None);
    }
}
