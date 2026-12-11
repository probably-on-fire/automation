//! What aired: the station's own account of every item that went to air, kept in
//! `<station dir>/state/aired/<YYYY-MM-DD>.jsonl` (one file per log date, one JSON object per
//! line) with `state/aired/cursor.json` saying how far it is complete.
//!
//! A row is never a claim the record cannot back. What was scheduled comes from the one rule
//! the engines play by ([`aired_render::Planner`]); what played comes from the main output's
//! `source` events ([`aired_ring::source_runs`]). An item's *range* is the blocks of the part
//! scheduled to sound (`[start_block, end_block)`, partial blocks included); a block counts as
//! on air when the main output took it from an engine while the station was not stopped.
//! Fallback, silence, blocks played while stopped and blocks with no record (the output not
//! running, a lost hand-over) do not count. A block played twice (a backward clock jump) counts
//! once; the replay is noted.
//!
//! When rows are written: an item's row is worked out once, from the planner as it is then,
//! when its range ended at least 2 s ago and either the output's record has reached it or it
//! ended more than 30 s ago (the output is not recording). Dropped and skipped items of a
//! stretch are written when the stretch ends (until then a skip can bring a dropped item
//! back). The cursor (`{"block": N}`: everything ending before block N is written) is saved,
//! temp file then rename, only after the rows it covers are appended and synced. A crash in
//! between is undone on the next start: rows already in the files are not written again.
//!
//! Time the supervisor was down is filled in afterwards from the output's events (its events
//! file and the rotated `.1` before it). The first run starts from now; a cursor more than 48 h
//! old restarts 48 h back and writes a `gap` line (`{"gap": true, "from_block", "to_block",
//! "reason": "no record kept"}`) in the day file of the date the record resumes.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aired_log::{Item, Kind, Log};
use aired_render::{
    DropReason, FRAMES_PER_BLOCK, HoldRecord, Outcome, Placed, Planner, Settings as RenderSettings, Stretch,
    read_holds, stopped_at,
};
use aired_ring::{Source, SourceRun, events_path, source_runs};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};

use crate::StationSettings;

/// An item still counts as aired with this much of it missing.
pub const COVERED_GRACE_MS: u64 = 500;
/// A row is written at the earliest this long after its range ends (2 s).
pub const WRITE_DELAY_BLOCKS: u64 = 200;
/// ... and without waiting for the output's record once it ended this long ago (30 s).
pub const RECORD_WAIT_BLOCKS: u64 = 3_000;
/// At most this much is worked out per [`Recorder::catch_up`] call (one hour).
pub const MAX_WINDOW_BLOCKS: u64 = 360_000;
/// A cursor older than this (48 h) restarts here, with a gap line.
pub const MAX_BACKFILL_BLOCKS: u64 = 48 * 3_600 * 100;
/// The folder under `state/`.
pub const AIRED_DIR: &str = "aired";
pub const CURSOR_FILE: &str = "cursor.json";

const MS_PER_BLOCK: u64 = 10;
/// The output's source record is kept back to this far before the cursor (12 h): runs an
/// item still to be written can start in.
const KEEP_RUNS_BLOCKS: u64 = 12 * 3_600 * 100;
/// How much of the end of a day file is read back on start to find rows already written.
const TAIL_BYTES: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Played to its planned end as scheduled.
    Complete,
    /// Ended early by a hard item or by a skip after it started.
    Cut,
    /// Skipped before it started.
    Skipped,
    /// Dropped for timing, or missing with no stand-in (the reason is in `faults`).
    Dropped,
    /// Placed, but not on air for long enough (`aired` is false).
    NotAired,
}

