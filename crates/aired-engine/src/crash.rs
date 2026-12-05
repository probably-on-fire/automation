//! Crash records and the skips they lead to.
//!
//! **The in-flight record.** Each engine keeps `<state>/inflight-<role>.bin`, a small
//! memory-mapped file naming the item it is *decoding right now*: the renderer's decode
//! observer marks it "decoding" just before every call into the decoder for an item and "idle"
//! just after the call returns. The file is mapped, so an update is a few stores into memory and
//! survives the process being killed or aborting; a call that panics or crashes never gets its
//! "idle", so the record still names the item. A process killed while idle (between decoder
//! calls) leaves nothing to record, which is right: the item did not kill it.
//!
//! Layout, 160 bytes, little-endian:
//!
//! | offset | size | field                                                   |
//! |--------|------|---------------------------------------------------------|
//! | 0      | 4    | magic `b"AIIF"`                                         |
//! | 4      | 4    | version, 1                                              |
//! | 8      | 8    | run id of the process that writes it                    |
//! | 16     | 4    | state: 0 idle, 1 decoding                               |
//! | 20     | 10   | log date, ASCII `YYYY-MM-DD`                            |
//! | 30     | 1    | item id length                                          |
//! | 31     | 128  | item id, UTF-8                                          |
//!
//! The item fields are written first and `state = 1` last; "idle" writes `state = 0` only.
//! A file of another size or with another magic or version is ignored and recreated.
//!
//! **At start-up**, [`check_crashes`] reads the record. If it says "decoding", the last run of
//! this role died inside a decoder call for that item: one [`CrashRecord`] goes into
//! `crashes.jsonl`, unless the same (role, run id, item) is already there, so a check that is
//! retried after a failure never counts one crash twice. Then the skip rule is applied and the
//! record is set idle under the new run's id.
//!
//! **An item is skipped only after two crashes while it was being decoded** within
//! [`CRASH_WINDOW_NS`]: one from each role, or two from one role (two different runs). With one,
//! killing a single healthy engine would make the engines disagree and put a jump on air. The
//! skip goes into the shared skip list (`skips.jsonl`) with `from_block = now_block +`
//! [`SKIP_DELAY_BLOCKS`], far enough ahead that both engines read it before any block it changes
//! is written. Records dated in the future (the clock was stepped back) are ignored.
//!
//! Both engines may die together and start together, so two deciders can run at the same
//! moment. Each appends its own record before reading them all back; of two such processes, the
//! later reader always sees both appends, so a due skip is never missed. If both see them, both
//! may append the same skip; a skip already visible is never appended again, and duplicate
//! skips for one item act as one (the earliest `from_block` wins).
//!
//! `crashes.jsonl`: one JSON object per line,
//! `{"role":"a","log_date":"YYYY-MM-DD","item_id":"…","run_id":N,"wall_ns":N}`, each line written
//! by a single `write` call on a file opened for appending; a last line without its newline is a
//! writer that died mid-line and is ignored.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{Ordering, fence};

use aired_render::{Skip, append_skip, read_skips};
use aired_ring::wall_ns;
use memmap2::{MmapMut, MmapOptions};
use serde::{Deserialize, Serialize};
use time::Date;
use time::macros::format_description;

use crate::MAX_LOOKAHEAD_BLOCKS;

/// How far after the decision a skip takes effect: 1 s.
pub const SKIP_DELAY_BLOCKS: u64 = 100;
/// Crash records older than this (10 minutes) no longer count.
pub const CRASH_WINDOW_NS: u64 = 600_000_000_000;
/// The crash log inside a state directory.
pub const CRASHES_FILE: &str = "crashes.jsonl";
/// The size of an in-flight record file.
pub const INFLIGHT_SIZE: usize = 160;
/// The longest item id an in-flight record holds, in bytes.
pub const INFLIGHT_MAX_ID: usize = 128;

// A skip must be read by both engines before either has written a block it changes. When it is
// decided, an engine has written at most the look-ahead past the playhead (`now_block`), and
// each engine re-reads the skip list on its next render call (the loop runs every 5 ms). So
// `from_block` must lie past the furthest block already written, with time to spare for the
// other engine to read the list: at least a whole further look-ahead (here 50 blocks, 500 ms).
const _: () = assert!(SKIP_DELAY_BLOCKS >= 2 * MAX_LOOKAHEAD_BLOCKS);

const MAGIC: [u8; 4] = *b"AIIF";
const VERSION: u32 = 1;
const OFF_VERSION: usize = 4;
const OFF_RUN_ID: usize = 8;
const OFF_STATE: usize = 16;
const OFF_DATE: usize = 20;
const OFF_ID_LEN: usize = 30;
const OFF_ID: usize = 31;
const STATE_IDLE: u32 = 0;
const STATE_DECODING: u32 = 1;
const _: () = assert!(OFF_ID + INFLIGHT_MAX_ID <= INFLIGHT_SIZE);

