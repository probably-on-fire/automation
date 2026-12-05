//! Control blocks: each output process publishes how far it has played, and engines read the
//! furthest playhead of all their station's outputs.

use crate::mapfile::MapFile;
use crate::{RingError, station_dir, wall_ms};
use std::path::{Path, PathBuf};
use std::sync::atomic::{Ordering, fence};
use std::time::{Duration, Instant};

const MAGIC: u64 = u64::from_le_bytes(*b"AIREDCTL");
const VERSION: u32 = 1;
const SIZE: u64 = 64;

const OFF_VERSION: usize = 8;
const OFF_PID: usize = 12;
const OFF_SEQ: usize = 16;
const OFF_PLAYHEAD_BLOCK: usize = 24;
const OFF_PLAYHEAD_WALL_NS: usize = 32;
const OFF_HEARTBEAT_MS: usize = 40;

/// How often `PlayheadWatcher` looks for new control files.
const RELIST_EVERY: Duration = Duration::from_millis(500);
/// How many times `snapshot` retries while a publish is in progress before giving up.
const SNAPSHOT_TRIES: u32 = 64;

/// What an output publishes from its audio callback each time it fetches a block:
/// `playhead_block` is the next block it will fetch (the one just fetched plus one), and
/// `playhead_wall_ns` is when it fetched the one before it, `playhead_block - 1`. So block
/// `playhead_block` is due about one block (10 ms) after `playhead_wall_ns`, not at it; an output
/// restarting from a snapshot with `start_block` therefore lands one block ahead (skips one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayheadSnapshot {
    pub playhead_block: u64,
    pub playhead_wall_ns: u64,
}

/// One output's control file. Only that output publishes to it; anyone may read it.
pub struct ControlBlock {
    map: MapFile,
}

impl ControlBlock {
    pub fn open(path: &Path) -> Result<ControlBlock, RingError> {
        let map = MapFile::open(path, SIZE, MAGIC, |m| {
            m.u32_at(OFF_VERSION).store(VERSION, Ordering::Relaxed);
        })?;
        let version = map.u32_at(OFF_VERSION).load(Ordering::Relaxed);
        if version != VERSION {
            return Err(RingError::VersionMismatch { found: version });
        }
        Ok(ControlBlock { map })
    }

    /// Publishes the playhead (single writer). `seq` is odd while the fields change.
    pub fn publish(&self, playhead_block: u64, playhead_wall_ns: u64) {
        let seq = self.map.u64_at(OFF_SEQ);
        // Next odd value; if a previous writer died mid-publish, `seq` is already odd.
        let odd = seq.load(Ordering::Relaxed) | 1;
        seq.store(odd, Ordering::Relaxed);
        // Orders the odd `seq` before the field stores (pairs with the reader's Acquire fence).
        fence(Ordering::Release);
        self.map.u64_at(OFF_PLAYHEAD_BLOCK).store(playhead_block, Ordering::Relaxed);
        self.map.u64_at(OFF_PLAYHEAD_WALL_NS).store(playhead_wall_ns, Ordering::Relaxed);
        seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// The last published playhead, or None if nothing has been published yet.
    ///
    /// None can also mean the publisher was busy (or died mid-publish) for every retry; callers
    /// should treat None as "no new information", not as "the output has stopped".
    pub fn snapshot(&self) -> Option<PlayheadSnapshot> {
        let seq = self.map.u64_at(OFF_SEQ);
        for _ in 0..SNAPSHOT_TRIES {
            let s1 = seq.load(Ordering::Acquire);
            if s1 == 0 {
                return None;
            }
            if s1 & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let snap = PlayheadSnapshot {
                playhead_block: self.map.u64_at(OFF_PLAYHEAD_BLOCK).load(Ordering::Relaxed),
                playhead_wall_ns: self.map.u64_at(OFF_PLAYHEAD_WALL_NS).load(Ordering::Relaxed),
            };
            fence(Ordering::Acquire);
            if seq.load(Ordering::Relaxed) == s1 {
                return Some(snap);
            }
        }
        None
    }

    /// Whether `path` still names the file this block has mapped (see
    /// [`crate::RingWriter::still_at`]).
    pub fn still_at(&self, path: &Path) -> bool {
        self.map.still_at(path)
    }

    pub fn set_pid(&self, pid: u32) {
        self.map.u32_at(OFF_PID).store(pid, Ordering::Relaxed);
    }

    /// Records that the output is alive (wall-clock milliseconds).
    pub fn heartbeat(&self) {
        self.map.u64_at(OFF_HEARTBEAT_MS).store(wall_ms(), Ordering::Relaxed);
    }
}

/// Finds the furthest playhead over all `output-*.ctl` files of one station.
pub struct PlayheadWatcher {
    dir: PathBuf,
    last_list: Option<Instant>,
    blocks: Vec<(PathBuf, ControlBlock)>,
}

impl PlayheadWatcher {
    pub fn new(runtime: &Path, station: &str) -> Result<PlayheadWatcher, RingError> {
        Ok(PlayheadWatcher { dir: station_dir(runtime, station)?, last_list: None, blocks: Vec::new() })
    }

