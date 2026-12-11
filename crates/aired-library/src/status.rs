//! `<station-dir>/state/library-status.json`: what the last pass of a watch found that the
//! index itself does not record, for the supervisor's alarms:
//! `{"held_removals":N,"disk_full":N,"store_away":N,"store_is_away":bool,"last_pass_wall_ms":N}`. Written by `aired-library watch`
//! after every pass (temporary file, sync, rename), so a reader sees a whole file or none.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The status file's name, in `<station-dir>/state`.
pub const STATUS_FILE: &str = "library-status.json";

/// What the last watch pass found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryStatus {
    /// Vanished files whose removal the pass held back (a mass removal, or an audio folder
    /// that is missing or empty).
    pub held_removals: u64,
    /// Files not converted for lack of room on the store volume.
    pub disk_full: u64,
    /// New or changed files not converted because the folder of converted audio is away
    /// (see [`crate::store_is_away`]). Absent in a file written before 2026-12-11: 0.
    #[serde(default)]
    pub store_away: u64,
    /// The folder of converted audio is away now ([`crate::store_is_away`]), whether or not
    /// a file is waiting for it. Absent in an older file: false.
    #[serde(default)]
    pub store_is_away: bool,
    /// When the pass ended, Unix ms.
    pub last_pass_wall_ms: u64,
}

/// `<station_dir>/state/library-status.json`
pub fn status_path(station_dir: &Path) -> PathBuf {
    station_dir.join("state").join(STATUS_FILE)
}

/// Replaces the status file (temporary file in the same folder, sync, rename). The state
/// folder is made when missing, inside a station folder that exists.
pub fn write_status(station_dir: &Path, status: &LibraryStatus) -> io::Result<()> {
    let path = status_path(station_dir);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(&serde_json::to_vec(status).map_err(io::Error::other)?)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, &path)
}

/// The status file, None when there is none (no watch has finished a pass) or it is not one.
pub fn read_status(station_dir: &Path) -> io::Result<Option<LibraryStatus>> {
    match fs::read(status_path(station_dir)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips_and_a_missing_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_status(dir.path()).unwrap(), None);
        let s = LibraryStatus { held_removals: 12, disk_full: 1, store_away: 3, store_is_away: true, last_pass_wall_ms: 1_800_000_000_000 };
        write_status(dir.path(), &s).unwrap();
        assert_eq!(read_status(dir.path()).unwrap(), Some(s));
        let text = fs::read_to_string(status_path(dir.path())).unwrap();
        assert!(text.contains("\"held_removals\":12"), "{text}");
        assert!(!status_path(dir.path()).with_extension("json.tmp").exists());
        // A file from before `store_away` was written reads as 0 of them.
        fs::write(status_path(dir.path()), r#"{"held_removals":1,"disk_full":0,"last_pass_wall_ms":5}"#).unwrap();
        let old = read_status(dir.path()).unwrap().unwrap();
        assert_eq!((old.held_removals, old.store_away, old.store_is_away, old.last_pass_wall_ms), (1, 0, false, 5));
    }
}
