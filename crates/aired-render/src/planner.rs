//! Which stretch holds a block, under the published log versions in force: the one rule the
//! renderer plays by and the supervisor reads what is (and was) on air with.
//!
//! Engines read logs only as published versions (`state/logs.jsonl`, see
//! [`aired_log::publish`]). The logs for block `b` are, for each UTC date from D − 1 to D + 2
//! (D being `b`'s date), the version of that date in force at `b` ([`aired_log::in_force`]).
//! A *stretch* (a [`Timeline`] segment) runs from one hard item to the next.
//!
//! **Why those four dates.** A log's items lie from the day before its date to the day after
//! it (validation), so the logs of D − 1 to D + 2 are exactly the logs that can hold an item
//! scheduled on UTC day D or D + 1. For any frame, then, everything scheduled for the rest
//! of its UTC day and the whole of the next is read: the hard item that closes its stretch is
//! known from the stretch's first frame unless it is more than a day off, whatever the
//! station's UTC offset. (With D − 1 to D + 1 only, the evening east of UTC did not read the
//! next local day's log, so a day's log was not cut by the next day's first hard item.) What
//! started before the frame's UTC day is carried by the midnight rule below.
//!
//! **Hard items.** A log with no hard item at all is read as if its first item were hard
//! ([`aired_log::Log::fixed_start`]): it starts at that item's time. "Hard item" below
//! includes such a first item. So every log anchors itself, and a station whose logs have no
//! fixed time plays each day's log from its first item's time, cutting what is left of the day
//! before, exactly like a log whose first item is marked hard.
//!
//! **The takeover rule.** What has been rendered never changes, and an item on air is never
//! jumped: it ends by itself, by a skip, or by a hard item's cut. A *change point* is a block
//! at which what is read changes: the `from_block` of a version in force, or the first block
//! of a UTC day (the dates read move on: D − 1 stops being read, D + 3 starts). Let `c` be
//! the latest change point at or before frame `f`'s block, `S` the stretch on air just before
//! it (the one the rule gives for frame `c × 480 − 1`), and `N` the stretch the versions in
//! force at `c` give for frame `c × 480`.
//!
//! 1. **Nothing on air at `c`:** the versions in force take over at `c`. A stretch whose
//!    anchor is earlier is joined part-way.
//! 2. **`N` plays alike:** `N` has `S`'s anchor frame and places the same items before `c`,
//!    each identical or differing only in how it ends at or after `c`
//!    ([`crate::timeline::plays_alike`]). Then `N` takes over at `c`, with nothing to hear at
//!    the change: the new version is on air at once, as if it had been published before the
//!    stretch began. (A log handed in for tomorrow closes today's stretch at tomorrow's first
//!    hard item, with the fill and the cut it would have had; an edit further down today's
//!    log is played.)
//! 3. **Otherwise** `S` plays on, as it is, to its end, or to the first hard item at or after
//!    `c` in the versions in force at `c` if that comes first: `S` is then cut there with the
//!    hard fade ([`crate::timeline::cut_short`]; the fade never starts before `c`), and what
//!    it would have played after is dropped. So a hard item always starts on time when its
//!    version is in force at or before its block. After `S`, the versions in force give the
//!    stretch (joined part-way when its anchor is earlier than `S`'s end). A cut made this
//!    way is taken back by a later change point whose versions no longer hold that hard
//!    item, unless its fade has begun.
//!
//! One rule for a publish and for a midnight: *what is on air plays on; what is new takes
//! over where it plays alike, and otherwise at the stretch's end or at a hard item*. So a
//! stretch anchored in a log that is no longer read (west of UTC: the day's only hard item
//! was yesterday evening) keeps its anchor. `tests/midnight_sweep.rs` checks all of this for
//! every whole-hour UTC offset, half- and quarter-hour offsets, daylight-saving change days
//! and several shapes of log, and hands logs in at several moments of the day before;
//! `tests/renderer.rs` and `tests/published.rs` pin single cases.
//!
//! **Too late for a hard item.** A version whose `from_block` is after one of its hard items
//! (it was handed in with that item already inside the look-ahead) cannot start it on time:
//! rule 3 lets the stretch on air end by itself, and the new stretch is joined part-way.
//!
//! **How far back.** The change points are followed back to the first block of the UTC day
//! [`LOOK_BACK_FRAMES`] (7 days) before the day of `f`, never further: before that *base* the
//! stretch on air is simply the one the versions in force there give. So the work for an
//! answer is bounded by the change points of 8 days, whatever the station's age, and the
//! answer is a pure function of the frame and the files (the base depends only on the frame's
//! UTC day; a takeover worked out under one base is never used under another). Every stretch
//! starts at a hard item or at the first item of a log, so the answers under two bases are
//! the same for any stretch that lasts under 7 days.
//!
//! The answer is a pure function of the list, the version files, the index, the skip list and
//! the frame, so a planner started before a publish and one started after agree about every
//! frame after the publish's `from_block` (and before it too, when nothing before it had been
//! asked about differently: `from_block` must lie past anything already rendered).
//!
//! A version whose file cannot be read, or does not hash to its listed fnv, counts as absent
//! (the newest readable one before it is used) and is reported once
//! ([`RenderEvent::LogUnreadable`]). A failed read (not a bad file) is tried again at each
//! [`Planner::refresh`] (a renderer: once per second of block time), and so is a file that is
//! not there at all.
//!
//! What the planner keeps between calls (loaded versions, built stretches, takeover points) is
//! only a cache of the rule. A change keeps what it cannot affect, so that a command or a
//! publish costs a few stretch builds, not the whole chain of change points of the last week:
//!
//! - entries appended to the list, the earliest in force from block `n`: a takeover for change
//!   point `c < n` depends only on entries with `from_block ≤ c`, so it is kept; an answer is
//!   kept for its frames before block `n`; a stretch built for a frame before block `n` is
//!   kept; the rest is dropped;
//! - skips appended, the earliest at frame `s`: a skip changes only a stretch it falls inside
//!   (`from_frame ≤ s`, and an item still sounding at `s`, so `s ≤ to_frame`), so stretch
//!   answers ending before `s`, and takeovers decided from stretches that end before `s`, are
//!   kept;
//! - a new UTC day: takeovers worked out under a base more than a day older, and stretches
//!   built for frames before it, are dropped (they are never asked for again);
//! - anything else (a list or skip list that is not the old one with lines added, a version
//!   read again after a failed read): everything is dropped.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aired_library::Index;
use aired_log::{Log, LogError, Published, in_force, load_version, read_published};
use time::{Date, OffsetDateTime};

