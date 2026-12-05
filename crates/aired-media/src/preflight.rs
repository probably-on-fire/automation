//! Cheap structural checks run before Symphonia's probe sees a file.
//!
//! Symphonia 0.5 allocates from counts and sizes it reads from the file before checking them
//! against anything: an MP4 sample table's entry count goes straight into
//! `Vec::with_capacity`, and a RIFF `INFO` entry's length into `vec![0; len]`. A 1 KB hostile
//! file can so ask for gigabytes, and an allocation failure aborts the process (it is not a
//! panic that `catch_unwind` could stop). These checks reject such files first.
//!
//! They only ever reject: a file that passes is decoded exactly as before, and every check
//! here is something a well-formed file satisfies. Like the other hand-written parsers, every
//! size is checked against the real file length with checked arithmetic, every step moves
//! strictly forward, and nothing larger than the file (and never more than 64 MiB) is read.

use std::io::{self, Read, Seek, SeekFrom};

use crate::decode::MediaError;

/// The `moov` box is metadata only; one larger than this cannot be checked cheaply, so it is
/// refused (a well-formed `moov` this size would describe days of audio).
const MAX_MOOV: u64 = 64 << 20;

/// Containers walked on the way from `moov` to the sample tables.
const CONTAINERS: [&[u8; 4]; 4] = [b"trak", b"mdia", b"minf", b"stbl"];

/// `Ok` when the stream (`len` bytes) may be handed to Symphonia; `Rejected` when its
/// structure would make Symphonia allocate more than the file could hold. Streams that are not
/// MP4 (`ftyp` box first), RIFF/WAVE or CAF ([`crate::caf::check`]) pass untouched. For an MP4
/// file the checked `moov` body comes back, so nothing reads it twice.
pub(crate) fn check_stream<R: Read + Seek>(r: &mut R, len: u64) -> Result<Option<Vec<u8>>, MediaError> {
    r.seek(SeekFrom::Start(0))?;
    let mut head = [0u8; 12];
    if !read_full(r, &mut head)? {
        return Ok(None);
    }
    if &head[4..8] == b"ftyp" {
        check_mp4(r, len)
    } else if &head[..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        check_riff(r, len).map(|()| None)
    } else if &head[..4] == b"caff" {
        crate::caf::check(r, len).map(|()| None)
    } else {
        Ok(None)
    }
}

/// Reads exactly `buf.len()` bytes; `false` when the stream ends first.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool, MediaError> {
    match r.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(MediaError::Io(e)),
    }
}

fn reject(why: &str) -> MediaError {
    MediaError::Rejected(format!("malformed file: {why}"))
}

/// RIFF/WAVE: every chunk Symphonia reads before `data` must lie inside the file. The `data`
/// chunk itself may say more than the file holds (a stream written before its length was
/// known reads to the end of the file); Symphonia stops its chunk walk there.
fn check_riff<R: Read + Seek>(r: &mut R, len: u64) -> Result<(), MediaError> {
    let mut pos: u64 = 12;
    loop {
        let Some(data_start) = pos.checked_add(8).filter(|&d| d <= len) else {
            // No room for another chunk header: Symphonia reports the missing data chunk.
            return Ok(());
        };
        let mut chunk = [0u8; 8];
        r.seek(SeekFrom::Start(pos))?;
        if !read_full(r, &mut chunk)? {
            return Ok(());
        }
        if &chunk[..4] == b"data" {
            return Ok(());
        }
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_end = data_start + size;
        if data_end > len {
            return Err(reject(&format!(
                "the {:?} chunk runs past the end of the file",
                String::from_utf8_lossy(&chunk[..4])
            )));
        }
        // Word alignment: an odd-sized chunk is followed by a pad byte. Always ≥ 8 bytes on.
        pos = data_end + (size & 1);
    }
}