impl Ended {
    pub fn name(self) -> &'static str {
        match self {
            Ended::Complete => "complete",
            Ended::Cut => "cut",
            Ended::Skipped => "skipped",
            Ended::Dropped => "dropped",
            Ended::NotAired => "not_aired",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayedAs {
    Scheduled,
    Fill,
    StandIn { for_item: String },
}

/// One item: what was scheduled to sound and how much of it went to air.
#[derive(Debug, Clone, PartialEq)]
pub struct AiredRow {
    pub item_id: String,
    pub log_date: Date,
    /// From the log; None for fill and stand-ins (the log item describes a file that did not
    /// play) and for items not found in the log versions.
    pub kind: Option<Kind>,
    pub title: Option<String>,
    pub artist: Option<String>,
    /// The file played (for a dropped item: the file the log names).
    pub path: Option<String>,
    /// Of the part scheduled to sound (a dropped item: its scheduled time, twice).
    pub start: OffsetDateTime,
    pub end: OffsetDateTime,
    pub start_block: u64,
    pub end_block: u64,
    pub played_as: PlayedAs,
    pub ended: Ended,
    /// Blocks of its range the main output took from an engine while not stopped, × 10.
    pub on_air_ms: u64,
    /// `on_air_ms >= scheduled length - COVERED_GRACE_MS`.
    pub aired: bool,
    /// `fallback 1200 ms`, `silence 300 ms`, `stopped`, `output down 300 ms`,
    /// `replayed 400 ms`, `dropped: droppable`.
    pub faults: Vec<String>,
}

fn date_text(d: Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day())
}

fn time_text(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

impl AiredRow {
    /// The row as one JSON object (no newline).
    pub fn to_json(&self) -> String {
        let mut v = json!({
            "item_id": self.item_id,
            "log_date": date_text(self.log_date),
            "kind": self.kind.map(Kind::name),
            "title": self.title,
            "artist": self.artist,
            "path": self.path,
            "start": time_text(self.start),
            "end": time_text(self.end),
            "start_block": self.start_block,
            "end_block": self.end_block,
            "played_as": match self.played_as {
                PlayedAs::Scheduled => "scheduled",
                PlayedAs::Fill => "fill",
                PlayedAs::StandIn { .. } => "stand_in",
            },
            "ended": self.ended.name(),
            "on_air_ms": self.on_air_ms,
            "aired": self.aired,
            "faults": self.faults,
        });
        if let PlayedAs::StandIn { for_item } = &self.played_as {
            v["for_item"] = json!(for_item);
        }
        v.to_string()
    }
}

fn frame_time(frame: u64) -> OffsetDateTime {
    let ns = i128::from(frame) * 1_000_000_000 / 48_000;
    OffsetDateTime::from_unix_timestamp_nanos(ns).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// The program frame of an item's scheduled time (as the timeline places it).
fn item_frame(item: &Item) -> u64 {
    let ns = u128::try_from(item.time.unix_timestamp_nanos()).unwrap_or(0);
    u64::try_from(ns * 48_000 / 1_000_000_000).unwrap_or(u64::MAX)
}

fn find_item<'a>(logs: &'a [Arc<Log>], date: Date, id: &str) -> Option<&'a Item> {
    logs.iter().filter(|l| l.date == date).find_map(|l| l.items.iter().find(|i| i.id == id))
}

/// Pure: the rows of the items of `stretches` whose range ends in `[from_block, to_block)`,
/// and of the dropped items of the stretches that end there, given what the main output
/// played (`runs`, in play order) and the stop / resume list. Each stretch holds frames from
/// its `from_frame`: an item of a stretch joined part-way counts only from there.
pub fn rows(stretches: &[Stretch], runs: &[SourceRun], holds: &[HoldRecord], from_block: u64, to_block: u64) -> Vec<AiredRow> {
    let window = from_block..to_block;
    let mut out = Vec::new();
    for st in stretches {
        let tl = &st.timeline;
        for p in &tl.placed {
            let (s, e) = (p.start_frame.max(st.from_frame), p.end_frame());
            if e <= s {
                continue;
            }
            let (sb, eb) = (s / FRAMES_PER_BLOCK, e.div_ceil(FRAMES_PER_BLOCK));
            if window.contains(&eb) {
                out.push(placed_row(st, p, (s, e), (sb, eb), runs, holds));
            }
        }
        if !window.contains(&tl.to_frame.div_ceil(FRAMES_PER_BLOCK)) {
            continue;
        }
        for d in &tl.dropped {
            let item = find_item(&st.logs, d.log_date, &d.item_id);
            let frame = item.map_or(tl.to_frame, item_frame);
            if frame < st.from_frame {
                // Scheduled before this stretch went on air: not its to report.
                continue;
            }
            let block = frame / FRAMES_PER_BLOCK;
            let (ended, faults) = match d.reason {
                DropReason::Skipped => (Ended::Skipped, Vec::new()),
                DropReason::Droppable => (Ended::Dropped, vec!["dropped: droppable".to_owned()]),
                DropReason::SoftOverrun => (Ended::Dropped, vec!["dropped: soft_overrun".to_owned()]),
                DropReason::HardOverrun => (Ended::Dropped, vec!["dropped: hard_overrun".to_owned()]),
                DropReason::Missing => (Ended::Dropped, vec!["dropped: missing".to_owned()]),
            };
            out.push(AiredRow {
                item_id: d.item_id.clone(),
                log_date: d.log_date,
                kind: item.map(|i| i.kind),
                title: item.and_then(|i| i.title.clone()),
                artist: item.and_then(|i| i.artist.clone()),
                path: item.and_then(|i| i.audio.clone()),
                start: frame_time(frame),
                end: frame_time(frame),
                start_block: block,
                end_block: block,
                played_as: PlayedAs::Scheduled,
                ended,
                on_air_ms: 0,
                aired: false,
                faults,
            });
        }
    }
    out.sort_by_key(|r| (r.end_block, r.start_block));
    out
}

/// What the output did with each block of `[sb, eb)`.
struct Coverage {
    on_air: u64,
    fallback: u64,
    silence: u64,
    stopped: u64,
    down: u64,
    replayed: u64,
}

const ON_AIR: u8 = 1;
const STOPPED: u8 = 2;
const FALLBACK: u8 = 4;
const SILENCE: u8 = 8;

fn coverage(sb: u64, eb: u64, runs: &[SourceRun], holds: &[HoldRecord]) -> Coverage {
    let n = (eb - sb) as usize;
    // Whether each block is stopped: stopped_at at the range start and at each hold inside it.
    let mut stopped = vec![false; n];
    let mut points: Vec<u64> = holds.iter().map(|h| h.from_block).filter(|&b| b > sb && b < eb).collect();
    points.sort_unstable();
    points.dedup();
    let mut at = sb;
    let mut now = stopped_at(holds, sb);
    for p in points.into_iter().chain([eb]) {
        stopped[(at - sb) as usize..(p - sb) as usize].fill(now);
        at = p;
        if p < eb {
            now = stopped_at(holds, p);
        }
    }
    let mut flags = vec![0u8; n];
    let mut plays = 0u64;
    for r in runs {
        let (a, b) = (r.from_block.max(sb), r.to_block.min(eb));
        if a >= b {
            continue;
        }
        plays += b - a;
        for k in (a - sb) as usize..(b - sb) as usize {
            flags[k] |= match r.source {
                Source::EngineA | Source::EngineB if stopped[k] => STOPPED,
                Source::EngineA | Source::EngineB => ON_AIR,
                Source::Fallback => FALLBACK,
                Source::Silence => SILENCE,
            };
        }
    }
    let mut c = Coverage { on_air: 0, fallback: 0, silence: 0, stopped: 0, down: 0, replayed: 0 };
    let mut covered = 0u64;
    for f in flags {
        if f != 0 {
            covered += 1;
        }
        if f & ON_AIR != 0 {
            c.on_air += 1;
        } else if f & STOPPED != 0 {
            c.stopped += 1;
        } else if f & FALLBACK != 0 {
            c.fallback += 1;
        } else if f & SILENCE != 0 {
            c.silence += 1;
        } else {
            c.down += 1;
        }
    }
    c.replayed = plays - covered;
    c
}

fn placed_row(
    st: &Stretch,
    p: &Placed,
    (s, e): (u64, u64),
    (sb, eb): (u64, u64),
    runs: &[SourceRun],
    holds: &[HoldRecord],
) -> AiredRow {
    let played_as = match &p.role {
        Outcome::Fill => PlayedAs::Fill,
        Outcome::StandIn { for_item } => PlayedAs::StandIn { for_item: for_item.clone() },
        Outcome::AsScheduled | Outcome::Cut => PlayedAs::Scheduled,
    };
    let item = match played_as {
        PlayedAs::Scheduled => find_item(&st.logs, p.log_date, &p.item_id),
        _ => None,
    };
    let c = coverage(sb, eb, runs, holds);
    let on_air_ms = c.on_air * MS_PER_BLOCK;
    let length_ms = (eb - sb) * MS_PER_BLOCK;
    let aired = on_air_ms + COVERED_GRACE_MS >= length_ms;
    let mut faults = Vec::new();
    let mut note = |what: &str, blocks: u64| {
        if blocks > 0 {
            faults.push(format!("{what} {} ms", blocks * MS_PER_BLOCK));
        }
    };
    note("fallback", c.fallback);
    note("silence", c.silence);
    note("output down", c.down);
    note("replayed", c.replayed);
    if c.stopped > 0 {
        faults.insert(0, "stopped".to_owned());
    }
    let ended = if !aired {
        Ended::NotAired
    } else if p.outcome == Outcome::Cut {
        Ended::Cut
    } else {
        Ended::Complete
    };
    AiredRow {
        item_id: p.item_id.clone(),
        log_date: p.log_date,
        kind: item.map(|i| i.kind),
        title: item.and_then(|i| i.title.clone()),
        artist: item.and_then(|i| i.artist.clone()),
        path: Some(p.path.clone()),
        start: frame_time(s),
        end: frame_time(e),
        start_block: sb,
        end_block: eb,
        played_as,
        ended,
        on_air_ms,
        aired,
        faults,
    }
}

// --- the output's source record, read as it grows ------------------------------------------

/// One `source`, `source_at` or `source_unknown` line of the events file.
struct SourceLine {
    text: String,
    kind: LineKind,
    /// The source a `source` or `source_at` line names.
    source: Option<String>,
    /// The highest block the line names (`block`, `after`, `last_block`).
    block: u64,
    /// Where it ends the run before it (exclusive), when that is not the run's own last
    /// named block: `after + 1` for a jump, `block` for a plain change, else 0.
    ends_prev: u64,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum LineKind {
    Source,
    At,
    Unknown,
}

/// The main output's source lines, read incrementally from its events file (and the rotated
/// `.1`, at the start and when a rotation is seen). Consecutive checkpoints of one source are
/// kept as the highest one, and lines whose runs end long before the cursor are let go, so
/// what is kept grows with the number of source changes, not with time.
struct EventTail {
    path: PathBuf,
    /// Bytes of the current file read so far, and the start of a line not yet complete.
    offset: u64,
    partial: Vec<u8>,
    lines: Vec<SourceLine>,
}

impl EventTail {
    fn open(path: PathBuf) -> io::Result<EventTail> {
        let mut t = EventTail { path, offset: 0, partial: Vec::new(), lines: Vec::new() };
        t.read_file(&t.rotated(), 0)?;
        t.partial.clear();
        t.offset = t.read_file(&t.path.clone(), 0)?;
        Ok(t)
    }