use crate::RenderEvent;
use crate::skips::{SKIPS_FILE, Skip, read_skips};
use crate::timeline::{FRAMES_PER_BLOCK, RenderError, Settings, Timeline, cut_short, plays_alike, segment_in};

const FRAMES_PER_SECOND: u64 = 48_000;
const BLOCKS_PER_SECOND: u64 = 100;
/// A UTC day (program frame 0 is a midnight).
pub const FRAMES_PER_DAY: u64 = 86_400 * FRAMES_PER_SECOND;
/// How far back a change point can still be waiting for the stretch on air to end: change
/// points are followed back to the first block of the UTC day this long before the frame's.
pub const LOOK_BACK_FRAMES: u64 = LOOK_BACK_DAYS * FRAMES_PER_DAY;
const BLOCKS_PER_DAY: u64 = 86_400 * BLOCKS_PER_SECOND;
const LOOK_BACK_DAYS: u64 = 7;
/// Stretches built for a frame and kept (see [`Planner::plain`]); cleared when it is reached.
const MEMO_MAX: usize = 4_096;
/// Stretches (and frame runs without one) kept.
const CACHED: usize = 8;

/// A stretch as the rule places it: `tl` holds frames `[from, tl.to_frame)` (`from` is later
/// than `tl.from_frame` only for a stretch joined part-way), built from `logs`.
#[derive(Clone)]
pub(crate) struct Found {
    pub(crate) from: u64,
    pub(crate) tl: Arc<Timeline>,
    pub(crate) logs: Arc<[Arc<Log>]>,
    /// When `tl` was cut short at a hard item of a later version (rule 3): the stretch as its
    /// own versions planned it.
    uncut: Option<Arc<Timeline>>,
}

/// A stretch as it is on air: `timeline` holds frames `[from_frame, to_frame)`.
/// `from_frame` is later than `timeline.from_frame` for a stretch joined part-way (the frames
/// before it belong to the stretch on air before) and where the frames before it are another
/// question (a change point). `to_frame` is earlier than `timeline.to_frame` when the frames
/// after it are asked about afresh (see [`Planner::stretch_holding`]). `logs` are the versions it was built from, so its items can
/// be looked up by id.
#[derive(Clone)]
pub struct Stretch {
    pub from_frame: u64,
    pub to_frame: u64,
    pub timeline: Arc<Timeline>,
    pub logs: Vec<Arc<Log>>,
}

/// What happens at a change point: the stretch on air from it (the one on air just before,
/// perhaps cut short) up to frame `at`, and from `at` on the stretch the versions in force
/// give, holding frames from `join` on (`at`, or earlier when it took over by playing alike).
#[derive(Clone)]
struct Takeover {
    at: u64,
    on_air: Option<Found>,
    join: u64,
    /// The last frame of the stretches this was decided from: a skip at or before it can
    /// change the decision.
    settled: u64,
}

/// The stretch the versions in force at a frame give for it (None: none), without its history.
type Plain = Option<(Arc<Timeline>, Arc<[Arc<Log>]>)>;

/// One answer kept, valid for frames `[lo, hi)`: the stretch holding them, or none. The run
/// never crosses a change point (a version's `from_block`, a UTC midnight).
enum Cached {
    Stretch { lo: u64, hi: u64, found: Found },
    Nothing { lo: u64, hi: u64 },
}

impl Cached {
    fn range(&self) -> (u64, u64) {
        match self {
            Cached::Stretch { lo, hi, .. } | Cached::Nothing { lo, hi } => (*lo, *hi),
        }
    }
}

/// What a state record that appeared since the last look is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    /// A published log version.
    Log,
    Skip,
    Stop,
    Resume,
}

impl RecordKind {
    /// "log", "skip", "stop" or "resume".
    pub fn name(self) -> &'static str {
        match self {
            RecordKind::Log => "log",
            RecordKind::Skip => "skip",
            RecordKind::Stop => "stop",
            RecordKind::Resume => "resume",
        }
    }
}

/// A record read from a state file that was not there at the previous read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewRecord {
    pub kind: RecordKind,
    pub from_block: u64,
    /// The first block whose render it can change: `from_block`, except for a stop or resume,
    /// which can change the fade in the `hard_fade_ms` before it.
    pub changes_from: u64,
}

