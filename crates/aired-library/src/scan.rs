//! One pass over the station's audio folder (`<station-dir>/audio` unless another is given,
//! see [`Folders`]): new and changed files are converted to the station's store (see
//! [`crate::store`]) and appended to the index, vanished files get a "removed" row. Paths in
//! the index are relative to the audio folder, wherever it is. One bad file or folder never
//! stops the pass.
//!
//! A one-shot [`scan_once`] analyses a file at once unless it was modified in the last
//! [`SETTLE_NS`]. A long-running watch ([`watch_pass`]) instead analyses a file only once a pass
//! finds the same size and modification time as the pass before, because copy tools that keep
//! the source's modification time make a half-copied file look old. Either way:
//! - an I/O error while analysing is not the file's fault (a permission refused, the file gone,
//!   a device error): it is reported as an error, no row is written, and the next pass tries
//!   again. But a file that ends too early to be read (an unexpected end of file) or holds
//!   data that cannot be read as what it says is the file's fault: a rejected row;
//! - while the audio folder is missing, unreadable or holds no audio file at all (an unmounted
//!   share), no removal is applied, however few files vanished: it is held back and reported
//!   as an error (by a watch, at most once a minute). When a pass finds more than half of the
//!   live files (and more than 10) gone at once with audio still there, their removal is held
//!   back too, and a watch applies it once two more passes in a row find the same files gone.
//!   Either way a one-shot scan applies it when asked to (`aired-library scan
//!   --apply-removals`, [`scan_applying_removals`]); nothing is removed under a folder that
//!   could not be read;
//! - a file that comes back with the size and modification time of its last ok row gets that
//!   analysis again without being decoded.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, DirEntry, Metadata};
use std::io::{self, ErrorKind};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use aired_media::{MediaError, StoreWritten};

use crate::index::{Index, Row, Status, system_time_ns, wall_clock_ns};
use crate::store::{MIN_FREE_BYTES, STORE_DIR, free_bytes, missing_store_files_with, store_is_away_with, store_name};

/// File extensions (compared without regard to case) the scanner treats as audio. What each
/// may hold is in `docs/engine/formats.md`; the decoder goes by a file's content, not its name.
pub const AUDIO_EXTENSIONS: [&str; 15] =
    ["wav", "mp3", "flac", "m4a", "aac", "ogg", "oga", "opus", "mp2", "mp1", "mpa", "aif", "aiff", "aifc", "caf"];
/// A one-shot scan leaves a file modified closer to now than this: it may still be arriving.
pub const SETTLE_NS: u64 = 5_000_000_000;
/// More than this many files vanishing in one pass (and more than half the live ones) holds
/// their removal back.
pub const MASS_REMOVAL_MIN: usize = 10;
/// The rejection reason when the store volume has too little room; not final, the file is tried
/// again on later passes.
pub const DISK_FULL: &str = "disk full";
/// Room a conversion needs beyond [`MIN_FREE_BYTES`], as a multiple of the source's size.
const SPACE_FACTOR: u64 = 12;
/// The name a problem with the audio folder itself is reported under.
const AUDIO_ROOT: &str = ".";

/// What one scan did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ScanReport {
    /// Files appended for the first time (or again after being removed).
    pub added: u32,
    /// Files appended as a new version because their size or modification time changed.
    pub updated: u32,
    /// (path, reason) for each file appended as rejected in this scan, and for each audio file
    /// or folder whose name is not valid UTF-8 (those get no row).
    pub rejected: Vec<(String, String)>,
    /// Files that disappeared and got a "removed" row.
    pub removed: u32,
    /// Files converted to a store file in this pass (including ones reconverted after a
    /// "disk full").
    pub converted: u64,
    /// Files not converted for lack of room on the store volume (a new rejected row only the
    /// first time; later passes try again and add none).
    pub disk_full: u64,
    /// Files whose newest row still matches their size and modification time.
    pub unchanged: u32,
    /// New or changed files left for a later pass because they may still be arriving.
    pub waiting: u32,
    /// Vanished files whose "removed" row was held back (part of a mass disappearance).
    pub held: u32,
    /// Problems that are not the file's fault and wrote no row: a folder or entry that could
    /// not be read, an I/O error while analysing, removals held back, or the index refusing or
    /// failing a write. The files are tried again next scan.
    pub errors: Vec<String>,
    /// New or changed files not converted because the folder of converted audio is away
    /// ([`crate::store_is_away`]: is its disk mounted?). Nothing is written anywhere for them;
    /// they are tried again next scan. One line in `errors` says so.
    pub store_away: u32,
}