/// MP4: the first `moov` box must fit the file and the 64 MiB limit, every box on the way to
/// the sample tables must fit its parent, and each sample table's entries must fit its box.
/// A file with no readable `moov` passes (Symphonia reports it). The checked `moov` body comes
/// back.
fn check_mp4<R: Read + Seek>(r: &mut R, len: u64) -> Result<Option<Vec<u8>>, MediaError> {
    let mut at = 0u64;
    while let Some(after_header) = at.checked_add(8).filter(|&h| h <= len) {
        r.seek(SeekFrom::Start(at))?;
        let mut head = [0u8; 16];
        if !read_full(r, &mut head[..8])? {
            return Ok(None);
        }
        let mut size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        let mut header = 8;
        if size == 1 {
            if after_header.checked_add(8).is_none_or(|h| h > len) || !read_full(r, &mut head[8..16])? {
                return Err(reject("a box header is cut short"));
            }
            size = u64::from_be_bytes(head[8..16].try_into().expect("8 bytes"));
            header = 16;
        } else if size == 0 {
            size = len - at;
        }
        let end = at.checked_add(size).filter(|&e| size >= header && e <= len);
        let is_moov = &head[4..8] == b"moov";
        let Some(end) = end else {
            if is_moov {
                return Err(reject("the moov box runs past the end of the file"));
            }
            // Symphonia stops at (or fails on) a box running past the end; no moov follows.
            return Ok(None);
        };
        if is_moov {
            let body_len = size - header;
            if body_len > MAX_MOOV {
                return Err(reject("the moov box is larger than 64 MiB"));
            }
            let mut body = vec![0u8; usize::try_from(body_len).map_err(|_| reject("the moov box is too large"))?];
            if !read_full(r, &mut body)? {
                return Err(reject("the moov box is cut short"));
            }
            check_moov(&body)?;
            return Ok(Some(body));
        }
        // size >= header >= 8, so `at` strictly moves forward.
        at = end;
    }
    Ok(None)
}

/// Walks `moov` down to every `stbl` and checks the sample tables there.
fn check_moov(moov: &[u8]) -> Result<(), MediaError> {
    for child in boxes(moov) {
        let (kind, body) = child?;
        if kind == b"trak" {
            check_container(body, 1)?;
        }
    }
    Ok(())
}

/// `body` is the body of `CONTAINERS[depth - 1]`; its children are checked, and the next
/// container on the way to `stbl` is walked into.
fn check_container(body: &[u8], depth: usize) -> Result<(), MediaError> {
    for item in boxes(body) {
        let (kind, child) = item?;
        if depth == CONTAINERS.len() {
            check_sample_table(kind, child)?;
        } else if kind == CONTAINERS[depth] {
            check_container(child, depth + 1)?;
        }
    }
    Ok(())
}

/// For the tables Symphonia sizes by their declared count: the entries must fit the box.
fn check_sample_table(kind: &[u8; 4], body: &[u8]) -> Result<(), MediaError> {
    // (bytes before the count, bytes per entry). stsz has a constant sample size before its
    // count; its entries are present only when that size is 0.
    let (count_at, entry_bytes) = match kind {
        b"stsz" => (8, 4),
        b"stco" => (4, 4),
        b"co64" => (4, 8),
        b"stts" => (4, 8),
        b"stsc" => (4, 12),
        _ => return Ok(()),
    };
    let name = String::from_utf8_lossy(kind);
    let count_bytes = body.get(count_at..count_at + 4).ok_or_else(|| reject(&format!("the {name} box is cut short")))?;
    let count = u64::from(u32::from_be_bytes(count_bytes.try_into().expect("4 bytes")));
    if kind == b"stsz" && body[4..8] != [0, 0, 0, 0] {
        return Ok(());
    }
    let room = (body.len() - count_at - 4) as u64;
    if count * entry_bytes > room {
        return Err(reject(&format!("the {name} box holds fewer entries than it declares")));
    }
    Ok(())
}