const DATE_FORMAT: &[time::format_description::BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day]");

pub(crate) fn format_date(d: Date) -> io::Result<String> {
    d.format(DATE_FORMAT).map_err(io::Error::other)
}

fn parse_date(s: &str) -> Option<Date> {
    Date::parse(s, DATE_FORMAT).ok()
}

/// A run id for this process: the wall clock mixed with the process id.
pub fn new_run_id() -> u64 {
    wall_ns() ^ (u64::from(std::process::id()) << 40)
}

// --- the in-flight record -----------------------------------------------------------------

/// `<state_dir>/inflight-<role>.bin`
pub fn inflight_path(state_dir: &Path, role: &str) -> PathBuf {
    state_dir.join(format!("inflight-{role}.bin"))
}

/// One role's in-flight record, mapped. One process writes it at a time (the engine of that
/// role); the next one reads it at start-up.
pub struct InflightRecord {
    map: MmapMut,
}

impl InflightRecord {
    /// Opens the record, creating it (idle, run id 0) when it is missing; a file of the wrong
    /// size, magic or version is ignored and recreated idle.
    pub fn open(state_dir: &Path, role: &str) -> io::Result<InflightRecord> {
        let path = inflight_path(state_dir, role);
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
        let mut fresh = file.metadata()?.len() != INFLIGHT_SIZE as u64;
        if fresh {
            file.set_len(0)?;
            file.set_len(INFLIGHT_SIZE as u64)?;
        }
        // SAFETY: the file is exactly INFLIGHT_SIZE bytes and is only ever resized by `open`
        // (above, before mapping). Another process mapping it at the same time (two engines
        // started with the same role, a misconfiguration) can only garble the record, which
        // costs a missed or extra crash record, never memory safety: the mapping is plain bytes.
        let map = unsafe { MmapOptions::new().len(INFLIGHT_SIZE).map_mut(&file)? };
        let mut rec = InflightRecord { map };
        fresh |= rec.map[..4] != MAGIC || rec.u32_at(OFF_VERSION) != VERSION;
        if fresh {
            rec.map.fill(0);
            rec.map[OFF_VERSION..OFF_VERSION + 4].copy_from_slice(&VERSION.to_le_bytes());
            fence(Ordering::SeqCst);
            rec.map[..4].copy_from_slice(&MAGIC);
        }
        Ok(rec)
    }

    fn u32_at(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.map[off..off + 4].try_into().expect("4 bytes"))
    }

    /// The run id of the process that wrote the record last.
    pub fn run_id(&self) -> u64 {
        u64::from_le_bytes(self.map[OFF_RUN_ID..OFF_RUN_ID + 8].try_into().expect("8 bytes"))
    }

    /// The item being decoded, if the record says "decoding" and names one readably.
    pub fn decoding(&self) -> Option<(Date, String)> {
        if self.u32_at(OFF_STATE) != STATE_DECODING {
            return None;
        }
        let date = std::str::from_utf8(&self.map[OFF_DATE..OFF_DATE + 10]).ok().and_then(parse_date)?;
        let len = usize::from(self.map[OFF_ID_LEN]);
        if len == 0 || len > INFLIGHT_MAX_ID {
            return None;
        }
        let id = std::str::from_utf8(&self.map[OFF_ID..OFF_ID + len]).ok()?;
        Some((date, id.to_string()))
    }

    /// "About to decode this item": the item fields first, then the state.
    pub fn begin(&mut self, log_date: Date, item_id: &str) {
        let date = format_date(log_date).unwrap_or_default();
        let mut date_bytes = [b'0'; 10];
        let n = date.len().min(10);
        date_bytes[..n].copy_from_slice(&date.as_bytes()[..n]);
        // Cut a too-long id at a character boundary (never expected: log ids are at most 64
        // bytes and fill ids add `+fillN`).
        let mut len = item_id.len().min(INFLIGHT_MAX_ID);
        while !item_id.is_char_boundary(len) {
            len -= 1;
        }
        self.map[OFF_DATE..OFF_DATE + 10].copy_from_slice(&date_bytes);
        self.map[OFF_ID_LEN] = len as u8;
        self.map[OFF_ID..OFF_ID + len].copy_from_slice(&item_id.as_bytes()[..len]);
        // The state must not become 1 before the fields are in place (a kill can come between
        // any two stores).
        fence(Ordering::SeqCst);
        self.set_state(STATE_DECODING);
    }

    /// "The decoder call returned."
    pub fn end(&mut self) {
        self.set_state(STATE_IDLE);
    }

    /// Takes the record over for a new run: idle, under `run_id`.
    pub fn start_run(&mut self, run_id: u64) {
        self.set_state(STATE_IDLE);
        fence(Ordering::SeqCst);
        self.map[OFF_RUN_ID..OFF_RUN_ID + 8].copy_from_slice(&run_id.to_le_bytes());
    }

    fn set_state(&mut self, state: u32) {
        self.map[OFF_STATE..OFF_STATE + 4].copy_from_slice(&state.to_le_bytes());
    }
}

