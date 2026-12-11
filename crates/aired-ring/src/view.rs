//! Read-only views of an output's control file and of a ring, for a process (the supervisor)
//! that checks whether the process writing it is alive and what it plays, and the one write
//! the supervisor may make to an output: its force-fallback lease ([`ControlLease`]).
//!
//! A view never creates, fills, initialises or writes a file, and never waits: the file is
//! opened read-only and mapped read-only, and anything not fully formed (missing, the wrong
//! size, its magic word not yet the ready value, another version or geometry) is simply no
//! view (None). Keep a view open and call [`ControlView::still_at`] / [`RingView::still_at`]
//! about once a second: when the path names another file, open a new view. A
//! [`ControlLease`] is opened the same way (never creating, initialising or waiting), mapped
//! read-write, and writes nothing but the lease word.

use crate::files::{FileId, still_at};
use crate::ring::BlockSource;
use crate::{Geometry, control, ring};
use memmap2::{Mmap, MmapMut, MmapOptions};
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

/// A read-only mapping, its words loaded as atomics.
struct View {
    // Field order: unmapped before the file is closed.
    map: Mmap,
    _file: File,
    id: Option<FileId>,
}

impl View {
    /// Maps `path` read-only if it is `len` bytes (any length when None, at least 64) and its
    /// first word is `magic`.
    fn open(path: &Path, len: Option<u64>, magic: u64) -> Option<View> {
        let file = OpenOptions::new().read(true).open(path).ok()?;
        let found = file.metadata().ok()?.len();
        if found < 64 || len.is_some_and(|l| l != found) {
            return None;
        }
        let n = usize::try_from(found).ok()?;
        // SAFETY: the file was just seen to be `n` bytes; the processes that write these files
        // never shrink them. The mapping is read-only and only ever loaded from through atomics.
        let map = unsafe { MmapOptions::new().len(n).map(&file).ok()? };
        let id = FileId::of_file(&file).ok();
        let v = View { map, _file: file, id };
        (v.u64_at(0).load(Ordering::Acquire) == magic).then_some(v)
    }

    fn u32_at(&self, off: usize) -> &AtomicU32 {
        assert!(off % 4 == 0 && off + 4 <= self.map.len());
        // SAFETY: in bounds and 4-aligned from a page-aligned base (checked above), living as
        // long as `self`. Only loads are made through it: Rust allows atomic loads of the
        // target's native width on read-only memory (as aired-engine's status reader does).
        unsafe { AtomicU32::from_ptr(self.map.as_ptr().add(off).cast::<u32>().cast_mut()) }
    }

    fn u64_at(&self, off: usize) -> &AtomicU64 {
        assert!(off % 8 == 0 && off + 8 <= self.map.len());
        // SAFETY: as for `u32_at`, 8-aligned.
        unsafe { AtomicU64::from_ptr(self.map.as_ptr().add(off).cast::<u64>().cast_mut()) }
    }
}

/// A read-only view of an output's control file: its pid and heartbeat.
pub struct ControlView {
    v: View,
}

impl ControlView {
    /// None unless `path` is a fully formed control file of the current version.
    pub fn open(path: &Path) -> Option<ControlView> {
        let v = View::open(path, Some(control::SIZE), control::MAGIC)?;
        (v.u32_at(control::OFF_VERSION).load(Ordering::Relaxed) == control::VERSION).then_some(ControlView { v })
    }

    /// The pid the output wrote at its start (0 before).
    pub fn pid(&self) -> u32 {
        self.v.u32_at(control::OFF_PID).load(Ordering::Relaxed)
    }

    /// The output's last heartbeat, wall ms (0 before the first).
    pub fn heartbeat_ms(&self) -> u64 {
        self.v.u64_at(control::OFF_HEARTBEAT_MS).load(Ordering::Relaxed)
    }

    /// Whether `path` still names the mapped file (a `stat`; about once a second).
    pub fn still_at(&self, path: &Path) -> bool {
        still_at(self.v.id, path)
    }

    /// The (peak left, peak right, source) of the last block the output fetched (see
    /// [`crate::ControlBlock::levels`]).
    pub fn levels(&self) -> (f32, f32, u8) {
        let peaks = self.v.u64_at(control::OFF_PEAKS).load(Ordering::Relaxed);
        let source = self.v.u32_at(control::OFF_SOURCE).load(Ordering::Relaxed);
        (f32::from_bits(peaks as u32), f32::from_bits((peaks >> 32) as u32), u8::try_from(source).unwrap_or(0))
    }

