//! Shared-memory rings and control blocks: the lock-free hand-off between engine processes and
//! the output process.
//!
//! Each engine writes 10 ms blocks into its own ring file (one writer, any number of readers).
//! Each output process publishes how far it has played in a small control file.
//! All shared fields are accessed only through atomics on the mapping, so readers and writers
//! in different processes never race on plain memory.

#[cfg(not(target_endian = "little"))]
compile_error!("aired-ring's file layouts are little-endian; big-endian targets are not supported");

mod checksum;
mod control;
pub mod engine_status;
mod files;
mod mapfile;
mod playheads;
mod ring;
mod source;
mod view;

pub use checksum::checksum;
pub use control::{ControlBlock, MAX_FORCE_LEASE_MS, PlayheadSnapshot, PlayheadWatcher};
pub use files::{FileId, create_zeroed, fill_with_zeros, still_at};
pub use playheads::{ControlOpener, PlayheadNote, Playheads};
pub use ring::{BlockSource, RingReader, RingWriter};
pub use source::{Source, SourceRun};
#[cfg(feature = "events")]
pub use source::{checkpoint_is_of, source_runs};
pub use view::{ControlLease, ControlView, RingView};

/// Slots in a program ring: how many 10 ms blocks it holds at once.
pub const PROGRAM_SLOTS: u32 = 64;
/// The fewest blocks a writer (engine, fallback player, stand-in) keeps ahead of the playhead.
pub const MIN_LOOKAHEAD_BLOCKS: u64 = 10;
/// The usual look-ahead: 300 ms.
pub const DEFAULT_LOOKAHEAD_BLOCKS: u64 = 30;
/// The most blocks a writer keeps ahead of the playhead (500 ms).
pub const MAX_LOOKAHEAD_BLOCKS: u64 = 50;

// A writer must never overwrite a block the output has not played yet: everything it holds
// ahead of the playhead has to fit in the ring at once.
const _: () = assert!(MAX_LOOKAHEAD_BLOCKS < PROGRAM_SLOTS as u64);
const _: () = assert!(MIN_LOOKAHEAD_BLOCKS <= DEFAULT_LOOKAHEAD_BLOCKS && DEFAULT_LOOKAHEAD_BLOCKS <= MAX_LOOKAHEAD_BLOCKS);

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Shape of the audio carried by a ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub sample_rate: u32,
    pub channels: u16,
    pub block_frames: u32,
    pub slots: u32,
}

impl Geometry {
    /// The program feed: stereo, 10 ms blocks, 64 slots.
    pub fn program(sample_rate: u32) -> Geometry {
        Geometry { sample_rate, channels: 2, block_frames: sample_rate / 100, slots: PROGRAM_SLOTS }
    }

    /// Interleaved samples in one block.
    pub fn block_samples(&self) -> usize {
        self.block_frames as usize * self.channels as usize
    }

    /// Length of one block in nanoseconds (always 10 ms).
    pub fn block_ns(&self) -> u64 {
        10_000_000
    }
}

/// Which source a ring carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    EngineA,
    EngineB,
    Fallback,
    Live,
}

impl Role {
    pub fn file_stem(&self) -> &'static str {
        match self {
            Role::EngineA => "engine-a",
            Role::EngineB => "engine-b",
            Role::Fallback => "fallback",
            Role::Live => "live",
        }
    }
}

#[derive(Debug)]
pub enum RingError {
    Io(std::io::Error),
    BadStationId(String),
    BadMagic,
    VersionMismatch { found: u32 },
    GeometryMismatch { expected: Geometry, found: Geometry },
    SizeMismatch { expected: u64, found: u64 },
}

impl fmt::Display for RingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RingError::Io(e) => write!(f, "i/o error: {e}"),
            RingError::BadStationId(id) => {
                write!(f, "bad station id {id:?} (must match ^[a-z0-9-]{{1,32}}$)")
            }
            RingError::BadMagic => write!(f, "file is not an aired ring or control file"),
            RingError::VersionMismatch { found } => write!(f, "unsupported file version {found}"),
            RingError::GeometryMismatch { expected, found } => {
                write!(f, "geometry mismatch: expected {expected:?}, found {found:?}")
            }
            RingError::SizeMismatch { expected, found } => {
                write!(f, "file size mismatch: expected {expected} bytes, found {found}")
            }
        }
    }
}

impl std::error::Error for RingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RingError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for RingError {
    fn from(e: std::io::Error) -> Self {
        RingError::Io(e)
    }
}

/// Station ids and output names both match `^[a-z0-9-]{1,32}$`.
fn valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `<runtime>/<station>/output-<output>.<ext>`, after checking both the station id and the
/// output name (a bad output name is also reported as `BadStationId`, carrying that name).
fn output_path(
    runtime: &Path,
    station: &str,
    output: &str,
    ext: &str,
) -> Result<PathBuf, RingError> {
    let dir = station_dir(runtime, station)?;
    if !valid_id(output) {
        return Err(RingError::BadStationId(output.to_owned()));
    }
    Ok(dir.join(format!("output-{output}.{ext}")))
}

