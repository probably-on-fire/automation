//! An engine's status record (written by `aired-engine`, read by the supervisor and by
//! `aired-library import-playlist`; here so both can use it without depending on the engine):
//! `<state>/status-<role>.bin`, a small memory-mapped file the engine
//! rewrites about every 100 ms (and at start), for a supervisor to see how it is doing without
//! talking to it. Writing it is a few stores into memory, never a file write in the loop.
//!
//! Layout, 64 bytes, little-endian:
//!
//! | offset | size | field                                                      |
//! |--------|------|------------------------------------------------------------|
//! | 0      | 4    | magic `b"AIST"`                                            |
//! | 4      | 4    | version, 1                                                 |
//! | 8      | 8    | sequence: odd while an update is being written             |
//! | 16     | 8    | run id                                                     |
//! | 24     | 4    | process id                                                 |
//! | 28     | 4    | 1 when the block at the playhead is stopped, else 0         |
//! | 32     | 8    | the first block not yet rendered                           |
//! | 40     | 8    | heartbeat: wall-clock milliseconds of the update           |
//! | 48     | 16   | zero                                                       |
//!
//! An update makes the sequence odd, writes the fields, then makes it even again; a reader
//! takes the fields only when it sees the same even sequence before and after them, so it
//! never mixes two updates. The fields and the sequence are read and written as atomics. A
//! new record is created full of written zeros (never a hole); a file of another size is
//! filled again. [`read_status`] needs only read access (it maps the file read-only) and never
//! creates or changes the file: one that is missing, short, not (yet) a record, or caught in
//! the middle of an update reads as None.

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use memmap2::{Mmap, MmapMut, MmapOptions};

/// The size of a status record file.
pub const STATUS_SIZE: usize = 64;

const MAGIC: u32 = u32::from_le_bytes(*b"AIST");
const VERSION: u32 = 1;
const OFF_MAGIC: usize = 0;
const OFF_VERSION: usize = 4;
const OFF_SEQ: usize = 8;
const OFF_RUN_ID: usize = 16;
const OFF_PID: usize = 24;
const OFF_STOPPED: usize = 28;
const OFF_NEXT: usize = 32;
const OFF_HEARTBEAT: usize = 40;
/// How many times a reader looks again when it caught an update half-way.
const READ_TRIES: usize = 100;

/// One engine's state as it last wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineStatus {
    pub run_id: u64,
    pub pid: u32,
    /// The first block not yet rendered (written or not).
    pub next_unrendered: u64,
    /// Wall-clock milliseconds when this was written.
    pub heartbeat_ms: u64,
    /// The block at the engine's playhead is stopped.
    pub stopped: bool,
}

/// `<state_dir>/status-<role>.bin`
pub fn status_path(state_dir: &Path, role: &str) -> PathBuf {
    state_dir.join(format!("status-{role}.bin"))
}

/// A mapping of a status file, handing out its words as atomics.
struct Words {
    // Field order: unmapped before anything else is dropped.
    map: MmapMut,
}

impl Words {
    fn u32_at(&self, off: usize) -> &AtomicU32 {
        debug_assert!(off % 4 == 0 && off + 4 <= STATUS_SIZE);
        // SAFETY: the mapping is STATUS_SIZE bytes from a page-aligned base, `off` comes from
        // the fixed layout (in bounds, 4-aligned), and the reference lives no longer than the
        // mapping. Every access to these bytes, in every process, is atomic and of this size.
        unsafe { AtomicU32::from_ptr(self.map.as_ptr().add(off).cast::<u32>().cast_mut()) }
    }

    fn u64_at(&self, off: usize) -> &AtomicU64 {
        debug_assert!(off % 8 == 0 && off + 8 <= STATUS_SIZE);
        // SAFETY: as for `u32_at`, 8-aligned.
        unsafe { AtomicU64::from_ptr(self.map.as_ptr().add(off).cast::<u64>().cast_mut()) }
    }
}

/// The engine's side: opens (creating) and updates its own role's record.
pub struct StatusWriter {
    words: Words,
    path: PathBuf,
    id: Option<crate::FileId>,
}