    /// The last published (clock offset ns, correction ppm) (see
    /// [`crate::ControlBlock::clock`]).
    pub fn clock(&self) -> (i64, f32) {
        let offset = self.v.u64_at(control::OFF_CLOCK_OFFSET_NS).load(Ordering::Relaxed) as i64;
        (offset, f32::from_bits(self.v.u32_at(control::OFF_CLOCK_PPM).load(Ordering::Relaxed)))
    }

    /// The published playhead block (the next block the output fetches), or None before the
    /// first publish or while one is in progress on every one of a few tries. Never waits.
    pub fn playhead_block(&self) -> Option<u64> {
        let seq = self.v.u64_at(control::OFF_SEQ);
        for _ in 0..8 {
            let s1 = seq.load(Ordering::Acquire);
            if s1 == 0 {
                return None;
            }
            if s1 & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let block = self.v.u64_at(control::OFF_PLAYHEAD_BLOCK).load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if seq.load(Ordering::Relaxed) == s1 {
                return Some(block);
            }
        }
        None
    }
}

/// The supervisor's handle on an output's force-fallback lease: an existing, fully formed
/// control file of the current version mapped read-write. It is never created, filled or
/// initialised through this, opening never waits, and the only word ever written is the lease
/// ([`ControlLease::set_force_fallback_until`]).
pub struct ControlLease {
    // Field order: unmapped before the file is closed.
    map: MmapMut,
    _file: File,
    id: Option<FileId>,
}

impl ControlLease {
    /// None unless `path` is a fully formed control file of the current version.
    pub fn open(path: &Path) -> Option<ControlLease> {
        let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
        if file.metadata().ok()?.len() != control::SIZE {
            return None;
        }
        // SAFETY: the file was just seen to be the control file's size; its only creator never
        // shrinks it. Every access to the mapping goes through atomics.
        let map = unsafe { MmapOptions::new().len(control::SIZE as usize).map_mut(&file).ok()? };
        let id = FileId::of_file(&file).ok();
        let lease = ControlLease { map, _file: file, id };
        let ready = lease.u64_at(0).load(Ordering::Acquire) == control::MAGIC
            && lease.u32_at(control::OFF_VERSION).load(Ordering::Relaxed) == control::VERSION;
        ready.then_some(lease)
    }

    fn u64_at(&self, off: usize) -> &AtomicU64 {
        assert!(off % 8 == 0 && off + 8 <= self.map.len());
        // SAFETY: in bounds and 8-aligned from a page-aligned base, living as long as `self`;
        // every process touches these bytes only through atomics of this size.
        unsafe { AtomicU64::from_ptr(self.map.as_ptr().add(off).cast::<u64>().cast_mut()) }
    }

    fn u32_at(&self, off: usize) -> &AtomicU32 {
        assert!(off % 4 == 0 && off + 4 <= self.map.len());
        // SAFETY: as for `u64_at`, 4-aligned.
        unsafe { AtomicU32::from_ptr(self.map.as_ptr().add(off).cast::<u32>().cast_mut()) }
    }

    /// Sets the lease: the output plays the fallback ahead of the engines while its clock reads
    /// before wall-clock millisecond `wall_ms` (0 ends it at once). See
    /// [`crate::ControlBlock::set_force_fallback_until`].
    pub fn set_force_fallback_until(&self, wall_ms: u64) {
        self.u64_at(control::OFF_FORCE_FALLBACK_UNTIL_MS).store(wall_ms, Ordering::Relaxed);
    }

    /// Whether the lease is in force at wall-clock millisecond `now_wall_ms`, as the output
    /// judges it ([`crate::ControlBlock::force_fallback`]).
    pub fn in_force(&self, now_wall_ms: u64) -> bool {
        let until = self.u64_at(control::OFF_FORCE_FALLBACK_UNTIL_MS).load(Ordering::Relaxed);
        now_wall_ms < until && until - now_wall_ms <= control::MAX_FORCE_LEASE_MS
    }

