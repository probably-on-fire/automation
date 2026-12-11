//! Control blocks: each output process publishes how far it has played, and engines read the
//! furthest playhead of all their station's outputs. The output also publishes the peak level
//! and source of the last block it fetched and its clock figures, and reads a force-fallback
//! lease that another process (the supervisor) sets.
//!
//! Layout, version 2, 128 bytes, little-endian, every field an atomic of its own size:
//!
//! | offset | type | field |
//! |---|---|---|
//! | 0 | u64 | magic `AIREDCTL` |
//! | 8 | u32 | version (2) |
//! | 12 | u32 | pid of the output |
//! | 16 | u64 | seqlock sequence for the playhead pair (odd while it changes) |
//! | 24 | u64 | playhead block |
//! | 32 | u64 | playhead wall ns |
//! | 40 | u64 | heartbeat, wall ms |
//! | 48 | u64 | peaks of the last fetched block: left f32 bits (low half), right (high half) |
//! | 56 | u32 | source of the last fetched block (see [`ControlBlock::publish_levels`]) |
//! | 60 | u32 | reserved, zero |
//! | 64 | u64 | clock offset, ns, as i64 (programme ahead of the clock positive) |
//! | 72 | u32 | clock correction in force, ppm, f32 bits |
//! | 76 | u32 | reserved, zero |
//! | 80 | u64 | force-fallback lease: in force while wall ms < this (0 = none; the supervisor) |
//! | 88 | u64 | the run on air: its first block (top 56 bits) and source byte (low 8); 0 = none |
//! | 96 | | reserved, zero |
//!
//! Only the playhead pair needs the seqlock; the other fields are single atomics (the two
//! peaks share one, so they always come from the same block). A version 1 file (64 bytes)
//! is refused by every opener (`SizeMismatch`); the output, its only creator, moves it aside
//! and makes a version 2 one, and readers open that at their next try.

use crate::mapfile::MapFile;
use crate::{RingError, station_dir, wall_ms};
use std::path::{Path, PathBuf};
use std::sync::atomic::{Ordering, fence};
use std::time::{Duration, Instant};

pub(crate) const MAGIC: u64 = u64::from_le_bytes(*b"AIREDCTL");
pub(crate) const VERSION: u32 = 2;
pub(crate) const SIZE: u64 = 128;

pub(crate) const OFF_VERSION: usize = 8;
pub(crate) const OFF_PID: usize = 12;
pub(crate) const OFF_SEQ: usize = 16;
pub(crate) const OFF_PLAYHEAD_BLOCK: usize = 24;
const OFF_PLAYHEAD_WALL_NS: usize = 32;
pub(crate) const OFF_HEARTBEAT_MS: usize = 40;
pub(crate) const OFF_PEAKS: usize = 48;
pub(crate) const OFF_SOURCE: usize = 56;
pub(crate) const OFF_CLOCK_OFFSET_NS: usize = 64;
pub(crate) const OFF_CLOCK_PPM: usize = 72;
pub(crate) const OFF_FORCE_FALLBACK_UNTIL_MS: usize = 80;
const OFF_RUN: usize = 88;

/// The longest force-fallback lease in force: a deadline further ahead of the output's clock
/// than this is ignored (a clock stepped back, a bad value), so a dead supervisor can never
/// leave the station on the fallback for longer than this.
pub const MAX_FORCE_LEASE_MS: u64 = 30_000;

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

/// One output's control file. Only that output publishes to it; anyone may read it, and the
/// supervisor sets its force-fallback lease.
pub struct ControlBlock {
    map: MapFile,
}

fn init(m: &MapFile) {
    m.u32_at(OFF_VERSION).store(VERSION, Ordering::Relaxed);
}

impl ControlBlock {
    /// Opens the control file at `path`, creating it (and its folder) if it is missing. The
    /// output uses this; so may anything that is happy to make the file first.
    pub fn open(path: &Path) -> Result<ControlBlock, RingError> {
        ControlBlock::checked(MapFile::open(path, SIZE, MAGIC, init)?)
    }

    /// Opens the control file at `path` only if it exists (a missing one is `Io` with
    /// `NotFound`): for a process such as the supervisor that reads it and sets the
    /// force-fallback lease, but must never be the one that makes it.
    pub fn open_existing(path: &Path) -> Result<ControlBlock, RingError> {
        ControlBlock::checked(MapFile::open_existing(path, SIZE, MAGIC, init)?)
    }

