//! Reading the post timers of a Broadcast Wave `cart` chunk (AES46-2002).
//!
//! The RIFF chunk list is walked with seeks, never read whole, and every step is bounds- and
//! overflow-checked and moves strictly forward. Anything malformed — a chunk running past the
//! end of the file, a cart chunk too short to hold its timers — reads as "no cart chunk".

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Offset of the eight post-timer entries inside the cart chunk's data.
const POST_TIMER_OFFSET: u64 = 684;
/// Eight entries of a four-byte ASCII usage id and a little-endian `u32`.
const POST_TIMER_BYTES: usize = 8 * 8;

/// The post timers Aired uses, in sample frames at the file's own rate. `None` when absent.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct CartTimers {
    /// `AUDs`: audio start.
    pub start: Option<u32>,
    /// `SEGs`: segue start.
    pub segue: Option<u32>,
    /// `AUDe`, or `EOD ` when there is no `AUDe`: audio end.
    pub end: Option<u32>,
    /// `INTe`: intro end.
    pub intro_end: Option<u32>,
}

/// The cart timers of the WAV file at `path`; `None` when it is not a RIFF/WAVE file, has no
/// cart chunk, or its chunk list is malformed before the cart chunk.
pub(crate) fn read_cart_timers(path: &Path) -> Option<CartTimers> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    find_timers(&mut file, len)
}

fn find_timers<R: Read + Seek>(r: &mut R, len: u64) -> Option<CartTimers> {
    let mut header = [0u8; 12];
    r.seek(SeekFrom::Start(0)).ok()?;
    r.read_exact(&mut header).ok()?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return None;
    }
    // The RIFF size field is not trusted; the file's real length bounds the walk.
    let mut pos: u64 = 12;
    loop {
        let data_start = pos.checked_add(8)?;
        if data_start > len {
            return None;
        }
        let mut chunk = [0u8; 8];
        r.seek(SeekFrom::Start(pos)).ok()?;
        r.read_exact(&mut chunk).ok()?;
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_end = data_start.checked_add(size)?;
        if data_end > len {
            return None;
        }
        if &chunk[..4] == b"cart" {
            if size < POST_TIMER_OFFSET + POST_TIMER_BYTES as u64 {
                return None;
            }
            let mut timers = [0u8; POST_TIMER_BYTES];
            r.seek(SeekFrom::Start(data_start.checked_add(POST_TIMER_OFFSET)?)).ok()?;
            r.read_exact(&mut timers).ok()?;
            return Some(parse_post_timers(&timers));
        }
        // Chunks are word aligned: an odd-sized chunk is followed by a pad byte. The next
        // position is at least 8 bytes on, so the walk always ends.
        pos = data_end.checked_add(size & 1)?;
    }
}