    fn rotated(&self) -> PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".1");
        PathBuf::from(p)
    }

    /// Reads `path` from `from` to its end; returns where it stopped (`from` if missing).
    fn read_file(&mut self, path: &Path, from: u64) -> io::Result<u64> {
        let mut f = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(from),
            Err(e) => return Err(e),
        };
        f.seek(SeekFrom::Start(from))?;
        let mut bytes = std::mem::take(&mut self.partial);
        let read = f.read_to_end(&mut bytes)? as u64;
        let complete = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        self.partial = bytes.split_off(complete);
        for line in bytes.split(|&b| b == b'\n') {
            self.take(line);
        }
        Ok(from + read)
    }

    /// Reads what was appended since the last look.
    fn read_new(&mut self) -> io::Result<()> {
        let len = match fs::metadata(&self.path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        if len < self.offset {
            // Rotated: the file we were reading is now `.1`; finish it, then start the new one.
            let rotated = self.rotated();
            self.read_file(&rotated, self.offset)?;
            self.partial.clear();
            self.offset = 0;
        }
        self.offset = self.read_file(&self.path.clone(), self.offset)?;
        Ok(())
    }

    fn take(&mut self, line: &[u8]) {
        const MARK: &[u8] = b"\"kind\":\"source";
        if !line.windows(MARK.len()).any(|w| w == MARK) {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
        let kind = match v["kind"].as_str() {
            Some("source") => LineKind::Source,
            Some("source_at") => LineKind::At,
            Some("source_unknown") => LineKind::Unknown,
            _ => return,
        };
        let block = ["block", "after", "last_block"].iter().filter_map(|k| v[*k].as_u64()).max().unwrap_or(0);
        let source = v["source"].as_str().map(str::to_owned);
        let ends_prev = match (kind, v["after"].as_u64(), v["start"].as_bool() == Some(true)) {
            (LineKind::Source, Some(k), _) => k.saturating_add(1),
            (LineKind::Source, None, false) => v["block"].as_u64().unwrap_or(0),
            _ => 0,
        };
        let text = String::from_utf8_lossy(line).into_owned();
        let line = SourceLine { text, kind, source, block, ends_prev };
        if let Some(prev) = self.lines.last_mut() {
            if kind == LineKind::At && prev.kind == LineKind::At && prev.source == line.source {
                // Two checkpoints in a row for one source say what the higher one says.
                if line.block >= prev.block {
                    *prev = line;
                }
                return;
            }
        }
        self.lines.push(line);
    }

    /// Lets go of the lines of runs that end before `keep_from`: a prefix ending just before
    /// a `source` line, when every block named before it is earlier than `keep_from` and that
    /// line ends the run before it no later than `keep_from`.
    fn forget_before(&mut self, keep_from: u64) {
        let mut cut = 0;
        let mut max = 0u64;
        for (i, l) in self.lines.iter().enumerate() {
            if l.kind == LineKind::Source && i > 0 {
                if max < keep_from && l.ends_prev <= keep_from {
                    cut = i;
                } else {
                    break;
                }
            }
            max = max.max(l.block);
            if max >= keep_from {
                break;
            }
        }
        self.lines.drain(..cut);
    }

    fn runs(&self) -> Vec<SourceRun> {
        source_runs(self.lines.iter().map(|l| l.text.clone()))
    }
}

// --- the recorder ----------------------------------------------------------------------------

/// Blocks since the Unix epoch, now.
pub fn now_block() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 10_000_000) as u64)
}

