//! `<station-dir>/state/library-status.json`: what the last pass of a watch found that the
//! index itself does not record, for the supervisor's alarms, and whether the watch is alive:
//! `{"held_removals":N,"disk_full":N,"store_away":N,"store_is_away":bool,"last_pass_wall_ms":N,
//! "alive_wall_ms":N,"pass_files_done":N,"pass_files_total":N,"waiting_for_lock":bool,
//! "lock_holder_pid":N|null,"test_mode":"..."|null}`.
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
    /// Set only while the watch is pretending something for a test (it was started with a
    /// `--test-...` option and that option is at work); in the file, the words to show,
    /// beginning "TEST MODE:" ([`TestMode::words`]). What the status says is then not the station's real state. Never set on
    /// a station that was started the ordinary way.
    #[serde(default)]
    pub test_mode: Option<TestMode>,
}

/// What a watch started with a `--test-...` option is pretending. In the status file each is
/// the very words to show a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestMode {
    /// `--test-pretend-disk-full-file`, while its file exists.
    #[serde(rename = "TEST MODE: pretending the disk is full")]
    PretendingDiskFull,
}

impl TestMode {
    /// The words to show and to log: they begin "TEST MODE:".
    pub fn words(self) -> &'static str {
        match self {
            TestMode::PretendingDiskFull => "TEST MODE: pretending the disk is full",
        }
    }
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

/// `<path>.<pid>.tmp`: a temporary file of this process's own, so two writers never write
/// into one file.
fn own_tmp(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    path.with_file_name(name)
}

/// Writes `bytes` to a temporary file of this process's own beside `path`, syncs it and
/// renames it over `path`; the temporary file is removed when anything fails.
fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = own_tmp(path);
    let written = (|| {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Replaces the status file (temporary file of this process's own in the same folder, sync,
/// rename, so a reader sees a whole file however many write it). The state
/// folder is made when missing, inside a station folder that exists.
pub fn write_status(station_dir: &Path, status: &LibraryStatus) -> io::Result<()> {
    let path = status_path(station_dir);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    replace_file(&path, &serde_json::to_vec(status).map_err(io::Error::other)?)
}

/// The status file, None when there is none (no watch has finished a pass) or it is not one.
pub fn read_status(station_dir: &Path) -> io::Result<Option<LibraryStatus>> {
    match fs::read(status_path(station_dir)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Removes this program's own temporary files in `<station_dir>/state` (of the status file and
/// the runtime-folder record, from any process) last changed more than `older_than` ago: left
/// by a program that stopped between writing one and renaming it into place. A writer at work
/// now has a younger one. Returns how many were removed; nothing else is touched.
pub fn remove_stale_temporary_files(station_dir: &Path, older_than: std::time::Duration) -> usize {
    let Ok(entries) = fs::read_dir(station_dir.join("state")) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let ours = [STATUS_FILE, RUNTIME_DIR_FILE].iter().any(|f| name.strip_prefix(f).is_some_and(|rest| rest.ends_with(".tmp")));
        if !ours {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > older_than);
        if old && entry.file_type().is_ok_and(|t| t.is_file()) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The file naming the runtime folder a watch was started with, in `<station-dir>/state`.
pub const RUNTIME_DIR_FILE: &str = "library-runtime-dir";

/// Records the runtime folder (temporary file of this process's own, sync, rename).
pub fn write_runtime_dir(station_dir: &Path, runtime_dir: &Path) -> io::Result<()> {
    let dir = station_dir.join("state");
    fs::create_dir_all(&dir)?;
    let text = runtime_dir.to_str().ok_or_else(|| io::Error::other("the runtime folder's name is not text"))?;
    replace_file(&dir.join(RUNTIME_DIR_FILE), text.as_bytes())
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
            test_mode: Some(TestMode::PretendingDiskFull),
        };
        write_status(dir.path(), &s).unwrap();
        assert_eq!(read_status(dir.path()).unwrap(), Some(s));
        let text = fs::read_to_string(status_path(dir.path())).unwrap();
        assert!(text.contains("\"held_removals\":12"), "{text}");
        assert!(text.contains(&format!("\"test_mode\":\"{}\"", TestMode::PretendingDiskFull.words())), "{text}");
        assert!(!own_tmp(&status_path(dir.path())).exists());
        // A file from before `store_away` was written reads as 0 of them.
        fs::write(status_path(dir.path()), r#"{"held_removals":1,"disk_full":0,"last_pass_wall_ms":5}"#).unwrap();
        let old = read_status(dir.path()).unwrap().unwrap();
        assert_eq!((old.held_removals, old.store_away, old.store_is_away, old.last_pass_wall_ms), (1, 0, false, 5));
        assert_eq!((old.alive_wall_ms, old.pass_files_done, old.pass_files_total, old.alive_at_wall_ms()), (0, 0, 0, 5));
        assert_eq!((old.waiting_for_lock, old.lock_holder_pid, old.test_mode), (false, None, None));
    }

    /// Two writers (a second watch started by hand) each write their own temporary file: one
    /// never truncates or renames the other's half-written file into place.
    #[test]
    fn another_writers_temporary_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let theirs = [state.join("library-status.json.tmp"), state.join("library-runtime-dir.tmp")];
        for t in &theirs {
            fs::write(t, b"half written by another process").unwrap();
        }
        let s = LibraryStatus { held_removals: 3, ..LibraryStatus::default() };
        write_status(dir.path(), &s).unwrap();
        write_runtime_dir(dir.path(), Path::new("/run/aired")).unwrap();
        assert_eq!(read_status(dir.path()).unwrap(), Some(s));
        assert_eq!(read_runtime_dir(dir.path()).as_deref(), Some(Path::new("/run/aired")));
        for t in &theirs {
            assert_eq!(fs::read(t).unwrap(), b"half written by another process");
        }
        // Ours are gone once renamed into place.
        let left: Vec<_> = fs::read_dir(&state).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left.len(), 4, "{left:?}");
    }

    #[test]
    fn stale_temporary_files_of_this_program_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        let make = |name: &str, aged: bool| {
            let f = File::create(state.join(name)).unwrap();
            if aged {
                f.set_modified(old).unwrap();
            }
        };
        make("library-status.json.4242.tmp", true);
        make("library-status.json.tmp", true);
        make("library-runtime-dir.77.tmp", true);
        make("library-status.json.4343.tmp", false); // a writer at work now
        make("other.tmp", true); // not ours
        make("library-status.json", true);
        assert_eq!(remove_stale_temporary_files(dir.path(), std::time::Duration::from_secs(60)), 3);
        let mut left: Vec<String> = fs::read_dir(&state).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["library-status.json", "library-status.json.4343.tmp", "other.tmp"]);
        assert_eq!(remove_stale_temporary_files(&dir.path().join("none"), std::time::Duration::from_secs(60)), 0);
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
