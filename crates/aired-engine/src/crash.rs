//! Crash records and the skips they lead to.
//!
//! While it plays, each engine keeps `inflight-<role>.json` in the state directory naming the
//! items sounding at the newest block it has written. A clean stop deletes it, so a marker found
//! at start-up means the last run of this role died while those items played.
//! [`record_crash_and_decide`] turns such a marker into one [`CrashRecord`] per item in
//! `crashes.jsonl`, then decides whether any of those items is now to be skipped.
//!
//! **An item is skipped only after two crashes while it was playing** within
//! [`CRASH_WINDOW_NS`]: one from each role, or two from one role. With one, killing a single
//! healthy engine would make the engines disagree and put a jump on air. The skip goes into
//! the shared skip list (`skips.jsonl`) with `from_block = now_block +` [`SKIP_DELAY_BLOCKS`],
//! far enough ahead that both engines read it before any block it changes is written.
//!
//! Both engines may die together and start together, so two deciders can run at the same
//! moment. Each appends its own records before reading them all back; of two such processes,
//! the later reader always sees both appends, so a due skip is never missed. If both see them,
//! both may append the same skip; a skip already visible is never appended again, and duplicate
//! skips for one item act as one (the earliest `from_block` wins).
//!
//! File formats, one JSON object per line, each line written by a single `write` call on a file
//! opened for appending; a last line without its newline is a writer that died mid-line and is
//! ignored:
//!
//! - `crashes.jsonl`: `{"role":"a","log_date":"YYYY-MM-DD","item_id":"…","wall_ns":N}`
//! - `inflight-<role>.json` (one object, replaced whole through a temporary file and a rename):
//!   `{"role":"a","items":[{"log_date":"YYYY-MM-DD","item_id":"…"}],"wall_ns":N}`

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use aired_render::{Skip, append_skip, read_skips};
use aired_ring::wall_ns;

use crate::MAX_LOOKAHEAD_BLOCKS;
use serde::{Deserialize, Serialize};
use time::Date;
use time::macros::format_description;

/// How far after the decision a skip takes effect: 1 s.
pub const SKIP_DELAY_BLOCKS: u64 = 100;
/// Crash records older than this (10 minutes) no longer count.
pub const CRASH_WINDOW_NS: u64 = 600_000_000_000;
/// The crash log inside a state directory.
pub const CRASHES_FILE: &str = "crashes.jsonl";

// A skip must be read by both engines before either has written a block it changes. When it is
// decided, an engine has written at most the look-ahead past the playhead (`now_block`), and
// each engine re-reads the skip list on its next render call (the loop runs every 5 ms). So
// `from_block` must lie past the furthest block already written, with time to spare for the
// other engine to read the list: at least a whole further look-ahead (here 50 blocks, 500 ms).
const _: () = assert!(SKIP_DELAY_BLOCKS >= 2 * MAX_LOOKAHEAD_BLOCKS);

const DATE_FORMAT: &[time::format_description::BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day]");

/// One engine died while this item was playing.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashRecord {
    /// "a" or "b".
    pub role: String,
    pub log_date: Date,
    pub item_id: String,
    /// When the crash was recorded (at the restart that found the marker).
    pub wall_ns: u64,
}

#[derive(Serialize, Deserialize)]
struct RawCrash {
    role: String,
    log_date: String,
    item_id: String,
    wall_ns: u64,
}

#[derive(Serialize, Deserialize)]
struct RawItem {
    log_date: String,
    item_id: String,
}

#[derive(Serialize, Deserialize)]
struct RawMarker {
    role: String,
    items: Vec<RawItem>,
    wall_ns: u64,
}

pub(crate) fn format_date(d: Date) -> io::Result<String> {
    d.format(DATE_FORMAT).map_err(io::Error::other)
}

fn parse_date(s: &str) -> Option<Date> {
    Date::parse(s, DATE_FORMAT).ok()
}

/// `<state_dir>/inflight-<role>.json`
pub fn inflight_path(state_dir: &Path, role: &str) -> PathBuf {
    state_dir.join(format!("inflight-{role}.json"))
}

/// Replaces this role's in-flight marker with `items` (log date, item id), through a temporary
/// file and a rename, so a reader finds the old marker or the new one, never half of one.
pub fn write_inflight(
    state_dir: &Path,
    role: &str,
    items: &[(Date, String)],
    wall_ns: u64,
) -> io::Result<()> {
    let items = items
        .iter()
        .map(|(d, id)| Ok(RawItem { log_date: format_date(*d)?, item_id: id.clone() }))
        .collect::<io::Result<Vec<_>>>()?;
    let raw = RawMarker { role: role.to_string(), items, wall_ns };
    let json = serde_json::to_vec(&raw).map_err(io::Error::other)?;
    let path = inflight_path(state_dir, role);
    let tmp = state_dir.join(format!("inflight-{role}.json.tmp"));
    fs::write(&tmp, json)?;
    // On Windows, `rename` replaces an existing file too (MoveFileEx with REPLACE_EXISTING).
    fs::rename(&tmp, &path)
}

