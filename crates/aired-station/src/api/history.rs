//! Reading a station's history: the end of a history file (alarms, audit), a day of what
//! aired, and the log as it is planned to play.

use super::http::{Body, Reply};
use super::{AIRED_MAX_BYTES, TAIL_BUDGET};
use crate::commands::date_text;
use crate::settings::StationSettings;
use aired_render::{FRAMES_PER_BLOCK, FRAMES_PER_DAY, Outcome, Planner, Settings as RenderSettings};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime, UtcOffset};

// --- reading history files from their end ---------------------------------------------------------

/// The last `n` complete lines (that are JSON) of the history file at `path`, with
/// `<path>.1` before them when `path` alone has fewer; read backwards in 64 KB chunks, at most
/// 8 MB in all.
pub(super) fn tail_lines(path: &Path, n: usize) -> Vec<Value> {
    let mut budget = TAIL_BUDGET;
    let mut lines = last_lines(path, n, &mut budget);
    if lines.len() < n {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let mut older = last_lines(Path::new(&rotated), n - lines.len(), &mut budget);
        older.append(&mut lines);
        lines = older;
    }
    lines.iter().filter_map(|l| serde_json::from_slice::<Value>(l).ok()).collect()
}

/// The last `n` complete lines of the file at `path` (an unfinished last line left out), in
/// file order, reading at most `budget` bytes (taken from it).
fn last_lines(path: &Path, n: usize, budget: &mut u64) -> Vec<Vec<u8>> {
    const CHUNK: u64 = 64 * 1024;
    let Ok(mut f) = File::open(path) else { return Vec::new() };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return Vec::new() };
    let mut pos = len;
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut newlines = 0usize;
    while pos > 0 && *budget > 0 && newlines <= n {
        let step = CHUNK.min(pos).min(*budget);
        pos -= step;
        *budget -= step;
        let mut chunk = vec![0u8; step as usize];
        if f.seek(SeekFrom::Start(pos)).and_then(|_| f.read_exact(&mut chunk)).is_err() {
            return Vec::new();
        }
        newlines += chunk.iter().filter(|&&b| b == b'\n').count();
        chunks.push(chunk);
    }
    let data: Vec<u8> = chunks.into_iter().rev().flatten().collect();
    let Some(end) = data.iter().rposition(|&b| b == b'\n') else { return Vec::new() };
    let mut pieces: Vec<&[u8]> = data[..end].split(|&b| b == b'\n').collect();
    if pos > 0 && !pieces.is_empty() {
        // Starts part-way through a line.
        pieces.remove(0);
    }
    let skip = pieces.len().saturating_sub(n);
    pieces.into_iter().skip(skip).filter(|l| !l.is_empty()).map(<[u8]>::to_vec).collect()
}

/// A day of what aired, streamed; 413 when over [`AIRED_MAX_BYTES`], 404 when there is none.
pub(super) fn aired_reply(state: &Path, date: Date) -> Reply {
    let path = state.join("aired").join(format!("{}.jsonl", date_text(date)));
    match fs::metadata(&path) {
        Ok(m) if m.len() > AIRED_MAX_BYTES => {
            Reply::error(413, "that day's record of what aired is over 50 MB, too large to send at once")
        }
        Ok(m) => Reply(Body::Aired { date, path, len: m.len() }),
        Err(_) => Reply::error(404, "there is no record of what aired for that date"),
    }
}

// --- the planned log ------------------------------------------------------------------------------

