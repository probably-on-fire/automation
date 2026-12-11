//! Published log versions: what engines play.
//!
//! A log reaches the engines only by being published into the station's state folder:
//! `state/logs/<YYYY-MM-DD>.v<N>.json` holds version N of that date's log (never rewritten),
//! and `state/logs.jsonl` lists the versions, one JSON object per line, appended only:
//! `{"date":"YYYY-MM-DD","version":N,"from_block":B,"fnv":"<16 hex digits>"}`. A version is in
//! force from block `from_block` on (blocks of 10 ms since the Unix epoch); of the versions of
//! a date in force at a block, the newest (highest N) is the one used ([`in_force`]). The
//! renderer decides when a version in force actually takes over on air (at the end of the
//! stretch then playing); this module only keeps the list.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use time::Date;

use crate::format::{DATE_FORMAT, Log, LogError, parse, to_json};
use crate::validate::validate;

/// The list of published versions, in `<station-dir>/state`.
pub const LOGS_LIST: &str = "logs.jsonl";
/// The folder of version files, in `<station-dir>/state`.
pub const VERSIONS_DIR: &str = "logs";

/// One line of the list: version `version` of the log for `date`, in force from `from_block`.
/// `fnv` is [`Log::fnv`] of the version, checked when it is loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub date: Date,
    pub version: u32,
    pub from_block: u64,
    pub fnv: u64,
}

#[derive(Serialize, Deserialize)]
struct RawPublished {
    date: String,
    version: u32,
    from_block: u64,
    fnv: String,
}

/// `<state_dir>/logs/<YYYY-MM-DD>.v<N>.json`
pub fn version_path(state_dir: &Path, date: Date, version: u32) -> PathBuf {
    let date = date.format(DATE_FORMAT).expect("date formats");
    state_dir.join(VERSIONS_DIR).join(format!("{date}.v{version}.json"))
}

/// Validates `log`, writes `state/logs/<date>.v<N>.json` (N = last + 1) with a temporary file,
/// sync and rename (and, where the system can, a sync of the folder, so the rename survives a
/// power cut), then appends the list line (one `write` on a file opened for appending, then
/// sync). Publishing a log identical (fnv) to the newest version of its date is a no-op
/// returning that version, provided that version's file can be loaded: when it cannot (lost or
/// emptied by a power cut between the rename and the list line becoming durable, or damaged
/// since), the log is published again as a new version, so handing the same log in again
/// repairs it.
///
/// `from_block` is the caller's business: it must lie ahead of anything the engines have
/// already rendered (the supervisor uses the playhead plus the look-ahead plus a margin).
/// Nothing here can check it; [`publish_checked`] refuses one below a floor the caller gives.
///
/// Several writers may publish at once: N is taken by creating the version file with
/// `create_new`, counting up past any that exist, so no version file is ever overwritten. A
/// version file left by a writer that died before appending its line is never listed, and its
/// number is not used again.
pub fn publish(state_dir: &Path, log: &Log, from_block: u64) -> io::Result<Published> {
    publish_reporting(state_dir, log, from_block).map(|(p, _)| p)
}

/// [`publish`], also saying whether it wrote and listed a new version (true) or found the log
/// identical to the newest version of its date and changed nothing (false). The returned
/// version's `from_block` cannot tell these apart: an identical log published again in the
/// same block asks for the `from_block` the newest version already has.
pub fn publish_reporting(state_dir: &Path, log: &Log, from_block: u64) -> io::Result<(Published, bool)> {
    publish_above(state_dir, log, from_block, None)
}

/// [`publish_reporting`], refusing a `from_block` below `floor`: the earliest block the
/// caller's evidence says the station has not yet played or made ready, and is not in the
/// past. A version in force from a block already played would rewrite what went out. The
/// caller takes both numbers from one reading of the same evidence (`aired-library` from one
/// answer of its `takeover::take_over`, whose floor is never above its block), so a refusal
/// means a fault in the caller, not bad luck. A log identical to the newest version of its
/// date is "unchanged" (false) whatever the floor, as with [`publish_reporting`]; anything
/// else below the floor is refused before anything is written, with a plain error
/// (`InvalidInput`) that gives times, not blocks. Every publisher should use this one.
pub fn publish_checked(state_dir: &Path, log: &Log, from_block: u64, floor: u64) -> io::Result<(Published, bool)> {
    publish_above(state_dir, log, from_block, Some(floor))
}

/// The publishing behind both: the log is checked once and the list read once.
fn publish_above(state_dir: &Path, log: &Log, from_block: u64, floor: Option<u64>) -> io::Result<(Published, bool)> {
    validate(log).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let fnv = log.fnv();
    let list = read_published(state_dir)?;
    let same_date = || list.iter().filter(|p| p.date == log.date);
    // Unchanged: the newest version of the date is this very log, and its file loads.
    if let Some(newest) = same_date().max_by_key(|p| p.version).filter(|n| n.fnv == fnv && load_version(state_dir, n).is_ok()) {
        return Ok((newest.clone(), false));
    }
    if let Some(floor) = floor.filter(|&floor| from_block < floor) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the log for {} would take over at {}, before {}, and the station may already have played that; \
                 nothing was published. Try again",
                log.date,
                utc_time_of_block(from_block),
                utc_time_of_block(floor)
            ),
        ));
    }
    fs::create_dir_all(state_dir.join(VERSIONS_DIR))?;
    let mut version = same_date().map(|p| p.version).max().unwrap_or(0) + 1;
    let path = loop {
        let path = version_path(state_dir, log.date, version);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => break path,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                version = version.checked_add(1).ok_or_else(|| io::Error::other("no version number left"))?;
            }
            Err(e) => return Err(e),
        }
    };
    if let Err(e) = write_version(&path, log) {
        // The name is ours (created above): an empty or partial file is never listed.
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    let published = Published { date: log.date, version, from_block, fnv };
    append_line(state_dir, &published)?;
    Ok((published, true))
}