impl StatusWriter {
    pub fn open(state_dir: &Path, role: &str) -> io::Result<StatusWriter> {
        let path = status_path(state_dir, role);
        crate::create_zeroed(&path, STATUS_SIZE as u64)?;
        let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
        if file.metadata()?.len() != STATUS_SIZE as u64 {
            file.set_len(0)?;
            crate::fill_with_zeros(&mut file, STATUS_SIZE as u64)?;
        }
        let id = crate::FileId::of_file(&file).ok();
        // SAFETY: the file is exactly STATUS_SIZE bytes; this code never shrinks it once
        // mapped. Readers in other processes touch it only through atomics (see `Words`).
        let map = unsafe { MmapOptions::new().len(STATUS_SIZE).map_mut(&file)? };
        let words = Words { map };
        if words.u32_at(OFF_MAGIC).load(Ordering::Relaxed) != MAGIC
            || words.u32_at(OFF_VERSION).load(Ordering::Relaxed) != VERSION
        {
            words.u32_at(OFF_MAGIC).store(0, Ordering::Relaxed);
            words.u64_at(OFF_SEQ).store(0, Ordering::Relaxed);
            words.u32_at(OFF_VERSION).store(VERSION, Ordering::Relaxed);
            words.u32_at(OFF_MAGIC).store(MAGIC, Ordering::Release);
        }
        Ok(StatusWriter { words, path, id })
    }

    /// Whether the path still names the mapped file (false once the state folder or the file
    /// was removed or replaced: open it again).
    pub fn still_at_path(&self) -> bool {
        crate::still_at(self.id, &self.path)
    }

    pub fn write(&self, st: &EngineStatus) {
        let w = &self.words;
        let seq = w.u64_at(OFF_SEQ);
        // Only this writer updates the record, so the sequence it reads is its own and even.
        let s = seq.load(Ordering::Relaxed) & !1;
        seq.store(s.wrapping_add(1), Ordering::Relaxed);
        // The odd sequence before any field: a reader that sees a new field sees it odd.
        fence(Ordering::Release);
        w.u64_at(OFF_RUN_ID).store(st.run_id, Ordering::Relaxed);
        w.u32_at(OFF_PID).store(st.pid, Ordering::Relaxed);
        w.u32_at(OFF_STOPPED).store(u32::from(st.stopped), Ordering::Relaxed);
        w.u64_at(OFF_NEXT).store(st.next_unrendered, Ordering::Relaxed);
        w.u64_at(OFF_HEARTBEAT).store(st.heartbeat_ms, Ordering::Relaxed);
        seq.store(s.wrapping_add(2), Ordering::Release);
    }
}

/// The record of `role` as last written; None when there is no usable record (see the module
/// docs). Needs only read access; never creates or changes the file.
pub fn read_status(state_dir: &Path, role: &str) -> Option<EngineStatus> {
    try_read_status(state_dir, role).ok().flatten()
}

/// As [`read_status`], telling "there is no usable record" (`Ok(None)`: no file, another
/// size or version, nothing written yet, or a writer busy for every try) from "the record
/// could not be read by this process at this moment" (`Err`: the file is there but could not
/// be opened, measured or mapped, e.g. out of file handles or memory). A watcher must not take
/// the second for a sign that the engine stands still.
pub fn try_read_status(state_dir: &Path, role: &str) -> std::io::Result<Option<EngineStatus>> {
    read_at(&status_path(state_dir, role))
}

fn read_at(path: &Path) -> std::io::Result<Option<EngineStatus>> {
    match read_checked(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        other => other,
    }
}

fn read_checked(path: &Path) -> std::io::Result<Option<EngineStatus>> {
    let file = OpenOptions::new().read(true).open(path)?;
    if file.metadata()?.len() != STATUS_SIZE as u64 {
        return Ok(None);
    }
    // SAFETY: the file was just seen to be STATUS_SIZE bytes; its writer never shrinks it. A
    // file shrunk by someone else under the mapping could fault, as any mapped file can. The
    // mapping is read-only; the words are only ever loaded through it.
    let map = unsafe { MmapOptions::new().len(STATUS_SIZE).map(&file)? };
    Ok(read_words(ReadWords { map }))
}

