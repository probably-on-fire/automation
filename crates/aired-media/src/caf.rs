//! Core Audio Format (CAF) files: a structural check run before Symphonia sees one, and the
//! packet table's priming and length, which Symphonia reads but does not apply.
//!
//! Symphonia 0.5's CAF reader allocates from sizes it reads from the file: a magic cookie
//! (`kuki`) chunk's size goes to one allocation, and a packet table's (`pakt`) packet count to
//! `Vec::with_capacity`. [`check`] refuses a file whose `kuki` or `pakt` runs past the end of the
//! file, or whose packet count could not fit its own table (each entry takes at least a byte),
//! would have Symphonia reserve more than [`MAX_RESERVE_PER_FILE_BYTE`] times the file's size,
//! or exceeds [`MAX_PACKETS`].
//!
//! A packet table also says how many frames the encoder put in front (`priming`, an AAC
//! encoder's delay) and how many frames are real (`valid`); the decoder drops the first and
//! keeps the second. Like the other chunk walks: seeks only, checked arithmetic, strictly
//! forward.

use std::io::{self, Read, Seek, SeekFrom};

use crate::decode::MediaError;

/// The most packets a packet table may list. Symphonia keeps 32 bytes per packet, so this is
/// at most 128 MiB; it is a day of AAC at 48 kHz (1 024 frames a packet), four of ALAC.
pub(crate) const MAX_PACKETS: u64 = 4 << 20;
/// Symphonia reserves 32 bytes per listed packet; a real packet takes several bytes of the file
/// (its table entry and its audio), so this many bytes of reservation per byte of file is
/// already generous. Above it the count is a lie, and the file is refused.
pub(crate) const MAX_RESERVE_PER_FILE_BYTE: u64 = 8;
/// Bytes Symphonia keeps per listed packet.
const RESERVE_PER_PACKET: u64 = 32;
/// The packet table's fixed part: packet count, valid frames, priming and remainder frames.
const PAKT_HEADER: u64 = 24;

/// What a CAF file's packet table says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PacketTable {
    /// Frames the stream really holds, after `priming`.
    pub valid_frames: u64,
    /// Frames to drop from the start.
    pub priming: u64,
    /// Frames of padding after the valid ones.
    pub remainder: u64,
}

fn reject(why: &str) -> MediaError {
    MediaError::Rejected(format!("malformed file: {why}"))
}

fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool, MediaError> {
    match r.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(MediaError::Io(e)),
    }
}

/// `Ok(())` when a file that starts `caff` may be handed to Symphonia (see the module docs).
pub(crate) fn check<R: Read + Seek>(r: &mut R, len: u64) -> Result<(), MediaError> {
    walk(r, len).map(|_| ())
}