    fn checked(map: MapFile) -> Result<ControlBlock, RingError> {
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

    /// Audio callback, once per fetched block: the block's peak absolute sample per channel
    /// and where it came from. `source` is the byte aired-output's `Source` uses: 1 engine A,
    /// 2 engine B, 3 fallback, 4 silence (0 = nothing published yet). Two relaxed stores.
    pub fn publish_levels(&self, peak_l: f32, peak_r: f32, source: u8) {
        let peaks = u64::from(peak_l.to_bits()) | (u64::from(peak_r.to_bits()) << 32);
        self.map.u64_at(OFF_PEAKS).store(peaks, Ordering::Relaxed);
        self.map.u32_at(OFF_SOURCE).store(u32::from(source), Ordering::Relaxed);
    }

    /// The last published (peak left, peak right, source). Reading does not reset anything:
    /// it is the peak of the last block fetched, not a peak since the last read. The source
    /// may be one block newer than the peaks.
    pub fn levels(&self) -> (f32, f32, u8) {
        let peaks = self.map.u64_at(OFF_PEAKS).load(Ordering::Relaxed);
        let source = self.map.u32_at(OFF_SOURCE).load(Ordering::Relaxed);
        (f32::from_bits(peaks as u32), f32::from_bits((peaks >> 32) as u32), u8::try_from(source).unwrap_or(0))
    }

    /// Audio callback, once per fetched block: the run the block belongs to in the output's
    /// source record, as the block its `source` event names (`first_block`: where this source
    /// began, or began again after a jump or a new stream) and the source byte. One relaxed
    /// store of one word, so the two always belong together.
    ///
    /// It is for the output that starts after this one was killed: with the playhead it says
    /// "every block from `first_block` to the playhead came from this source", which the dead
    /// output had no chance to write to its events file (see `source_at` with `recovered` in
    /// the aired-output program's docs).
    pub fn publish_run(&self, first_block: u64, source: u8) {
        self.map.u64_at(OFF_RUN).store((first_block << 8) | u64::from(source), Ordering::Relaxed);
    }

    /// The last published run: (its first block, its source byte). None before the first
    /// block (and in a file left by a version that did not publish it).
    pub fn run(&self) -> Option<(u64, u8)> {
        let word = self.map.u64_at(OFF_RUN).load(Ordering::Relaxed);
        (word != 0).then_some((word >> 8, (word & 0xff) as u8))
    }

    /// Supervisor: asks the output to play the fallback ahead of the engines whenever the
    /// fallback has the block, until wall-clock millisecond `wall_ms` (0 clears it at once).
    ///
    /// It is a lease, so a supervisor that dies cannot leave the station on the fallback: the
    /// supervisor renews it every second with now + 5 s, and it runs out by itself 5 s after
    /// the last renewal. The output clears it whenever it opens its control file (at start and
    /// when the file is replaced), so a renewal is needed within a second of that too.
    ///
    /// A deadline more than [`MAX_FORCE_LEASE_MS`] ahead of the output's clock is not in force,
    /// so a clock stepped back (or a bad value) cannot stretch a lease. The supervisor must
    /// therefore compute deadlines from the same wall clock the output reads (Unix time in ms).
    /// The output's TEST-ONLY `--test-clock-file` offset moves its clock, not the supervisor's:
    /// a test that uses it must add the same offset to the deadlines it writes.
    pub fn set_force_fallback_until(&self, wall_ms: u64) {
        self.map.u64_at(OFF_FORCE_FALLBACK_UNTIL_MS).store(wall_ms, Ordering::Relaxed);
    }

    /// Whether the fallback is forced at wall-clock millisecond `now_wall_ms`: true while it is
    /// before the lease's end and that end is at most [`MAX_FORCE_LEASE_MS`] away. One relaxed
    /// load and two compares (the audio callback asks once per block).
    pub fn force_fallback(&self, now_wall_ms: u64) -> bool {
        let until = self.map.u64_at(OFF_FORCE_FALLBACK_UNTIL_MS).load(Ordering::Relaxed);
        now_wall_ms < until && until - now_wall_ms <= MAX_FORCE_LEASE_MS
    }

    /// Output main thread: the clock offset (ns, programme ahead of the clock positive) and the
    /// correction in force (ppm), each time the drift estimator observes (once a second).
    pub fn publish_clock(&self, offset_ns: i64, ppm: f32) {
        self.map.u64_at(OFF_CLOCK_OFFSET_NS).store(offset_ns as u64, Ordering::Relaxed);
        self.map.u32_at(OFF_CLOCK_PPM).store(ppm.to_bits(), Ordering::Relaxed);
    }

    /// The last published (clock offset ns, ppm); (0, 0.0) until the first observation. The
    /// two may come from consecutive observations.
    pub fn clock(&self) -> (i64, f32) {
        let offset = self.map.u64_at(OFF_CLOCK_OFFSET_NS).load(Ordering::Relaxed) as i64;
        (offset, f32::from_bits(self.map.u32_at(OFF_CLOCK_PPM).load(Ordering::Relaxed)))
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
pub(crate) mod tests {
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
        c.map.u32_at(OFF_VERSION).store(3, Ordering::Relaxed);
        assert!(matches!(ControlBlock::open(&path), Err(RingError::VersionMismatch { found: 3 })));
        assert!(matches!(ControlBlock::open_existing(&path), Err(RingError::VersionMismatch { found: 3 })));
    }

    /// A version 1 file as the outputs before version 2 made it: 64 bytes, magic, version 1.
    pub(crate) fn write_v1(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = vec![0u8; 64];
        bytes[0..8].copy_from_slice(&MAGIC.to_le_bytes());
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[24..32].copy_from_slice(&777u64.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn version_1_file_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        write_v1(&path);
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(ControlBlock::open(&path), Err(RingError::SizeMismatch { expected: 128, found: 64 })));
        assert!(matches!(ControlBlock::open_existing(&path), Err(RingError::SizeMismatch { expected: 128, found: 64 })));
        assert_eq!(std::fs::read(&path).unwrap(), before, "a reader never writes a file it cannot read");
    }

    #[test]
    fn levels_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        let c = ControlBlock::open(&path).unwrap();
        assert_eq!(c.levels(), (0.0, 0.0, 0));
        c.publish_levels(0.5, 0.25, 3);
        assert_eq!(c.levels(), (0.5, 0.25, 3));
        // Reading does not reset: it is the last block's peak.
        assert_eq!(c.levels(), (0.5, 0.25, 3));
        let other = ControlBlock::open_existing(&path).unwrap();
        c.publish_levels(1.0, 0.0078125, 1);
        assert_eq!(other.levels(), (1.0, 0.0078125, 1));
        // The playhead is untouched by levels.
        assert_eq!(c.snapshot(), None);
    }

    #[test]
    fn force_fallback_and_clock_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        let output = ControlBlock::open(&path).unwrap();
        let supervisor = ControlBlock::open_existing(&path).unwrap();
        assert!(!output.force_fallback(1_000));
        // A lease until wall ms 5_000: in force before it, over from it on, nobody clearing it.
        supervisor.set_force_fallback_until(5_000);
        assert!(output.force_fallback(1_000));
        assert!(output.force_fallback(4_999));
        assert!(!output.force_fallback(5_000));
        assert!(!output.force_fallback(u64::MAX));
        // Renewed, then cleared.
        supervisor.set_force_fallback_until(9_000);
        assert!(output.force_fallback(6_000));
        supervisor.set_force_fallback_until(0);
        assert!(!output.force_fallback(0));
        assert!(!output.force_fallback(6_000));
        assert_eq!(supervisor.clock(), (0, 0.0));
        output.publish_clock(-1_234_567, 12.5);
        assert_eq!(supervisor.clock(), (-1_234_567, 12.5));
        output.publish_clock(i64::MAX, -0.25);
        assert_eq!(supervisor.clock(), (i64::MAX, -0.25));
    }