impl NewRecord {
    pub(crate) fn at(kind: RecordKind, from_block: u64) -> NewRecord {
        NewRecord { kind, from_block, changes_from: from_block }
    }
}

/// The length of a file as `stat` gives it: None when it does not exist.
pub(crate) fn file_len(path: &Path) -> std::io::Result<Option<u64>> {
    match fs::metadata(path) {
        Ok(m) => Ok(Some(m.len())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub struct Planner {
    station_dir: PathBuf,
    state_dir: PathBuf,
    settings: Settings,
    index: Option<Index>,
    list: Vec<Published>,
    /// The list's length when last read (None: not there).
    list_len: Option<u64>,
    list_failing: bool,
    loaded: HashMap<(Date, u32), Arc<Log>>,
    /// Versions that count as absent, and why.
    absent: HashMap<(Date, u32), Absent>,
    skips: Vec<Skip>,
    skips_len: Option<u64>,
    skips_failing: bool,
    cached: Vec<Cached>,
    /// By (base, change point): see the module docs.
    takeovers: HashMap<(u64, u64), Takeover>,
    /// By frame: what [`Planner::plain`] built for it. A new day's base asks for the same
    /// frames again, so its chain costs no stretch builds.
    plain_memo: HashMap<u64, Plain>,
    /// By change point: the stretches built from what is read from it on. Any frame of one
    /// that has the same latest change point gets the same stretch, without building it again.
    built: HashMap<u64, Vec<(Arc<Timeline>, Arc<[Arc<Log>]>)>>,
    /// The base the last answer was worked out under (what is older is pruned when it moves).
    pruned_for: Option<u64>,
    events: Vec<RenderEvent>,
    reported_versions: HashSet<(Date, u32)>,
    reported_unanchored: HashSet<u64>,
    /// The latest block asked about (stamps events a refresh raises).
    at_block: u64,
    /// Records read since [`Planner::take_new_records`] was last called.
    new_records: Vec<NewRecord>,
    /// Stretches built (a test counter).
    builds: u64,
}

impl Planner {
    /// A planner for the station at `station_dir`, with the list, the skip list and the index
    /// read as they are now (see [`Planner::refresh`]). Nothing needs to exist yet: what is
    /// missing is looked for again at each refresh.
    pub fn open(station_dir: &Path, settings: Settings) -> Result<Planner, RenderError> {
        let mut planner = Planner {
            station_dir: station_dir.to_path_buf(),
            state_dir: station_dir.join("state"),
            settings,
            index: None,
            list: Vec::new(),
            list_len: None,
            list_failing: false,
            loaded: HashMap::new(),
            absent: HashMap::new(),
            skips: Vec::new(),
            skips_len: None,
            skips_failing: false,
            cached: Vec::new(),
            takeovers: HashMap::new(),
            plain_memo: HashMap::new(),
            built: HashMap::new(),
            pruned_for: None,
            events: Vec::new(),
            reported_versions: HashSet::new(),
            reported_unanchored: HashSet::new(),
            at_block: 0,
            new_records: Vec::new(),
            builds: 0,
        };
        planner.refresh();
        planner.new_records.clear();
        Ok(planner)
    }

    /// Re-reads the published list (when its length changed), the skip list (when its length
    /// changed) and opens the index if it is not open yet. True when any of them changed.
    pub fn refresh(&mut self) -> bool {
        let block = self.at_block;
        let list = self.refresh_list(block);
        let retried = self.retry_absent();
        let skips = self.refresh_skips(block);
        let index = self.open_index();
        list || retried || skips || index
    }

    /// The stretch holding the first frame of `block`, or None (no log in force, no index yet,
    /// before the first item or past the natural end of the last).
    pub fn stretch_at(&mut self, block: u64) -> Result<Option<Arc<Timeline>>, RenderError> {
        self.stretch_at_frame(block.saturating_mul(FRAMES_PER_BLOCK))
    }

    /// The stretch holding program frame `frame`.
    pub fn stretch_at_frame(&mut self, frame: u64) -> Result<Option<Arc<Timeline>>, RenderError> {
        Ok(self.found_at(frame)?.map(|f| f.tl))
    }

    /// The stretch holding program frame `frame`, with the frames around `frame` it is the
    /// answer for, and the versions it was built from.
    ///
    /// The rule is asked per frame and worked out per change point (a version coming into
    /// force, a UTC midnight: see the module docs), so the answer is given for the frames up
    /// to the next change point only, and from the last one: `from_frame` is not before it
    /// and `to_frame` not after the next. A stretch on air at a change point usually plays
    /// on, so the stretch holding `to_frame` is then the same timeline again, or one that
    /// places the items on air alike (ask, and compare).
    pub fn stretch_holding(&mut self, frame: u64) -> Result<Option<Stretch>, RenderError> {
        Ok(self.held_at(frame)?.map(|(f, lo, hi)| Stretch { from_frame: lo, to_frame: hi, timeline: f.tl, logs: f.logs.to_vec() }))
    }

    /// When no stretch holds `frame`: a later frame such that none holds the frames between
    /// (at least `frame + 1`). None when a stretch holds `frame`.
    pub fn no_stretch_until(&mut self, frame: u64) -> Result<Option<u64>, RenderError> {
        if self.found_at(frame)?.is_some() {
            return Ok(None);
        }
        let hi = self.cached.iter().find_map(|c| match c {
            Cached::Nothing { lo, hi } if *lo <= frame && frame < *hi => Some(*hi),
            _ => None,
        });
        Ok(Some(hi.unwrap_or(0).max(frame.saturating_add(1))))
    }

    /// Why the planner's answers may not be what the engines play by: the published list or
    /// the skip list could not be read at the last refresh, so the one read before (for a new
    /// planner, none) is still in use. None when both were read.
    pub fn unreadable_state(&self) -> Option<&'static str> {
        if self.list_failing {
            Some("the list of published logs cannot be read")
        } else if self.skips_failing {
            Some("the skip list cannot be read")
        } else {
            None
        }
    }

    /// A log version in force at some block of `[from_block, to_block)` that counts as absent
    /// because reading its file failed (an I/O error other than "not found": tried again at
    /// each refresh), so what the engines read of it is not known. Bad versions (fnv or parse)
    /// and versions whose file is not there are passed over, as the engines pass over them.
    ///
    /// Checked at `from_block`, at every list `from_block` inside the range and at every UTC
    /// midnight inside it (where the dates read change): what is in force only changes there.
    pub fn unread_version_in(&mut self, from_block: u64, to_block: u64) -> Option<(Date, u32)> {
        let mut points: Vec<u64> = self.list.iter().map(|p| p.from_block).filter(|&b| b > from_block && b < to_block).collect();
        let day = BLOCKS_PER_SECOND * 86_400;
        points.extend((from_block / day + 1..).map(|d| d * day).take_while(|&b| b < to_block));
        points.push(from_block);
        points.sort_unstable();
        points.dedup();
        for block in points {
            // Loads what is in force there, marking what cannot be read.
            let _ = self.in_force_at(block);
            let dates = window(day_of(block));
            let usable: Vec<Published> = self
                .list
                .iter()
                .filter(|p| dates.contains(&p.date) && !matches!(self.absent.get(&(p.date, p.version)), Some(Absent::Bad | Absent::Missing)))
                .cloned()
                .collect();
            let unread = in_force(&usable, block).into_iter().map(|p| (p.date, p.version)).find(|k| self.absent.get(k) == Some(&Absent::Unread));
            if unread.is_some() {
                return unread;
            }
        }
        None
    }

    /// The log versions the stretch holding `block`'s first frame was built from (by date), so
    /// a caller can look its items up by id. With no stretch there, the versions in force at
    /// `block`.
    pub fn logs_at(&mut self, block: u64) -> Vec<Arc<Log>> {
        match self.found_at(block.saturating_mul(FRAMES_PER_BLOCK)) {
            Ok(Some(found)) => found.logs.to_vec(),
            _ => self.in_force_at(block).into_iter().map(|(_, log)| log).collect(),
        }
    }

    /// Whether an edit is waiting at block `c` (the `from_block` of a listed version):
    /// `Some(frame)` when the versions in force at `c` are not on air until `frame` (rule 3
    /// of the module docs: the stretch on air does not play alike, and plays on to its end or
    /// to the next hard item) **and** they schedule something else, between the start of the
    /// stretch on air and `frame`, than the versions **the stretch on air was built from**.
    /// So an operator's change in that span is not heard where the log shows it; `frame` is
    /// where the versions in force take over.
    ///
    /// The comparison is with what is on air, not with the versions just before `c`: an edit
    /// that waits is still waiting when a later version comes into force that adds nothing
    /// of its own before `frame` (tomorrow's log handed in, a second edit further down), and
    /// the answer at that later `c` says so.
    ///
    /// None when the versions take over at `c` (nothing on air, or they play alike), when
    /// they schedule the same as what is on air up to the takeover, and when `c` is not a
    /// version's `from_block` in force. A pure function of the files and `c`, like every
    /// answer here.
    pub fn edit_waits_until(&mut self, c: u64) -> Result<Option<u64>, RenderError> {
        let start = c.saturating_mul(FRAMES_PER_BLOCK);
        if c == 0 || self.index.is_none() || !self.in_force_at(c).iter().any(|(p, _)| p.from_block == c) {
            return Ok(None);
        }
        self.rule(start)?;
        let base = (c - c % BLOCKS_PER_DAY).saturating_sub(LOOK_BACK_DAYS * BLOCKS_PER_DAY);
        let Some((at, from, on_air)) = self.takeovers.get(&(base, c)).and_then(|t| {
            let s = t.on_air.as_ref()?;
            (t.at > start).then(|| (t.at, s.tl.from_frame, s.logs.clone()))
        }) else {
            return Ok(None);
        };
        let scheduled = |logs: &mut dyn Iterator<Item = &Arc<Log>>| -> Vec<(Date, aired_log::Item)> {
            let mut items: Vec<(Date, aired_log::Item)> = logs
                .flat_map(|log| log.items.iter().map(|i| (log.date, i.clone())))
                .filter(|(_, i)| (from..at).contains(&time_frame(i.time)))
                .collect();
            items.sort_by(|a, b| (a.0, a.1.time, &a.1.id).cmp(&(b.0, b.1.time, &b.1.id)));
            items
        };
        let now = self.in_force_at(c);
        // A date whose log is on air but no longer read (it left the four-date window at a
        // midnight) was not edited: it is left out of the comparison.
        let read: HashSet<Date> = now.iter().map(|(_, log)| log.date).collect();
        let (was, now) = (scheduled(&mut on_air.iter().filter(|l| read.contains(&l.date))), scheduled(&mut now.iter().map(|(_, log)| log)));
        Ok((was != now).then_some(at))
    }

    /// Events since the last call, oldest first.
    pub fn take_events(&mut self) -> Vec<RenderEvent> {
        std::mem::take(&mut self.events)
    }

    /// The list entries and skips read since the last call (not those there when the planner
    /// was opened), oldest first.
    pub fn take_new_records(&mut self) -> Vec<NewRecord> {
        std::mem::take(&mut self.new_records)
    }

    /// How many stretches were built so far (a test hook: what a change costs).
    #[doc(hidden)]
    pub fn stretch_builds(&self) -> u64 {
        self.builds
    }

    /// Drops everything kept between calls (a test hook: the answers must not depend on it).
    #[doc(hidden)]
    pub fn drop_cache(&mut self) {
        self.forget();
    }

    // --- for the renderer ----------------------------------------------------------------

    /// Whether the library index is open (until it is, no stretch is ever found).
    pub fn has_index(&self) -> bool {
        self.index.is_some()
    }

    /// Whether there is anything to play at `block`: a log version in force for its dates, or
    /// a stretch still on air from dates no longer read (it plays to its end).
    pub(crate) fn has_logs(&mut self, block: u64) -> bool {
        !self.in_force_at(block).is_empty() || matches!(self.found_at(block.saturating_mul(FRAMES_PER_BLOCK)), Ok(Some(_)))
    }

    /// Re-reads the list when its length (`stat`) changed. True when it changed; what it can
    /// have affected is dropped from the cache (see the module docs). A list that cannot be
    /// looked at or read keeps the one we have, reported once per outage
    /// ([`RenderEvent::LogListUnreadable`]).
    pub(crate) fn refresh_list(&mut self, block: u64) -> bool {
        self.at_block = block;
        let path = self.state_dir.join(aired_log::LOGS_LIST);
        let read = file_len(&path).and_then(|len| {
            if len == self.list_len {
                return Ok(None);
            }
            read_published(&self.state_dir).map(|list| Some((len, list)))
        });
        let (len, list) = match read {
            Ok(None) => {
                self.list_failing = false;
                return false;
            }
            Ok(Some(found)) => found,
            Err(e) => {
                // The length is not taken, so the next refresh tries again.
                if !self.list_failing {
                    self.list_failing = true;
                    self.events.push(RenderEvent::LogListUnreadable { block, reason: e.to_string() });
                }
                return false;
            }
        };
        self.list_failing = false;
        self.list_len = len;
        if list == self.list {
            return false;
        }
        let old = std::mem::replace(&mut self.list, list);
        if self.list.starts_with(&old) {
            let added = &self.list[old.len()..];
            self.new_records.extend(added.iter().map(|p| NewRecord::at(RecordKind::Log, p.from_block)));
            let n = added.iter().map(|p| p.from_block).min().unwrap_or(u64::MAX);
            self.forget_from_list(n);
        } else {
            let added = self.list.iter().filter(|p| !old.contains(p));
            self.new_records.extend(added.map(|p| NewRecord::at(RecordKind::Log, p.from_block)));
            self.forget();
        }
        true
    }

    /// Tries again the versions whose read failed or whose file was not there (not those that
    /// were bad). True when one loaded now (every cached answer is then dropped).
    pub(crate) fn retry_absent(&mut self) -> bool {
        let mut changed = false;
        let retry: Vec<(Date, u32)> = self.absent.iter().filter(|(_, why)| **why != Absent::Bad).map(|(k, _)| *k).collect();
        for key in retry {
            let Some(p) = self.list.iter().find(|p| (p.date, p.version) == key).cloned() else {
                continue;
            };
            if let Ok(log) = load_version(&self.state_dir, &p) {
                self.absent.remove(&key);
                self.loaded.insert(key, Arc::new(log));
                changed = true;
            }
        }
        if changed {
            self.forget();
        }
        changed
    }

    /// Re-reads the skip list when its length (`stat`) changed. True when it changed; what it
    /// can have affected is dropped from the cache.
    pub(crate) fn refresh_skips(&mut self, block: u64) -> bool {
        let read = file_len(&self.state_dir.join(SKIPS_FILE)).and_then(|len| {
            if len == self.skips_len {
                return Ok(None);
            }
            read_skips(&self.state_dir).map(|skips| Some((len, skips)))
        });
        // A failed read keeps the list (and its length) as it was, so the next refresh tries
        // again: a list read as empty would let the engines disagree.
        let (len, skips) = match read {
            Ok(None) => {
                self.skips_failing = false;
                return false;
            }
            Ok(Some(found)) => found,
            Err(e) => {
                if !self.skips_failing {
                    self.skips_failing = true;
                    self.events.push(RenderEvent::SkipsUnreadable { block, reason: e.to_string() });
                }
                return false;
            }
        };
        self.skips_len = len;
        self.skips_failing = false;
        if skips == self.skips {
            return false;
        }
        let old = std::mem::replace(&mut self.skips, skips);
        if self.skips.starts_with(&old) {
            let added = &self.skips[old.len()..];
            self.new_records.extend(added.iter().map(|s| NewRecord::at(RecordKind::Skip, s.from_block)));
            let s = added.iter().map(|s| s.from_block).min().unwrap_or(u64::MAX);
            self.forget_from_frame(s.saturating_mul(FRAMES_PER_BLOCK));
        } else {
            let added = self.skips.iter().filter(|s| !old.contains(s));
            self.new_records.extend(added.map(|s| NewRecord::at(RecordKind::Skip, s.from_block)));
            self.forget();
        }
        true
    }

    /// Opens the index read-only if it is not open yet. True when it was opened now.
    pub(crate) fn open_index(&mut self) -> bool {
        if self.index.is_some() {
            return false;
        }
        self.index = Index::open_ro(&self.station_dir).ok();
        self.index.is_some()
    }

    /// The stretch holding frame `f` by the rule, from the cache when it holds the answer.
    pub(crate) fn found_at(&mut self, f: u64) -> Result<Option<Found>, RenderError> {
        Ok(self.held_at(f)?.map(|(found, _, _)| found))
    }

    /// [`Planner::found_at`], with the frames `[lo, hi)` around `f` the answer holds for.
    fn held_at(&mut self, f: u64) -> Result<Option<(Found, u64, u64)>, RenderError> {
        self.at_block = f / FRAMES_PER_BLOCK;
        let hit = self.cached.iter().position(|c| {
            let (lo, hi) = c.range();
            lo <= f && f < hi
        });
        if let Some(i) = hit {
            let c = self.cached.remove(i);
            let answer = match &c {
                Cached::Stretch { lo, hi, found } => Some((found.clone(), *lo, *hi)),
                Cached::Nothing { .. } => None,
            };
            self.cached.push(c);
            return Ok(answer);
        }
        if self.index.is_none() {
            return Ok(None);
        }
        let answer = self.rule(f)?;
        let since = self.change_at(f).saturating_mul(FRAMES_PER_BLOCK);
        let until = self.next_change_after(f);
        let entry = match &answer {
            Some(found) => {
                if !found.tl.hard_anchor && self.reported_unanchored.insert(found.tl.from_frame) {
                    self.events.push(RenderEvent::NoHardAnchor { block: found.tl.from_frame / FRAMES_PER_BLOCK });
                }
                Cached::Stretch { lo: found.from.max(since), hi: found.tl.to_frame.min(until), found: found.clone() }
            }
            None => Cached::Nothing { lo: f, hi: self.nothing_until(f).min(until) },
        };
        let (lo, hi) = entry.range();
        if self.cached.len() == CACHED {
            self.cached.remove(0);
        }
        self.cached.push(entry);
        Ok(answer.map(|found| (found, lo, hi)))
    }

    // --- the rule --------------------------------------------------------------------------

    fn rule(&mut self, f: u64) -> Result<Option<Found>, RenderError> {
        let b = f / FRAMES_PER_BLOCK;
        let base = (b - b % BLOCKS_PER_DAY).saturating_sub(LOOK_BACK_DAYS * BLOCKS_PER_DAY);
        self.prune(base);
        // Walk back through the change points whose takeover is not known yet, then work
        // them out oldest first: each needs the stretch on air just before it.
        let mut chain = Vec::new();
        let mut governing: Option<Takeover> = None;
        let mut x = f;
        loop {
            let c = self.change_at(x);
            if c <= base {
                break;
            }
            if let Some(t) = self.takeovers.get(&(base, c)) {
                governing = Some(t.clone());
                break;
            }
            chain.push(c);
            // `c > base ≥ 0`, and the change point found from here is before `c`.
            x = c.saturating_mul(FRAMES_PER_BLOCK) - 1;
        }
        for &c in chain.iter().rev() {
            let start = c.saturating_mul(FRAMES_PER_BLOCK);
            let on_air = self.governed(start - 1, governing.as_ref())?;
            let t = self.take_over(start, on_air)?;
            self.takeovers.insert((base, c), t.clone());
            governing = Some(t);
        }
        self.governed(f, governing.as_ref())
    }

    /// The stretch holding `x`, given the takeover of the latest change point at or before it.
    fn governed(&mut self, x: u64, t: Option<&Takeover>) -> Result<Option<Found>, RenderError> {
        match t {
            Some(t) if x < t.at => Ok(t.on_air.clone()),
            Some(t) => self.plain(x, t.join),
            None => self.plain(x, 0),
        }
    }

    /// What happens at the change point whose first frame is `start`, given the stretch on
    /// air just before it: rules 1 to 3 of the module docs.
    fn take_over(&mut self, start: u64, on_air: Option<Found>) -> Result<Takeover, RenderError> {
        let Some(s) = on_air else {
            return Ok(Takeover { at: start, on_air: None, join: start, settled: start });
        };
        if s.tl.to_frame <= start {
            // It ends here by itself: nothing to decide.
            return Ok(Takeover { at: start, on_air: Some(s), join: start, settled: start });
        }
        let next = self.plain(start, 0)?;
        let settled = s.uncut.as_ref().unwrap_or(&s.tl).to_frame.max(next.as_ref().map_or(0, |n| n.tl.to_frame));
        if next.as_ref().is_some_and(|n| plays_alike(&s.tl, &n.tl, start)) {
            return Ok(Takeover { at: start, join: s.from, on_air: Some(s), settled });
        }
        let fade = u64::from(self.settings.hard_fade_ms) * (FRAMES_PER_SECOND / 1_000);
        if s.uncut.is_some() && s.tl.to_frame.saturating_sub(fade) < start {
            // Cut by an earlier change point, and the fade has begun: it ends as it is.
            let at = s.tl.to_frame;
            return Ok(Takeover { at, join: at, on_air: Some(s), settled });
        }
        let whole = s.uncut.clone().unwrap_or_else(|| s.tl.clone());
        let hard = self.next_hard(start).filter(|h| *h < whole.to_frame);
        let s = match hard {
            Some(h) => Found { tl: Arc::new(cut_short(&whole, h, start, &self.settings)), uncut: Some(whole), ..s },
            None => Found { tl: whole, uncut: None, ..s },
        };
        let at = s.tl.to_frame;
        Ok(Takeover { at, join: at, on_air: Some(s), settled })
    }

    /// The frame of the first hard item (or first item of a log with none) at or after frame
    /// `start`, in the versions in force at its block.
    fn next_hard(&mut self, start: u64) -> Option<u64> {
        let logs = self.in_force_at(start / FRAMES_PER_BLOCK);
        logs.iter().flat_map(|(_, l)| l.fixed_starts()).map(|i| time_frame(i.time)).filter(|h| *h >= start).min()
    }

    /// The first frame after `f` at which what is read changes: the next UTC midnight, or the
    /// `from_block` of a listed version (of any date), whichever is first.
    fn next_change_after(&self, f: u64) -> u64 {
        let midnight = (f - f % FRAMES_PER_DAY).saturating_add(FRAMES_PER_DAY);
        let listed = self.list.iter().map(|p| p.from_block.saturating_mul(FRAMES_PER_BLOCK)).filter(|c| *c > f).min();
        listed.map_or(midnight, |c| c.min(midnight))
    }

    /// The latest block at or before `x`'s at which what is read for it changed: the highest
    /// `from_block` among the versions in force, or the first block of `x`'s UTC day (the
    /// dates read change there), whichever is later.
    fn change_at(&mut self, x: u64) -> u64 {
        let b = x / FRAMES_PER_BLOCK;
        let version = self.in_force_at(b).iter().map(|(p, _)| p.from_block).max().unwrap_or(0);
        version.max(b - b % BLOCKS_PER_DAY)
    }

    /// Drops what an answer under `base` can no longer need: takeovers of bases more than a
    /// day away, stretches built for frames before the base of the day before (frames either
    /// side of a midnight are asked for in turn, so yesterday's base stays) or more than two
    /// days after this base's day, and loaded versions of dates far from it.
    fn prune(&mut self, base: u64) {
        if self.pruned_for == Some(base) {
            return;
        }
        self.pruned_for = Some(base);
        let keep_from = base.saturating_sub(BLOCKS_PER_DAY);
        let keep_to = base.saturating_add((LOOK_BACK_DAYS + 3) * BLOCKS_PER_DAY);
        self.takeovers.retain(|&(b, _), _| b.abs_diff(base) <= BLOCKS_PER_DAY);
        let frames = keep_from.saturating_mul(FRAMES_PER_BLOCK)..keep_to.saturating_mul(FRAMES_PER_BLOCK);
        self.plain_memo.retain(|x, _| frames.contains(x));
        self.built.retain(|c, _| (keep_from..keep_to).contains(c));
        // Keep the versions of dates the chain can read in memory, not every day ever played.
        let day = day_of(base.saturating_add(LOOK_BACK_DAYS * BLOCKS_PER_DAY));
        self.loaded.retain(|(d, _), _| (*d - day).whole_days().abs() <= 9);
    }

    /// The stretch the versions in force at `x` give for it, holding frames from `not_before`
    /// on.
    ///
    /// The stretch itself depends only on `x` and the files, so it is kept by `x`
    /// (`plain_memo`): the chain of a new day's base asks for the frames just before the same
    /// change points again.
    fn plain(&mut self, x: u64, not_before: u64) -> Result<Option<Found>, RenderError> {
        let plain = match self.plain_memo.get(&x) {
            Some(kept) => kept.clone(),
            None => {
                let c = self.change_at(x);
                let holds = |(tl, _): &&(Arc<Timeline>, Arc<[Arc<Log>]>)| tl.from_frame <= x && x < tl.to_frame;
                let built = match self.built.get(&c).and_then(|v| v.iter().find(holds)) {
                    Some(kept) => Some(kept.clone()),
                    None => {
                        let built = self.build(x)?;
                        if let Some(b) = &built {
                            self.built.entry(c).or_default().push(b.clone());
                        }
                        built
                    }
                };
                if self.plain_memo.len() >= MEMO_MAX {
                    self.plain_memo.clear();
                    self.built.clear();
                }
                self.plain_memo.insert(x, built.clone());
                built
            }
        };
        Ok(plain.map(|(tl, logs)| Found { from: tl.from_frame.max(not_before), tl, logs, uncut: None }))
    }

    /// The stretch the versions in force at `x` give for it, built.
    fn build(&mut self, x: u64) -> Result<Plain, RenderError> {
        let logs: Vec<Arc<Log>> = self.in_force_at(x / FRAMES_PER_BLOCK).into_iter().map(|(_, l)| l).collect();
        if first_frame(&logs).is_none_or(|first| x < first) {
            return Ok(None);
        }
        let Some(index) = &self.index else {
            return Ok(None);
        };
        let refs: Vec<&Log> = logs.iter().map(|l| &**l).collect();
        self.builds += 1;
        let Some(tl) = segment_in(x, &refs, index, &self.skips, &self.settings)? else {
            return Ok(None);
        };
        Ok(Some((Arc::new(sorted(tl)), logs.into())))
    }

    /// Where a run of frames without a stretch, found at `f`, ends at the latest: the next
    /// change of versions for its dates, the next UTC midnight, or the first item.
    fn nothing_until(&mut self, f: u64) -> u64 {
        let block = f / FRAMES_PER_BLOCK;
        let day = day_of(block);
        let dates = window(day);
        let next_change = self
            .list
            .iter()
            .filter(|p| dates.contains(&p.date))
            .map(|p| p.from_block.saturating_mul(FRAMES_PER_BLOCK))
            .filter(|&c| c > f)
            .min()
            .unwrap_or(u64::MAX);
        let midnight = day.next_day().map_or(u64::MAX, |d| {
            let s = d.midnight().assume_utc().unix_timestamp();
            u64::try_from(s).unwrap_or(0).saturating_mul(FRAMES_PER_SECOND)
        });
        let logs: Vec<Arc<Log>> = self.in_force_at(block).into_iter().map(|(_, l)| l).collect();
        let first = first_frame(&logs).filter(|&first| first > f).unwrap_or(u64::MAX);
        next_change.min(midnight).min(first)
    }

    /// The versions in force at `block` for its dates, loaded; a version that cannot be loaded
    /// counts as absent (reported once) and the one before it is used.
    fn in_force_at(&mut self, block: u64) -> Vec<(Published, Arc<Log>)> {
        let dates = window(day_of(block));
        'again: loop {
            let usable: Vec<Published> = self
                .list
                .iter()
                .filter(|p| dates.contains(&p.date) && !self.absent.contains_key(&(p.date, p.version)))
                .cloned()
                .collect();
            let mut out = Vec::new();
            for p in in_force(&usable, block) {
                let key = (p.date, p.version);
                let log = match self.loaded.get(&key) {
                    Some(log) => log.clone(),
                    None => match load_version(&self.state_dir, &p) {
                        Ok(log) => {
                            let log = Arc::new(log);
                            self.loaded.insert(key, log.clone());
                            log
                        }
                        Err(e) => {
                            // Nothing cached was built from it (it was never loaded), so the
                            // cache stays valid.
                            let why = match e {
                                LogError::Io(_) => Absent::Unread,
                                LogError::NotFound(_) => Absent::Missing,
                                _ => Absent::Bad,
                            };
                            self.absent.insert(key, why);
                            if self.reported_versions.insert(key) {
                                let (log_date, version, reason) = (p.date, p.version, e.to_string());
                                self.events.push(RenderEvent::LogUnreadable { block, log_date, version, reason });
                            }
                            continue 'again;
                        }
                    },
                };
                out.push((p, log));
            }
            return out;
        }
    }

    fn forget(&mut self) {
        self.cached.clear();
        self.takeovers.clear();
        self.plain_memo.clear();
        self.built.clear();
    }

    /// Drops what list entries in force from block `n` on can change (see the module docs).
    fn forget_from_list(&mut self, n: u64) {
        let nf = n.saturating_mul(FRAMES_PER_BLOCK);
        self.takeovers.retain(|&(_, c), _| c < n);
        self.plain_memo.retain(|&x, _| x < nf);
        self.built.retain(|&c, _| c < n);
        self.cached.retain_mut(|c| match c {
            Cached::Stretch { lo, hi, .. } | Cached::Nothing { lo, hi } => {
                *hi = (*hi).min(nf);
                *lo < *hi
            }
        });
    }

    /// Drops what skips at program frame `s` or later can change (see the module docs).
    fn forget_from_frame(&mut self, s: u64) {
        self.takeovers.retain(|_, t| t.settled < s);
        self.plain_memo.retain(|&x, kept| match kept {
            Some((tl, _)) => tl.to_frame < s,
            None => x < s,
        });
        for v in self.built.values_mut() {
            v.retain(|(tl, _)| tl.to_frame < s);
        }
        self.cached.retain(|c| match c {
            Cached::Stretch { found, .. } => found.uncut.as_ref().unwrap_or(&found.tl).to_frame < s,
            Cached::Nothing { hi, .. } => *hi < s,
        });
    }
}

/// Why a listed version counts as absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Absent {
    /// Its file does not parse or does not hash to its listed fnv (not tried again).
    Bad,
    /// Its file is not there (tried again at each refresh).
    Missing,
    /// Reading its file failed otherwise (tried again at each refresh).
    Unread,
}