/// [`check`], and the packet table when there is one (`None` too when the stream is not CAF).
pub(crate) fn walk<R: Read + Seek>(r: &mut R, len: u64) -> Result<Option<PacketTable>, MediaError> {
    let mut head = [0u8; 8];
    r.seek(SeekFrom::Start(0))?;
    if !read_full(r, &mut head)? || &head[..4] != b"caff" {
        return Ok(None);
    }
    let mut table = None;
    let mut pos: u64 = 8;
    // Each step moves at least the 12-byte chunk header on.
    while let Some(body) = pos.checked_add(12).filter(|&b| b <= len) {
        let mut chunk = [0u8; 12];
        r.seek(SeekFrom::Start(pos))?;
        if !read_full(r, &mut chunk)? {
            break;
        }
        let kind = &chunk[..4];
        let size = i64::from_be_bytes(chunk[4..12].try_into().expect("eight bytes"));
        // Negative sizes: -1 is a data chunk running to the end of the file; Symphonia refuses
        // any other, and reads nothing more after the data chunk's either way.
        let Ok(size) = u64::try_from(size) else { break };
        let end = body.checked_add(size).filter(|&e| e <= len);
        match kind {
            b"kuki" if end.is_none() => return Err(reject("the CAF magic cookie runs past the end of the file")),
            b"pakt" => {
                if end.is_none() {
                    return Err(reject("the CAF packet table runs past the end of the file"));
                }
                if size < PAKT_HEADER {
                    break; // Symphonia refuses it.
                }
                let mut fixed = [0u8; PAKT_HEADER as usize];
                if !read_full(r, &mut fixed)? {
                    break;
                }
                let field = |at: usize| i64::from_be_bytes(fixed[at..at + 8].try_into().expect("eight bytes"));
                let packets = field(0);
                let valid = field(8);
                let priming = i32::from_be_bytes(fixed[16..20].try_into().expect("four bytes"));
                let remainder = i32::from_be_bytes(fixed[20..24].try_into().expect("four bytes"));
                let room = size - PAKT_HEADER;
                if u64::try_from(packets).is_ok_and(|p| p > room || p > MAX_PACKETS) {
                    return Err(reject(&format!("the CAF packet table lists {packets} packets in {room} bytes")));
                }
                if u64::try_from(packets).is_ok_and(|p| {
                    p.saturating_mul(RESERVE_PER_PACKET) > len.saturating_mul(MAX_RESERVE_PER_FILE_BYTE)
                }) {
                    return Err(reject(&format!(
                        "the CAF packet table lists {packets} packets, more than a {len}-byte file can hold"
                    )));
                }
                if let (Ok(valid_frames), Ok(priming), Ok(remainder)) =
                    (u64::try_from(valid), u64::try_from(priming), u64::try_from(remainder))
                {
                    table = Some(PacketTable { valid_frames, priming, remainder });
                }
            }
            _ => {}
        }
        let Some(end) = end else { break };
        pos = end;
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn chunk(kind: &[u8; 4], size: i64, body: &[u8]) -> Vec<u8> {
        [kind.to_vec(), size.to_be_bytes().to_vec(), body.to_vec()].concat()
    }

    fn caf(chunks: &[Vec<u8>]) -> Vec<u8> {
        [b"caff\0\x01\0\0".to_vec(), chunks.concat()].concat()
    }

    fn pakt(packets: i64, valid: i64, priming: i32, entries: &[u8]) -> Vec<u8> {
        let body = [
            packets.to_be_bytes().to_vec(),
            valid.to_be_bytes().to_vec(),
            priming.to_be_bytes().to_vec(),
            0i32.to_be_bytes().to_vec(),
            entries.to_vec(),
        ]
        .concat();
        chunk(b"pakt", body.len() as i64, &body)
    }

    fn run(bytes: &[u8]) -> Result<Option<PacketTable>, MediaError> {
        walk(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    #[test]
    fn reads_the_packet_table_after_the_data() {
        let f = caf(&[chunk(b"desc", 32, &[0; 32]), chunk(b"data", 8, &[0; 8]), pakt(2, 8_000, 2_112, &[4, 4])]);
        assert_eq!(run(&f).unwrap(), Some(PacketTable { valid_frames: 8_000, priming: 2_112, remainder: 0 }));
        assert_eq!(run(&caf(&[chunk(b"desc", 32, &[0; 32])])).unwrap(), None);
        assert_eq!(run(b"RIFF....WAVE").unwrap(), None);
        // A data chunk of unknown size ends the walk (it runs to the end of the file).
        assert_eq!(run(&caf(&[chunk(b"data", -1, &[0; 8])])).unwrap(), None);
    }

    #[test]
    fn hostile_sizes_are_rejected() {
        assert!(matches!(run(&caf(&[chunk(b"kuki", 1 << 40, &[0; 4])])), Err(MediaError::Rejected(_))));
        assert!(matches!(run(&caf(&[chunk(b"kuki", i64::MAX, &[0; 4])])), Err(MediaError::Rejected(_))));
        let mut big = pakt(1, 0, 0, &[4]);
        big[4..12].copy_from_slice(&(1i64 << 40).to_be_bytes());
        assert!(matches!(run(&caf(&[big])), Err(MediaError::Rejected(_))));
        // More packets than the table has bytes for.
        assert!(matches!(run(&caf(&[pakt(i64::MAX, 0, 0, &[4])])), Err(MediaError::Rejected(_))));
        assert!(matches!(run(&caf(&[pakt(3, 0, 0, &[4, 4])])), Err(MediaError::Rejected(_))));
        // A table whose every entry is one byte fits itself, but not the file: 2 000 packets
        // (64 000 bytes reserved) in a file of about 2 100 bytes.
        let crowded = caf(&[pakt(2_000, 0, 0, &[1; 2_000])]);
        assert!(2_000 * RESERVE_PER_PACKET > crowded.len() as u64 * MAX_RESERVE_PER_FILE_BYTE);
        assert!(matches!(run(&crowded), Err(MediaError::Rejected(m)) if m.contains("more than")));
        // A cookie that fits passes.
        assert!(run(&caf(&[chunk(b"kuki", 4, &[0; 4])])).is_ok());
    }

    #[test]
    fn garbage_never_panics() {
        let mut x: u32 = 0x2545_f491;
        for _ in 0..500 {
            let mut f = caf(&[]);
            for _ in 0..80 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                f.push(x as u8);
            }
            let _ = run(&f);
        }
    }
}