fn block_date(block: u64) -> Date {
    let seconds = i64::try_from(block / 100).unwrap_or(i64::MAX);
    OffsetDateTime::from_unix_timestamp(seconds).map_or(Date::MAX, OffsetDateTime::date)
}

/// A row's identity: written once per (log date, item id, start block).
type RowKey = (String, String, u64);

/// Keeps one station's record of what aired.
pub struct Recorder {
    state_dir: PathBuf,
    aired_dir: PathBuf,
    planner: Planner,
    events: EventTail,
    cursor: u64,
    /// Rows found in the day files on start (a crash after an append, before the cursor was
    /// saved): not written again.
    written: HashSet<RowKey>,
    /// A gap line written by `open`: (from_block, to_block).
    gap: Option<(u64, u64)>,
}

impl Recorder {
    /// Opens the record of the station at `station_dir` whose main output writes
    /// `events_file`. With no cursor yet it starts at `now_block`; a cursor more than 48 h old
    /// starts 48 h back, after writing a gap line.
    pub fn open(station_dir: &Path, events_file: PathBuf, settings: RenderSettings, now_block: u64) -> io::Result<Recorder> {
        let state_dir = station_dir.join("state");
        let aired_dir = state_dir.join(AIRED_DIR);
        fs::create_dir_all(&aired_dir)?;
        let planner = Planner::open(station_dir, settings).map_err(io::Error::other)?;
        let events = EventTail::open(events_file)?;
        let mut rec =
            Recorder { state_dir, aired_dir, planner, events, cursor: now_block, written: HashSet::new(), gap: None };
        match rec.read_cursor()? {
            None => rec.save_cursor(now_block)?,
            Some(c) => {
                rec.cursor = c;
                rec.written = rec.rows_near(c)?;
                let oldest = now_block.saturating_sub(MAX_BACKFILL_BLOCKS);
                if c < oldest {
                    let gap = json!({"gap": true, "from_block": c, "to_block": oldest, "reason": "no record kept"});
                    rec.append(&rec.aired_dir.join(format!("{}.jsonl", date_text(block_date(oldest)))), &gap.to_string())?;
                    rec.save_cursor(oldest)?;
                    rec.gap = Some((c, oldest));
                }
            }
        }
        Ok(rec)
    }

