//! The shared skip list: `<state-dir>/skips.jsonl`, one JSON object per line,
//! `{"log_date":"YYYY-MM-DD","item_id":"…","from_block":N}`. Both engines read it, so a skip
//! changes both timelines alike.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use time::Date;
use time::macros::format_description;

/// The skip list inside a state directory.
pub const SKIPS_FILE: &str = "skips.jsonl";

const DATE_FORMAT: &[time::format_description::BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day]");

/// "Stop playing this item from this block on." `item_id` is a [`crate::Placed::item_id`]: a
/// log item, a stand-in (the id of the item it replaces) or a fill item (`<id>+fillN`).
#[derive(Debug, Clone, PartialEq)]
pub struct Skip {
    pub log_date: Date,
    pub item_id: String,
    pub from_block: u64,
}

#[derive(Serialize, Deserialize)]
struct RawSkip {
    log_date: String,
    item_id: String,
    from_block: u64,
}

/// Every skip in `<state_dir>/skips.jsonl`, in file order. A missing file is an empty list; a
/// file that cannot be read is an error (the caller keeps the list it had). A line that is not a
/// valid skip is ignored, and so is a last line without its newline (a writer may be in the
/// middle of it).
pub fn read_skips(state_dir: &Path) -> io::Result<Vec<Skip>> {
    let bytes = match fs::read(state_dir.join(SKIPS_FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let Some(complete) = complete_lines(&bytes) else {
        return Ok(Vec::new());
    };
    Ok(complete.split(|&b| b == b'\n').filter_map(parse_line).collect())
}

fn parse_line(line: &[u8]) -> Option<Skip> {
    let raw: RawSkip = serde_json::from_slice(line).ok()?;
    let log_date = Date::parse(&raw.log_date, DATE_FORMAT).ok()?;
    Some(Skip { log_date, item_id: raw.item_id, from_block: raw.from_block })
}

/// Appends one skip as one line ([`append_line`]: one `write` call in append mode).
pub fn append_skip(state_dir: &Path, skip: &Skip) -> io::Result<()> {
    let date = skip.log_date.format(DATE_FORMAT).map_err(io::Error::other)?;
    let raw =
        RawSkip { log_date: date, item_id: skip.item_id.clone(), from_block: skip.from_block };
    let line = serde_json::to_vec(&raw).map_err(io::Error::other)?;
    append_line(&state_dir.join(SKIPS_FILE), line)
}

/// The complete lines of an appended-to list: everything up to the last newline (a last line
/// without one may be a writer in the middle of it). None when there is no complete line.
pub(crate) fn complete_lines(bytes: &[u8]) -> Option<&[u8]> {
    bytes.iter().rposition(|&b| b == b'\n').map(|end| &bytes[..end])
}

/// Appends `line` and a newline to the list at `path` with a single `write` call on a file
/// opened in append mode, so a concurrent reader sees either nothing or the whole line. If the
/// file ends in a line left unfinished by a writer that died, a newline is written first (in
/// the same call) so that half line stays invalid on its own instead of spoiling this one.
pub(crate) fn append_line(path: &Path, mut line: Vec<u8>) -> io::Result<()> {
    line.push(b'\n');
    let mut file = OpenOptions::new().create(true).append(true).read(true).open(path)?;
    if ends_unfinished(&mut file)? {
        line.insert(0, b'\n');
    }
    let written = file.write(&line)?;
    if written != line.len() {
        return Err(io::Error::new(io::ErrorKind::WriteZero, "line written only in part"));
    }
    Ok(())
}

/// True when the file is not empty and its last byte is not a newline.
fn ends_unfinished(file: &mut fs::File) -> io::Result<bool> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}
