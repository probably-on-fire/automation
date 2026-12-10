//! Which stretch holds a block, under the published log versions in force: the one rule the
//! renderer plays by and the supervisor reads what is (and was) on air with.
//!
//! Engines read logs only as published versions (`state/logs.jsonl`, see
//! [`aired_log::publish`]). The logs for block `b` are, for each UTC date D − 1, D and D + 1
//! (D being `b`'s date), the version of that date in force at `b` ([`aired_log::in_force`]).
//! A *stretch* (a [`Timeline`] segment) runs from one hard item to the next.
//!
//! **The takeover rule.** A newly published version never changes a stretch already on air.
//! Let `c` be the latest block at or before frame `f`'s block at which the versions in force
//! changed (the highest `from_block` among them). The stretch on air just before `c` (the one
//! the rule gives for frame `c × 480 − 1`) plays to its end `T`; nothing on air there gives
//! `T = c × 480`. Then:
//!
//! - `f < T`: `f` is in that stretch, built from the versions it started with;
//! - `f ≥ T`: `f` is in the stretch the versions in force at `f` give for it. When its anchor
//!   is before `T` (the new log moved a timed event earlier), it is joined part-way: it holds
//!   frames only from `T` on.
//!
//! So a new version is first heard at the first block after the stretch on air ends, usually
//! at the old log's next hard item. A change point more than [`LOOK_BACK_FRAMES`] (7 days)
//! before `f` counts as taken over at its own `from_block` (no stretch lasts that long:
//! a log's items lie within a day of its date).
//!
//! The answer is a pure function of the list, the version files, the index, the skip list and
//! the frame, so a planner started before a publish and one started after agree about every
//! frame after the publish's `from_block` (and before it too, when nothing before it had been
//! asked about differently: `from_block` must lie past anything already rendered).
//!
//! A version whose file cannot be read, or does not hash to its listed fnv, counts as absent
//! (the newest readable one before it is used) and is reported once
//! ([`RenderEvent::LogUnreadable`]). A failed read (not a bad file) is tried again at each
//! [`Planner::refresh`].
//!
//! What the planner keeps between calls (loaded versions, built stretches, takeover points) is
//! only a cache of the rule, dropped whenever the list, the skip list or the index changes.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aired_library::Index;
use aired_log::{Log, LogError, Published, in_force, load_version, read_published};
use time::{Date, OffsetDateTime};

use crate::RenderEvent;
use crate::skips::{SKIPS_FILE, Skip, read_skips};
use crate::timeline::{FRAMES_PER_BLOCK, RenderError, Settings, Timeline, segment_in};

const FRAMES_PER_SECOND: u64 = 48_000;
const BLOCKS_PER_SECOND: u64 = 100;
/// How far back a change of versions can still be waiting for the stretch on air to end.
pub const LOOK_BACK_FRAMES: u64 = 7 * 86_400 * FRAMES_PER_SECOND;
/// Stretches (and frame runs without one) kept.
const CACHED: usize = 8;

/// A stretch as the rule places it: `tl` holds frames `[from, tl.to_frame)` (`from` is later
/// than `tl.from_frame` only for a stretch joined part-way), built from `logs`.
#[derive(Clone)]
pub(crate) struct Found {
    pub(crate) from: u64,
    pub(crate) tl: Arc<Timeline>,
    pub(crate) logs: Arc<[Arc<Log>]>,
}

/// What happens at a change point: the stretch on air just before it, and where it ends.
#[derive(Clone)]
struct Takeover {
    at: u64,
    on_air: Option<Found>,
}

/// One answer kept, valid for frames of `day` (the UTC date of the frame asked) in
/// `[found.from, found.tl.to_frame)`, or with no stretch in `[lo, hi)`.
enum Cached {
    Stretch { day: Date, found: Found },
    Nothing { day: Date, lo: u64, hi: u64 },
}

