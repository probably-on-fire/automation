//! The log folder: a log dropped in `<station-dir>/logs/<YYYY-MM-DD>.json` (by a person or a
//! scheduler) is published for the engines by itself once it has stood still for 5 seconds.
//!
//! A file counts as still when a look finds the same size and modification time as the looks
//! of the last 5 seconds. It is then read once ([`publish_file`]): it must parse and validate
//! as a log, carry this station's id, and have the date its name gives. A valid one is
//! published ([`aired_log::publish_reporting`]) from the block after everything an engine can
//! have rendered: the furthest playhead of the station's outputs, plus the look-ahead, plus
//! 200 blocks (2 s); a log identical to the newest published version of its date changes
//! nothing ([`LogFolderEvent::Unchanged`]). One that is not valid is reported once
//! ([`LogFolderEvent::Invalid`], the `log-invalid:<file>` alarm), and again only when the file
//! changes; a file deleted or renamed is reported gone ([`LogFolderEvent::Gone`]), which
//! clears its alarm. A file over 20 MB is not read: it is too large to be a log. Files in
//! `logs/` are only ever read: never changed, moved or deleted.

use aired_log::{Log, Published, check_for_air, parse, publish_reporting};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use time::Date;
use time::macros::format_description;

/// How long a file must stand still before it is read: 5 s, in blocks.
pub const SETTLE_BLOCKS: u64 = 500;
/// Blocks past the playhead plus the look-ahead from which a log dropped in takes effect.
pub const PUBLISH_MARGIN_BLOCKS: u64 = 200;
/// A file larger than this is not read: it is reported too large to be a log.
pub const MAX_LOG_BYTES: u64 = 20 * 1024 * 1024;
/// The folder, in the station folder.
pub const LOGS_DIR: &str = "logs";

/// What a look at the folder did with a file.
#[derive(Debug, Clone, PartialEq)]
pub enum LogFolderEvent {
    /// Published as a new version.
    Published(Published),
    /// `file` (its name in `logs/`) is not a log this station can play; `reason` says why, in
    /// plain words.
    Invalid { file: String, reason: String },
    /// Valid, and identical to the newest version of its date, which is given.
    Unchanged(Published),
    /// `file` (its name in `logs/`) was seen before and is no longer there (deleted or
    /// renamed).
    Gone { file: String },
}

impl LogFolderEvent {
    /// The file name in `logs/` it is about.
    pub fn file(&self) -> String {
        match self {
            LogFolderEvent::Published(p) | LogFolderEvent::Unchanged(p) => format!("{}.json", date_text(p.date)),
            LogFolderEvent::Invalid { file, .. } | LogFolderEvent::Gone { file } => file.clone(),
        }
    }
}

fn date_text(d: Date) -> String {
    d.format(format_description!("[year]-[month]-[day]")).unwrap_or_default()
}

/// The block a log dropped in now takes effect from, `playhead` being the furthest playhead of
/// the station's outputs (the wall clock's block when none plays).
pub fn from_block(playhead: u64, lookahead: u64) -> u64 {
    playhead.saturating_add(lookahead).saturating_add(PUBLISH_MARGIN_BLOCKS)
}

/// A log file taken in.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    /// The version it is (new, or the one already in use).
    pub published: Published,
    /// Whether a new version was written and listed.
    pub new: bool,
    /// Whether its first item has a fixed time ([`aired_log::check_for_air`]). A log without
    /// is loaded and played all the same, with the `log-first-item-not-hard:<date>` alarm.
    pub fixed_start: bool,
}

/// Reads the log file at `file`, checks it is this station's log for the date its name gives,
/// and publishes it into `state_dir`. `from_block` is asked for only once the file has been
/// read and checked, just before it is published, so that reading a large file on a slow disk
/// never eats into the margin. The error says in plain words why it cannot be played. The
/// file is only read.
pub fn publish_file(state_dir: &Path, station: &str, file: &Path, from_block: impl FnOnce() -> u64) -> Result<Loaded, String> {
    let log = read_log(station, file)?;
    let fixed_start = check_for_air(&log).is_ok();
    let (published, new) = publish_reporting(state_dir, &log, from_block()).map_err(|e| format!("it could not be published: {e}"))?;
    Ok(Loaded { published, new, fixed_start })
}