    /// Whether `path` still names the mapped file (a `stat`; about once a second).
    pub fn still_at(&self, path: &Path) -> bool {
        still_at(self.id, path)
    }
}

/// A read-only view of a ring: its writer's pid and heartbeat, and its blocks.
pub struct RingView {
    v: View,
    g: Geometry,
    slot_size: usize,
}

impl RingView {
    /// None unless `path` is a fully formed ring of the current version whose size matches
    /// the geometry in its own header.
    pub fn open(path: &Path) -> Option<RingView> {
        let v = View::open(path, None, ring::MAGIC)?;
        if v.u32_at(ring::OFF_VERSION).load(Ordering::Relaxed) != ring::VERSION {
            return None;
        }
        let g = Geometry {
            sample_rate: v.u32_at(ring::OFF_SAMPLE_RATE).load(Ordering::Relaxed),
            channels: u16::try_from(v.u32_at(ring::OFF_CHANNELS).load(Ordering::Relaxed)).ok()?,
            block_frames: v.u32_at(ring::OFF_BLOCK_FRAMES).load(Ordering::Relaxed),
            slots: v.u32_at(ring::OFF_SLOTS).load(Ordering::Relaxed),
        };
        let (slot_size, size) = ring::sizes(g).ok()?;
        (size == v.map.len() as u64).then_some(RingView { v, g, slot_size })
    }

    /// The geometry in the ring's header.
    pub fn geometry(&self) -> Geometry {
        self.g
    }

    /// The pid of the writer that last opened the ring (0 before any).
    pub fn writer_pid(&self) -> u32 {
        self.v.u32_at(ring::OFF_WRITER_PID).load(Ordering::Relaxed)
    }

    /// The writer's last heartbeat, wall ms (0 before any).
    pub fn writer_heartbeat_ms(&self) -> u64 {
        self.v.u64_at(ring::OFF_WRITER_HEARTBEAT_MS).load(Ordering::Relaxed)
    }

    /// Whether `path` still names the mapped file (a `stat`; about once a second).
    pub fn still_at(&self, path: &Path) -> bool {
        still_at(self.v.id, path)
    }
}

impl BlockSource for RingView {
    /// As [`crate::RingReader`]'s: block `index` intact, or false (the stamp checked before and
    /// after the copy).
    fn read_block(&self, index: u64, out: &mut [f32]) -> bool {
        if out.len() != self.g.block_samples() {
            return false;
        }
        let slot = ring::HEADER + (index % u64::from(self.g.slots)) as usize * self.slot_size;
        let stamp = self.v.u64_at(slot);
        let s1 = stamp.load(Ordering::Acquire);
        if s1 == 0 || s1 & ring::STAMP_INDEX != index.wrapping_add(1) & ring::STAMP_INDEX {
            return false;
        }
        for (i, o) in out.iter_mut().enumerate() {
            *o = f32::from_bits(self.v.u32_at(slot + ring::SLOT_SAMPLES + 4 * i).load(Ordering::Relaxed));
        }
        // Orders the sample loads before the second stamp load (pairs with the writer's fence).
        fence(Ordering::Acquire);
        stamp.load(Ordering::Relaxed) == s1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlockSource, ControlBlock, RingWriter, Role, ctl_path, ring_path};