fn read_words(w: ReadWords) -> Option<EngineStatus> {
    if w.u32_at(OFF_MAGIC).load(Ordering::Acquire) != MAGIC || w.u32_at(OFF_VERSION).load(Ordering::Relaxed) != VERSION {
        return None;
    }
    let seq = w.u64_at(OFF_SEQ);
    for _ in 0..READ_TRIES {
        let s1 = seq.load(Ordering::Acquire);
        if s1 & 1 == 0 {
            let st = EngineStatus {
                run_id: w.u64_at(OFF_RUN_ID).load(Ordering::Relaxed),
                pid: w.u32_at(OFF_PID).load(Ordering::Relaxed),
                stopped: w.u32_at(OFF_STOPPED).load(Ordering::Relaxed) != 0,
                next_unrendered: w.u64_at(OFF_NEXT).load(Ordering::Relaxed),
                heartbeat_ms: w.u64_at(OFF_HEARTBEAT).load(Ordering::Relaxed),
            };
            // The field loads before the second look at the sequence.
            fence(Ordering::Acquire);
            if seq.load(Ordering::Relaxed) == s1 {
                return (s1 != 0).then_some(st);
            }
        }
        std::thread::yield_now();
    }
    None
}

/// A read-only mapping of a status file, its words loaded as atomics.
struct ReadWords {
    map: Mmap,
}

impl ReadWords {
    fn u32_at(&self, off: usize) -> &AtomicU32 {
        debug_assert!(off % 4 == 0 && off + 4 <= STATUS_SIZE);
        // SAFETY: as for `Words::u32_at`. The pages are mapped read-only and only loads are
        // made through the reference. Rust allows atomic loads on read-only memory for sizes up
        // to the target's native atomic width, 8 bytes on the x86_64 and aarch64 targets this
        // builds for (a target that made a 64-bit load out of a compare-exchange would fault).
        unsafe { AtomicU32::from_ptr(self.map.as_ptr().add(off).cast::<u32>().cast_mut()) }
    }

    fn u64_at(&self, off: usize) -> &AtomicU64 {
        debug_assert!(off % 8 == 0 && off + 8 <= STATUS_SIZE);
        // SAFETY: as for `u32_at`, 8-aligned.
        unsafe { AtomicU64::from_ptr(self.map.as_ptr().add(off).cast::<u64>().cast_mut()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_status_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let w = StatusWriter::open(dir.path(), "a").unwrap();
        // Opened but never written: nothing to read yet.
        assert_eq!(read_status(dir.path(), "a"), None);
        let st = EngineStatus { run_id: 9, pid: 42, next_unrendered: 1_234, heartbeat_ms: 5_678, stopped: true };
        w.write(&st);
        assert_eq!(read_status(dir.path(), "a"), Some(st));
        let st2 = EngineStatus { stopped: false, next_unrendered: 1_300, ..st };
        w.write(&st2);
        assert_eq!(read_status(dir.path(), "a"), Some(st2));
        let bytes = std::fs::read(status_path(dir.path(), "a")).unwrap();
        assert_eq!(bytes.len(), STATUS_SIZE);
        assert_eq!(&bytes[0..4], b"AIST");
        assert_eq!(u64::from_le_bytes(bytes[8..16].try_into().unwrap()), 4);
        assert_eq!(u64::from_le_bytes(bytes[32..40].try_into().unwrap()), 1_300);
    }

    #[test]
    fn a_wrong_sized_file_is_filled_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(status_path(dir.path(), "b"), [7u8; 5]).unwrap();
        let w = StatusWriter::open(dir.path(), "b").unwrap();
        w.write(&EngineStatus { run_id: 1, pid: 2, next_unrendered: 3, heartbeat_ms: 4, stopped: false });
        assert_eq!(read_status(dir.path(), "b").map(|s| s.run_id), Some(1));
    }
}