/// Reads and checks the log file at `file` (see [`publish_file`]).
pub fn read_log(station: &str, file: &Path) -> Result<Log, String> {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = name.strip_suffix(".json").unwrap_or("");
    let named = Date::parse(stem, format_description!("[year]-[month]-[day]"))
        .map_err(|_| format!("the file name must be the log's date, such as 2026-12-31.json, not {name}"))?;
    let len = fs::metadata(file).map_err(|e| format!("the file cannot be read: {e}"))?.len();
    if len > MAX_LOG_BYTES {
        return Err(format!(
            "the file is too large to be a log ({:.1} MB; a log is at most {} MB)",
            len as f64 / (1024.0 * 1024.0),
            MAX_LOG_BYTES / (1024 * 1024)
        ));
    }
    let text = fs::read_to_string(file).map_err(|e| format!("the file cannot be read: {e}"))?;
    let log = parse(&text).map_err(|e| format!("it is not a valid log: {e}"))?;
    if log.station != station {
        return Err(format!("it is a log for station {}, not for this station ({station})", log.station));
    }
    if log.date != named {
        return Err(format!("it is the log for {}, but the file is named for {}", date_text(log.date), date_text(named)));
    }
    Ok(log)
}

/// What the folder memory knows of one file.
struct Seen {
    size: u64,
    mtime: Option<SystemTime>,
    /// The block at which it was first seen with this size and modification time.
    since: u64,
    handled: bool,
}

/// The folder watcher: remembers each file's size and modification time to tell when it has
/// stood still, and which it has handled.
pub struct LogFolder {
    dir: PathBuf,
    state_dir: PathBuf,
    station: String,
    seen: HashMap<String, Seen>,
    /// (date, whether its first item has a fixed time) of every log taken in since
    /// [`LogFolder::take_starts`] was last called.
    starts: Vec<(Date, bool)>,
}

impl LogFolder {
    /// The folder `<station_dir>/logs` of station `station`.
    pub fn new(station_dir: &Path, station: &str) -> LogFolder {
        LogFolder {
            dir: station_dir.join(LOGS_DIR),
            state_dir: station_dir.join("state"),
            station: station.to_owned(),
            seen: HashMap::new(),
            starts: Vec::new(),
        }
    }

    /// For every log taken in (published or found unchanged) since the last call: its date and
    /// whether its first item has a fixed time, in the order they were taken in.
    pub fn take_starts(&mut self) -> Vec<(Date, bool)> {
        std::mem::take(&mut self.starts)
    }

    /// [`LogFolder::poll_with`] with the playhead read once, before the look.
    pub fn poll(&mut self, now_block: u64, playhead: u64, lookahead: u64) -> Vec<LogFolderEvent> {
        self.poll_with(now_block, &mut || playhead, lookahead)
    }

    /// One look at the folder at block `now_block`: every file seen before and no longer there
    /// is reported [`LogFolderEvent::Gone`] (once; a missing folder has no files, but a folder
    /// that cannot be read reports nothing and is looked at again next time); every `*.json` file that has stood still
    /// for [`SETTLE_BLOCKS`] and was not handled in that state is read and published from
    /// [`from_block`]`(playhead(), lookahead)`, the playhead asked for afresh for each file,
    /// after it was read (several large files dropped at once must not use up the margin of
    /// the later ones). A file over [`MAX_LOG_BYTES`] is reported invalid without being read.
    pub fn poll_with(&mut self, now_block: u64, playhead: &mut dyn FnMut() -> u64, lookahead: u64) -> Vec<LogFolderEvent> {
        let mut present = Vec::new();
        let mut due = Vec::new();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries.collect::<Vec<_>>(),
            // No folder: no files (those seen before are gone).
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            // It cannot be read now: nothing is known, nothing reported; tried again next time.
            Err(_) => return Vec::new(),
        };
        for entry in entries {
            // An entry that cannot be read: nothing is known (it is not gone either).
            let Ok(entry) = entry else { return Vec::new() };
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                // Seen but not measurable now: kept as it was.
                present.push(name);
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let (size, mtime) = (meta.len(), meta.modified().ok());
            present.push(name.clone());
            let s = self.seen.entry(name.clone()).or_insert(Seen { size, mtime, since: now_block, handled: false });
            if s.size != size || s.mtime != mtime {
                *s = Seen { size, mtime, since: now_block, handled: false };
            }
            if !s.handled && now_block.saturating_sub(s.since) >= SETTLE_BLOCKS {
                s.handled = true;
                due.push(name);
            }
        }
        let mut gone: Vec<String> = self.seen.keys().filter(|name| !present.contains(name)).cloned().collect();
        gone.sort();
        self.seen.retain(|name, _| present.contains(name));
        due.sort();
        let mut events: Vec<LogFolderEvent> = gone.into_iter().map(|file| LogFolderEvent::Gone { file }).collect();
        for name in due {
            let from = || from_block(playhead(), lookahead);
            events.push(match publish_file(&self.state_dir, &self.station, &self.dir.join(&name), from) {
                Ok(l) => {
                    self.starts.push((l.published.date, l.fixed_start));
                    if l.new { LogFolderEvent::Published(l.published) } else { LogFolderEvent::Unchanged(l.published) }
                }
                Err(reason) => LogFolderEvent::Invalid { file: name, reason },
            });
        }
        events
    }
}
