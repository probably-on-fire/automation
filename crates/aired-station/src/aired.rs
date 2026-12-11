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
//! running, a lost hand-over, or before the oldest event its files still hold) do not count.
//! An item is aired when some of it was on air and no more than half a second or a tenth of
//! it, whichever is less, is missing. A block played twice (a backward clock jump) counts
//! once; the replay is noted.
//!
//! When rows are written: an item's row is worked out once, from the planner as it is then,
//! when its range ended at least 2 s ago and either the output's record has reached it or it
//! ended more than 30 s ago (the output is not recording). Dropped and skipped items of a
//! stretch are written when the stretch ends (until then a skip can bring a dropped item
//! back). The cursor (`{"block": N}`: everything ending before block N is written) is saved,
//! temp file then rename, only after the rows it covers are appended and synced. A crash in
//! between is undone on the next start: rows already in the files are not written again.
//! While the library index cannot be opened (or the planner cannot answer) the cursor is
//! held: a window is never passed over unplanned.
//!
//! Time the supervisor was down is filled in afterwards from the output's events (its events
//! file and the rotated `.1` before it). The first run starts from now; a cursor more than 49 h
//! old restarts 48 h back and writes a `gap` line (`{"gap": true, "from_block", "to_block",
//! "reason": "no record kept"}`) in the day file of the date the record resumes. The same
//! happens while the cursor is held: once an hour, each gap line starting where the one before
//! it ended, for as long as the cause lasts.
//!
//! Over a UTC midnight the record follows the engines (see [`aired_render::Planner`]): the
//! stretch on air there plays on to its own end, so an item on air over a midnight has one
//! row over both sides. The planner answers per UTC day, so the recorder asks again at each
//! midnight and joins what comes back as the same timeline.

use std::cell::Cell;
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
    COMMANDS_FILE, DropReason, FRAMES_PER_BLOCK, HoldRecord, Outcome, Placed, Planner,
    Settings as RenderSettings, Stretch, read_holds, stopped_at,
};
use aired_ring::{Source, SourceRun, events_path, source_runs};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};

use crate::StationSettings;
use crate::tail::{LineSink, LineTail};

/// An item still counts as aired with this much of it missing (or a tenth of it, when that
/// is less): see [`aired_rule`].
pub const COVERED_GRACE_MS: u64 = 500;
/// A row is written at the earliest this long after its range ends (2 s).
pub const WRITE_DELAY_BLOCKS: u64 = 200;
/// ... and without waiting for the output's record once it ended this long ago (30 s).
pub const RECORD_WAIT_BLOCKS: u64 = 3_000;
/// At most this much is worked out per [`Recorder::catch_up`] call (one hour).
pub const MAX_WINDOW_BLOCKS: u64 = 360_000;
/// A cursor left too far behind restarts this far back (48 h), with a gap line.
pub const MAX_BACKFILL_BLOCKS: u64 = 48 * 3_600 * 100;
/// "Too far behind" is more than [`MAX_BACKFILL_BLOCKS`] and this (1 h): each gap line covers
/// more than an hour, so a wait that goes on and on writes one line an hour, not one per try.
pub const GAP_STEP_BLOCKS: u64 = 3_600 * 100;
/// The folder under `state/`.
pub const AIRED_DIR: &str = "aired";
pub const CURSOR_FILE: &str = "cursor.json";

const MS_PER_BLOCK: u64 = 10;
/// The output's source record is kept back to this far before the cursor (12 h): runs an
/// item still to be written can start in.
const KEEP_RUNS_BLOCKS: u64 = 12 * 3_600 * 100;
/// How much of the end of a day file is read back on start to find rows already written.
const TAIL_BYTES: u64 = 1 << 20;
/// The clock this far (30 s) behind the cursor has been set back (see [`Recorder::catch_up`]).
const CLOCK_BACK_BLOCKS: u64 = 3_000;
/// Above this many remembered rows, those too old to be worked out again are forgotten.
const WRITTEN_MAX: usize = 50_000;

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
    /// [`aired_rule`]: some of it on air, and at most 500 ms (or a tenth of it) missing.
    pub aired: bool,
    /// `fallback 1200 ms`, `silence 300 ms`, `stopped`, `output down 300 ms`,
    /// `no record 300 ms` (before the oldest event the output's files hold), `replayed 400 ms`,
    /// `dropped: droppable`.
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

/// Whether an item with `on_air_ms` of `length_ms` on air counts as aired: some of it was on
/// air, and no more than half a second or a tenth of it (whichever is less) is missing.
pub fn aired_rule(on_air_ms: u64, length_ms: u64) -> bool {
    on_air_ms > 0 && on_air_ms + COVERED_GRACE_MS.min(length_ms / 10) >= length_ms
}

/// What the main output played, as the record knows it.
#[derive(Debug, Clone, Copy)]
pub struct Played<'a> {
    /// Its runs, in play order.
    pub runs: &'a [SourceRun],
    /// The stop / resume list.
    pub holds: &'a [HoldRecord],
    /// The first block the output's record says anything about (None: it says nothing).
    /// Uncovered blocks before it are `no record`; after it, `output down`.
    pub record_from: Option<u64>,
}

