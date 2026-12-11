//! The shared stop / resume list: `<state-dir>/commands.jsonl`, one JSON object per line,
//! `{"kind":"stop"|"resume","from_block":N}`, appended only. Both engines read it, so a stop
//! silences both alike from the same block.
//!
//! **The rule.** Block `b` is stopped when, of the records with `from_block <= b`, the one with
//! the highest `from_block` is a stop (of several with that `from_block`, the last in the file).
//! So each record sets the state from its block on, whatever order the lines were written in.
//! A stop does not stop the log: the timeline moves on underneath it, and a resume is heard at
//! full level wherever the timeline is by then. How a stop sounds (the fade before it) is the
//! renderer's business ([`crate::Renderer`]).
//!
//! **What a writer must respect.** A stop (and a resume) changes blocks from `from_block -
//! ceil(hard fade frames / 480)` on, not from `from_block`: the fade before it is rendered in
//! the blocks just ahead. An engine renders up to playhead + look-ahead, so a writer that sets
//! `from_block >= playhead + look-ahead + 10 blocks` avoids `late_state` only while the hard
//! fade is 100 ms (10 blocks) or less; it is 50 ms by default (`hard_fade_ms`). A longer fade
//! needs a correspondingly larger margin.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::skips::{append_line, complete_lines};

/// The stop / resume list inside a state directory.
pub const COMMANDS_FILE: &str = "commands.jsonl";

/// What a record does from its block on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hold {
    /// Silence (written), from `from_block` on.
    Stop,
    /// The programme again, at full level, from `from_block` on.
    Resume,
}

/// "From this block on, stop (or play again)."
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HoldRecord {
    pub kind: Hold,
    pub from_block: u64,
}

#[derive(Serialize, Deserialize)]
struct RawHold {
    kind: String,
    from_block: u64,
}

impl Hold {
    /// "stop" or "resume", as the file spells it.
    pub fn name(self) -> &'static str {
        match self {
            Hold::Stop => "stop",
            Hold::Resume => "resume",
        }
    }
}

/// Appends one record as one line, written with a single `write` call on a file opened in
/// append mode (a concurrent reader sees nothing or the whole line; a half line a dead writer
/// left is ended first).
pub fn append_hold(state_dir: &Path, rec: &HoldRecord) -> io::Result<()> {
    let raw = RawHold { kind: rec.kind.name().to_string(), from_block: rec.from_block };
    let line = serde_json::to_vec(&raw).map_err(io::Error::other)?;
    append_line(&state_dir.join(COMMANDS_FILE), line)
}

/// Every record in `<state_dir>/commands.jsonl`, in file order. A missing file is an empty
/// list; a file that cannot be read is an error (the caller keeps the list it had). A line that
/// is not a valid record is ignored, and so is a last line without its newline.
pub fn read_holds(state_dir: &Path) -> io::Result<Vec<HoldRecord>> {
    let bytes = match fs::read(state_dir.join(COMMANDS_FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let Some(complete) = complete_lines(&bytes) else {
        return Ok(Vec::new());
    };
    Ok(complete.split(|&b| b == b'\n').filter_map(parse_line).collect())
}

fn parse_line(line: &[u8]) -> Option<HoldRecord> {
    let raw: RawHold = serde_json::from_slice(line).ok()?;
    let kind = match raw.kind.as_str() {
        "stop" => Hold::Stop,
        "resume" => Hold::Resume,
        _ => return None,
    };
    Some(HoldRecord { kind, from_block: raw.from_block })
}

/// Whether block `block` is stopped: of the records with `from_block <= block`, the one with
/// the highest `from_block` (the last in `holds` among equals) is a stop. No such record: not
/// stopped.
pub fn stopped_at(holds: &[HoldRecord], block: u64) -> bool {
    let mut best: Option<&HoldRecord> = None;
    for h in holds.iter().filter(|h| h.from_block <= block) {
        if best.is_none_or(|b| h.from_block >= b.from_block) {
            best = Some(h);
        }
    }
    best.is_some_and(|h| h.kind == Hold::Stop)
}

/// The first block after `block` that is stopped, if one is no later than `block + within`.
/// The state can change only at a record's `from_block`, so only those are looked at.
pub(crate) fn next_stop_after(holds: &[HoldRecord], block: u64, within: u64) -> Option<u64> {
    let limit = block.saturating_add(within);
    let mut points: Vec<u64> =
        holds.iter().map(|h| h.from_block).filter(|&f| f > block && f <= limit).collect();
    points.sort_unstable();
    points.dedup();
    points.into_iter().find(|&f| stopped_at(holds, f))
}
