//! Block rings: one writer process, any number of reader processes.
//!
//! Each slot carries a stamp in front of one block of samples: 0 while empty or being written,
//! else `index + 1` in its low 48 bits and, in its top 16, how many times that same index was
//! written again (an engine re-rendering blocks after a late state record), so no two writes of
//! a slot leave the same stamp. Readers check the stamp before and after copying, seqlock
//! style, so a block that changed underneath them, even into the same index, reads as a miss
//! instead of torn audio. Block numbers (10 ms since 1970) stay far below 2^48.

use crate::mapfile::MapFile;
use crate::{Geometry, RingError, wall_ms};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

const MAGIC: u64 = u64::from_le_bytes(*b"AIREDRNG");
const VERSION: u32 = 1;
const HEADER: usize = 64;

const OFF_VERSION: usize = 8;
const OFF_SAMPLE_RATE: usize = 12;
/// u16 channels then u16 0, accessed as one little-endian u32.
const OFF_CHANNELS: usize = 16;
const OFF_BLOCK_FRAMES: usize = 20;
const OFF_SLOTS: usize = 24;
const OFF_WRITER_PID: usize = 28;
const OFF_WRITER_HEARTBEAT_MS: usize = 32;

/// Stamp u64, a zero u64, then the samples.
const SLOT_SAMPLES: usize = 16;
/// The part of a stamp that holds `index + 1`; the bits above count rewrites.
const STAMP_INDEX: u64 = (1 << 48) - 1;
const STAMP_REWRITE: u64 = 1 << 48;

/// Anything that can hand over block `index` of a feed.
pub trait BlockSource {
    /// Copies block `index` into `out` and returns true, or returns false if that block is not
    /// (or no longer) available intact. `out` must be `block_samples()` long.
    fn read_block(&self, index: u64, out: &mut [f32]) -> bool;
}

/// The mapped ring file, shared by the writer and reader types.
struct Ring {
    map: MapFile,
    g: Geometry,
    slot_size: usize,
}

impl Ring {
    fn open(path: &Path, g: Geometry) -> Result<Ring, RingError> {
        Ring::open_with(path, g, true)
    }

    fn open_with(path: &Path, g: Geometry, create: bool) -> Result<Ring, RingError> {
        let (slot_size, size) = sizes(g)?;
        let init = |m: &MapFile| {
            m.u32_at(OFF_VERSION).store(VERSION, Ordering::Relaxed);
            m.u32_at(OFF_SAMPLE_RATE).store(g.sample_rate, Ordering::Relaxed);
            m.u32_at(OFF_CHANNELS).store(u32::from(g.channels), Ordering::Relaxed);
            m.u32_at(OFF_BLOCK_FRAMES).store(g.block_frames, Ordering::Relaxed);
            m.u32_at(OFF_SLOTS).store(g.slots, Ordering::Relaxed);
        };
        let map = if create {
            MapFile::open(path, size, MAGIC, init)?
        } else {
            MapFile::open_existing(path, size, MAGIC, init)?
        };
        let version = map.u32_at(OFF_VERSION).load(Ordering::Relaxed);
        if version != VERSION {
            return Err(RingError::VersionMismatch { found: version });
        }
        let found = Geometry {
            sample_rate: map.u32_at(OFF_SAMPLE_RATE).load(Ordering::Relaxed),
            // Non-zero padding bits mean a foreign layout; 0 channels never matches.
            channels: u16::try_from(map.u32_at(OFF_CHANNELS).load(Ordering::Relaxed))
                .unwrap_or(0),
            block_frames: map.u32_at(OFF_BLOCK_FRAMES).load(Ordering::Relaxed),
            slots: map.u32_at(OFF_SLOTS).load(Ordering::Relaxed),
        };
        if found != g {
            return Err(RingError::GeometryMismatch { expected: g, found });
        }
        Ok(Ring { map, g, slot_size })
    }

    fn slot_offset(&self, index: u64) -> usize {
        HEADER + (index % u64::from(self.g.slots)) as usize * self.slot_size
    }

    fn stamp(&self, index: u64) -> &AtomicU64 {
        self.map.u64_at(self.slot_offset(index))
    }

    /// The sample words of `index`'s slot, in order.
    fn samples(&self, index: u64) -> impl Iterator<Item = &AtomicU32> {
        let first = self.slot_offset(index) + SLOT_SAMPLES;
        (0..self.g.block_samples()).map(move |i| self.map.u32_at(first + 4 * i))
    }
}

