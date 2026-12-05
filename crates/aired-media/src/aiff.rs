//! The length of an AIFF or AIFF-C file's sound data.
//!
//! Symphonia 0.5 counts the `SSND` chunk's eight-byte header (offset and block size) as sound
//! data: it reports a few frames too many, and when another chunk follows `SSND` it decodes
//! that chunk's first eight bytes as audio. The decoder keeps only the frames the chunk really
//! holds, read here.
//!
//! Like the other chunk walks: seeks only, every size checked with checked arithmetic, every
//! step strictly forward, anything malformed is "not known" (`None`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The `SSND` chunk's header before the samples: offset and block size, both `u32`.
const SSND_HEADER: u64 = 8;

/// Bytes of sound data the `SSND` chunk says it holds (its size less its header), or `None`
/// when the file is not AIFF/AIFF-C or has no readable `SSND` chunk. The size is the header's:
/// a file cut short still says how much it should hold.
pub(crate) fn sound_bytes(path: &Path) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    sound_bytes_in(&mut file, len)
}

fn sound_bytes_in<R: Read + Seek>(r: &mut R, len: u64) -> Option<u64> {
    let mut head = [0u8; 12];
    r.seek(SeekFrom::Start(0)).ok()?;
    r.read_exact(&mut head).ok()?;
    if &head[..4] != b"FORM" || !(&head[8..] == b"AIFF" || &head[8..] == b"AIFC") {
        return None;
    }
    let mut pos: u64 = 12;
    loop {
        let body = pos.checked_add(8).filter(|&b| b <= len)?;
        let mut chunk = [0u8; 8];
        r.seek(SeekFrom::Start(pos)).ok()?;
        r.read_exact(&mut chunk).ok()?;
        let size = u64::from(u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        if &chunk[..4] == b"SSND" {
            return size.checked_sub(SSND_HEADER);
        }
        // Chunks are padded to an even length; at least 8 bytes on.
        pos = body.checked_add(size)?.checked_add(size & 1)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn chunk(id: &[u8; 4], size: u32, data: &[u8]) -> Vec<u8> {
        [id.to_vec(), size.to_be_bytes().to_vec(), data.to_vec()].concat()
    }

    fn form(kind: &[u8; 4], chunks: &[Vec<u8>]) -> Vec<u8> {
        let body = chunks.concat();
        [b"FORM".to_vec(), (4 + body.len() as u32).to_be_bytes().to_vec(), kind.to_vec(), body].concat()
    }

    fn run(bytes: &[u8]) -> Option<u64> {
        sound_bytes_in(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    #[test]
    fn finds_the_sound_chunk_past_others() {
        let f = form(b"AIFF", &[chunk(b"COMM", 18, &[0; 18]), chunk(b"ANNO", 3, &[1, 2, 3, 0]), chunk(b"SSND", 12, &[0; 12])]);
        assert_eq!(run(&f), Some(4));
        let f = form(b"AIFC", &[chunk(b"FVER", 4, &[0; 4]), chunk(b"SSND", 108, &[0; 20])]);
        assert_eq!(run(&f), Some(100), "a cut-short file keeps its stated size");
    }

    #[test]
    fn other_or_malformed_files_are_not_known() {
        assert_eq!(run(b"RIFF\0\0\0\0WAVE"), None);
        assert_eq!(run(&form(b"AIFF", &[chunk(b"COMM", u32::MAX, &[0; 4])])), None);
        assert_eq!(run(&form(b"AIFF", &[chunk(b"SSND", 4, &[0; 4])])), None);
        assert_eq!(run(&form(b"8SVX", &[chunk(b"SSND", 12, &[0; 12])])), None);
        assert_eq!(run(b""), None);
    }
}