/// Where a station's library lives: the station folder (the index, the store of converted
/// audio, `state/`) and the audio folder it indexes. The audio folder may be anywhere; the
/// index records paths relative to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub station: PathBuf,
    pub audio: PathBuf,
}

impl Folders {
    /// The usual layout: the audio folder is `<station>/audio`.
    pub fn of(station: &Path) -> Folders {
        Folders { station: station.to_path_buf(), audio: station.join(AUDIO_DIR) }
    }

    /// The audio folder `audio`, or `<station>/audio` when None.
    pub fn with_audio(station: &Path, audio: Option<&Path>) -> Folders {
        let mut f = Folders::of(station);
        if let Some(a) = audio {
            f.audio = a.to_path_buf();
        }
        f
    }
}

/// The audio folder's name inside the station folder, when no other is given.
pub const AUDIO_DIR: &str = "audio";

/// How far a pass has got: audio files handled so far, out of those it found. Given to the
/// pass's `progress` callback after each file (see [`run_pass`]), so a long first import
/// can show it is still working.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// Passes in a row, after the one that first held them back, that must find the same files
/// gone (with audio files still in the folder) before a watch applies a mass removal.
pub const MASS_REMOVAL_CONFIRMATIONS: u32 = 2;
/// A watch reports a held mass removal at most this often (it holds it on every pass).
const HELD_REPORT_EVERY_NS: u64 = 60_000_000_000;

/// What a long-running watch remembers from one pass to the next. It lives in the process
/// only, never in the index: a restarted watch starts afresh.
#[derive(Debug, Default)]
pub struct WatchMemory {
    /// (size, modification time) of every audio file the previous pass saw.
    previous: HashMap<String, (u64, u64)>,
    /// Paths whose removal the previous pass held back.
    held: HashSet<String>,
    /// Passes in a row since `held` was first held that found the same files gone while the
    /// audio folder still held audio files.
    confirmations: u32,
    /// Wall-clock time a held removal was last reported.
    held_reported_ns: Option<u64>,
    /// Paths to convert again although their source is unchanged (their store file is gone).
    again: HashSet<String>,
}

impl WatchMemory {
    /// Has the next passes convert these paths again, as new versions, although their source
    /// files are unchanged: their store files were found missing
    /// ([`crate::missing_store_files`]). Each is dropped once a row was written for it.
    pub fn convert_again(&mut self, paths: impl IntoIterator<Item = String>) {
        self.again.extend(paths);
    }
}

/// One scan of `<station_dir>/audio` converting with [`aired_media::write_store_file`]. Each row
/// is stamped when it is committed (see [`Index::commit`]); `at` overrides the clock (the
/// hidden `--effective-ns` option and tests) and is raised the same way when not later than
/// the table's newest row.
pub fn scan_once(station_dir: &Path, index: &mut Index, at: Option<u64>) -> ScanReport {
    scan_once_with(station_dir, index, at, &mut aired_media::write_store_file)
}

/// [`scan_once`] with the caller's converter (source, destination) in place of
/// [`aired_media::write_store_file`].
pub fn scan_once_with(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
) -> ScanReport {
    scan_until(station_dir, index, at, convert, &|| false)
}