    /// Everything ending before this block is written.
    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    /// The gap line `open` wrote, if any: (from_block, to_block).
    pub fn gap(&self) -> Option<(u64, u64)> {
        self.gap
    }

    /// Writes the rows that are due at `now_block`, at most [`MAX_WINDOW_BLOCKS`] of them per
    /// call, and returns the new cursor (call again while it moved by a whole window).
    pub fn catch_up(&mut self, now_block: u64) -> io::Result<u64> {
        self.planner.refresh();
        let _ = self.planner.take_events();
        let _ = self.planner.take_new_records();
        self.events.read_new()?;
        let runs = self.events.runs();
        let holds = read_holds(&self.state_dir)?;
        let recorded = runs.iter().map(|r| r.to_block).max().unwrap_or(0);
        let ready = now_block.saturating_sub(WRITE_DELAY_BLOCKS);
        let frontier = ready.min(recorded.max(now_block.saturating_sub(RECORD_WAIT_BLOCKS)));
        let to = frontier.min(self.cursor.saturating_add(MAX_WINDOW_BLOCKS));
        if to <= self.cursor {
            return Ok(self.cursor);
        }
        let stretches = self.stretches(self.cursor, to)?;
        let rows = rows(&stretches, &runs, &holds, self.cursor, to);
        let mut by_file: HashMap<Date, String> = HashMap::new();
        for r in rows {
            let key = (date_text(r.log_date), r.item_id.clone(), r.start_block);
            if self.written.contains(&key) {
                continue;
            }
            let text = by_file.entry(r.log_date).or_default();
            text.push_str(&r.to_json());
            text.push('\n');
        }
        let mut dates: Vec<Date> = by_file.keys().copied().collect();
        dates.sort();
        for d in dates {
            let path = self.aired_dir.join(format!("{}.jsonl", date_text(d)));
            self.append(&path, &by_file[&d])?;
        }
        self.save_cursor(to)?;
        self.events.forget_before(to.saturating_sub(KEEP_RUNS_BLOCKS));
        Ok(to)
    }

