//! One pass over `<station-dir>/audio`: new and changed files are analysed and appended to the
//! index, vanished files get a "removed" row. One bad file or folder never stops the pass.
//!
//! A one-shot [`scan_once`] analyses a file at once unless it was modified in the last
//! [`SETTLE_NS`]. A long-running watch ([`watch_pass`]) instead analyses a file only once a pass
//! finds the same size and modification time as the pass before, because copy tools that keep
//! the source's modification time make a half-copied file look old. Either way:
//! - an I/O error while analysing is not the file's fault: it is reported as an error, no row
//!   is written, and the next pass tries again;
//! - when a pass finds more than half of the live files (and more than 10) gone at once, as an
//!   unmounted or emptied audio folder looks, their removal is held back and reported as an
//!   error; a watch removes them only if its next pass finds the same files still gone (a
//!   one-shot scan, having no next pass, never does);
//! - a file that comes back with the size and modification time of its last ok row gets that
//!   analysis again without being decoded.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, DirEntry, Metadata};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use aired_media::{Analysis, MediaError};

use crate::index::{Index, Row, Status, system_time_ns, wall_clock_ns};

/// File extensions (compared without regard to case) the scanner treats as audio. What each
/// may hold is in `docs/engine/formats.md`; the decoder goes by a file's content, not its name.
pub const AUDIO_EXTENSIONS: [&str; 15] =
    ["wav", "mp3", "flac", "m4a", "aac", "ogg", "oga", "opus", "mp2", "mp1", "mpa", "aif", "aiff", "aifc", "caf"];
/// A one-shot scan leaves a file modified closer to now than this: it may still be arriving.
pub const SETTLE_NS: u64 = 5_000_000_000;
/// More than this many files vanishing in one pass (and more than half the live ones) holds
/// their removal back.
pub const MASS_REMOVAL_MIN: usize = 10;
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
}

/// What a long-running watch remembers from one pass to the next. It lives in the process
/// only, never in the index: a restarted watch starts afresh (one more interval of waiting).
#[derive(Debug, Default)]
pub struct WatchMemory {
    /// (size, modification time) of every audio file the previous pass saw.
    previous: HashMap<String, (u64, u64)>,
    /// Paths whose removal the previous pass held back.
    held: HashSet<String>,
}

/// One scan of `<station_dir>/audio` with [`aired_media::analyze`]. Each row is stamped when it
/// is committed (see [`Index::commit`]); `at` overrides the clock (the hidden `--effective-ns`
/// option and tests) and is raised the same way when not later than the table's newest row.
pub fn scan_once(station_dir: &Path, index: &mut Index, at: Option<u64>) -> ScanReport {
    scan_once_with(station_dir, index, at, &mut aired_media::analyze)
}

/// [`scan_once`] with the caller's analyser in place of [`aired_media::analyze`].
pub fn scan_once_with(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    analyze: &mut dyn FnMut(&Path) -> Result<Analysis, MediaError>,
) -> ScanReport {
    scan_until(station_dir, index, at, analyze, &|| false)
}

/// [`scan_once_with`] that checks `stop` before each file it would analyse and, once it is
/// true, analyses nothing more (files not reached are left for the next scan).
pub fn scan_until(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    analyze: &mut dyn FnMut(&Path) -> Result<Analysis, MediaError>,
    stop: &dyn Fn() -> bool,
) -> ScanReport {
    pass(station_dir, index, at, analyze, stop, None)
}

/// One pass of a long-running watch: as [`scan_until`], except that a new or changed file is
/// analysed only when this pass finds the same size and modification time as the previous
/// pass did (`memory`), and that a held-back mass removal is applied when this pass finds the
/// same files still gone.
pub fn watch_pass(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    memory: &mut WatchMemory,
    analyze: &mut dyn FnMut(&Path) -> Result<Analysis, MediaError>,
    stop: &dyn Fn() -> bool,
) -> ScanReport {
    pass(station_dir, index, at, analyze, stop, Some(memory))
}