    /// The snapshot with the highest `playhead_block`, or None if no output has published.
    /// Re-lists the station directory at most every 500 ms; mappings stay open between calls.
    ///
    /// A re-listing does file I/O and, if it finds a control file another process is still
    /// initialising, can block for up to about 1 s (the init handshake's takeover wait). Do not
    /// call this from a timing-critical thread such as an audio callback.
    pub fn max_playhead(&mut self) -> Option<PlayheadSnapshot> {
        if self.last_list.is_none_or(|t| t.elapsed() >= RELIST_EVERY) {
            self.relist();
            self.last_list = Some(Instant::now());
        }
        self.blocks.iter().filter_map(|(_, c)| c.snapshot()).max_by_key(|s| s.playhead_block)
    }

    fn relist(&mut self) {
        // A missing directory just means no output has started yet.
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !(name.starts_with("output-") && name.ends_with(".ctl")) {
                continue;
            }
            let path = entry.path();
            if self.blocks.iter().any(|(p, _)| *p == path) {
                continue;
            }
            // A stale or foreign file is skipped; it is retried at the next listing.
            if let Ok(c) = ControlBlock::open(&path) {
                self.blocks.push((path, c));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctl_path;

    #[test]
    fn snapshot_none_until_published() {
        let dir = tempfile::tempdir().unwrap();
        let c = ControlBlock::open(&ctl_path(dir.path(), "s1", "main").unwrap()).unwrap();
        assert_eq!(c.snapshot(), None);
        c.set_pid(42);
        c.heartbeat();
        assert_eq!(c.snapshot(), None);
    }

    #[test]
    fn publish_then_snapshot_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        let c = ControlBlock::open(&path).unwrap();
        c.publish(123, 456);
        let want = PlayheadSnapshot { playhead_block: 123, playhead_wall_ns: 456 };
        assert_eq!(c.snapshot(), Some(want));
        // A second mapping of the same file sees it too.
        let other = ControlBlock::open(&path).unwrap();
        assert_eq!(other.snapshot(), Some(want));
    }

    #[test]
    fn watcher_returns_highest_playhead() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = PlayheadWatcher::new(dir.path(), "s1").unwrap();
        assert_eq!(watcher.max_playhead(), None);
        let a = ControlBlock::open(&ctl_path(dir.path(), "s1", "a").unwrap()).unwrap();
        let b = ControlBlock::open(&ctl_path(dir.path(), "s1", "b").unwrap()).unwrap();
        a.publish(100, 1_000);
        b.publish(140, 2_000);
        // A fresh watcher lists the directory on its first call.
        let mut watcher = PlayheadWatcher::new(dir.path(), "s1").unwrap();
        let want = PlayheadSnapshot { playhead_block: 140, playhead_wall_ns: 2_000 };
        assert_eq!(watcher.max_playhead(), Some(want));
        // Mappings stay open: later publishes are seen without re-listing.
        a.publish(150, 3_000);
        assert_eq!(watcher.max_playhead().map(|s| s.playhead_block), Some(150));
    }

    #[test]
    fn wrong_version_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        let c = ControlBlock::open(&path).unwrap();
        c.map.u32_at(OFF_VERSION).store(2, Ordering::Relaxed);
        assert!(matches!(ControlBlock::open(&path), Err(RingError::VersionMismatch { found: 2 })));
    }

    #[test]
    fn garbage_magic_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [0xa5u8; SIZE as usize]).unwrap();
        assert!(matches!(ControlBlock::open(&path), Err(RingError::BadMagic)));
    }
}
