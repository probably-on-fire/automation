//! One pass over `<station-dir>/audio`: new and changed files are analysed and appended to the
//! index, vanished files get a "removed" row. One bad file or folder never stops the pass.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, DirEntry, Metadata};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use aired_media::{Analysis, MediaError};

use crate::index::{Index, Row, Status, system_time_ns, wall_clock_ns};

/// File extensions (compared without regard to case) the scanner treats as audio.
pub const AUDIO_EXTENSIONS: [&str; 6] = ["wav", "mp3", "flac", "m4a", "aac", "ogg"];
/// A file modified closer to now than this may still be arriving; the next scan takes it.
pub const SETTLE_NS: u64 = 5_000_000_000;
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
    /// Problems that are not the file's fault and wrote no row: a folder or entry that could
    /// not be read, or the index refusing or failing a write. The files are tried again next
    /// scan.
    pub errors: Vec<String>,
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

    // Only for the "still arriving" test; rows are stamped by the index when committed.
    let wall = wall_clock_ns();
    for file in walk.files {
        if wall.abs_diff(file.mtime_ns) < SETTLE_NS {
            continue;
        }
        let live = newest.get(&file.rel).filter(|r| !r.is_removed());
        if live.is_some_and(|r| r.size == file.size && r.mtime_ns == file.mtime_ns) {
            report.unchanged += 1;
            continue;
        }
        if stop() {
            break;
        }
        // Analysed outside any transaction; the row is stamped when it is committed.
        let (status, analysis) = match analyse_safely(analyze, &file.full) {
            Ok(a) => (Status::Ok, Some(a)),
            Err(why) => (Status::Rejected(why), None),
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

    for (path, row) in &newest {
        let covered = |b: &String| {
            b.is_empty() || path == b || path.strip_prefix(b.as_str()).is_some_and(|r| r.starts_with('/'))
        };
        if row.is_removed() || walk.seen.contains(path) || walk.unread.iter().any(covered) {
            continue;
        }
        match index.mark_removed(path, at) {
            Ok(()) => report.removed += 1,
            Err(e) => report.errors.push(format!("{path}: {e}")),
        }
    }
    report
}

/// `category` of a relative path: its first folder, `""` for a file directly in `audio/`.
pub fn category_of(rel: &str) -> &str {
    rel.split_once('/').map_or("", |(first, _)| first)
}

/// Runs the analyser, turning an error or a panic into the rejection reason.
fn analyse_safely(
    analyze: &mut dyn FnMut(&Path) -> Result<Analysis, MediaError>,
    path: &Path,
) -> Result<Analysis, String> {
    match catch_unwind(AssertUnwindSafe(|| analyze(path))) {
        Ok(Ok(a)) => Ok(a),
        Ok(Err(e)) => Err(e.to_string()),
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".into());
            Err(format!("analysis panicked: {msg}"))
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