/// Slot size (rounded up to 64 bytes) and total file size for `g`.
fn sizes(g: Geometry) -> Result<(usize, u64), RingError> {
    let invalid = || {
        RingError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unusable ring geometry {g:?}"),
        ))
    };
    if g.slots == 0 || g.block_samples() == 0 {
        return Err(invalid());
    }
    let slot = (SLOT_SAMPLES as u64 + 4 * g.block_samples() as u64).next_multiple_of(64);
    let size = slot
        .checked_mul(u64::from(g.slots))
        .and_then(|s| s.checked_add(HEADER as u64))
        .ok_or_else(invalid)?;
    let slot = usize::try_from(slot).map_err(|_| invalid())?;
    Ok((slot, size))
}

/// The single writer of a ring.
pub struct RingWriter {
    ring: Ring,
}

impl RingWriter {
    /// Opens or creates the ring, clears every stamp (nothing a previous writer left is
    /// readable any more) and records this process as the writer.
    pub fn open(path: &Path, g: Geometry) -> Result<RingWriter, RingError> {
        let ring = Ring::open(path, g)?;
        for slot in 0..u64::from(g.slots) {
            ring.stamp(slot).store(0, Ordering::Relaxed);
        }
        // Keeps the clears ordered before this writer's later stores. It does not make them
        // visible to readers at any particular moment; a reader may still see an old stamp until
        // the clear reaches it, which only means it can read an old intact block, never a torn one.
        fence(Ordering::Release);
        ring.map.u32_at(OFF_WRITER_PID).store(std::process::id(), Ordering::Relaxed);
        let w = RingWriter { ring };
        w.heartbeat();
        Ok(w)
    }

    /// Writes block `index` into slot `index % slots`.
    ///
    /// Panics if `samples.len() != g.block_samples()`.
    pub fn write_block(&mut self, index: u64, samples: &[f32]) {
        assert_eq!(
            samples.len(),
            self.ring.g.block_samples(),
            "write_block: wrong number of samples"
        );
        let stamp = self.ring.stamp(index);
        let want = index.wrapping_add(1) & STAMP_INDEX;
        // Only this writer stores stamps, so the old one is what it last wrote.
        let old = stamp.load(Ordering::Relaxed);
        let new = if old != 0 && old & STAMP_INDEX == want { old.wrapping_add(STAMP_REWRITE) } else { want };
        stamp.store(0, Ordering::Relaxed);
        // Orders the stamp clear before every sample store below: a reader that sees any new
        // sample (and then fences with Acquire) also sees the stamp as 0 or newer.
        fence(Ordering::Release);
        for (word, s) in self.ring.samples(index).zip(samples) {
            word.store(s.to_bits(), Ordering::Relaxed);
        }
        stamp.store(new, Ordering::Release);
    }

    /// Records that the writer is alive (wall-clock milliseconds).
    pub fn heartbeat(&self) {
        self.ring.map.u64_at(OFF_WRITER_HEARTBEAT_MS).store(wall_ms(), Ordering::Relaxed);
    }

    /// Whether `path` still names the file this writer has mapped. False once it (or its
    /// folder) was removed or replaced: open the path again, or readers never see this
    /// writer's blocks. Does a `stat` (Windows: an open) of the path; call it about once a
    /// second, not per block.
    pub fn still_at(&self, path: &Path) -> bool {
        self.ring.map.still_at(path)
    }

    #[cfg(test)]
    fn stamp(&self, index: u64) -> &AtomicU64 {
        self.ring.stamp(index)
    }
}

/// A reader of a ring; any number may be open at once, in any process.
pub struct RingReader {
    ring: Ring,
}

impl RingReader {
    pub fn open(path: &Path, g: Geometry) -> Result<RingReader, RingError> {
        Ok(RingReader { ring: Ring::open(path, g)? })
    }

    /// As [`RingReader::open`], but a missing file is an error (`Io`, `NotFound`), never
    /// created: for a process (the supervisor) that only looks at a ring another one writes.
    pub fn open_existing(path: &Path, g: Geometry) -> Result<RingReader, RingError> {
        Ok(RingReader { ring: Ring::open_with(path, g, false)? })
    }

    /// The pid of the writer that last opened the ring (0 before any).
    pub fn writer_pid(&self) -> u32 {
        self.ring.map.u32_at(OFF_WRITER_PID).load(Ordering::Relaxed)
    }