// --- crash records ------------------------------------------------------------------------

/// One engine died while decoding this item.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashRecord {
    /// "a" or "b".
    pub role: String,
    pub log_date: Date,
    pub item_id: String,
    /// The run that died.
    pub run_id: u64,
    /// When the crash was recorded (at the restart that found it).
    pub wall_ns: u64,
}

impl CrashRecord {
    fn same_crash(&self, other: &CrashRecord) -> bool {
        self.role == other.role
            && self.run_id == other.run_id
            && self.log_date == other.log_date
            && self.item_id == other.item_id
    }
}

#[derive(Serialize, Deserialize)]
struct RawCrash {
    role: String,
    log_date: String,
    item_id: String,
    run_id: u64,
    wall_ns: u64,
}

/// Appends one crash record as one line, written with a single `write` call. If the file ends
/// in a line a dead writer left unfinished, a newline goes first in the same call, so that half
/// line stays invalid on its own instead of spoiling this one.
pub fn append_crash(state_dir: &Path, rec: &CrashRecord) -> io::Result<()> {
    let raw = RawCrash {
        role: rec.role.clone(),
        log_date: format_date(rec.log_date)?,
        item_id: rec.item_id.clone(),
        run_id: rec.run_id,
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
                run_id: raw.run_id,
                wall_ns: raw.wall_ns,
            })
        })
        .collect()
}

// --- deciding -----------------------------------------------------------------------------

/// What one start-up's crash check found and did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CrashCheck {
    /// The crash found in the record (None when the last run stopped cleanly or died idle).
    pub recorded: Option<CrashRecord>,
    /// The skips appended to the skip list.
    pub skips: Vec<Skip>,
}

/// Reads this role's in-flight record left by a run that died while decoding, appends one
/// CrashRecord for it to crashes.jsonl, and returns the skips now due (also appended to the
/// shared skip list). The record is then left idle under a new run id; an engine uses
/// [`check_crashes`] instead, to keep the record and its own run id.
pub fn record_crash_and_decide(state_dir: &Path, role: &str, now_block: u64) -> io::Result<Vec<Skip>> {
    let mut rec = InflightRecord::open(state_dir, role)?;
    check_crashes(state_dir, role, &mut rec, new_run_id(), now_block).map(|c| c.skips)
}

/// The start-up crash check on an open record: records what it names (once only, however often
/// the check is retried), applies the skip rule, then hands the record to `run_id`, idle. On an
/// error the record is left as it was, so a retry does the same work again.
pub fn check_crashes(
    state_dir: &Path,
    role: &str,
    rec: &mut InflightRecord,
    run_id: u64,
    now_block: u64,
) -> io::Result<CrashCheck> {
    let mut check = CrashCheck::default();
    if let Some((log_date, item_id)) = rec.decoding() {
        let now = wall_ns();
        let crash =
            CrashRecord { role: role.to_string(), log_date, item_id, run_id: rec.run_id(), wall_ns: now };
        if !read_crashes(state_dir).iter().any(|c| c.same_crash(&crash)) {
            append_crash(state_dir, &crash)?;
        }
        if let Some(skip) = due_skip(state_dir, &crash, now_block) {
            append_skip(state_dir, &skip)?;
            check.skips.push(skip);
        }
        check.recorded = Some(crash);
    }
    rec.start_run(run_id);
    Ok(check)
}

/// The skip for `crash`'s item, if the crashes within the window call for one and none exists.
fn due_skip(state_dir: &Path, crash: &CrashRecord, now_block: u64) -> Option<Skip> {
    let mut runs: HashMap<&str, HashSet<u64>> = HashMap::new();
    let crashes = read_crashes(state_dir);
    // Read after the file: a record another engine appended before this read is never "in the
    // future" of this instant.
    let now = wall_ns();
    for c in &crashes {
        let counts = c.log_date == crash.log_date && c.item_id == crash.item_id;
        if counts && c.wall_ns <= now && now - c.wall_ns <= CRASH_WINDOW_NS {
            runs.entry(c.role.as_str()).or_default().insert(c.run_id);
        }
    }
    let due = runs.len() >= 2 || runs.values().any(|r| r.len() >= 2);
    let exists = read_skips(state_dir)
        .iter()
        .any(|s| s.log_date == crash.log_date && s.item_id == crash.item_id);
    (due && !exists).then(|| Skip {
        log_date: crash.log_date,
        item_id: crash.item_id.clone(),
        from_block: now_block.saturating_add(SKIP_DELAY_BLOCKS),
    })
}
