//! The Aired library: an append-only SQLite index of every audio file in a station's
//! audio folder (`<station>/audio` unless another is given) and what was measured in it, and
//! the scanner that keeps it up to date.
//!
//! Rows are only ever appended. Engines look a file up "as of" a time fixed by the schedule,
//! so the same (path, as-of time) gives the same row forever, and two engines agree without
//! talking to each other.

mod index;
mod lock;
mod scan;
mod status;
mod store;
pub mod takeover;

pub use index::{INDEX_FILE, Index, IndexError, REMOVED, Row, Status, wall_clock_ns};
pub use lock::{LOCK_FILE, LockError, StationLock, lock_station};
pub use scan::{
    AUDIO_DIR, AUDIO_EXTENSIONS, DISK_FULL, Folders, MASS_REMOVAL_CONFIRMATIONS, MASS_REMOVAL_MIN, Progress, SETTLE_NS,
    ScanReport, WatchMemory, category_of, run_pass, run_pass_with_space, scan_applying_removals, scan_once, scan_once_with, scan_until,
    scan_with_space, watch_pass, watch_pass_with_space,
};
pub use status::{
    ALIVE_EVERY_MS, LibraryStatus, TestMode, RUNTIME_DIR_FILE, STATUS_FILE, read_runtime_dir, read_status, remove_stale_temporary_files, status_path,
    write_runtime_dir,
    write_status,
};
pub use store::{
    KEEP_OLD_NS, MIN_FREE_BYTES, STORE_DIR, free_bytes, missing_store_files, missing_store_files_with, store_is_away,
    store_is_away_with, store_name, sweep, sweep_with,
};