    /// The writer's last heartbeat, wall-clock milliseconds (0 before any).
    pub fn writer_heartbeat_ms(&self) -> u64 {
        self.ring.map.u64_at(OFF_WRITER_HEARTBEAT_MS).load(Ordering::Relaxed)
    }

    /// Whether `path` still names the file this reader has mapped (see
    /// [`RingWriter::still_at`]).
    pub fn still_at(&self, path: &Path) -> bool {
        self.ring.map.still_at(path)
    }
}

impl BlockSource for RingReader {
    fn read_block(&self, index: u64, out: &mut [f32]) -> bool {
        if out.len() != self.ring.g.block_samples() {
            return false;
        }
        let want = index.wrapping_add(1) & STAMP_INDEX;
        let stamp = self.ring.stamp(index);
        let s1 = stamp.load(Ordering::Acquire);
        if s1 == 0 || s1 & STAMP_INDEX != want {
            return false;
        }
        for (o, word) in out.iter_mut().zip(self.ring.samples(index)) {
            *o = f32::from_bits(word.load(Ordering::Relaxed));
        }
        // Orders the sample loads before the second stamp load (pairs with the writer's
        // Release fence after it clears the stamp).
        fence(Ordering::Acquire);
        stamp.load(Ordering::Relaxed) == s1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Geometry, RingError, Role, ring_path, station_dir};
    use std::sync::atomic::Ordering;

