//! `<station-dir>/state/library-status.json`: what the last pass of a watch found that the
//! index itself does not record, for the supervisor's alarms, and whether the watch is alive:
//! `{"held_removals":N,"disk_full":N,"store_away":N,"store_is_away":bool,"last_pass_wall_ms":N,
//! "alive_wall_ms":N,"pass_files_done":N,"pass_files_total":N,"waiting_for_lock":bool,
//! "lock_holder_pid":N|null}`.
//!
//! Written by `aired-library watch` (temporary file, sync, rename, so a reader sees a whole
//! file or none) when it starts, after every pass, and **during a pass at least every
//! [`ALIVE_EVERY_MS`]** while it is getting on with files. A first import of a large library
//! can take hours; `last_pass_wall_ms` stays where it was all that time, but `alive_wall_ms`
//! keeps moving, and `pass_files_done` of `pass_files_total` says how far the pass has got.
//! A reader that wants to know whether the watch is alive and working looks at
//! `alive_wall_ms` (falling back to `last_pass_wall_ms` for a file written before it existed):
//! it moves at least every [`ALIVE_EVERY_MS`], except while one single file is being converted,
//! which for a file of several hours on a slow PC can take a minute or two.
//!
//! A watch that finds another library program working on the station (a scan run by hand)
//! waits for it rather than stopping: meanwhile `waiting_for_lock` is true, `lock_holder_pid`
//! names that program when it is known, and `alive_wall_ms` still moves at the same interval.
//!
//! Next to it, `<station-dir>/state/library-runtime-dir` holds the runtime folder the watch was
//! started with (one line, the path), so `import-playlist` can find the station's sound outputs
//! without being told where they are.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The status file's name, in `<station-dir>/state`.
pub const STATUS_FILE: &str = "library-status.json";

/// How often, at least, a watch that is getting on with a pass says so (`alive_wall_ms`).
pub const ALIVE_EVERY_MS: u64 = 10_000;

/// What the last watch pass found, and how far the pass under way has got.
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
    /// When the last pass ended, Unix ms (0 before the first has).
    pub last_pass_wall_ms: u64,
    /// The last sign of life, Unix ms: the watch's start, the end of a pass, or progress
    /// during one (written at least every [`ALIVE_EVERY_MS`] while files are being handled).
    /// Absent in an older file: 0 (use `last_pass_wall_ms`).
    #[serde(default)]
    pub alive_wall_ms: u64,
    /// Audio files the pass under way has handled so far; 0 between passes.
    #[serde(default)]
    pub pass_files_done: u64,
    /// Audio files the pass under way found; 0 between passes.
    #[serde(default)]
    pub pass_files_total: u64,
    /// The watch is waiting for another library program to finish with the station (it does
    /// nothing else meanwhile). Absent in an older file: false.
    #[serde(default)]
    pub waiting_for_lock: bool,
    /// The process id of the program waited for, when it is known.
    #[serde(default)]
    pub lock_holder_pid: Option<u32>,
}

impl LibraryStatus {
    /// When the watch last showed it was alive: `alive_wall_ms`, or for a file written before
    /// that field existed, `last_pass_wall_ms`.
    pub fn alive_at_wall_ms(&self) -> u64 {
        self.alive_wall_ms.max(self.last_pass_wall_ms)
    }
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

/// The file naming the runtime folder a watch was started with, in `<station-dir>/state`.
pub const RUNTIME_DIR_FILE: &str = "library-runtime-dir";

/// Records the runtime folder (temporary file, sync, rename).
pub fn write_runtime_dir(station_dir: &Path, runtime_dir: &Path) -> io::Result<()> {
    let dir = station_dir.join("state");
    fs::create_dir_all(&dir)?;
    let path = dir.join(RUNTIME_DIR_FILE);
    let tmp = path.with_extension("tmp");
    let mut f = File::create(&tmp)?;
    let text = runtime_dir.to_str().ok_or_else(|| io::Error::other("the runtime folder's name is not text"))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, &path)
}

/// The runtime folder a watch of this station was last started with, if any was recorded.
pub fn read_runtime_dir(station_dir: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(station_dir.join("state").join(RUNTIME_DIR_FILE)).ok()?;
    let text = text.trim_end_matches(['\r', '\n']);
    (!text.is_empty()).then(|| PathBuf::from(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips_and_a_missing_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_status(dir.path()).unwrap(), None);
        let s = LibraryStatus {
            held_removals: 12,
            disk_full: 1,
            store_away: 3,
            store_is_away: true,
            last_pass_wall_ms: 1_800_000_000_000,
            alive_wall_ms: 1_800_000_009_000,
            pass_files_done: 7,
            pass_files_total: 40,
            waiting_for_lock: true,
            lock_holder_pid: Some(4242),
        };
        write_status(dir.path(), &s).unwrap();
        assert_eq!(read_status(dir.path()).unwrap(), Some(s));
        let text = fs::read_to_string(status_path(dir.path())).unwrap();
        assert!(text.contains("\"held_removals\":12"), "{text}");
        assert!(!status_path(dir.path()).with_extension("json.tmp").exists());
        // A file from before `store_away` was written reads as 0 of them.
        fs::write(status_path(dir.path()), r#"{"held_removals":1,"disk_full":0,"last_pass_wall_ms":5}"#).unwrap();
        let old = read_status(dir.path()).unwrap().unwrap();
        assert_eq!((old.held_removals, old.store_away, old.store_is_away, old.last_pass_wall_ms), (1, 0, false, 5));
        assert_eq!((old.alive_wall_ms, old.pass_files_done, old.pass_files_total, old.alive_at_wall_ms()), (0, 0, 0, 5));
        assert_eq!((old.waiting_for_lock, old.lock_holder_pid), (false, None));
    }

    #[test]
    fn runtime_dir_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_runtime_dir(dir.path()), None);
        let rt = dir.path().join("run dir");
        write_runtime_dir(dir.path(), &rt).unwrap();
        assert_eq!(read_runtime_dir(dir.path()), Some(rt));
    }
}