fn pass(
    station_dir: &Path,
    index: &mut Index,
    at: Option<u64>,
    analyze: &mut dyn FnMut(&Path) -> Result<Analysis, MediaError>,
    stop: &dyn Fn() -> bool,
    mut memory: Option<&mut WatchMemory>,
) -> ScanReport {
    let mut walk = Walk::default();
    walk.dir(&station_dir.join("audio"), "");
    let mut report = ScanReport {
        rejected: std::mem::take(&mut walk.bad_names),
        errors: std::mem::take(&mut walk.errors),
        ..ScanReport::default()
    };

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
        walk.files.iter().map(|f| (f.rel.clone(), (f.size, f.mtime_ns))).collect();
    let mut stopped = false;
    for file in walk.files {
        let newest_row = newest.get(&file.rel);
        let live = newest_row.filter(|r| !r.is_removed());
        if live.is_some_and(|r| r.size == file.size && r.mtime_ns == file.mtime_ns) {
            report.unchanged += 1;
            continue;
        }
        if stopped || stop() {
            stopped = true;
            continue;
        }
        // Back with the size and modification time of its last ok row: that analysis again.
        let reused = if newest_row.is_some_and(Row::is_removed) {
            match index.last_ok(&file.rel) {
                Ok(row) => row.filter(|r| r.size == file.size && r.mtime_ns == file.mtime_ns).and_then(|r| r.analysis),
                Err(e) => {
                    report.errors.push(format!("{}: {e}", file.rel));
                    continue;
                }
            }
        } else {
            None
        };
        let (status, analysis) = match reused {
            Some(a) => (Status::Ok, Some(a)),
            None => {
                let settled = match memory.as_deref() {
                    Some(m) => m.previous.get(&file.rel) == Some(&(file.size, file.mtime_ns)),
                    None => wall.abs_diff(file.mtime_ns) >= SETTLE_NS,
                };
                if !settled {
                    report.waiting += 1;
                    continue;
                }
                // Analysed outside any transaction; the row is stamped when it is committed.
                match analyse_safely(analyze, &file.full) {
                    Analysed::Ok(a) => (Status::Ok, Some(a)),
                    Analysed::Rejected(why) => (Status::Rejected(why), None),
                    Analysed::Transient(why) => {
                        report.errors.push(format!("{}: {why} (tried again next scan)", file.rel));
                        continue;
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
        };
        match index.commit(&row, at) {
            Ok(_) => {
                if live.is_some() {
                    report.updated += 1;
                } else {
                    report.added += 1;
                }
                if let Status::Rejected(why) = row.status {
                    report.rejected.push((row.path, why));
                }
            }
            Err(e) => report.errors.push(format!("{}: {e}", row.path)),
        }
    }

    let live_before = newest.values().filter(|r| !r.is_removed()).count();
    let vanished: Vec<&String> = newest
        .iter()
        .filter(|(path, row)| {
            let covered = |b: &String| {
                b.is_empty() || *path == b || path.strip_prefix(b.as_str()).is_some_and(|r| r.starts_with('/'))
            };
            !row.is_removed() && !walk.seen.contains(*path) && !walk.unread.iter().any(covered)
        })
        .map(|(path, _)| path)
        .collect();
    let mass = vanished.len() > MASS_REMOVAL_MIN && vanished.len() * 2 > live_before;
    let confirmed = memory.as_deref_mut().map(|m| std::mem::take(&mut m.held)).unwrap_or_default();
    let mut held = HashSet::new();
    for path in vanished {
        if mass && !confirmed.contains(path) {
            held.insert(path.clone());
            continue;
        }
        match index.mark_removed(path, at) {
            Ok(()) => report.removed += 1,
            Err(e) => report.errors.push(format!("{path}: {e}")),
        }
    }
    if !held.is_empty() {
        report.held = held.len() as u32;
        report.errors.push(format!(
            "{AUDIO_ROOT}: {} of {live_before} files vanished at once; not marked removed until a later \
             pass of `watch` finds them still gone (is the audio folder there and complete?)",
            held.len()
        ));
    }
    if let Some(m) = memory {
        m.previous = seen_now;
        m.held = held;
    }
    report
}

/// `category` of a relative path: its first folder, `""` for a file directly in `audio/`.
pub fn category_of(rel: &str) -> &str {
    rel.split_once('/').map_or("", |(first, _)| first)
}

enum Analysed {
    Ok(Analysis),
    /// Not fit to play: a rejected row.
    Rejected(String),
    /// Not the file's fault (an I/O error): no row; tried again next scan.
    Transient(String),
}

/// Runs the analyser, turning an error or a panic into the rejection reason, except an I/O
/// error, which is transient.
fn analyse_safely(analyze: &mut dyn FnMut(&Path) -> Result<Analysis, MediaError>, path: &Path) -> Analysed {
    match catch_unwind(AssertUnwindSafe(|| analyze(path))) {
        Ok(Ok(a)) => Analysed::Ok(a),
        Ok(Err(e @ MediaError::Io(_))) => Analysed::Transient(e.to_string()),
        Ok(Err(e)) => Analysed::Rejected(e.to_string()),
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".into());
            Analysed::Rejected(format!("analysis panicked: {msg}"))
        }
    }
}

struct Found {
    rel: String,
    full: PathBuf,
    size: u64,
    mtime_ns: u64,
}

#[derive(Default)]
struct Walk {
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

impl Walk {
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