/// `<runtime>/<station>`, after checking the station id matches `^[a-z0-9-]{1,32}$`.
pub fn station_dir(runtime: &Path, station: &str) -> Result<PathBuf, RingError> {
    if !valid_id(station) {
        return Err(RingError::BadStationId(station.to_owned()));
    }
    Ok(runtime.join(station))
}

/// `<runtime>/<station>/<role>.ring`
pub fn ring_path(runtime: &Path, station: &str, role: Role) -> Result<PathBuf, RingError> {
    Ok(station_dir(runtime, station)?.join(format!("{}.ring", role.file_stem())))
}

/// `<runtime>/<station>/output-<output>.ctl`; the output name follows the station id rule.
pub fn ctl_path(runtime: &Path, station: &str, output: &str) -> Result<PathBuf, RingError> {
    output_path(runtime, station, output, "ctl")
}

/// `<runtime>/<station>/output-<output>.tap`
pub fn tap_path(runtime: &Path, station: &str, output: &str) -> Result<PathBuf, RingError> {
    output_path(runtime, station, output, "tap")
}

/// `<runtime>/<station>/output-<output>.events.jsonl`
pub fn events_path(runtime: &Path, station: &str, output: &str) -> Result<PathBuf, RingError> {
    output_path(runtime, station, output, "events.jsonl")
}

/// Nanoseconds since the Unix epoch (0 if the clock reads before 1970).
pub fn wall_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// The blocks to render now: from `max(playhead, next_unrendered)` up to
/// `playhead + lookahead` (exclusive). Empty when everything up to there is done; after a
/// stall it starts at the playhead, never at blocks already in the past.
pub fn blocks_to_render(playhead: u64, next_unrendered: u64, lookahead: u64) -> std::ops::Range<u64> {
    playhead.max(next_unrendered)..playhead.saturating_add(lookahead)
}

/// What a ring writer does next: [`plan_render`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderPlan {
    /// The blocks to write now.
    pub blocks: std::ops::Range<u64>,
    /// Set when the writer starts again from the playhead: the first unwritten block it had
    /// before, now abandoned.
    pub reset_from: Option<u64>,
}

/// The one rule every ring writer follows. Normally [`blocks_to_render`]. But when the
/// playhead is so far behind what was written that the ring no longer holds the playhead's
/// block (`next_unrendered > playhead + slots`: an output restarted far back), what was written
/// is gone, and the writer starts again from the playhead.
pub fn plan_render(playhead: u64, next_unrendered: u64, lookahead: u64, slots: u32) -> RenderPlan {
    if next_unrendered > playhead.saturating_add(u64::from(slots)) {
        RenderPlan {
            blocks: blocks_to_render(playhead, playhead, lookahead),
            reset_from: Some(next_unrendered),
        }
    } else {
        RenderPlan { blocks: blocks_to_render(playhead, next_unrendered, lookahead), reset_from: None }
    }
}

/// Milliseconds since the Unix epoch, for heartbeat fields.
pub(crate) fn wall_ms() -> u64 {
    wall_ns() / 1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_ids() {
        for ok in ["s1", "wwkz-fm", "a", &"x".repeat(32)] {
            assert!(valid_id(ok), "{ok}");
        }
        for bad in ["", "WWKZ", "wwkz fm", "../x", "a/b", "é", &"x".repeat(33)] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn render_window() {
        assert_eq!(blocks_to_render(100, 0, 10), 100..110);
        assert_eq!(blocks_to_render(100, 105, 10), 105..110);
        assert_eq!(blocks_to_render(100, 120, 10), 120..110);
    }

    #[test]
    fn far_behind_playhead_resets() {
        // Within the ring: nothing below what was written is written again.
        assert_eq!(plan_render(100, 120, 30, 64), RenderPlan { blocks: 120..130, reset_from: None });
        assert_eq!(plan_render(100, 164, 30, 64), RenderPlan { blocks: 164..130, reset_from: None });
        // Block 100's slot already holds block 164: start again from the playhead.
        assert_eq!(plan_render(100, 165, 30, 64), RenderPlan { blocks: 100..130, reset_from: Some(165) });
        assert_eq!(plan_render(0, 0, 30, 64).reset_from, None);
    }

    #[test]
    fn bad_output_name_rejected() {
        let rt = Path::new("/run/aired");
        for bad in ["../x", "a/b"] {
            for r in [ctl_path(rt, "s1", bad), tap_path(rt, "s1", bad), events_path(rt, "s1", bad)] {
                assert!(matches!(r, Err(RingError::BadStationId(ref n)) if n == bad), "{bad}");
            }
        }
        assert_eq!(ctl_path(rt, "s1", "main").unwrap(), rt.join("s1").join("output-main.ctl"));
    }
}