    /// The stretches holding any frame from block `from − 1` up to block `to`, each once.
    fn stretches(&mut self, from: u64, to: u64) -> io::Result<Vec<Stretch>> {
        let mut out = Vec::new();
        let end = to.saturating_mul(FRAMES_PER_BLOCK);
        let mut f = from.saturating_sub(1).saturating_mul(FRAMES_PER_BLOCK);
        while f < end {
            match self.planner.stretch_holding(f).map_err(io::Error::other)? {
                Some(st) => {
                    f = st.timeline.to_frame.max(f + 1);
                    out.push(st);
                }
                None => f = (f / FRAMES_PER_BLOCK + 1) * FRAMES_PER_BLOCK,
            }
        }
        Ok(out)
    }

    /// Appends `text` to `path` with one write and syncs it. A torn last line (a crash during
    /// a write) is ended first so the new line stays whole.
    fn append(&self, path: &Path, text: &str) -> io::Result<()> {
        let mut f = File::options().create(true).append(true).read(true).open(path)?;
        let len = f.metadata()?.len();
        let mut buf = Vec::with_capacity(text.len() + 1);
        if len > 0 {
            let mut last = [0u8; 1];
            f.seek(SeekFrom::Start(len - 1))?;
            f.read_exact(&mut last)?;
            if last[0] != b'\n' {
                buf.push(b'\n');
            }
        }
        buf.extend_from_slice(text.as_bytes());
        f.write_all(&buf)?;
        f.sync_all()
    }

