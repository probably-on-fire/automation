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
mod mapfile;
mod ring;

pub use checksum::checksum;
pub use control::{ControlBlock, PlayheadSnapshot, PlayheadWatcher};
pub use ring::{BlockSource, RingReader, RingWriter};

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
        Geometry { sample_rate, channels: 2, block_frames: sample_rate / 100, slots: 64 }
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