/// The direct child boxes of a box body, one at a time: (type, body). A child running past
/// its parent's end (or smaller than its own header) is an error, and ends the walk: Symphonia
/// would read on past the parent. Lazy, so a `moov` of millions of tiny boxes costs time in
/// proportion to its size and no memory.
fn boxes(body: &[u8]) -> impl Iterator<Item = Result<(&[u8; 4], &[u8]), MediaError>> {
    let mut rest = body;
    std::iter::from_fn(move || {
        if rest.len() < 8 {
            return None;
        }
        let kind: &[u8; 4] = rest[4..8].try_into().expect("4 bytes");
        let (size, header) = match u32::from_be_bytes(rest[..4].try_into().expect("4 bytes")) {
            0 => (rest.len() as u64, 8u64),
            1 => match rest.get(8..16) {
                Some(large) => (u64::from_be_bytes(large.try_into().expect("8 bytes")), 16),
                None => {
                    rest = &[];
                    return Some(Err(reject("a box header is cut short")));
                }
            },
            n => (u64::from(n), 8),
        };
        if size < header || size > rest.len() as u64 {
            rest = &[];
            return Some(Err(reject(&format!("the {} box runs past its parent", String::from_utf8_lossy(kind)))));
        }
        let (size, header) = (size as usize, header as usize);
        let item = (kind, &rest[header..size]);
        rest = &rest[size..];
        Some(Ok(item))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn run(bytes: &[u8]) -> Result<(), MediaError> {
        check_stream(&mut Cursor::new(bytes), bytes.len() as u64).map(drop)
    }

    fn is_rejected(bytes: &[u8]) -> bool {
        matches!(run(bytes), Err(MediaError::Rejected(_)))
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    /// A table body: version/flags, `prefix`, count, then `entries` bytes.
    fn table(prefix: &[u8], count: u32, entries: usize) -> Vec<u8> {
        let mut b = vec![0u8; 4];
        b.extend_from_slice(prefix);
        b.extend_from_slice(&count.to_be_bytes());
        b.extend(vec![0u8; entries]);
        b
    }

    fn mp4_with(stbl_children: &[Vec<u8>]) -> Vec<u8> {
        let stbl = bx(b"stbl", &stbl_children.concat());
        let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &stbl)));
        let moov = bx(b"moov", &[bx(b"mvhd", &[0u8; 100]), trak].concat());
        [bx(b"ftyp", b"M4A \0\0\0\0"), bx(b"mdat", &[0u8; 64]), moov].concat()
    }

    #[test]
    fn well_formed_tables_pass() {
        let ok = mp4_with(&[
            bx(b"stts", &table(&[], 1, 8)),
            bx(b"stsc", &table(&[], 2, 24)),
            bx(b"stsz", &table(&[0, 0, 0, 0], 3, 12)),
            bx(b"stco", &table(&[], 1, 4)),
            bx(b"co64", &table(&[], 1, 8)),
        ]);
        run(&ok).unwrap();
        // A constant sample size carries no entries, whatever the count.
        run(&mp4_with(&[bx(b"stsz", &table(&[0, 0, 4, 0], u32::MAX, 0))])).unwrap();
    }

    #[test]
    fn overstated_entry_counts_are_rejected() {
        for (kind, prefix, entry) in [
            (b"stts", &[][..], 8),
            (b"stsc", &[][..], 12),
            (b"stsz", &[0, 0, 0, 0][..], 4),
            (b"stco", &[][..], 4),
            (b"co64", &[][..], 8),
        ] {
            assert!(is_rejected(&mp4_with(&[bx(kind, &table(prefix, u32::MAX, 0))])), "{kind:?}");
            assert!(is_rejected(&mp4_with(&[bx(kind, &table(prefix, 2, entry))])), "{kind:?}");
            run(&mp4_with(&[bx(kind, &table(prefix, 2, 2 * entry))])).unwrap();
            // Too short to hold even the count.
            assert!(is_rejected(&mp4_with(&[bx(kind, &[0u8; 4])])), "{kind:?}");
        }
    }

    #[test]
    fn boxes_running_past_their_parent_are_rejected() {
        let good = mp4_with(&[bx(b"stts", &table(&[], 1, 8))]);
        let set_size = |kind: &[u8; 4], size: u32| {
            let mut b = good.clone();
            let at = b.windows(4).position(|w| w == kind).unwrap() - 4;
            b[at..at + 4].copy_from_slice(&size.to_be_bytes());
            b
        };
        assert!(is_rejected(&set_size(b"minf", 10_000)));
        assert!(is_rejected(&set_size(b"stts", 3)));
        assert!(is_rejected(&set_size(b"moov", 1 << 30)));
        // A 64-bit size of u64::MAX on a child.
        let mut big = good.clone();
        let at = big.windows(4).position(|w| w == b"mvhd").unwrap() - 4;
        big[at..at + 4].copy_from_slice(&1u32.to_be_bytes());
        big[at + 8..at + 16].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(is_rejected(&big));
    }

    /// A `moov` of two million 8-byte boxes: walked one box at a time (it used to be collected
    /// into a Vec of every child first, hundreds of MB for a 64 MiB `moov`), and the tables
    /// after them are still checked.
    #[test]
    fn a_moov_of_millions_of_tiny_boxes_is_walked_lazily() {
        let tiny: Vec<u8> = bx(b"free", &[]).repeat(2_000_000);
        let file = |stsz_count: u32| {
            let stbl = bx(b"stbl", &bx(b"stsz", &table(&[0, 0, 0, 0], stsz_count, 4)));
            let trak = bx(b"trak", &bx(b"mdia", &[tiny.as_slice(), &bx(b"minf", &stbl)].concat()));
            let moov = bx(b"moov", &[tiny.as_slice(), &trak].concat());
            [bx(b"ftyp", b"M4A \0\0\0\0"), moov].concat()
        };
        let started = std::time::Instant::now();
        run(&file(1)).unwrap();
        assert!(is_rejected(&file(u32::MAX)), "the table after the tiny boxes was not checked");
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
        // The walk yields one box at a time, and stops at the first bad one.
        let bytes = [bx(b"free", &[]), vec![0, 0, 0, 99, b'x', b'x', b'x', b'x']].concat();
        let mut it = boxes(&bytes);
        assert!(it.next().unwrap().is_ok());
        assert!(it.next().unwrap().is_err());
        assert!(it.next().is_none());
    }

    #[test]
    fn mp4_without_moov_or_with_odd_top_level_passes_to_symphonia() {
        run(&[bx(b"ftyp", b"M4A \0\0\0\0"), bx(b"mdat", &[0u8; 16])].concat()).unwrap();
        // An mdat running past the end: no moov can follow, Symphonia reports the file.
        let mut f = [bx(b"ftyp", b"M4A \0\0\0\0"), bx(b"mdat", &[0u8; 16])].concat();
        let at = f.windows(4).position(|w| w == b"mdat").unwrap() - 4;
        f[at..at + 4].copy_from_slice(&(1u32 << 30).to_be_bytes());
        run(&f).unwrap();
    }

    fn chunk(id: &[u8; 4], size: u32, data: &[u8]) -> Vec<u8> {
        let mut c = id.to_vec();
        c.extend_from_slice(&size.to_le_bytes());
        c.extend_from_slice(data);
        c
    }

    fn riff(riff_len: u32, chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut f = b"RIFF".to_vec();
        f.extend_from_slice(&riff_len.to_le_bytes());
        f.extend_from_slice(b"WAVE");
        f.extend_from_slice(&chunks.concat());
        f
    }

    #[test]
    fn riff_chunk_past_the_end_is_rejected_but_data_may_run_to_the_end() {
        let fmt = chunk(b"fmt ", 16, &[0u8; 16]);
        // A LIST/INFO entry claiming 4 GB inside a RIFF that says 4 GB.
        let info = chunk(b"INAM", u32::MAX - 100, b"x");
        let list = chunk(b"LIST", u32::MAX - 50, &[b"INFO".to_vec(), info].concat());
        assert!(is_rejected(&riff(u32::MAX, &[fmt.clone(), list, chunk(b"data", 4, &[0; 4])])));
        // A data chunk saying more than the file holds is allowed (read to the end).
        run(&riff(u32::MAX, &[fmt.clone(), chunk(b"data", u32::MAX, &[0; 4])])).unwrap();
        // Chunks after data are never looked at.
        run(&riff(u32::MAX, &[fmt.clone(), chunk(b"data", 4, &[0; 4]), chunk(b"junk", u32::MAX, &[])])).unwrap();
        // Well-formed, with an odd chunk and its pad byte.
        run(&riff(40, &[fmt, chunk(b"odd ", 3, &[1, 2, 3, 0]), chunk(b"data", 4, &[0; 4])])).unwrap();
    }

    #[test]
    fn other_files_pass() {
        run(b"ID3\x04\0\0\0\0\0\0rest of an mp3").unwrap();
        run(b"abc").unwrap();
        run(b"").unwrap();
    }

    #[test]
    fn garbage_never_panics() {
        let mut x: u32 = 0x1234_5678;
        for i in 0..400 {
            let mut f = if i % 2 == 0 { b"RIFF\0\0\0\0WAVE".to_vec() } else { bx(b"ftyp", b"M4A \0\0\0\0") };
            for _ in 0..96 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                f.push(x as u8);
            }
            let _ = run(&f);
        }
    }
}