pub struct Planner {
    station_dir: PathBuf,
    state_dir: PathBuf,
    settings: Settings,
    index: Option<Index>,
    list: Vec<Published>,
    /// The list's length when last read (None: not there).
    list_len: Option<u64>,
    loaded: HashMap<(Date, u32), Arc<Log>>,
    /// Versions that count as absent; true when the read failed (tried again at a refresh)
    /// rather than the file being bad.
    absent: HashMap<(Date, u32), bool>,
    skips: Vec<Skip>,
    skips_len: Option<u64>,
    skips_failing: bool,
    cached: Vec<Cached>,
    takeovers: HashMap<u64, Takeover>,
    events: Vec<RenderEvent>,
    reported_versions: HashSet<(Date, u32)>,
    reported_unanchored: HashSet<u64>,
    /// The latest block asked about (stamps events a refresh raises).
    at_block: u64,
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
            loaded: HashMap::new(),
            absent: HashMap::new(),
            skips: Vec::new(),
            skips_len: None,
            skips_failing: false,
            cached: Vec::new(),
            takeovers: HashMap::new(),
            events: Vec::new(),
            reported_versions: HashSet::new(),
            reported_unanchored: HashSet::new(),
            at_block: 0,
        };
        planner.refresh();
        Ok(planner)
    }

    /// Re-reads the published list (when its length changed), the skip list (when its length
    /// changed) and opens the index if it is not open yet. True when any of them changed.
    pub fn refresh(&mut self) -> bool {
        let block = self.at_block;
        let list = self.refresh_list(block);
        let skips = self.refresh_skips(block);
        let index = self.open_index();
        list || skips || index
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

    /// The log versions the stretch holding `block`'s first frame was built from (by date), so
    /// a caller can look its items up by id. With no stretch there, the versions in force at
    /// `block`.
    pub fn logs_at(&mut self, block: u64) -> Vec<Arc<Log>> {
        match self.found_at(block.saturating_mul(FRAMES_PER_BLOCK)) {
            Ok(Some(found)) => found.logs.to_vec(),
            _ => self.in_force_at(block).into_iter().map(|(_, log)| log).collect(),
        }
    }

    /// Events since the last call, oldest first.
    pub fn take_events(&mut self) -> Vec<RenderEvent> {
        std::mem::take(&mut self.events)
    }

    // --- for the renderer ----------------------------------------------------------------

    pub(crate) fn has_index(&self) -> bool {
        self.index.is_some()
    }

    /// Whether any log version is in force for `block`'s dates.
    pub(crate) fn has_logs(&mut self, block: u64) -> bool {
        !self.in_force_at(block).is_empty()
    }

    /// Re-reads the list when its length changed, and retries versions whose read failed.
    /// True when what is in force may have changed (every cached answer is then dropped).
    pub(crate) fn refresh_list(&mut self, block: u64) -> bool {
        self.at_block = block;
        let mut changed = false;
        let len = fs::metadata(self.state_dir.join(aired_log::LOGS_LIST)).ok().map(|m| m.len());
        if len != self.list_len {
            // A list that cannot be read keeps the one we have (and its length, so the next
            // refresh tries again).
            if let Ok(list) = read_published(&self.state_dir) {
                self.list_len = len;
                changed = list != self.list;
                self.list = list;
            }
        }
        let retry: Vec<(Date, u32)> = self.absent.iter().filter(|(_, io)| **io).map(|(k, _)| *k).collect();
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
            // Keep the versions of dates near the block in memory, not every day ever played.
            let day = day_of(block);
            self.loaded.retain(|(d, _), _| (*d - day).whole_days().abs() <= 8);
        }
        changed
    }

    /// Re-reads the skip list when its length changed. True when it changed.
    pub(crate) fn refresh_skips(&mut self, block: u64) -> bool {
        let len = fs::metadata(self.state_dir.join(SKIPS_FILE)).ok().map(|m| m.len());
        if len == self.skips_len {
            return false;
        }
        // A failed read keeps the list (and its length) as it was, so the next refresh tries
        // again: a list read as empty would let the engines disagree.
        match read_skips(&self.state_dir) {
            Ok(skips) => {
                self.skips_len = len;
                self.skips = skips;
                self.skips_failing = false;
                self.forget();
                true
            }
            Err(e) => {
                if !self.skips_failing {
                    self.skips_failing = true;
                    self.events.push(RenderEvent::SkipsUnreadable { block, reason: e.to_string() });
                }
                false
            }
        }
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
        self.at_block = f / FRAMES_PER_BLOCK;
        let day = day_of(f / FRAMES_PER_BLOCK);
        let hit = self.cached.iter().position(|c| match c {
            Cached::Stretch { day: d, found } => *d == day && found.from <= f && f < found.tl.to_frame,
            Cached::Nothing { day: d, lo, hi } => *d == day && *lo <= f && f < *hi,
        });
        if let Some(i) = hit {
            let c = self.cached.remove(i);
            let answer = match &c {
                Cached::Stretch { found, .. } => Some(found.clone()),
                Cached::Nothing { .. } => None,
            };
            self.cached.push(c);
            return Ok(answer);
        }
        if self.index.is_none() {
            return Ok(None);
        }
        let answer = self.rule(f)?;
        let entry = match &answer {
            Some(found) => Cached::Stretch { day, found: found.clone() },
            None => Cached::Nothing { day, lo: f, hi: self.nothing_until(f) },
        };
        if self.cached.len() == CACHED {
            self.cached.remove(0);
        }
        self.cached.push(entry);
        Ok(answer)
    }

    // --- the rule --------------------------------------------------------------------------

    fn rule(&mut self, f: u64) -> Result<Option<Found>, RenderError> {
        // Walk back through the change points whose takeover is not known yet, then work
        // them out oldest first: each needs the stretch on air just before it.
        let mut chain = Vec::new();
        let mut governing: Option<Takeover> = None;
        let mut x = f;
        while let Some(c) = self.latest_change(x) {
            if let Some(t) = self.takeovers.get(&c) {
                governing = Some(t.clone());
                break;
            }
            chain.push(c);
            if c == 0 {
                break;
            }
            x = c.saturating_mul(FRAMES_PER_BLOCK) - 1;
        }
        for &c in chain.iter().rev() {
            let start = c.saturating_mul(FRAMES_PER_BLOCK);
            let on_air = if c == 0 { None } else { self.governed(start - 1, governing.as_ref())? };
            let at = on_air.as_ref().map_or(start, |o| o.tl.to_frame);
            let t = Takeover { at, on_air };
            self.takeovers.insert(c, t.clone());
            governing = Some(t);
        }
        self.governed(f, governing.as_ref())
    }

    /// The stretch holding `x`, given the takeover of the latest change point at or before it.
    fn governed(&mut self, x: u64, t: Option<&Takeover>) -> Result<Option<Found>, RenderError> {
        match t {
            Some(t) if x < t.at => Ok(t.on_air.clone()),
            Some(t) => self.plain(x, t.at),
            None => self.plain(x, 0),
        }
    }

    /// The latest block at or before `x`'s at which the versions in force changed: the highest
    /// `from_block` among them. None when none is in force, or that change is too old to be
    /// waiting still.
    fn latest_change(&mut self, x: u64) -> Option<u64> {
        let c = self.in_force_at(x / FRAMES_PER_BLOCK).iter().map(|(p, _)| p.from_block).max()?;
        let too_old = c.saturating_mul(FRAMES_PER_BLOCK).saturating_add(LOOK_BACK_FRAMES) < x;
        (!too_old).then_some(c)
    }

    /// The stretch the versions in force at `x` give for it, holding frames from `not_before`
    /// on.
    fn plain(&mut self, x: u64, not_before: u64) -> Result<Option<Found>, RenderError> {
        let logs: Vec<Arc<Log>> = self.in_force_at(x / FRAMES_PER_BLOCK).into_iter().map(|(_, l)| l).collect();
        if first_frame(&logs).is_none_or(|first| x < first) {
            return Ok(None);
        }
        let Some(index) = &self.index else {
            return Ok(None);
        };
        let refs: Vec<&Log> = logs.iter().map(|l| &**l).collect();
        let Some(tl) = segment_in(x, &refs, index, &self.skips, &self.settings)? else {
            return Ok(None);
        };
        if !tl.hard_anchor && self.reported_unanchored.insert(tl.from_frame) {
            self.events.push(RenderEvent::NoHardAnchor { block: tl.from_frame / FRAMES_PER_BLOCK });
        }
        let from = tl.from_frame.max(not_before);
        Ok(Some(Found { from, tl: Arc::new(sorted(tl)), logs: logs.into() }))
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
                            self.absent.insert(key, matches!(e, LogError::Io(_)));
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
    }
}

/// The UTC date of a block.
pub(crate) fn day_of(block: u64) -> Date {
    let seconds = i64::try_from(block / BLOCKS_PER_SECOND).unwrap_or(i64::MAX);
    OffsetDateTime::from_unix_timestamp(seconds).map_or(Date::MAX, |t| t.date())
}

/// The dates whose logs a block of `day` reads: the day before, the day, the day after.
fn window(day: Date) -> Vec<Date> {
    [day.previous_day(), Some(day), day.next_day()].into_iter().flatten().collect()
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