/// The start of 10 ms block `block` as a UTC date and time, to the second.
pub fn utc_time_of_block(block: u64) -> String {
    let ns = i128::from(block) * 10_000_000;
    let format = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second] UTC");
    time::OffsetDateTime::from_unix_timestamp_nanos(ns)
        .ok()
        .and_then(|t| t.format(format).ok())
        .unwrap_or_else(|| format!("{} s after 1970", block / 100))
}

fn write_version(path: &Path, log: &Log) -> io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(to_json(log).as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        sync_dir(dir);
    }
    Ok(())
}

/// Makes a rename or a new file in `dir` durable: without it a power cut can leave the list
/// (synced) naming a version file whose rename never reached the disk. Best effort: Windows
/// has no folder sync (the self-repair in [`publish_reporting`] covers what is left), and a
/// failure here does not undo a publish whose files are in place.
#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

/// Appends one line with a single `write` call, so a concurrent reader sees either nothing or
/// the whole line. A last line left unfinished by a writer that died is ended first (in the
/// same call), so that half line stays invalid on its own instead of spoiling this one.
fn append_line(state_dir: &Path, p: &Published) -> io::Result<()> {
    let raw = RawPublished {
        date: p.date.format(DATE_FORMAT).map_err(io::Error::other)?,
        version: p.version,
        from_block: p.from_block,
        fnv: format!("{:016x}", p.fnv),
    };
    let mut line = serde_json::to_vec(&raw).map_err(io::Error::other)?;
    line.push(b'\n');
    let path = state_dir.join(LOGS_LIST);
    let created = !path.exists();
    let mut file = OpenOptions::new().create(true).append(true).read(true).open(&path)?;
    if ends_unfinished(&mut file)? {
        line.insert(0, b'\n');
    }
    let written = file.write(&line)?;
    if written != line.len() {
        return Err(io::Error::new(io::ErrorKind::WriteZero, "list line written only in part"));
    }
    file.sync_all()?;
    if created {
        sync_dir(state_dir);
    }
    Ok(())
}

/// True when the file is not empty and its last byte is not a newline.
fn ends_unfinished(file: &mut File) -> io::Result<bool> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Every version in `<state_dir>/logs.jsonl`, in file order. A missing list is empty; a list
/// that cannot be read is an error. A line that is not a valid entry is ignored, and so is a
/// last line without its newline (a writer may be in the middle of it).
pub fn read_published(state_dir: &Path) -> io::Result<Vec<Published>> {
    let bytes = match fs::read(state_dir.join(LOGS_LIST)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let complete = match bytes.iter().rposition(|&b| b == b'\n') {
        Some(end) => &bytes[..end],
        None => return Ok(Vec::new()),
    };
    Ok(complete.split(|&b| b == b'\n').filter_map(parse_line).collect())
}

fn parse_line(line: &[u8]) -> Option<Published> {
    let raw: RawPublished = serde_json::from_slice(line).ok()?;
    let date = Date::parse(&raw.date, DATE_FORMAT).ok()?;
    if raw.fnv.len() != 16 {
        return None;
    }
    let fnv = u64::from_str_radix(&raw.fnv, 16).ok()?;
    Some(Published { date, version: raw.version, from_block: raw.from_block, fnv })
}

/// Reads version `p` and checks it: it must parse, be the log for `p.date`, and hash to
/// `p.fnv`.
pub fn load_version(state_dir: &Path, p: &Published) -> Result<Log, LogError> {
    let path = version_path(state_dir, p.date, p.version);
    let json = fs::read_to_string(&path).map_err(|e| {
        let m = format!("{}: {e}", path.display());
        if e.kind() == io::ErrorKind::NotFound { LogError::NotFound(m) } else { LogError::Io(m) }
    })?;
    let log = parse(&json)?;
    let found = log.fnv();
    if log.date != p.date || found != p.fnv {
        return Err(LogError::FnvMismatch { expected: p.fnv, found });
    }
    Ok(log)
}

/// The newest version of each date with `from_block <= at_block`, ordered by date. "Newest"
/// is the highest version number, wherever its line is in the list; of two lines naming the
/// same version, the first.
pub fn in_force(list: &[Published], at_block: u64) -> Vec<Published> {
    let mut newest: BTreeMap<Date, &Published> = BTreeMap::new();
    for p in list.iter().filter(|p| p.from_block <= at_block) {
        let slot = newest.entry(p.date).or_insert(p);
        if p.version > slot.version {
            *slot = p;
        }
    }
    newest.into_values().cloned().collect()
}