    #[test]
    fn views_never_make_or_change_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let ctl = ctl_path(dir.path(), "s1", "main").unwrap();
        let ring = ring_path(dir.path(), "s1", Role::Fallback).unwrap();
        assert!(ControlView::open(&ctl).is_none() && RingView::open(&ring).is_none());
        assert!(!ctl.exists() && !ring.exists());
        // An empty file and one whose magic is not ready are not views, and stay as they are.
        std::fs::create_dir_all(ctl.parent().unwrap()).unwrap();
        std::fs::write(&ctl, b"").unwrap();
        assert!(ControlView::open(&ctl).is_none());
        assert_eq!(std::fs::read(&ctl).unwrap().len(), 0);
        std::fs::write(&ctl, [0u8; 128]).unwrap();
        assert!(ControlView::open(&ctl).is_none());
        assert_eq!(std::fs::read(&ctl).unwrap(), vec![0u8; 128]);
        std::fs::remove_file(&ctl).unwrap();
    }

    #[test]
    fn views_read_pid_and_heartbeat() {
        let dir = tempfile::tempdir().unwrap();
        let ctl = ctl_path(dir.path(), "s1", "main").unwrap();
        let c = ControlBlock::open(&ctl).unwrap();
        c.set_pid(42);
        c.heartbeat();
        let v = ControlView::open(&ctl).unwrap();
        assert_eq!(v.pid(), 42);
        assert!(v.heartbeat_ms() > 1_700_000_000_000);
        assert!(v.still_at(&ctl));

        let ring = ring_path(dir.path(), "s1", Role::Fallback).unwrap();
        let w = RingWriter::open(&ring, Geometry::program(48_000)).unwrap();
        w.heartbeat();
        let r = RingView::open(&ring).unwrap();
        assert_eq!(r.writer_pid(), std::process::id());
        assert!(r.writer_heartbeat_ms() > 1_700_000_000_000);
        std::fs::remove_file(&ring).unwrap();
        assert!(!r.still_at(&ring));
    }

    #[test]
    fn views_read_levels_clock_and_playhead() {
        let dir = tempfile::tempdir().unwrap();
        let ctl = ctl_path(dir.path(), "s1", "main").unwrap();
        let c = ControlBlock::open(&ctl).unwrap();
        let v = ControlView::open(&ctl).unwrap();
        assert_eq!(v.playhead_block(), None);
        c.publish_levels(0.25, 0.5, 3);
        c.publish_clock(-1_500, 12.5);
        c.publish(1_234, 99);
        assert_eq!(v.levels(), (0.25, 0.5, 3));
        assert_eq!(v.clock(), (-1_500, 12.5));
        assert_eq!(v.playhead_block(), Some(1_234));
    }

    #[test]
    fn a_lease_sets_only_the_lease_and_never_makes_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let ctl = ctl_path(dir.path(), "s1", "main").unwrap();
        assert!(ControlLease::open(&ctl).is_none());
        assert!(!ctl.exists());
        std::fs::create_dir_all(ctl.parent().unwrap()).unwrap();
        std::fs::write(&ctl, b"").unwrap();
        assert!(ControlLease::open(&ctl).is_none());
        assert_eq!(std::fs::read(&ctl).unwrap().len(), 0, "an empty file is left empty");
        std::fs::write(&ctl, [0u8; 128]).unwrap();
        assert!(ControlLease::open(&ctl).is_none());
        assert_eq!(std::fs::read(&ctl).unwrap(), vec![0u8; 128], "a file not yet formed is not touched");
        std::fs::remove_file(&ctl).unwrap();

        let c = ControlBlock::open(&ctl).unwrap();
        c.publish(7, 8);
        let before = std::fs::read(&ctl).unwrap();
        let lease = ControlLease::open(&ctl).unwrap();
        let now = 1_800_000_000_000;
        assert!(!lease.in_force(now));
        lease.set_force_fallback_until(now + 5_000);
        assert!(c.force_fallback(now));
        assert!(!c.force_fallback(now + 5_000));
        assert!(lease.in_force(now) && !lease.in_force(now + 5_000));
        let after = std::fs::read(&ctl).unwrap();
        let changed: Vec<usize> = (0..128).filter(|&i| before[i] != after[i]).collect();
        assert!(changed.iter().all(|i| (80..88).contains(i)), "bytes {changed:?} changed");
        lease.set_force_fallback_until(0);
        assert!(!c.force_fallback(now));
        assert!(lease.still_at(&ctl));
    }

    #[test]
    fn a_ring_view_reads_blocks_as_a_reader_does() {
        let dir = tempfile::tempdir().unwrap();
        let path = ring_path(dir.path(), "s1", Role::EngineA).unwrap();
        let g = Geometry::program(48_000);
        let mut w = RingWriter::open(&path, g).unwrap();
        let block: Vec<f32> = (0..g.block_samples()).map(|i| i as f32 * 0.001).collect();
        w.write_block(500, &block);
        let r = RingView::open(&path).unwrap();
        assert_eq!(r.geometry(), g);
        let mut out = vec![0.0f32; g.block_samples()];
        assert!(r.read_block(500, &mut out));
        assert_eq!(out, block);
        assert!(!r.read_block(501, &mut out));
        assert!(!r.read_block(500 + 64, &mut out));
        assert!(!r.read_block(500, &mut out[1..]));
    }
}

