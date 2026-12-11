//! Read-only views of an output's control file and of a ring, for a process (the supervisor)
//! that only checks whether the process writing it is alive.
//!
//! A view never creates, fills, initialises or writes a file, and never waits: the file is
//! opened read-only and mapped read-only, and anything not fully formed (missing, the wrong
//! size, its magic word not yet the ready value, another version or geometry) is simply no
//! view (None). Keep a view open and call [`ControlView::still_at`] / [`RingView::still_at`]
//! about once a second: when the path names another file, open a new view.

use crate::files::{FileId, still_at};
use crate::{Geometry, control, ring};
use memmap2::{Mmap, MmapOptions};
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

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
}

/// A read-only view of a ring's header: its writer's pid and heartbeat.
pub struct RingView {
    v: View,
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
        let (_, size) = ring::sizes(g).ok()?;
        (size == v.map.len() as u64).then_some(RingView { v })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ControlBlock, RingWriter, Role, ctl_path, ring_path};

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
}