    #[test]
    fn force_fallback_lease_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let c = ControlBlock::open(&ctl_path(dir.path(), "s1", "main").unwrap()).unwrap();
        let now = 1_000_000_000u64;
        // A deadline far in the future (a bug, another clock) is not in force.
        c.set_force_fallback_until(now + 3_600_000);
        assert!(!c.force_fallback(now));
        c.set_force_fallback_until(u64::MAX);
        assert!(!c.force_fallback(now));
        // Exactly the longest lease ahead: in force; one ms more: not.
        c.set_force_fallback_until(now + MAX_FORCE_LEASE_MS);
        assert!(c.force_fallback(now));
        c.set_force_fallback_until(now + MAX_FORCE_LEASE_MS + 1);
        assert!(!c.force_fallback(now));
        // A 5 s lease, then the output's clock steps back an hour: not in force, although
        // "now" is long before the deadline.
        c.set_force_fallback_until(now + 5_000);
        assert!(c.force_fallback(now));
        assert!(!c.force_fallback(now - 3_600_000));
    }

    #[test]
    fn open_existing_never_creates() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        assert!(matches!(ControlBlock::open_existing(&path), Err(RingError::Io(_))));
        assert!(!path.exists());
        assert!(!path.parent().unwrap().exists(), "no folder made either");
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