    fn read_cursor(&self) -> io::Result<Option<u64>> {
        match fs::read(self.aired_dir.join(CURSOR_FILE)) {
            Ok(b) => Ok(serde_json::from_slice::<Value>(&b).ok().and_then(|v| v["block"].as_u64())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn save_cursor(&mut self, block: u64) -> io::Result<()> {
        let tmp = self.aired_dir.join(format!("{CURSOR_FILE}.tmp"));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(json!({ "block": block }).to_string().as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, self.aired_dir.join(CURSOR_FILE))?;
        self.cursor = block;
        Ok(())
    }

    /// The rows already in the day files a window starting at `cursor` can write to (log
    /// dates two days either side), read from the last MiB of each.
    fn rows_near(&self, cursor: u64) -> io::Result<HashSet<RowKey>> {
        let mut found = HashSet::new();
        let day = block_date(cursor);
        for k in -2..=2i64 {
            let Some(d) = day.checked_add(time::Duration::days(k)) else { continue };
            let path = self.aired_dir.join(format!("{}.jsonl", date_text(d)));
            let mut f = match File::open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let len = f.metadata()?.len();
            f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)?;
            for line in bytes.split(|&b| b == b'\n') {
                let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
                if let (Some(date), Some(id), Some(start)) =
                    (v["log_date"].as_str(), v["item_id"].as_str(), v["start_block"].as_u64())
                {
                    found.insert((date.to_owned(), id.to_owned(), start));
                }
            }
        }
        Ok(found)
    }
}

// --- the recorder thread --------------------------------------------------------------------

/// What the recorder thread reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecorderEvent {
    /// The cursor was too old: a gap line was written.
    Gap { from_block: u64, to_block: u64 },
    /// Opening or catching up failed; tried again (reported once until it works again).
    Error(String),
    /// A panic; the recorder starts again from the cursor 10 s later.
    Panicked(String),
}

/// How long the recorder waits after a panic or a failed open.
pub const RETRY_AFTER: Duration = Duration::from_secs(10);

/// Sleeps `d` in small steps; false when `stop` was set.
fn nap(d: Duration, stop: &AtomicBool) -> bool {
    let step = Duration::from_millis(100);
    let mut left = d;
    while !left.is_zero() {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let s = left.min(step);
        std::thread::sleep(s);
        left -= s;
    }
    !stop.load(Ordering::SeqCst)
}

/// Keeps `station`'s record until `stop` is set: catches up about once a second. A panic is
/// reported and the recorder starts again from its cursor [`RETRY_AFTER`] later. Never
/// touches a process.
pub fn run_recorder(station: &StationSettings, runtime_dir: &Path, stop: &AtomicBool, report: &(dyn Fn(RecorderEvent) + Sync)) {
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let outcome = catch_unwind(AssertUnwindSafe(|| keep_record(station, runtime_dir, stop, report)));
        match outcome {
            Ok(()) => return,
            Err(p) => {
                let text = p
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic".to_owned());
                report(RecorderEvent::Panicked(text));
                if !nap(RETRY_AFTER, stop) {
                    return;
                }
            }
        }
    }
}

