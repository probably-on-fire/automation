//! The Aired library: an append-only SQLite index of every audio file in a station's
//! `audio/` folder and what was measured in it, and the scanner that keeps it up to date.
//!
//! Rows are only ever appended. Engines look a file up "as of" a time fixed by the schedule,
//! so the same (path, as-of time) gives the same row forever, and two engines agree without
//! talking to each other.

mod index;
mod scan;

pub use index::{INDEX_FILE, Index, IndexError, REMOVED, Row, Status};
pub use scan::{
    AUDIO_EXTENSIONS, SETTLE_NS, ScanReport, category_of, scan_once, scan_once_with, scan_until,
    wall_clock_ns,
};