fn parse_post_timers(bytes: &[u8; POST_TIMER_BYTES]) -> CartTimers {
    let mut t = CartTimers::default();
    let mut eod = None;
    for entry in bytes.chunks_exact(8) {
        let value = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
        // The first entry with a given usage id counts.
        let slot = match &entry[..4] {
            b"AUDs" => &mut t.start,
            b"SEGs" => &mut t.segue,
            b"AUDe" => &mut t.end,
            b"EOD " => &mut eod,
            b"INTe" => &mut t.intro_end,
            _ => continue,
        };
        slot.get_or_insert(value);
    }
    t.end = t.end.or(eod);
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn chunk(id: &[u8; 4], size_field: u32, data: &[u8]) -> Vec<u8> {
        let mut c = id.to_vec();
        c.extend_from_slice(&size_field.to_le_bytes());
        c.extend_from_slice(data);
        c
    }

    fn cart_data(timers: &[(&[u8; 4], u32)]) -> Vec<u8> {
        let mut d = vec![0u8; 2048];
        d[..4].copy_from_slice(b"0101");
        for (i, (id, v)) in timers.iter().enumerate() {
            let at = POST_TIMER_OFFSET as usize + i * 8;
            d[at..at + 4].copy_from_slice(*id);
            d[at + 4..at + 8].copy_from_slice(&v.to_le_bytes());
        }
        d
    }

    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.concat();
        let mut f = b"RIFF".to_vec();
        f.extend_from_slice(&(4 + body.len() as u32).to_le_bytes());
        f.extend_from_slice(b"WAVE");
        f.extend_from_slice(&body);
        f
    }

    fn timers_of(bytes: &[u8]) -> Option<CartTimers> {
        find_timers(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    fn fmt() -> Vec<u8> {
        chunk(b"fmt ", 16, &[0u8; 16])
    }

    #[test]
    fn reads_timers() {
        let data = cart_data(&[(b"AUDs", 1), (b"SEGs", 2), (b"AUDe", 3), (b"INTe", 4), (b"EOD ", 9)]);
        let f = riff(&[fmt(), chunk(b"cart", 2048, &data), chunk(b"data", 4, &[0; 4])]);
        let t = timers_of(&f).unwrap();
        assert_eq!(t, CartTimers { start: Some(1), segue: Some(2), end: Some(3), intro_end: Some(4) });
    }

    #[test]
    fn eod_stands_in_for_aude_and_first_entry_wins() {
        let data = cart_data(&[(b"EOD ", 7), (b"SEGs", 2), (b"SEGs", 5)]);
        let t = timers_of(&riff(&[chunk(b"cart", 2048, &data)])).unwrap();
        assert_eq!(t, CartTimers { start: None, segue: Some(2), end: Some(7), intro_end: None });
    }

    #[test]
    fn no_cart_chunk_or_not_wave() {
        assert_eq!(timers_of(&riff(&[fmt(), chunk(b"data", 4, &[0; 4])])), None);
        let mut not_wave = riff(&[chunk(b"cart", 2048, &cart_data(&[(b"AUDs", 1)]))]);
        not_wave[8..12].copy_from_slice(b"AVI ");
        assert_eq!(timers_of(&not_wave), None);
        assert_eq!(timers_of(b"RIFF"), None);
        assert_eq!(timers_of(b""), None);
    }

    #[test]
    fn chunk_size_past_eof_is_no_cart() {
        // A chunk before the cart claims more bytes than the file has.
        let cart = chunk(b"cart", 2048, &cart_data(&[(b"AUDs", 1)]));
        let f = riff(&[chunk(b"LIST", 100_000, &[0; 8]), cart.clone()]);
        assert_eq!(timers_of(&f), None);
        // The cart chunk itself is cut short.
        let mut f = riff(&[fmt(), cart]);
        f.truncate(f.len() - 1);
        assert_eq!(timers_of(&f), None);
    }

    #[test]
    fn size_ffffffff_is_no_cart() {
        let cart = chunk(b"cart", 2048, &cart_data(&[(b"AUDs", 1)]));
        assert_eq!(timers_of(&riff(&[chunk(b"junk", u32::MAX, &[0; 8]), cart])), None);
        assert_eq!(timers_of(&riff(&[chunk(b"cart", u32::MAX, &cart_data(&[(b"AUDs", 1)]))])), None);
        // And on a reader whose stated length is near u64::MAX, nothing overflows.
        let f = riff(&[chunk(b"junk", u32::MAX, &[0; 8])]);
        assert_eq!(find_timers(&mut Cursor::new(&f), u64::MAX), None);
    }

    #[test]
    fn cart_shorter_than_the_timer_area_is_no_cart() {
        let short = cart_data(&[(b"AUDs", 1)])[..POST_TIMER_OFFSET as usize + POST_TIMER_BYTES - 1].to_vec();
        let size = short.len() as u32;
        assert_eq!(timers_of(&riff(&[chunk(b"cart", size, &short), vec![0]])), None);
        // Exactly long enough is fine.
        let exact = cart_data(&[(b"AUDs", 1)])[..POST_TIMER_OFFSET as usize + POST_TIMER_BYTES].to_vec();
        let t = timers_of(&riff(&[chunk(b"cart", exact.len() as u32, &exact)])).unwrap();
        assert_eq!(t.start, Some(1));
    }

    #[test]
    fn odd_size_chunk_is_padded() {
        let cart = chunk(b"cart", 2048, &cart_data(&[(b"AUDs", 42)]));
        // An odd 3-byte chunk, its pad byte, then the cart chunk.
        let padded = riff(&[chunk(b"odd ", 3, &[1, 2, 3, 0]), cart.clone()]);
        assert_eq!(timers_of(&padded).unwrap().start, Some(42));
        // Without the pad byte the walk is misaligned: no cart, and no panic or hang.
        let unpadded = riff(&[chunk(b"odd ", 3, &[1, 2, 3]), cart]);
        assert_eq!(timers_of(&unpadded), None);
    }

    #[test]
    fn zero_size_chunks_still_advance() {
        let zeros: Vec<Vec<u8>> = (0..1000).map(|_| chunk(b"zero", 0, &[])).collect();
        let mut chunks = zeros;
        chunks.push(chunk(b"cart", 2048, &cart_data(&[(b"SEGs", 5)])));
        assert_eq!(timers_of(&riff(&chunks)).unwrap().segue, Some(5));
    }

    #[test]
    fn garbage_never_panics() {
        // Deterministic pseudo-random bytes behind a valid RIFF/WAVE header.
        let mut x: u32 = 0x1234_5678;
        for _ in 0..200 {
            let mut f = b"RIFF\0\0\0\0WAVE".to_vec();
            for _ in 0..64 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                f.push(x as u8);
            }
            let _ = timers_of(&f);
        }
    }
}