/// [`scan_once_with`] that checks `stop` before each file it would convert and, once it is
/// true, converts nothing more (files not reached are left for the next scan).
pub fn scan_until(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    stop: &dyn Fn() -> bool,
) -> ScanReport {
    pass(&Folders::of(station_dir), index, at, convert, &free_bytes, stop, None, false, &mut |_| {})
}

/// [`scan_once_with`] taking the free space of the store volume from `free` instead of the real
/// figure (tests use it to run out of disk without filling one).
pub fn scan_with_space(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    free: &dyn Fn(&Path) -> io::Result<u64>,
) -> ScanReport {
    pass(&Folders::of(station_dir), index, at, convert, free, &|| false, None, false, &mut |_| {})
}

/// [`scan_until`] that applies a mass removal it would hold back (`aired-library scan
/// --apply-removals`): for when the audio folder really was emptied, or a watch cannot be
/// left to confirm it. Removals are never applied for files under a folder that could not be
/// read.
pub fn scan_applying_removals(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    stop: &dyn Fn() -> bool,
) -> ScanReport {
    pass(&Folders::of(station_dir), index, at, convert, &free_bytes, stop, None, true, &mut |_| {})
}

/// One pass of a long-running watch: as [`scan_until`], except that a new or changed file is
/// converted only when this pass finds the same size and modification time as the previous
/// pass did (`memory`), and that a held-back mass removal is applied once
/// [`MASS_REMOVAL_CONFIRMATIONS`] more passes find the same files gone while the audio folder
/// still holds audio files.
pub fn watch_pass(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    memory: &mut WatchMemory,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    stop: &dyn Fn() -> bool,
) -> ScanReport {
    watch_pass_with_space(station_dir, index, at, memory, convert, &free_bytes, stop)
}

/// [`watch_pass`] taking the free space from `free` (see [`scan_with_space`]).
pub fn watch_pass_with_space(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    memory: &mut WatchMemory,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    free: &dyn Fn(&Path) -> io::Result<u64>,
    stop: &dyn Fn() -> bool,
) -> ScanReport {
    pass(&Folders::of(station_dir), index, at, convert, free, stop, Some(memory), false, &mut |_| {})
}

/// The pass behind every function above, for an audio folder anywhere ([`Folders`]): a watch
/// pass when `memory` is given, else a one-shot scan (`apply_removals` as
/// [`scan_applying_removals`]). `progress` is called after each audio file found is handled
/// (whether it was converted, left unchanged, or left for later), and once before the first;
/// before that, while the folders are walked, at every folder entry read with `done` 0 and
/// `total` the audio files found so far (and so too during a one-shot scan's store check).
#[allow(clippy::too_many_arguments)]
pub fn run_pass(
    folders: &Folders,
    index: &mut Index,
    at: Option<u64>,
    memory: Option<&mut WatchMemory>,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    stop: &dyn Fn() -> bool,
    apply_removals: bool,
    progress: &mut dyn FnMut(Progress),
) -> ScanReport {
    pass(folders, index, at, convert, &free_bytes, stop, memory, apply_removals, progress)
}

/// [`run_pass`] taking the free space of the store volume from `free` instead of the real
/// figure (see [`scan_with_space`]; `watch --test-pretend-disk-full-file` uses it).
#[allow(clippy::too_many_arguments)]
pub fn run_pass_with_space(
    folders: &Folders,
    index: &mut Index,
    at: Option<u64>,
    memory: Option<&mut WatchMemory>,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    free: &dyn Fn(&Path) -> io::Result<u64>,
    stop: &dyn Fn() -> bool,
    apply_removals: bool,
    progress: &mut dyn FnMut(Progress),
) -> ScanReport {
    pass(folders, index, at, convert, free, stop, memory, apply_removals, progress)
}