/// The UTC date of a block.
pub(crate) fn day_of(block: u64) -> Date {
    let seconds = i64::try_from(block / BLOCKS_PER_SECOND).unwrap_or(i64::MAX);
    OffsetDateTime::from_unix_timestamp(seconds).map_or(Date::MAX, |t| t.date())
}

/// The dates whose logs a block of `day` reads: from the day before to two days after (every
/// log that can hold an item scheduled on `day` or the day after it; see the module docs).
fn window(day: Date) -> Vec<Date> {
    (-1..=2).filter_map(|k| day.checked_add(time::Duration::days(k))).collect()
}

/// The earliest item frame of the logs.
fn first_frame(logs: &[Arc<Log>]) -> Option<u64> {
    logs.iter().flat_map(|l| l.items.iter()).map(|i| time_frame(i.time)).min()
}

/// The program frame of an instant (0 before 1970), as the timeline counts it.
fn time_frame(t: OffsetDateTime) -> u64 {
    let ns = u128::try_from(t.unix_timestamp_nanos()).unwrap_or(0);
    u64::try_from(ns * u128::from(FRAMES_PER_SECOND) / 1_000_000_000).unwrap_or(u64::MAX)
}

/// A timeline with its items in mix order: (start frame, item id).
fn sorted(mut tl: Timeline) -> Timeline {
    tl.placed.sort_by(|a, b| (a.start_frame, &a.item_id).cmp(&(b.start_frame, &b.item_id)));
    tl
}