/// Deletes this role's in-flight marker (a clean stop). A marker that is not there is fine.
pub fn clear_inflight(state_dir: &Path, role: &str) -> io::Result<()> {
    match fs::remove_file(inflight_path(state_dir, role)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The marker's items, None when there is no marker. A marker that cannot be read as one is
/// treated as absent and deleted.
fn take_marker(state_dir: &Path, role: &str) -> io::Result<Option<Vec<(Date, String)>>> {
    let path = inflight_path(state_dir, role);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let items = serde_json::from_slice::<RawMarker>(&bytes).ok().and_then(|m| {
        m.items
            .into_iter()
            .map(|i| Some((parse_date(&i.log_date)?, i.item_id)))
            .collect::<Option<Vec<_>>>()
    });
    if items.is_none() {
        clear_inflight(state_dir, role)?;
    }
    Ok(items)
}

/// Appends one crash record as one line, written with a single `write` call. If the file ends
/// in a line a dead writer left unfinished, a newline goes first in the same call, so that half
/// line stays invalid on its own instead of spoiling this one.
pub fn append_crash(state_dir: &Path, rec: &CrashRecord) -> io::Result<()> {
    let raw = RawCrash {
        role: rec.role.clone(),
        log_date: format_date(rec.log_date)?,
        item_id: rec.item_id.clone(),
        wall_ns: rec.wall_ns,
    };
    let mut line = serde_json::to_vec(&raw).map_err(io::Error::other)?;
    line.push(b'\n');
    let mut file =
        OpenOptions::new().create(true).append(true).read(true).open(state_dir.join(CRASHES_FILE))?;
    if ends_unfinished(&mut file)? {
        line.insert(0, b'\n');
    }
    let written = file.write(&line)?;
    if written != line.len() {
        return Err(io::Error::new(io::ErrorKind::WriteZero, "crash line written only in part"));
    }
    Ok(())
}

/// True when the file is not empty and its last byte is not a newline.
pub(crate) fn ends_unfinished(file: &mut fs::File) -> io::Result<bool> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Every crash record in `<state_dir>/crashes.jsonl`, in file order. A missing file is an empty
/// list; a line that is not a valid record is ignored, and so is a last line without its newline.
pub fn read_crashes(state_dir: &Path) -> Vec<CrashRecord> {
    let Ok(bytes) = fs::read(state_dir.join(CRASHES_FILE)) else {
        return Vec::new();
    };
    let complete = match bytes.iter().rposition(|&b| b == b'\n') {
        Some(end) => &bytes[..end],
        None => return Vec::new(),
    };
    complete
        .split(|&b| b == b'\n')
        .filter_map(|line| {
            let raw: RawCrash = serde_json::from_slice(line).ok()?;
            Some(CrashRecord {
                role: raw.role,
                log_date: parse_date(&raw.log_date)?,
                item_id: raw.item_id,
                wall_ns: raw.wall_ns,
            })
        })
        .collect()
}

/// What one start-up's crash check found and did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CrashCheck {
    /// The records appended for the marker found (none after a clean stop).
    pub recorded: Vec<CrashRecord>,
    /// The skips appended to the skip list.
    pub skips: Vec<Skip>,
}

/// Reads this role's in-flight marker left by a run that did not exit cleanly, appends one
/// CrashRecord per item in it to crashes.jsonl, and returns the skips now due. The due skips are
/// also appended to the shared skip list, and the marker is deleted once its records are written.
pub fn record_crash_and_decide(state_dir: &Path, role: &str, now_block: u64) -> io::Result<Vec<Skip>> {
    check_crashes(state_dir, role, now_block).map(|c| c.skips)
}

/// [`record_crash_and_decide`], also returning the records it appended.
pub fn check_crashes(state_dir: &Path, role: &str, now_block: u64) -> io::Result<CrashCheck> {
    let Some(items) = take_marker(state_dir, role)? else {
        return Ok(CrashCheck::default());
    };
    let now = wall_ns();
    let mut recorded = Vec::new();
    for (i, (log_date, item_id)) in items.iter().cloned().enumerate() {
        if items[..i].iter().any(|(d, id)| *d == log_date && *id == item_id) {
            continue;
        }
        let rec = CrashRecord { role: role.to_string(), log_date, item_id, wall_ns: now };
        append_crash(state_dir, &rec)?;
        recorded.push(rec);
    }
    // Only once its records are safely written: a failure above leaves the marker for a retry.
    clear_inflight(state_dir, role)?;

    // Crashes per item within the window, counted by role.
    let mut by_item: HashMap<(Date, String), HashMap<String, u32>> = HashMap::new();
    for c in read_crashes(state_dir) {
        if now.saturating_sub(c.wall_ns) <= CRASH_WINDOW_NS {
            *by_item.entry((c.log_date, c.item_id)).or_default().entry(c.role).or_default() += 1;
        }
    }
    let existing = read_skips(state_dir);
    let mut skips = Vec::new();
    for rec in &recorded {
        let roles = by_item.get(&(rec.log_date, rec.item_id.clone()));
        let due = roles.is_some_and(|r| r.len() >= 2 || r.values().any(|&n| n >= 2));
        let skipped =
            existing.iter().any(|s| s.log_date == rec.log_date && s.item_id == rec.item_id);
        if due && !skipped {
            let skip = Skip {
                log_date: rec.log_date,
                item_id: rec.item_id.clone(),
                from_block: now_block.saturating_add(SKIP_DELAY_BLOCKS),
            };
            append_skip(state_dir, &skip)?;
            skips.push(skip);
        }
    }
    Ok(CrashCheck { recorded, skips })
}