#[allow(clippy::too_many_arguments)]
fn pass(
    folders: &Folders,
    index: &mut Index,
    at: Option<u64>,
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    free: &dyn Fn(&Path) -> io::Result<u64>,
    stop: &dyn Fn() -> bool,
    mut memory: Option<&mut WatchMemory>,
    apply_removals: bool,
    progress: &mut dyn FnMut(Progress),
) -> ScanReport {
    let station_dir = folders.station.as_path();
    let mut walking = |found: u64| progress(Progress { done: 0, total: found });
    let mut walk = Walk::new(&mut walking);
    walk.dir(&folders.audio, "");
    let Walk { files, seen, unread, bad_names, errors, .. } = walk;
    let total = files.len() as u64;
    let mut report = ScanReport { rejected: bad_names, errors, ..ScanReport::default() };

    let newest: BTreeMap<String, Row> = match index.rows(u64::MAX) {
        Ok(rows) => rows.into_iter().map(|r| (r.path.clone(), r)).collect(),
        Err(e) => {
            report.errors.push(e.to_string());
            return report;
        }
    };

    // Only for the one-shot "still arriving" test; rows are stamped by the index when committed.
    let wall = wall_clock_ns();
    let seen_now: HashMap<String, (u64, u64)> =
        files.iter().map(|f| (f.rel.clone(), (f.size, f.mtime_ns))).collect();
    let mut stopped = false;
    let store = station_dir.join(STORE_DIR);
    // Whether the store is away (see `store_is_away`); looked at when first needed.
    let mut away: Option<bool> = None;
    let mut check_failed = false;
    // Ok rows whose store file is gone: a watch is told (a stat per file per pass is too much
    // for a big library on a share); a one-shot scan looks now.
    let mut again: HashSet<String> = match memory.as_deref_mut() {
        Some(m) => std::mem::take(&mut m.again),
        None => missing_store_files_with(station_dir, index, &mut || progress(Progress { done: 0, total }))
            .unwrap_or_default()
            .into_iter()
            .collect(),
    };
    let mut handled = Progress { done: 0, total };
    progress(handled);
    for file in files {
        // Counted (and told) at the top of the next turn or after the loop, whichever way
        // this turn ends.
        if handled.done > 0 {
            progress(handled);
        }
        handled.done += 1;
        let newest_row = newest.get(&file.rel);
        let live = newest_row.filter(|r| !r.is_removed());
        let same_file = |r: &Row| r.size == file.size && r.mtime_ns == file.mtime_ns;
        // A "disk full" rejection is not final: the same file is tried again.
        let retry = newest_row.is_some_and(|r| same_file(r) && r.status == Status::Rejected(DISK_FULL.into()));
        if live.is_some_and(same_file) && !retry && !again.contains(&file.rel) {
            report.unchanged += 1;
            continue;
        }
        if stopped || stop() {
            stopped = true;
            continue;
        }
        // Back with the size and modification time of its last ok row, and its store file still
        // there: that analysis and file again, nothing decoded.
        let reused = if newest_row.is_some_and(Row::is_removed) {
            match index.last_ok(&file.rel) {
                Ok(row) => row.filter(same_file).and_then(|r| match (r.analysis, r.store_file) {
                    (Some(a), Some(f)) if store.join(&f).is_file() => Some((a, f)),
                    _ => None,
                }),
                Err(e) => {
                    report.errors.push(format!("{}: {e}", file.rel));
                    continue;
                }
            }
        } else {
            None
        };
        let version = newest_row.map_or(1, |r| r.version + 1);
        let (status, analysis, store_file, converted) = match reused {
            Some((a, f)) => (Status::Ok, Some(a), Some(f), false),
            None => {
                let settled = match memory.as_deref() {
                    Some(m) => m.previous.get(&file.rel) == Some(&(file.size, file.mtime_ns)),
                    None => wall.abs_diff(file.mtime_ns) >= SETTLE_NS,
                };
                if !settled {
                    report.waiting += 1;
                    continue;
                }
                // Looked at once per pass, before the first conversion, and never after one:
                // a conversion must not be what makes an unmounted store look present.
                let is_away = match away {
                    Some(a) => a,
                    None => match store_is_away_with(station_dir, index, &mut || progress(handled)) {
                        Ok(a) => *away.insert(a),
                        Err(e) => {
                            // Not known: nothing is converted this pass, and it is not
                            // called a missing disk.
                            if !check_failed {
                                report.errors.push(format!("{STORE_DIR}: cannot check the folder of converted audio: {e} (tried again next scan)"));
                            }
                            check_failed = true;
                            continue;
                        }
                    },
                };
                if is_away {
                    if report.store_away == 0 {
                        report.errors.push(format!(
                            "{STORE_DIR}: the folder of converted audio holds none of the files the index names (is its disk \
                             mounted?); nothing is converted until it is back"
                        ));
                    }
                    report.store_away += 1;
                    continue;
                }
                if let Err(e) = fs::create_dir_all(&store) {
                    report.errors.push(format!("{}: cannot create the store folder: {e} (tried again next scan)", file.rel));
                    continue;
                }
                let room = match free(&store) {
                    Ok(room) => room,
                    Err(e) => {
                        report.errors.push(format!("{}: cannot read the free space: {e} (tried again next scan)", file.rel));
                        continue;
                    }
                };
                if room < MIN_FREE_BYTES.saturating_add(SPACE_FACTOR.saturating_mul(file.size)) {
                    report.disk_full += 1;
                    if retry {
                        // Still the state of the row already there: no new row.
                        continue;
                    }
                    (Status::Rejected(DISK_FULL.into()), None, None, false)
                } else {
                    let name = store_name(&file.rel, version);
                    let dest = store.join(&name);
                    if let Some(parent) = dest.parent() {
                        if let Err(e) = fs::create_dir_all(parent) {
                            report.errors.push(format!(
                                "{}: cannot create {}: {e} (tried again next scan)",
                                file.rel,
                                parent.display()
                            ));
                            continue;
                        }
                    }
                    // Converted outside any transaction; the row is stamped when it is committed.
                    match convert_safely(convert, &file.full, &dest) {
                        Converted::Ok(w) => (Status::Ok, Some(w.analysis), Some(name), true),
                        Converted::Rejected(why) => (Status::Rejected(why), None, None, false),
                        Converted::Transient(why) => {
                            report.errors.push(format!("{}: {why} (tried again next scan)", file.rel));
                            continue;
                        }
                    }
                }
            }
        };
        let row = Row {
            category: category_of(&file.rel).to_string(),
            path: file.rel,
            version: 0,
            effective_ns: 0,
            status,
            size: file.size,
            mtime_ns: file.mtime_ns,
            analysis,
            store_file,
        };
        match index.commit(&row, at) {
            Ok(_) => {
                again.remove(&row.path);
                if live.is_some() {
                    report.updated += 1;
                } else {
                    report.added += 1;
                }
                if converted {
                    report.converted += 1;
                }
                if let Status::Rejected(why) = row.status {
                    report.rejected.push((row.path, why));
                }
            }
            Err(e) => {
                // The file is not named by any row: it would only be swept later.
                if let Some(f) = &row.store_file.filter(|_| converted) {
                    let _ = fs::remove_file(store.join(f));
                }
                report.errors.push(format!("{}: {e}", row.path));
            }
        }
    }

    if handled.done > 0 {
        progress(handled);
    }

    let live_before = newest.values().filter(|r| !r.is_removed()).count();
    let vanished: Vec<&String> = newest
        .iter()
        .filter(|(path, row)| {
            let covered = |b: &String| {
                b.is_empty() || *path == b || path.strip_prefix(b.as_str()).is_some_and(|r| r.starts_with('/'))
            };
            !row.is_removed() && !seen.contains(*path) && !unread.iter().any(covered)
        })
        .map(|(path, _)| path)
        .collect();
    let mass = vanished.len() > MASS_REMOVAL_MIN && vanished.len() * 2 > live_before;
    // An unmounted share leaves the folder missing or empty: never a reason to remove, however
    // few files vanished.
    let no_audio = unread.iter().any(String::is_empty) || seen.is_empty();
    let held_back = !vanished.is_empty() && (mass || no_audio);
    let vanished_set: HashSet<String> = vanished.iter().map(|p| (*p).clone()).collect();
    let apply = !held_back
        || apply_removals
        || match memory.as_deref_mut() {
            None => false,
            Some(m) => {
                if no_audio {
                    m.confirmations = 0;
                } else if m.held == vanished_set {
                    m.confirmations += 1;
                } else {
                    m.confirmations = 0;
                }
                m.confirmations >= MASS_REMOVAL_CONFIRMATIONS
            }
        };
    if apply {
        for path in &vanished {
            match index.mark_removed(path, at) {
                Ok(()) => report.removed += 1,
                Err(e) => report.errors.push(format!("{path}: {e}")),
            }
        }
    } else {
        report.held = vanished.len() as u32;
        let due = memory.as_deref().is_none_or(|m| {
            m.held_reported_ns.is_none_or(|t| wall.saturating_sub(t) >= HELD_REPORT_EVERY_NS) || m.held != vanished_set
        });
        if due {
            let why = if no_audio {
                "the audio folder holds no audio file (is it mounted?); never marked removed while it is so"
                    .to_string()
            } else {
                format!(
                    "marked removed once {MASS_REMOVAL_CONFIRMATIONS} more passes of `watch` find them still gone"
                )
            };
            report.errors.push(format!(
                "{AUDIO_ROOT}: {} of {live_before} files vanished at once; {why}, or by `aired-library scan \
                 --apply-removals`",
                vanished.len()
            ));
            if let Some(m) = memory.as_deref_mut() {
                m.held_reported_ns = Some(wall);
            }
        }
    }
    if let Some(m) = memory {
        // What was not reached (stopped, not settled, a transient error) is tried again.
        m.again.extend(again.into_iter().filter(|p| seen_now.contains_key(p)));
        m.previous = seen_now;
        if apply {
            m.held.clear();
            m.confirmations = 0;
            m.held_reported_ns = None;
        } else {
            m.held = vanished_set;
        }
    }
    report
}