fn keep_record(station: &StationSettings, runtime_dir: &Path, stop: &AtomicBool, report: &(dyn Fn(RecorderEvent) + Sync)) {
    let mut failing = false;
    let fail = |e: String, failing: &mut bool| {
        if !*failing {
            report(RecorderEvent::Error(e));
        }
        *failing = true;
    };
    let mut rec = loop {
        let opened = station
            .outputs
            .first()
            .ok_or_else(|| io::Error::other("the station has no output"))
            .and_then(|o| events_path(runtime_dir, &station.id, &o.name).map_err(|e| io::Error::other(e.to_string())))
            .and_then(|events| {
                let settings = RenderSettings { target_lufs: station.target_lufs, ..RenderSettings::default() };
                Recorder::open(&station.dir, events, settings, now_block())
            });
        match opened {
            Ok(r) => break r,
            Err(e) => fail(format!("cannot open the record: {e}"), &mut failing),
        }
        if !nap(RETRY_AFTER, stop) {
            return;
        }
    };
    failing = false;
    if let Some((from_block, to_block)) = rec.gap() {
        report(RecorderEvent::Gap { from_block, to_block });
    }
    loop {
        let now = now_block();
        loop {
            let before = rec.cursor();
            match rec.catch_up(now) {
                Ok(c) => {
                    failing = false;
                    if c < before.saturating_add(MAX_WINDOW_BLOCKS) || stop.load(Ordering::SeqCst) {
                        break;
                    }
                }
                Err(e) => {
                    fail(format!("cannot write the record: {e}"), &mut failing);
                    break;
                }
            }
        }
        if !nap(Duration::from_secs(1), stop) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(block: u64, source: &str, extra: &str) -> String {
        format!(r#"{{"wall_ns":1,"kind":"source","block":{block},"source":"{source}"{extra}}}"#)
    }

    fn at(block: u64, source: &str) -> String {
        format!(r#"{{"wall_ns":1,"kind":"source_at","block":{block},"source":"{source}"}}"#)
    }

    fn append(path: &Path, lines: &[String]) {
        let mut f = File::options().create(true).append(true).open(path).unwrap();
        for l in lines {
            f.write_all(l.as_bytes()).unwrap();
            f.write_all(b"\n").unwrap();
        }
    }

    /// Read as it grows, across a rotation, with a line arriving in two pieces: the same runs
    /// as reading every line at once, with the checkpoints folded.
    #[test]
    fn the_event_tail_reads_what_source_runs_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output-main.events.jsonl");
        let old = dir.path().join("output-main.events.jsonl.1");
        let mut all = vec![src(100, "a", r#","start":true"#), at(150, "a"), at(200, "a"), src(250, "fallback", "")];
        append(&old, &all);
        let more = vec![r#"{"wall_ns":1,"kind":"opened"}"#.to_owned(), at(260, "fallback"), src(300, "b", "")];
        append(&path, &more);
        all.extend(more);
        let mut tail = EventTail::open(path.clone()).unwrap();
        assert_eq!(tail.runs(), source_runs(all.iter().cloned()));
        assert_eq!(tail.lines.len(), 5, "the opened line is left out and two checkpoints folded");

        // Half a line, then the rest.
        let line = at(400, "b");
        let (a, b) = line.split_at(20);
        File::options().append(true).open(&path).unwrap().write_all(a.as_bytes()).unwrap();
        tail.read_new().unwrap();
        assert_eq!(tail.runs(), source_runs(all.iter().cloned()));
        File::options().append(true).open(&path).unwrap().write_all(format!("{b}\n").as_bytes()).unwrap();
        all.push(line);
        tail.read_new().unwrap();
        assert_eq!(tail.runs(), source_runs(all.iter().cloned()));

        // Rotated: the last lines of the old file arrive with the rename, then a new file.
        let late = vec![src(500, "a", "")];
        append(&path, &late);
        all.extend(late);
        fs::rename(&path, &old).unwrap();
        let fresh = vec![at(600, "a")];
        append(&path, &fresh);
        all.extend(fresh);
        tail.read_new().unwrap();
        assert_eq!(tail.runs(), source_runs(all.iter().cloned()));
    }

    #[test]
    fn the_event_tail_lets_go_only_of_runs_that_ended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("e.jsonl");
        let all = vec![src(100, "a", r#","start":true"#), at(150, "a"), src(200, "b", ""), at(300, "b"), src(1_000, "a", r#","after":400"#), at(1_100, "a")];
        append(&path, &all);
        let mut tail = EventTail::open(path).unwrap();
        let runs = tail.runs();
        tail.forget_before(150);
        assert_eq!(tail.runs(), runs, "the run 100..200 reaches 150");
        tail.forget_before(450);
        assert_eq!(tail.runs(), runs[2..], "B ended at 400 (the jump's `after`)");
        assert_eq!(tail.lines.len(), 2);
        tail.forget_before(401);
        assert_eq!(tail.runs(), runs[2..]);
    }
}