    fn pattern(g: Geometry, index: u64) -> Vec<f32> {
        (0..g.block_samples())
            .map(|i| (index as f32) * 1000.0 + i as f32 * 0.5 - 7.25)
            .collect()
    }

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, Geometry) {
        let dir = tempfile::tempdir().unwrap();
        let path = ring_path(dir.path(), "wwkz-fm", Role::EngineA).unwrap();
        (dir, path, Geometry::program(48_000))
    }

    fn read(r: &RingReader, g: Geometry, index: u64) -> Option<Vec<f32>> {
        let mut out = vec![0.0f32; g.block_samples()];
        r.read_block(index, &mut out).then_some(out)
    }

    #[test]
    fn written_block_reads_back_exactly() {
        let (_dir, path, g) = setup();
        let mut w = RingWriter::open(&path, g).unwrap();
        let r = RingReader::open(&path, g).unwrap();
        let want = pattern(g, 7);
        w.write_block(7, &want);
        let got = read(&r, g, 7).expect("block 7 should read back");
        let bits = |v: &[f32]| v.iter().map(|s| s.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&got), bits(&want));
    }

    #[test]
    fn supervisor_view_of_a_ring() {
        let (_dir, path, g) = setup();
        // Looking never makes the file.
        assert!(RingReader::open_existing(&path, g).is_err());
        assert!(!path.exists());
        let w = RingWriter::open(&path, g).unwrap();
        w.heartbeat();
        let r = RingReader::open_existing(&path, g).unwrap();
        assert_eq!(r.writer_pid(), std::process::id());
        assert!(r.writer_heartbeat_ms() > 1_700_000_000_000);
    }

    #[test]
    fn wrong_index_misses() {
        let (_dir, path, g) = setup();
        let mut w = RingWriter::open(&path, g).unwrap();
        let r = RingReader::open(&path, g).unwrap();
        w.write_block(7, &pattern(g, 7));
        assert!(read(&r, g, 8).is_none());
        assert!(read(&r, g, 7 + 64).is_none());
    }

    #[test]
    fn overwritten_slot_misses_old_index() {
        let (_dir, path, g) = setup();
        let mut w = RingWriter::open(&path, g).unwrap();
        let r = RingReader::open(&path, g).unwrap();
        w.write_block(7, &pattern(g, 7));
        w.write_block(71, &pattern(g, 71));
        assert!(read(&r, g, 7).is_none());
        assert_eq!(read(&r, g, 71), Some(pattern(g, 71)));
    }

    /// A block written again under the same index (an engine re-rendering after a late
    /// record) gets a new stamp, so a reader that copied part of the old samples and part of the
    /// new ones sees the stamp change and misses, instead of taking a torn block.
    #[test]
    fn rewritten_block_gets_a_new_stamp() {
        let (_dir, path, g) = setup();
        let mut w = RingWriter::open(&path, g).unwrap();
        let r = RingReader::open(&path, g).unwrap();
        let mut stamps = Vec::new();
        for n in 0..3u64 {
            let samples: Vec<f32> = pattern(g, 7).iter().map(|s| s + n as f32).collect();
            w.write_block(7, &samples);
            stamps.push(w.stamp(7).load(Ordering::Relaxed));
            assert_eq!(read(&r, g, 7), Some(samples), "write {n}");
        }
        assert!(stamps[0] != stamps[1] && stamps[1] != stamps[2], "{stamps:?}");
        // Another index in the slot starts afresh, and is not mistaken for 7.
        w.write_block(71, &pattern(g, 71));
        assert!(read(&r, g, 7).is_none());
        assert_eq!(read(&r, g, 71), Some(pattern(g, 71)));
    }

    #[test]
    fn half_written_slot_misses() {
        let (_dir, path, g) = setup();
        let mut w = RingWriter::open(&path, g).unwrap();
        let r = RingReader::open(&path, g).unwrap();
        // Fresh writer: every stamp is 0, nothing is readable.
        for index in [0, 1, 7, 63, 64, 1_000_000] {
            assert!(read(&r, g, index).is_none());
        }
        // A writer that died between clearing the stamp and finishing the samples.
        w.write_block(7, &pattern(g, 7));
        w.stamp(7).store(0, Ordering::Relaxed);
        assert!(read(&r, g, 7).is_none());
    }

    #[test]
    fn mappings_notice_their_file_was_replaced() {
        let (dir, path, g) = setup();
        let w = RingWriter::open(&path, g).unwrap();
        let r = RingReader::open(&path, g).unwrap();
        assert!(w.still_at(&path) && r.still_at(&path));
        std::fs::remove_dir_all(dir.path().join("wwkz-fm")).unwrap();
        assert!(!w.still_at(&path) && !r.still_at(&path));
        let fresh = RingWriter::open(&path, g).unwrap();
        assert!(fresh.still_at(&path));
        assert!(!w.still_at(&path) && !r.still_at(&path));
    }

    #[test]
    fn writer_reopen_clears_stamps() {
        let (_dir, path, g) = setup();
        let mut w = RingWriter::open(&path, g).unwrap();
        w.write_block(7, &pattern(g, 7));
        drop(w);
        let _w = RingWriter::open(&path, g).unwrap();
        let r = RingReader::open(&path, g).unwrap();
        assert!(read(&r, g, 7).is_none());
    }

    #[test]
    fn open_with_different_geometry_fails() {
        let (_dir, path, g) = setup();
        let _w = RingWriter::open(&path, g).unwrap();
        match RingReader::open(&path, Geometry::program(44_100)) {
            Err(RingError::SizeMismatch { .. }) | Err(RingError::GeometryMismatch { .. }) => {}
            Err(e) => panic!("unexpected error {e:?}"),
            Ok(_) => panic!("open with a different geometry succeeded"),
        }
    }

    #[test]
    fn bad_station_id_rejected() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            station_dir(dir.path(), "WWKZ FM"),
            Err(RingError::BadStationId(_))
        ));
        assert!(matches!(
            ring_path(dir.path(), "WWKZ FM", Role::EngineA),
            Err(RingError::BadStationId(_))
        ));
    }

    #[test]
    fn equal_size_different_geometry_fails() {
        let (_dir, path, g) = setup();
        let _w = RingWriter::open(&path, g).unwrap();
        let other = Geometry { sample_rate: 48_001, ..g };
        assert_eq!(sizes(other).unwrap().1, sizes(g).unwrap().1);
        match RingReader::open(&path, other) {
            Err(RingError::GeometryMismatch { expected, found }) => {
                assert_eq!((expected, found), (other, g));
            }
            Err(e) => panic!("unexpected error {e:?}"),
            Ok(_) => panic!("open with a different geometry succeeded"),
        }
    }

    #[test]
    fn wrong_version_fails() {
        let (_dir, path, g) = setup();
        let w = RingWriter::open(&path, g).unwrap();
        w.ring.map.u32_at(OFF_VERSION).store(2, Ordering::Relaxed);
        assert!(matches!(
            RingReader::open(&path, g),
            Err(RingError::VersionMismatch { found: 2 })
        ));
        assert!(matches!(
            RingWriter::open(&path, g),
            Err(RingError::VersionMismatch { found: 2 })
        ));
    }

    #[test]
    fn garbage_magic_fails() {
        let (_dir, path, g) = setup();
        let size = sizes(g).unwrap().1 as usize;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, vec![0xa5u8; size]).unwrap();
        assert!(matches!(RingReader::open(&path, g), Err(RingError::BadMagic)));
        assert!(matches!(RingWriter::open(&path, g), Err(RingError::BadMagic)));
    }
}