/// `category` of a relative path: its first folder, `""` for a file directly in `audio/`.
pub fn category_of(rel: &str) -> &str {
    rel.split_once('/').map_or("", |(first, _)| first)
}

enum Converted {
    Ok(StoreWritten),
    /// Not fit to play: a rejected row.
    Rejected(String),
    /// Not the file's fault (an I/O error other than the file ending early): no row; tried
    /// again next scan.
    Transient(String),
}

/// Runs the converter, turning an error or a panic into the rejection reason, except an I/O
/// error that is not the file's content (permission, gone, device, a full disk), which is
/// transient.
fn convert_safely(
    convert: &mut dyn FnMut(&Path, &Path) -> Result<StoreWritten, MediaError>,
    source: &Path,
    dest: &Path,
) -> Converted {
    match catch_unwind(AssertUnwindSafe(|| convert(source, dest))) {
        Ok(Ok(w)) => Converted::Ok(w),
        // A file too short for what it says, or whose bytes are not what they claim, stays so.
        Ok(Err(MediaError::Io(e))) if matches!(e.kind(), ErrorKind::UnexpectedEof | ErrorKind::InvalidData) => {
            Converted::Rejected(MediaError::Io(e).to_string())
        }
        Ok(Err(e @ MediaError::Io(_))) => Converted::Transient(e.to_string()),
        Ok(Err(e)) => Converted::Rejected(e.to_string()),
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".into());
            Converted::Rejected(format!("conversion panicked: {msg}"))
        }
    }
}