/// Whether `q`, of the stretch that takes over at frame `at`, is `p` playing on: the same
/// item from the same file at the same place, so the same file frames follow on.
fn plays_on(p: &Placed, q: &Placed, at: u64) -> bool {
    q.end_frame() > at
        && (q.log_date, &q.item_id, &q.role) == (p.log_date, &p.item_id, &p.role)
        && (&q.path, q.version, &q.store_file) == (&p.path, p.version, &p.store_file)
        && (q.start_frame, q.file_from) == (p.start_frame, p.file_from)
}

/// Pure: the rows of the items of `stretches` whose range ends in `[from_block, to_block)`,
/// and of the dropped items of the stretches that end there, given what the main output
/// played.
///
/// Each stretch is on air over `[from_frame, to_frame)` only, and its items count only there:
/// an item of a stretch joined part-way counts from `from_frame`, and an item still sounding
/// at a `to_frame` that is before the timeline's end (the engines planned afresh there, see
/// [`Planner::stretch_holding`]) ends there, cut. One exception keeps such an item in one
/// row: when the next stretch in the slice starts at that frame and holds the same item at
/// the same place ([`plays_on`]), the item's range runs on into it. So the stretches must be
/// in air order, and a stretch that starts where the engines planned afresh must come with
/// the one before it.
pub fn rows(stretches: &[Stretch], played: &Played<'_>, from_block: u64, to_block: u64) -> Vec<AiredRow> {
    let window = from_block..to_block;
    let mut out = Vec::new();
    // Items of the stretch at hand that play on from the one before: where in `placed`, and
    // the frame their range began.
    let mut begun: HashMap<usize, u64> = HashMap::new();
    for (i, st) in stretches.iter().enumerate() {
        let tl = &st.timeline;
        let planned_afresh = st.to_frame < tl.to_frame;
        let next = stretches.get(i + 1).filter(|n| planned_afresh && n.from_frame == st.to_frame);
        let mut go_on = HashMap::new();
        for (j, p) in tl.placed.iter().enumerate() {
            let (s, e) = (p.start_frame.max(st.from_frame), p.end_frame().min(st.to_frame));
            if e <= s {
                continue;
            }
            let s = begun.get(&j).copied().unwrap_or(s);
            let cut_off = e < p.end_frame();
            let on = next.filter(|_| cut_off).and_then(|n| n.timeline.placed.iter().position(|q| plays_on(p, q, n.from_frame)));
            if let Some(k) = on {
                go_on.insert(k, s);
                continue;
            }
            let (sb, eb) = (s / FRAMES_PER_BLOCK, e.div_ceil(FRAMES_PER_BLOCK));
            if window.contains(&eb) {
                out.push(placed_row(st, p, (s, e), (sb, eb), cut_off, played));
            }
        }
        begun = go_on;
        if !window.contains(&st.to_frame.div_ceil(FRAMES_PER_BLOCK)) {
            continue;
        }
        for d in &tl.dropped {
            let item = find_item(&st.logs, d.log_date, &d.item_id);
            let frame = item.map_or(st.to_frame, item_frame);
            if frame < st.from_frame || (planned_afresh && item.is_some() && frame >= st.to_frame) {
                // Scheduled before this stretch went on air, or after it went off: not its
                // to report.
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
    no_record: u64,
    replayed: u64,
}

const ON_AIR: u8 = 1;
const STOPPED: u8 = 2;
const FALLBACK: u8 = 4;
const SILENCE: u8 = 8;

fn coverage(sb: u64, eb: u64, played: &Played<'_>) -> Coverage {
    let (runs, holds) = (played.runs, played.holds);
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
    let mut c = Coverage { on_air: 0, fallback: 0, silence: 0, stopped: 0, down: 0, no_record: 0, replayed: 0 };
    let mut covered = 0u64;
    let known_from = played.record_from.unwrap_or(u64::MAX);
    for (k, f) in (sb..).zip(flags) {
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
        } else if k < known_from {
            c.no_record += 1;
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
    cut_off: bool,
    played: &Played<'_>,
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
    let c = coverage(sb, eb, played);
    let on_air_ms = c.on_air * MS_PER_BLOCK;
    let aired = aired_rule(on_air_ms, (eb - sb) * MS_PER_BLOCK);
    let mut faults = Vec::new();
    let mut note = |what: &str, blocks: u64| {
        if blocks > 0 {
            faults.push(format!("{what} {} ms", blocks * MS_PER_BLOCK));
        }
    };
    note("fallback", c.fallback);
    note("silence", c.silence);
    note("output down", c.down);
    note("no record", c.no_record);
    note("replayed", c.replayed);
    if c.stopped > 0 {
        faults.insert(0, "stopped".to_owned());
    }
    let ended = if !aired {
        Ended::NotAired
    } else if p.outcome == Outcome::Cut || cut_off {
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

/// The longest line the source record is read for: far longer than any source line.
const MAX_LINE: usize = 1 << 20;

/// The main output's source record, read incrementally from its events file (and the rotated
/// `.1`, at the start and when a rotation is seen) through a [`LineTail`], in chunks of at
/// most 1 MiB.
///
/// Each line is parsed once. Runs are closed as the line that ends them arrives (by
/// [`source_runs`] over the open run's lines and that line, so the reading rule is the one
/// implementation); the open run is kept as its `source` line and its highest checkpoint.
/// Closed runs that ended before `keep_from` are let go (a prefix in play order), so what is
/// kept grows with the number of source changes since then, not with the file.
pub struct SourceTail {
    tail: LineTail,
    runs: Runs,
}

/// The runs read so far (the [`LineSink`] a [`SourceTail`] reads into).
struct Runs {
    closed: Vec<SourceRun>,
    /// The highest end of any closed run (pruned ones included).
    closed_until: u64,
    /// The open run: its `source` line, then its highest checkpoint.
    open: Vec<String>,
    open_source: Option<Source>,
    /// The block the open run's `source` line names.
    open_from: u64,
    open_at: u64,
    keep_from: u64,
    record_from: Option<u64>,
}

impl LineSink for Runs {
    fn line(&mut self, line: &[u8]) {
        self.take(line);
    }

    fn chunk_done(&mut self) {
        self.prune();
    }

    /// Part of the output's record could not be read: the open run ends at the last block
    /// it named (as for a `source_unknown` line), so the next `source` line cannot claim the
    /// blocks in between for it. What was not read is not on record: under-credited, never
    /// over-credited.
    fn lost(&mut self) {
        if !self.open.is_empty() {
            let runs = source_runs(self.open.iter().cloned());
            self.close(runs);
            self.open.clear();
            self.open_source = None;
        }
    }
}

impl SourceTail {
    /// Reads the events file at `path` (its `.1` first) from the start, keeping runs that end
    /// at or after `keep_from`.
    pub fn open(path: PathBuf, keep_from: u64) -> io::Result<SourceTail> {
        let mut t = SourceTail {
            tail: LineTail::new(path, MAX_LINE),
            runs: Runs {
                closed: Vec::new(),
                closed_until: 0,
                open: Vec::new(),
                open_source: None,
                open_from: 0,
                open_at: 0,
                keep_from,
                record_from: None,
            },
        };
        t.tail.read_all(&mut t.runs)?;
        Ok(t)
    }

    /// Reads what was appended since the last look (see [`LineTail::read_new`]).
    pub fn read_new(&mut self) -> io::Result<()> {
        self.tail.read_new(&mut self.runs)
    }

    /// Lets go of closed runs, in play order, while they ended before `keep_from`.
    pub fn forget_before(&mut self, keep_from: u64) {
        self.runs.keep_from = keep_from;
        self.runs.prune();
    }

    /// The runs kept that reach into `[from_block, to_block)`, in play order.
    pub fn runs_overlapping(&self, from_block: u64, to_block: u64) -> Vec<SourceRun> {
        let open = source_runs(self.runs.open.iter().cloned());
        self.runs.closed.iter().chain(&open).filter(|r| r.to_block > from_block && r.from_block < to_block).copied().collect()
    }

    /// The block after the last one the record names (0: none).
    pub fn recorded_until(&self) -> u64 {
        source_runs(self.runs.open.iter().cloned()).iter().map(|r| r.to_block).fold(self.runs.closed_until, u64::max)
    }

    /// The runs kept, in play order (the open run last).
    pub fn runs(&self) -> Vec<SourceRun> {
        let mut runs = self.runs.closed.clone();
        runs.extend(source_runs(self.runs.open.iter().cloned()));
        runs
    }

    /// The lowest block any `source` line has named (None: none yet).
    pub fn record_from(&self) -> Option<u64> {
        self.runs.record_from
    }
}

impl Runs {
    fn take(&mut self, line: &[u8]) {
        const MARK: &[u8] = b"\"kind\":\"source";
        if !line.windows(MARK.len()).any(|w| w == MARK) {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
        let block = v["block"].as_u64();
        let source = v["source"].as_str().and_then(Source::from_name);
        let text = || String::from_utf8_lossy(line).into_owned();
        match v["kind"].as_str() {
            Some("source") => {
                let (Some(block), Some(source)) = (block, source) else { return };
                self.record_from = Some(self.record_from.map_or(block, |r| r.min(block)));
                let line = text();
                if !self.open.is_empty() {
                    let mut runs = self.close_with(&line);
                    // The last run is the one this line opens.
                    runs.pop();
                    self.close(runs);
                }
                self.open = vec![line];
                self.open_source = Some(source);
                self.open_from = block;
                self.open_at = block;
            }
            Some("source_unknown") => {
                if !self.open.is_empty() {
                    let runs = self.close_with(&text());
                    self.close(runs);
                    self.open.clear();
                    self.open_source = None;
                }
            }
            Some("source_at") => {
                // Only a checkpoint of the open run's source, higher than any before, counts.
                if let (Some(block), Some(s)) = (block, source) {
                    if self.open_source == Some(s) && block > self.open_at && aired_ring::checkpoint_is_of(&v, self.open_from) {
                        self.open.truncate(1);
                        self.open.push(text());
                        self.open_at = block;
                    }
                }
            }
            _ => {}
        }
    }

    fn close(&mut self, runs: Vec<SourceRun>) {
        self.closed_until = runs.iter().map(|r| r.to_block).fold(self.closed_until, u64::max);
        self.closed.extend(runs);
    }

    /// The runs of the open run's lines followed by `line`.
    fn close_with(&self, line: &str) -> Vec<SourceRun> {
        source_runs(self.open.iter().cloned().chain(std::iter::once(line.to_owned())))
    }

    fn prune(&mut self) {
        let keep = self.closed.iter().position(|r| r.to_block >= self.keep_from).unwrap_or(self.closed.len());
        if keep > 0 {
            self.closed.drain(..keep);
        }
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

/// The JSON lines in the last [`TAIL_BYTES`] of the day files of `dates`.
fn tail_lines(dir: &Path, dates: impl Iterator<Item = Date>) -> io::Result<Vec<Value>> {
    let mut out = Vec::new();
    for d in dates {
        let path = dir.join(format!("{}.jsonl", date_text(d)));
        let mut f = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)?;
        out.extend(bytes.split(|&b| b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok()));
    }
    Ok(out)
}

/// The dates `k` days either side of `day`.
fn around(day: Date, k: i64) -> impl Iterator<Item = Date> {
    (-k..=k).filter_map(move |i| day.checked_add(time::Duration::days(i)))
}

/// Keeps one station's record of what aired.
pub struct Recorder {
    state_dir: PathBuf,
    aired_dir: PathBuf,
    planner: Planner,
    events: SourceTail,
    cursor: u64,
    holds: Vec<HoldRecord>,
    /// The commands file's length when the holds were read (None: not there).
    holds_len: Option<u64>,
    /// Rows known to be in the day files and possibly past the saved cursor: those found on
    /// start (a crash after an append, before the cursor was saved) and every row appended
    /// since (a failure after an append, before the cursor was saved, makes the next call
    /// work the same window out again). Not written again.
    written: HashSet<RowKey>,
    /// The cursor a "clock moved back" gap line was written for (once per episode).
    clock_back_for: Option<u64>,
    /// The gap line of a cursor that was too old: (from_block, to_block).
    gap: Option<(u64, u64)>,
    /// That gap line, until [`Recorder::take_gap`] hands it out.
    new_gap: Option<(u64, u64)>,
    /// Items written as dropped because their file was missing (item id, title), until
    /// [`Recorder::take_missing`] hands them out.
    missing: Vec<(String, Option<String>)>,
}

impl Recorder {
    /// Opens the record of the station at `station_dir` whose main output writes
    /// `events_file`. With no cursor yet it starts at `now_block`; a cursor more than 49 h old
    /// starts 48 h back, after writing a gap line (once: a gap line from the same cursor,
    /// left by a crash before the cursor was saved, is taken as written).
    pub fn open(station_dir: &Path, events_file: PathBuf, settings: RenderSettings, now_block: u64) -> io::Result<Recorder> {
        let state_dir = station_dir.join("state");
        let aired_dir = state_dir.join(AIRED_DIR);
        fs::create_dir_all(&aired_dir)?;
        let mut gap = None;
        let read = match read_cursor(&aired_dir)? {
            // The cursor file is there but cannot be read as one (cut short, overwritten):
            // not a first start. The record goes on from the end of the last row or gap line
            // in the last days' files, so nothing is left out unmarked: rows since then are
            // worked out again (none twice), and a stretch too old for that gets a gap line.
            Cursor::Unreadable => {
                let rows = tail_lines(&aired_dir, around(block_date(now_block), 3))?;
                rows.iter().filter_map(|v| v["end_block"].as_u64().or_else(|| v["to_block"].as_u64())).max().map(|c| (c.min(now_block), None))
            }
            Cursor::None => None,
            Cursor::At(c, pending) => Some((c, pending)),
        };
        let cursor = match read {
            None => {
                save_cursor(&aired_dir, now_block, None)?;
                now_block
            }
            Some((mut c, pending)) => {
                if let Some(to) = pending.filter(|&to| to > c) {
                    // A gap line was being written when the last run stopped: it is written
                    // now unless its day file already has it.
                    let same = |v: &Value| v["gap"] == true && v["from_block"].as_u64() == Some(c) && v["to_block"].as_u64() == Some(to);
                    if !tail_lines(&aired_dir, std::iter::once(block_date(to)))?.iter().any(same) {
                        write_gap(&aired_dir, c, to)?;
                    }
                    save_cursor(&aired_dir, to, None)?;
                    gap = Some((c, to));
                    c = to;
                }
                if let Some((_, to)) = skip_old(&aired_dir, c, now_block)? {
                    gap = Some((gap.map_or(c, |(from, _)| from), to));
                    c = to;
                }
                c
            }
        };
        let mut written = HashSet::new();
        for v in tail_lines(&aired_dir, around(block_date(cursor), 2))? {
            if let (Some(date), Some(id), Some(start)) = (v["log_date"].as_str(), v["item_id"].as_str(), v["start_block"].as_u64()) {
                written.insert((date.to_owned(), id.to_owned(), start));
            }
        }
        let planner = Planner::open(station_dir, settings).map_err(io::Error::other)?;
        let events = SourceTail::open(events_file, cursor.saturating_sub(KEEP_RUNS_BLOCKS))?;
        Ok(Recorder {
            state_dir,
            aired_dir,
            planner,
            events,
            cursor,
            holds: Vec::new(),
            holds_len: None,
            written,
            clock_back_for: None,
            gap,
            new_gap: gap,
            missing: Vec::new(),
        })
    }

    /// The items written as dropped for a missing file since the last call: (item id, title).
    pub fn take_missing(&mut self) -> Vec<(String, Option<String>)> {
        std::mem::take(&mut self.missing)
    }

    /// Everything ending before this block is written.
    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    /// The last gap line written (or found by `open`), if any: (from_block, to_block).
    pub fn gap(&self) -> Option<(u64, u64)> {
        self.gap
    }

    /// The gap line written since the last call (by `open`, or by a `catch_up` whose cursor
    /// was held too far behind), once.
    pub fn take_gap(&mut self) -> Option<(u64, u64)> {
        self.new_gap.take()
    }

    /// Writes the rows that are due at `now_block`, at most [`MAX_WINDOW_BLOCKS`] of them per
    /// call, and returns the new cursor (call again while it moved by a whole window). Fails,
    /// holding the cursor, while the library index cannot be opened, the planner cannot
    /// answer, or state the engines read cannot be read: a window is never passed over
    /// unplanned. A cursor more than 49 h behind first moves to 48 h behind after a gap line
    /// ([`Recorder::take_gap`]), so a hold never lasts for ever, and one that goes on writes
    /// one gap line an hour.
    pub fn catch_up(&mut self, now_block: u64) -> io::Result<u64> {
        // The output's record is read even while the cursor is held, so a rotation in the
        // meantime loses nothing.
        self.events.read_new()?;
        // A hold never lasts for ever: a cursor left too far behind moves on as at `open`,
        // after a gap line (the next one an hour later, if the hold goes on).
        if let Some(g) = skip_old(&self.aired_dir, self.cursor, now_block)? {
            self.cursor = g.1;
            self.gap = Some(g);
            self.new_gap = Some(g);
            self.events.forget_before(g.1.saturating_sub(KEEP_RUNS_BLOCKS));
        }
        // The clock is well behind the cursor: it was ahead (a wrong clock at boot, one set by
        // hand) and has been set back. The rows for the time between were written while it was
        // ahead, mostly as not aired; what plays now, over that time again, is not recorded
        // until the clock passes the cursor. The record says so, once, and waits.
        if now_block.saturating_add(CLOCK_BACK_BLOCKS) < self.cursor {
            if self.clock_back_for != Some(self.cursor) {
                let to = self.cursor;
                let same = |v: &Value| v["gap"] == true && v["to_block"].as_u64() == Some(to) && v["clock_moved_back"] == true;
                if !tail_lines(&self.aired_dir, std::iter::once(block_date(now_block)))?.iter().any(same) {
                    let line = json!({
                        "gap": true,
                        "from_block": now_block,
                        "to_block": to,
                        "clock_moved_back": true,
                        "reason": "the clock moved back: rows for this time were written before it did, and what plays now is not recorded",
                    });
                    append(&self.aired_dir.join(format!("{}.jsonl", date_text(block_date(now_block)))), &format!("{line}\n"))?;
                }
                self.clock_back_for = Some(to);
                self.gap = Some((now_block, to));
                self.new_gap = Some((now_block, to));
            }
            return Ok(self.cursor);
        }
        self.refresh_holds()?;
        self.planner.refresh();
        // What its events report (an unreadable list, skip list or version) is asked of its
        // state below: the events come once per outage, a hold must last as long as it.
        let _ = self.planner.take_events();
        let _ = self.planner.take_new_records();
        if !self.planner.has_index() {
            return Err(io::Error::other("the library index cannot be opened"));
        }
        if let Some(why) = self.planner.unreadable_state() {
            return Err(io::Error::other(why));
        }
        let recorded = self.events.recorded_until();
        let ready = now_block.saturating_sub(WRITE_DELAY_BLOCKS);
        let frontier = ready.min(recorded.max(now_block.saturating_sub(RECORD_WAIT_BLOCKS)));
        let to = frontier.min(self.cursor.saturating_add(MAX_WINDOW_BLOCKS));
        if to <= self.cursor {
            return Ok(self.cursor);
        }
        let stretches = self.stretches(self.cursor, to)?;
        let first = stretches.iter().map(|s| s.from_frame / FRAMES_PER_BLOCK).fold(self.cursor.saturating_sub(1), u64::min);
        if let Some((date, version)) = self.planner.unread_version_in(first, to) {
            // The engines may have read it: what the recorder would build without it is not
            // what played.
            return Err(io::Error::other(format!("version {version} of the log for {} cannot be read", date_text(date))));
        }
        let runs = self.events.runs_overlapping(first, to);
        let played = Played { runs: &runs, holds: &self.holds, record_from: self.events.record_from() };
        let rows = rows(&stretches, &played, self.cursor, to);
        // Per day file: its text, the rows in it, and the missing items among them.
        type Batch = (String, Vec<RowKey>, Vec<(String, Option<String>)>);
        let mut by_file: HashMap<Date, Batch> = HashMap::new();
        for r in rows {
            let key = (date_text(r.log_date), r.item_id.clone(), r.start_block);
            if self.written.contains(&key) {
                continue;
            }
            let (text, keys, missing) = by_file.entry(r.log_date).or_default();
            if r.faults.iter().any(|f| f == "dropped: missing") {
                missing.push((r.item_id.clone(), r.title.clone()));
            }
            text.push_str(&r.to_json());
            text.push('\n');
            keys.push(key);
        }
        let mut dates: Vec<Date> = by_file.keys().copied().collect();
        dates.sort();
        for d in dates {
            let Some((text, keys, missing)) = by_file.remove(&d) else { continue };
            // A row is written once. Once its bytes are in the file it is never appended
            // again, even when what follows fails (the sync, another day's file, saving the
            // cursor) and the next call works the same window out again.
            let (in_file, result) = append_tracked(&self.aired_dir.join(format!("{}.jsonl", date_text(d))), &text);
            if in_file {
                self.written.extend(keys);
                self.missing.extend(missing);
            }
            result?;
        }
        save_cursor(&self.aired_dir, to, None)?;
        if self.written.len() > WRITTEN_MAX {
            // Rows that started within three days of the cursor can still be worked out again.
            self.written.retain(|k| k.2.saturating_add(3 * 8_640_000) >= to);
        }
        self.cursor = to;
        self.events.forget_before(to.saturating_sub(KEEP_RUNS_BLOCKS));
        Ok(to)
    }

    /// Re-reads the stop / resume list when the commands file's length changed.
    /// An error (held: the stops in the window are not known) names the file.
    fn refresh_holds(&mut self) -> io::Result<()> {
        let unreadable = |e: io::Error| io::Error::new(e.kind(), format!("the command file cannot be read: {e}"));
        let len = match fs::metadata(self.state_dir.join(COMMANDS_FILE)) {
            Ok(m) => Some(m.len()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(unreadable(e)),
        };
        if len != self.holds_len {
            self.holds = read_holds(&self.state_dir).map_err(unreadable)?;
            self.holds_len = len;
        }
        Ok(())
    }

    /// What was on air from block `from − 1` up to block `to`, in air order: each stretch with
    /// the frames the engines played it over, as [`rows`] wants them.
    ///
    /// The engines ask the planner per frame, and at each change point (a UTC midnight, a
    /// version coming into force) the answer is worked out afresh
    /// ([`Planner::stretch_holding`] answers up to the next one). So the walk asks again at
    /// each. The same timeline again is the same stretch going on; another one took over
    /// there, and the one before it ends there. The first stretch is followed back over the
    /// change points before it in the same way, so that an item on air over one is seen whole
    /// from whichever side the walk starts.
    fn stretches(&mut self, from: u64, to: u64) -> io::Result<Vec<Stretch>> {
        let mut out: Vec<Stretch> = Vec::new();
        let end = to.saturating_mul(FRAMES_PER_BLOCK);
        let mut f = from.saturating_sub(1).saturating_mul(FRAMES_PER_BLOCK);
        while f < end {
            match self.planner.stretch_holding(f).map_err(io::Error::other)? {
                Some(mut st) => {
                    if !out.is_empty() {
                        // Never again what the one before it covered.
                        st.from_frame = st.from_frame.max(f);
                    }
                    f = st.to_frame.max(f + 1);
                    match out.last_mut() {
                        Some(last) if goes_on(last, &st) => {
                            last.to_frame = st.to_frame;
                            add_logs(&mut last.logs, &st.logs);
                        }
                        _ => out.push(st),
                    }
                }
                None => f = self.planner.no_stretch_until(f).map_err(io::Error::other)?.unwrap_or(f + 1),
            }
        }
        // The first piece may begin where the engines planned afresh (a UTC midnight, or a
        // version coming into force) rather than where its stretch began: the pieces before
        // it are fetched too, back to one that begins a stretch. No stretch lasts longer than
        // the planner looks back (7 days); the bound allows a publish every few hours as well.
        for _ in 0..64 {
            let Some(first) = out.first_mut() else { break };
            if first.from_frame == 0 || first.from_frame <= first.timeline.from_frame {
                break;
            }
            let Some(mut before) = self.planner.stretch_holding(first.from_frame - 1).map_err(io::Error::other)? else { break };
            if before.to_frame != first.from_frame || before.to_frame >= before.timeline.to_frame {
                // It ended there by its own plan: nothing of it goes on.
                break;
            }
            if goes_on(&before, first) {
                first.from_frame = before.from_frame;
                add_logs(&mut before.logs, &first.logs);
                first.logs = before.logs;
            } else {
                out.insert(0, before);
            }
        }
        Ok(out)
    }
}

/// Whether `b`, asked for at the midnight where `a`'s day ended, is `a` going on: the same
/// timeline, worked out again.
fn goes_on(a: &Stretch, b: &Stretch) -> bool {
    a.to_frame == b.from_frame
        && a.to_frame < a.timeline.to_frame
        && (Arc::ptr_eq(&a.timeline, &b.timeline) || *a.timeline == *b.timeline)
}

/// Adds to `logs` those of `more` it does not hold yet.
fn add_logs(logs: &mut Vec<Arc<Log>>, more: &[Arc<Log>]) {
    for l in more {
        if !logs.iter().any(|have| Arc::ptr_eq(have, l)) {
            logs.push(l.clone());
        }
    }
}

/// Appends `text` to `path` with one write and syncs it. A torn last line (a crash during a
/// write) is ended first so the new line stays whole.
fn append(path: &Path, text: &str) -> io::Result<()> {
    append_tracked(path, text).1
}

/// [`append`], also saying whether the text went into the file (true even when the sync after
/// it failed: the lines are there for any reader).
fn append_tracked(path: &Path, text: &str) -> (bool, io::Result<()>) {
    append_with(path, text, |f, buf| f.write_all(buf))
}

/// [`append_tracked`] with the write itself given (tests make it fail part-way).
///
/// A write that fails part-way (a disk that fills) can leave whole lines of `text` in the
/// file; they would be appended again at the next try. So the file is cut back to the length
/// it had, and only then is the text reported as not written. If even that fails, it is
/// reported as written when anything of it may be there (the rows of it that did not get in
/// are then missing from the record rather than there twice; the alarm for the failed write
/// is raised either way).
fn append_with(path: &Path, text: &str, write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>) -> (bool, io::Result<()>) {
    let mut before = 0;
    let mut open = || -> io::Result<(File, Vec<u8>)> {
        let mut f = File::options().create(true).append(true).read(true).open(path)?;
        let len = f.metadata()?.len();
        before = len;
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
        Ok((f, buf))
    };
    let (mut f, buf) = match open() {
        Ok(x) => x,
        Err(e) => return (false, Err(e)),
    };
    if let Err(e) = write(&mut f, &buf) {
        drop(f);
        // (A handle opened for appending cannot shorten a file on Windows: a second one.)
        let cut = File::options().write(true).open(path).and_then(|f| f.set_len(before));
        let still_there = cut.is_err() && fs::metadata(path).is_ok_and(|m| m.len() > before);
        return (still_there, Err(e));
    }
    (true, f.sync_all())
}

/// A cursor more than 49 h behind `now_block` ([`MAX_BACKFILL_BLOCKS`] and
/// [`GAP_STEP_BLOCKS`]) moves to 48 h back: the move is declared in the cursor first, so a
/// crash cannot leave a second line, then the gap line is written and the cursor saved.
/// Returns the gap (from_block, to_block) when it moved. Called again and again while the
/// cursor cannot move otherwise, it moves it once an hour, each gap starting where the one
/// before it ended.
fn skip_old(aired_dir: &Path, cursor: u64, now_block: u64) -> io::Result<Option<(u64, u64)>> {
    let oldest = now_block.saturating_sub(MAX_BACKFILL_BLOCKS);
    if cursor.saturating_add(GAP_STEP_BLOCKS) >= oldest {
        return Ok(None);
    }
    save_cursor(aired_dir, cursor, Some(oldest))?;
    // Not again when a call before this one wrote the line and then failed (its sync, or
    // saving the cursor after it).
    let same = |v: &Value| v["gap"] == true && v["from_block"].as_u64() == Some(cursor) && v["to_block"].as_u64() == Some(oldest);
    if !tail_lines(aired_dir, std::iter::once(block_date(oldest)))?.iter().any(same) {
        write_gap(aired_dir, cursor, oldest)?;
    }
    save_cursor(aired_dir, oldest, None)?;
    Ok(Some((cursor, oldest)))
}

/// What the cursor file says.
enum Cursor {
    /// No file: the first start.
    None,
    /// The cursor, and the end of a gap line being written (`gap_to`), if any.
    At(u64, Option<u64>),
    /// A file that is not a cursor.
    Unreadable,
}

fn read_cursor(aired_dir: &Path) -> io::Result<Cursor> {
    match fs::read(aired_dir.join(CURSOR_FILE)) {
        Ok(b) => Ok(serde_json::from_slice::<Value>(&b)
            .ok()
            .and_then(|v| v["block"].as_u64().map(|c| Cursor::At(c, v["gap_to"].as_u64())))
            .unwrap_or(Cursor::Unreadable)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Cursor::None),
        Err(e) => Err(e),
    }
}

/// Appends a gap line to the day file of `to_block`'s date.
fn write_gap(aired_dir: &Path, from_block: u64, to_block: u64) -> io::Result<()> {
    let line = json!({"gap": true, "from_block": from_block, "to_block": to_block, "reason": "no record kept"});
    append(&aired_dir.join(format!("{}.jsonl", date_text(block_date(to_block)))), &format!("{line}\n"))
}

/// Temp file, synced, then renamed over the cursor. `gap_to`: a gap line to `gap_to` is
/// about to be written.
fn save_cursor(aired_dir: &Path, block: u64, gap_to: Option<u64>) -> io::Result<()> {
    let tmp = aired_dir.join(format!("{CURSOR_FILE}.tmp"));
    let mut v = json!({ "block": block });
    if let Some(to) = gap_to {
        v["gap_to"] = json!(to);
    }
    {
        let mut f = File::create(&tmp)?;
        f.write_all(v.to_string().as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, aired_dir.join(CURSOR_FILE))
}

// --- the recorder thread --------------------------------------------------------------------

/// What the recorder thread reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecorderEvent {
    /// The cursor was too old: a gap line was written.
    Gap { from_block: u64, to_block: u64 },
    /// Opening or catching up failed; tried again (reported once until it works again).
    Error(String),
    /// It works again after an [`RecorderEvent::Error`].
    Recovered,
    /// An item was written as dropped because its file was missing and nothing stood in.
    MissingDropped { item_id: String, title: Option<String> },
    /// A panic; the recorder starts again from its cursor after `retry_after`.
    Panicked(String),
}

/// How long the recorder waits after a panic or a failed open, in production.
pub const RETRY_AFTER: Duration = Duration::from_secs(10);

/// One station's recorder thread: what it reads, and its timing.
pub struct Runner {
    pub station_dir: PathBuf,
    pub events_file: PathBuf,
    pub settings: RenderSettings,
    /// Blocks since the epoch, now ([`now_block`]; tests pass their own clock).
    pub clock: fn() -> u64,
    /// How often it catches up (1 s).
    pub every: Duration,
    /// The wait after a panic or a failed open ([`RETRY_AFTER`]).
    pub retry_after: Duration,
    /// Test hook: called with the cursor before each catch-up (a test panics in it).
    pub before_catch_up: Option<fn(u64)>,
}

impl Runner {
    /// The runner for `station` (its main output's events file under `runtime_dir`).
    pub fn for_station(station: &StationSettings, runtime_dir: &Path) -> io::Result<Runner> {
        let output = station.outputs.first().ok_or_else(|| io::Error::other("the station has no output"))?;
        let events_file = events_path(runtime_dir, &station.id, &output.name).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Runner {
            station_dir: station.dir.clone(),
            events_file,
            settings: RenderSettings { target_lufs: station.target_lufs, ..RenderSettings::default() },
            clock: now_block,
            every: Duration::from_secs(1),
            retry_after: RETRY_AFTER,
            before_catch_up: None,
        })
    }
}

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

/// Keeps a station's record until `stop` is set: catches up every `runner.every`. A panic is
/// reported and the recorder starts again from its cursor `runner.retry_after` later. Never
/// touches a process.
pub fn run_recorder(runner: &Runner, stop: &AtomicBool, report: &(dyn Fn(RecorderEvent) + Sync)) {
    // Whether an Error was reported and no Recovered since: kept across a panic's restart, so
    // the recovery is reported whichever run of the loop sees it.
    let failing = Cell::new(false);
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match catch_unwind(AssertUnwindSafe(|| keep_record(runner, stop, report, &failing))) {
            Ok(()) => return,
            Err(p) => {
                let text = p
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic".to_owned());
                report(RecorderEvent::Panicked(text));
                if !nap(runner.retry_after, stop) {
                    return;
                }
            }
        }
    }
}

fn keep_record(runner: &Runner, stop: &AtomicBool, report: &(dyn Fn(RecorderEvent) + Sync), failing: &Cell<bool>) {
    let fail = |e: String| {
        if !failing.replace(true) {
            report(RecorderEvent::Error(e));
        }
    };
    let works = || {
        if failing.replace(false) {
            report(RecorderEvent::Recovered);
        }
    };
    let mut rec = loop {
        match Recorder::open(&runner.station_dir, runner.events_file.clone(), runner.settings.clone(), (runner.clock)()) {
            Ok(r) => break r,
            Err(e) => fail(format!("cannot open the record: {e}")),
        }
        if !nap(runner.retry_after, stop) {
            return;
        }
    };
    loop {
        let now = (runner.clock)();
        loop {
            if let Some((from_block, to_block)) = rec.take_gap() {
                report(RecorderEvent::Gap { from_block, to_block });
            }
            let before = rec.cursor();
            if let Some(hook) = runner.before_catch_up {
                hook(before);
            }
            let result = rec.catch_up(now);
            if let Some((from_block, to_block)) = rec.take_gap() {
                report(RecorderEvent::Gap { from_block, to_block });
            }
            for (item_id, title) in rec.take_missing() {
                report(RecorderEvent::MissingDropped { item_id, title });
            }
            match result {
                Ok(c) => {
                    works();
                    if c < before.saturating_add(MAX_WINDOW_BLOCKS) || stop.load(Ordering::SeqCst) {
                        break;
                    }
                }
                Err(e) => {
                    fail(format!("cannot write the record: {e}"));
                    break;
                }
            }
        }
        if !nap(runner.every, stop) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A write that fails part-way (a disk that fills in the middle of several rows) leaves
    /// nothing of them in the file, so the next try cannot put whole rows there twice.
    #[test]
    fn a_write_that_fails_part_way_leaves_no_rows_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2026-12-11.jsonl");
        assert!(append("one\n".as_ref() as &str, &path).is_ok());
        let rows = "two\nthree\nfour\n";
        // Two whole rows and half of the third get in, then the disk is full.
        let (written, res) = append_with(&path, rows, |f, buf| {
            f.write_all(&buf[..buf.len() - 3])?;
            Err(io::Error::other("no space left on device"))
        });
        assert!(res.is_err() && !written);
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\n");
        // The next try writes them once.
        let (written, res) = append_tracked(&path, rows);
        assert!(res.is_ok() && written);
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo\nthree\nfour\n");
        // A file that did not exist before the failed write is left empty.
        let fresh = dir.path().join("2026-12-12.jsonl");
        let (written, res) = append_with(&fresh, rows, |f, buf| {
            f.write_all(&buf[..5])?;
            Err(io::Error::other("no space left on device"))
        });
        assert!(res.is_err() && !written);
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "");
    }

    fn append(text: &str, path: &Path) -> io::Result<()> {
        super::append(path, text)
    }
}