/// The log of `date` in force now, each item with where the timeline places it:
/// `planned_start` and `planned_end` (RFC 3339, the item's own offset) and `outcome`, or
/// `dropped` with why. Planned as the engines plan ([`Planner`]), so a skip or a later version
/// shows here as it will play. The fill the timeline adds is listed under `fill`.
pub fn planned_log(station: &StationSettings, date: Date) -> Result<Value, (u16, String)> {
    let state = station.dir.join("state");
    let list = aired_log::read_published(&state).map_err(|e| (500, format!("the list of published logs cannot be read: {e}")))?;
    let now_block = aired_ring::wall_ns() / 10_000_000;
    // The newest version in force that can be read: the one the engines play (they pass over
    // a version whose file is lost or damaged, and so does this).
    let mut versions: Vec<aired_log::Published> = list.iter().filter(|p| p.date == date && p.from_block <= now_block).cloned().collect();
    if versions.is_empty() {
        return Err((404, format!("no log for {} is in force now", date_text(date))));
    }
    versions.sort_by_key(|p| std::cmp::Reverse(p.version));
    versions.dedup_by_key(|p| p.version);
    let mut unreadable = String::new();
    let loaded = versions.iter().find_map(|p| match aired_log::load_version(&state, p) {
        Ok(log) => Some((p.clone(), log)),
        Err(e) => {
            if unreadable.is_empty() {
                unreadable = e.to_string();
            }
            None
        }
    });
    let Some((version, log)) = loaded else {
        return Err((500, format!("the log cannot be read: {unreadable}")));
    };
    let render = RenderSettings { target_lufs: station.target_lufs, ..RenderSettings::default() };
    let mut planner = Planner::open(&station.dir, render).map_err(|e| (500, format!("the log cannot be planned: {e}")))?;
    let frame_of = |t: OffsetDateTime| u64::try_from(t.unix_timestamp_nanos() * 48 / 1_000_000).unwrap_or(0);
    let first = log.items.iter().map(|i| frame_of(i.time)).min().unwrap_or(0);
    let last = log.items.iter().map(|i| frame_of(i.time)).max().unwrap_or(0);
    // Items run on past their times; a day past the last is more than enough.
    let end = last.saturating_add(FRAMES_PER_DAY);
    let mut placed: HashMap<String, (u64, u64, &'static str)> = HashMap::new();
    let mut fill: Vec<(String, u64, u64)> = Vec::new();
    let mut dropped: HashMap<String, String> = HashMap::new();
    let mut f = first;
    // Bounded: each pass moves at least a block, and a day of stretches is far fewer.
    for _ in 0..20_000 {
        if f > end || log.items.iter().all(|i| placed.contains_key(&i.id) || dropped.contains_key(&i.id)) {
            break;
        }
        match planner.stretch_holding(f) {
            Ok(Some(s)) => {
                // A stretch is asked for piece by piece (a UTC midnight, or a version coming
                // into force, ends a piece, and the next may be planned differently): an item
                // counts where it starts, and what a stretch dropped counts once the stretch
                // has played to its own end.
                let starts_here = |p: &&aired_render::Placed| p.start_frame < s.to_frame && (p.start_frame >= s.from_frame || f == first);
                for p in s.timeline.placed.iter().filter(|p| p.log_date == date).filter(starts_here) {
                    if p.role == Outcome::Fill {
                        if !fill.iter().any(|x| x.0 == p.item_id) {
                            fill.push((p.item_id.clone(), p.start_frame, p.end_frame()));
                        }
                    } else {
                        let outcome = match &p.outcome {
                            Outcome::AsScheduled => "as_scheduled",
                            Outcome::Cut => "cut",
                            Outcome::Fill => "fill",
                            Outcome::StandIn { .. } => "stand_in",
                        };
                        placed.entry(p.item_id.clone()).or_insert((p.start_frame, p.end_frame(), outcome));
                    }
                }
                if s.to_frame >= s.timeline.to_frame {
                    for d in s.timeline.dropped.iter().filter(|d| d.log_date == date && !placed.contains_key(&d.item_id)) {
                        dropped.entry(d.item_id.clone()).or_insert_with(|| drop_reason(&d.reason).to_owned());
                    }
                }
                f = s.to_frame.max(f + FRAMES_PER_BLOCK);
            }
            Ok(None) => {
                let next = planner.no_stretch_until(f).map_err(|e| (500, format!("the library index cannot be read: {e}")))?;
                f = next.unwrap_or(f).max(f + FRAMES_PER_BLOCK);
            }
            Err(e) => return Err((500, format!("the library index cannot be read: {e}"))),
        }
    }
    let at = |frame: u64, offset: UtcOffset| {
        let ns = i128::from(frame) * 1_000_000_000 / 48_000;
        OffsetDateTime::from_unix_timestamp_nanos(ns).ok().and_then(|t| t.to_offset(offset).format(&Rfc3339).ok())
    };
    let items: Vec<Value> = log
        .items
        .iter()
        .map(|i| {
            let p = placed.get(&i.id);
            json!({
                "item_id": i.id,
                "kind": i.kind.name(),
                "title": i.title,
                "artist": i.artist,
                "time": i.time.format(&Rfc3339).unwrap_or_default(),
                "timing": match i.timing {
                    aired_log::Timing::Hard => "hard",
                    aired_log::Timing::Soft => "soft",
                    aired_log::Timing::None => "none",
                },
                "planned_start": p.and_then(|p| at(p.0, i.time.offset())),
                "planned_end": p.and_then(|p| at(p.1, i.time.offset())),
                "outcome": p.map(|p| p.2),
                "dropped": if p.is_none() { dropped.get(&i.id).cloned() } else { None },
            })
        })
        .collect();
    let offset = log.items.first().map_or(UtcOffset::UTC, |i| i.time.offset());
    let fill: Vec<Value> =
        fill.iter().map(|(id, s, e)| json!({"item_id": id, "planned_start": at(*s, offset), "planned_end": at(*e, offset)})).collect();
    Ok(json!({
        "date": date_text(date),
        "version": version.version,
        "from_block": version.from_block,
        "items": items,
        "fill": fill,
    }))
}

fn drop_reason(r: &aired_render::DropReason) -> &'static str {
    use aired_render::DropReason;
    match r {
        DropReason::Droppable => "droppable",
        DropReason::SoftOverrun => "soft_overrun",
        DropReason::HardOverrun => "hard_overrun",
        DropReason::Missing => "missing",
        DropReason::Skipped => "skipped",
    }
}