struct Found {
    rel: String,
    full: PathBuf,
    size: u64,
    mtime_ns: u64,
}

struct Walk<'a> {
    /// Told how many audio files have been found so far, at every folder entry read: a walk
    /// over a big library on a slow share can take minutes, and the watch shows life meanwhile.
    found_so_far: &'a mut dyn FnMut(u64),
    files: Vec<Found>,
    /// Every audio path seen on disk, whether or not it could be measured.
    seen: HashSet<String>,
    /// Relative paths (folders or files) whose contents could not be fully read: nothing at
    /// or under them is marked removed. `""` is the whole audio folder.
    unread: Vec<String>,
    /// Audio files and folders whose names are not valid UTF-8.
    bad_names: Vec<(String, String)>,
    errors: Vec<String>,
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

fn shown(rel: &str) -> &str {
    if rel.is_empty() { AUDIO_ROOT } else { rel }
}

fn is_audio(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.iter().any(|a| e.eq_ignore_ascii_case(a)))
}

#[cfg(windows)]
fn hidden_attribute(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
fn hidden_attribute(_meta: &Metadata) -> bool {
    false
}

impl<'a> Walk<'a> {
    fn new(found_so_far: &'a mut dyn FnMut(u64)) -> Walk<'a> {
        Walk {
            found_so_far,
            files: Vec::new(),
            seen: HashSet::new(),
            unread: Vec::new(),
            bad_names: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn tick(&mut self) {
        (self.found_so_far)(self.files.len() as u64);
    }

    fn error(&mut self, rel: &str, why: String) {
        self.errors.push(format!("{}: {why}", shown(rel)));
    }

    /// Reads folder `full` (`rel` relative to `audio/`, `""` for `audio/` itself).
    fn dir(&mut self, full: &Path, rel: &str) {
        let reader = match fs::read_dir(full) {
            Ok(r) => r,
            Err(e) => {
                self.error(rel, format!("cannot read folder: {e}"));
                self.unread.push(rel.to_string());
                return;
            }
        };
        let mut entries: Vec<(OsString, DirEntry)> = Vec::new();
        for entry in reader {
            self.tick();
            match entry {
                Ok(e) => entries.push((e.file_name(), e)),
                Err(e) => {
                    self.error(rel, format!("cannot read a folder entry: {e}"));
                    self.unread.push(rel.to_string());
                }
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, entry) in entries {
            self.tick();
            self.entry(rel, &name, &entry);
        }
    }

    fn entry(&mut self, dir_rel: &str, name: &OsString, entry: &DirEntry) {
        if name.as_encoded_bytes().first() == Some(&b'.') {
            return;
        }
        let utf8 = name.to_str();
        let rel = join(dir_rel, utf8.unwrap_or(&name.to_string_lossy()));
        // Neither call follows a symbolic link.
        let (kind, meta) = match (entry.file_type(), entry.metadata()) {
            (Ok(k), Ok(m)) => (k, m),
            (Err(e), _) | (_, Err(e)) => {
                if utf8.is_some() {
                    self.unread.push(rel.clone());
                }
                self.error(&rel, format!("cannot read: {e}"));
                return;
            }
        };
        if kind.is_symlink() || hidden_attribute(&meta) {
            return;
        }
        let is_dir = kind.is_dir();
        if !is_dir && !(kind.is_file() && is_audio(&name.to_string_lossy())) {
            return;
        }
        if utf8.is_none() {
            self.bad_names.push((rel, "name is not valid UTF-8; rename it".into()));
            return;
        }
        if is_dir {
            self.dir(&entry.path(), &rel);
            return;
        }
        let mtime_ns = meta.modified().map_or(0, system_time_ns);
        self.seen.insert(rel.clone());
        self.files.push(Found { rel, full: entry.path(), size: meta.len(), mtime_ns });
    }
}
