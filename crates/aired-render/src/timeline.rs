//! The timeline of one segment: which item plays from which file frame, at which program frame
//! and gain.
//!
//! A segment runs from a hard item (its *anchor*) to the next hard item (its *closing* item) or,
//! when none follows, to the natural end of the last loaded log. [`segment_containing`] (and
//! [`segment_for`]) is a pure function of its arguments: the same logs, index answers, skips
//! and settings give the identical [`Timeline`] whichever frame of the segment it is asked
//! for, whenever and however often. Nothing here reads a clock or the files on disk.
//!
//! Units: a *program frame* is Unix time × 48 000. Block `k` starts at program frame `k × 480`.
//!
//! How a segment is built, in order:
//!
//! 1. Every item is resolved once, against the index as of the anchor's time − 60 s. An item
//!    with no row then, or whose row then is rejected (removed included), is *missing*; the
//!    fill category is read as of the same instant. Files on disk are not looked at: whether a
//!    file still matches its row is the renderer's business when it opens it.
//! 2. The chain is walked item by item ([`Segment::simulate`]). The first item starts at its own
//!    scheduled frame; each next item starts where the one before reaches its segue point
//!    (`segue_at` for [`Segue::Cue`], `cue_out` for [`Segue::Cut`]). Commands take no time and
//!    are neither placed nor dropped. A missing item gets one stand-in from the fill chooser,
//!    or is dropped (`Missing`) when the fill category is empty. A soft item reached more than
//!    the tolerance early gets fill before it (step 4's loop, aimed at its time); it never
//!    starts before its time. Reached more than the tolerance late, the items after the one
//!    playing at its time are dropped (`SoftOverrun`) and it starts when that item reaches its
//!    segue point.
//! 3. Landing on the closing item at frame H ([`Segment::land`]): while the chain ends more
//!    than the tolerance after H, the latest droppable item is dropped and the chain re-walked.
//!    A drop that does not move the chain's end earlier (the item lies before a soft item that
//!    waits for its time, say) is undone and the next one tried.
//! 4. Fill: while the chain ends more than the tolerance before H, the fill file whose advance
//!    best fits the gap is appended (the longest that fits; equal lengths go to the first in
//!    the chooser's rotation). When none fits, the shortest is appended and the loop stops.
//! 5. Everything still sounding at H is cut there with the hard fade (outcome `Cut`); an item
//!    that would only start at or after H is dropped (`HardOverrun`).
//! 6. Skips, in order of their block, each judged against the timeline with the skips before
//!    it applied. A skip whose item is not placed there, or has ended by the skip's frame, is
//!    ignored. At or before the item's start, the item is dropped (`Skipped`); before its segue
//!    point, it ends with a 20 ms fade at the skip's frame and the rest re-chains from there;
//!    later, only its tail is cut and nothing moves. When something moves, steps 3–5 run again
//!    for the items after it. What started before the skip's frame (including which items were
//!    dropped to land) is kept exactly as it was, because it has already played.
//!
//! The fill chooser: the fill category's ok rows whose file checks out and whose advance is
//! more than zero, in path order. Its cursor starts at `seed mod count`, where `seed` is
//! FNV-1a 64 over the anchor's log date as `YYYY-MM-DD` followed by the 8 little-endian bytes
//! of the anchor's scheduled program frame (nothing about the closing item). Every pick
//! scans the files in rotation from the cursor, skipping the previous pick when there is more
//! than one file; a stand-in takes the first file of the scan, a fill takes the best fit as
//! above; then the cursor moves to the file after the one picked. Picks are made in timeline
//! order, and each walk of the chain starts a fresh chooser, so a re-walk picks alike.

use std::collections::BTreeSet;
use std::fmt;

use aired_library::{Index, IndexError, Row, Status};
use aired_log::{Item, Kind, Log, Segue, Timing};
use aired_media::play_gain;
use time::Date;

use crate::skips::Skip;

/// 10 ms of 48 kHz audio.
pub const FRAMES_PER_BLOCK: u64 = 480;
const FRAMES_PER_SECOND: u128 = 48_000;
const FRAMES_PER_MS: u64 = 48;
/// A segment's rows are looked up as of its anchor's time minus this.
const AS_OF_MARGIN_NS: i128 = 60_000_000_000;
/// The fade that ends a skipped item.
const SKIP_FADE_FRAMES: u64 = 20 * FRAMES_PER_MS;
/// Fill added to one segment stops here, whatever is left of the gap.
const MAX_FILL_ITEMS: usize = 10_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// The loudness every file is evened out to.
    pub target_lufs: f64,
    /// The fade that cuts whatever is still sounding at a hard item.
    pub hard_fade_ms: u32,
    /// How early or late a timed item may be reached before fill is added or items dropped.
    pub tolerance_ms: u32,
    /// The category stand-ins and fill come from.
    pub fill_category: String,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            target_lufs: -18.0,
            hard_fade_ms: 50,
            tolerance_ms: 2_000,
            fill_category: "fill".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    AsScheduled,
    /// Ended early: by a hard item (or a soft one, for the fill that could not fit before it),
    /// or by a skip. A cut fill item or stand-in is also `Cut`; its id still says what it was.
    Cut,
    Fill,
    StandIn { for_item: String },
}

/// One file played.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    /// The log item id; a stand-in keeps the id of the item it replaces; fill items get
    /// `<id of the item they follow>+fill1`, `+fill2`, ...
    pub item_id: String,
    /// The log date of that item.
    pub log_date: Date,
    pub path: String,
    pub version: u64,
    /// The row's store file, relative to `<station-dir>/store`: what the voice plays.
    pub store_file: String,
    /// The program frame where file frame `file_from` (always the file's cue-in) plays.
    pub start_frame: u64,
    /// File frames played: `[file_from, file_to)`.
    pub file_from: u64,
    pub file_to: u64,
    pub gain: f32,
    /// Program frame the fade starts at, and its length in frames.
    pub fade_out: Option<(u64, u32)>,
    pub outcome: Outcome,
    /// What it was placed as: `AsScheduled`, `Fill` or `StandIn`, never `Cut`. `outcome`
    /// becomes `Cut` when it is cut; this keeps what it was.
    pub role: Outcome,
}

impl Placed {
    /// The program frame just after its last frame.
    pub fn end_frame(&self) -> u64 {
        self.start_frame.saturating_add(self.file_to - self.file_from)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DropReason {
    /// Marked droppable and dropped to land on the closing hard item.
    Droppable,
    /// Between the item playing at a soft item's time and that soft item, which was late.
    SoftOverrun,
    /// Would only have started at or after the closing hard item (nothing droppable was left).
    HardOverrun,
    /// Missing, and the fill category had nothing to stand in.
    Missing,
    /// Skipped before it started.
    Skipped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Dropped {
    pub item_id: String,
    /// The log date of that item.
    pub log_date: Date,
    pub reason: DropReason,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Timeline {
    /// In the order they start (fill and stand-ins included). Frames no item covers are gaps.
    pub placed: Vec<Placed>,
    pub dropped: Vec<Dropped>,
    /// The anchor's scheduled frame.
    pub from_frame: u64,
    /// The closing item's scheduled frame; without one, the latest end of a placed item (the
    /// anchor's frame if nothing is placed).
    pub to_frame: u64,
    /// Whether the anchor is a hard item, or the first item of a log with no hard item (which
    /// counts as one). False only for what plays before the first such item of the logs read:
    /// the first item of the oldest log stands in.
    pub hard_anchor: bool,
}

#[derive(Debug)]
pub enum RenderError {
    /// The index could not answer; nothing is guessed.
    Index(IndexError),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderError::Index(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RenderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RenderError::Index(e) => Some(e),
        }
    }
}

impl From<IndexError> for RenderError {
    fn from(e: IndexError) -> RenderError {
        RenderError::Index(e)
    }
}

/// The timeline segment that holds the last frame of `block` (`block × 480 + 479`); see
/// [`segment_containing`] for the rule. Frames of `block` before the returned `from_frame`
/// belong to earlier segments: ask [`segment_containing`] for `from_frame − 1` (usually that is
/// `segment_for(block − 1)`; hard items under 10 ms apart can put three segments in one block).
/// None when no segment holds that frame; the block's first frames may still end the last
/// segment of the loaded logs.
pub fn segment_for(
    block: u64,
    logs: &[Log],
    index: &Index,
    skips: &[Skip],
    settings: &Settings,
) -> Result<Option<Timeline>, RenderError> {
    let last_frame = block.saturating_mul(FRAMES_PER_BLOCK).saturating_add(FRAMES_PER_BLOCK - 1);
    segment_containing(last_frame, logs, index, skips, settings)
}

/// The timeline segment `[from_frame, to_frame)` that holds program frame `frame`.
///
/// The logs are the ones the caller reads for the frame (the planner: the versions in force
/// for the four dates from the day before the frame's UTC day to two days after). Only one log per date is
/// used: of several with the same date, the one with the lowest [`Log::fnv`] (the others are
/// ignored; on disk there is one file per date). Their items are merged into one sequence
/// ordered by (scheduled program frame, log date, position in its log), so logs that overlap
/// interleave by time and hard items' frames never decrease along it.
/// A log with no hard item at all is read as if its first item were hard ([`Log::fixed_start`]):
/// it starts at that item's time, so each day is anchored by its own log and by nothing else.
/// "Hard item" below includes such a first item.
/// The segment's anchor is the last hard item in that sequence whose scheduled frame is at or
/// before `frame`; when there is none, the first item of the sequence if its frame is at or
/// before `frame`. The segment ends at the next hard item after the anchor (`to_frame` is its
/// frame), or, with none, at the natural end of what was placed. So every frame belongs to
/// exactly one segment. Hard items on the identical frame: the last in the sequence anchors,
/// and the segments of the earlier ones are empty and never returned. None when no segment
/// holds `frame`: no items, `frame` before the first item, or at or past the natural end of
/// the last one.
///
/// The answer depends only on the arguments: index rows as of the anchor's time − 60 s (never
/// the files on disk), the skips and the settings. Which logs to pass is the caller's choice:
/// on air, [`crate::Planner`] passes the published versions in force for the stretch, so a
/// stretch on air never changes when a new version is published.
pub fn segment_containing(
    frame: u64,
    logs: &[Log],
    index: &Index,
    skips: &[Skip],
    settings: &Settings,
) -> Result<Option<Timeline>, RenderError> {
    let logs: Vec<&Log> = logs.iter().collect();
    segment_in(frame, &logs, index, skips, settings)
}

/// [`segment_containing`] over borrowed logs.
pub(crate) fn segment_in(
    frame: u64,
    logs: &[&Log],
    index: &Index,
    skips: &[Skip],
    settings: &Settings,
) -> Result<Option<Timeline>, RenderError> {
    let mut ordered: Vec<&Log> = logs.to_vec();
    ordered.sort_by_cached_key(|l| (l.date, l.fnv()));
    ordered.dedup_by_key(|l| l.date);
    // (log date, item, whether it starts at its time: hard, or first of a log with no hard item)
    let mut flat: Vec<(Date, &Item, bool)> = Vec::new();
    for l in &ordered {
        let first_stands_in = !l.has_hard_item();
        flat.extend(l.items.iter().enumerate().map(|(i, item)| (l.date, item, item.timing == Timing::Hard || (i == 0 && first_stands_in))));
    }
    // A stable sort: ties keep (log date, position in its log).
    flat.sort_by_key(|&(date, i, _)| (item_frame(i), date));
    let Some(&(_, first, _)) = flat.first() else {
        return Ok(None);
    };
    let anchor = match flat.iter().rposition(|(_, i, fixed)| *fixed && item_frame(i) <= frame) {
        Some(a) => a,
        None if item_frame(first) <= frame => 0,
        None => return Ok(None),
    };
    let closing = flat[anchor + 1..].iter().position(|(_, _, fixed)| *fixed).map(|j| anchor + 1 + j);
    let items: Vec<(Date, &Item)> = flat[anchor..closing.unwrap_or(flat.len())].iter().map(|&(d, i, _)| (d, i)).collect();
    let seg = Segment::resolve(&items, closing.map(|j| flat[j].1), index, settings)?;
    let mut tl = seg.build(skips);
    tl.hard_anchor = flat[anchor].2;
    if closing.is_none() && frame >= tl.to_frame {
        return Ok(None);
    }
    Ok(Some(tl))
}

/// `tl` ended at frame `at` by a hard item its own logs did not hold: what would only start
/// at or after `at` is dropped (`HardOverrun`), and what is still sounding there is cut with
/// the hard fade. The fade never starts before `not_before` (frames before it may have been
/// rendered already): it is shortened instead, and an item already fading out before
/// `not_before` keeps its fade and simply ends at `at`.
pub(crate) fn cut_short(tl: &Timeline, at: u64, not_before: u64, settings: &Settings) -> Timeline {
    let hard_fade = u64::from(settings.hard_fade_ms) * FRAMES_PER_MS;
    let mut out = Timeline { placed: Vec::with_capacity(tl.placed.len()), dropped: tl.dropped.clone(), from_frame: tl.from_frame, to_frame: at.min(tl.to_frame), hard_anchor: tl.hard_anchor };
    for p in &tl.placed {
        if p.start_frame >= at {
            out.dropped.push(Dropped { item_id: p.item_id.clone(), log_date: p.log_date, reason: DropReason::HardOverrun });
            continue;
        }
        let mut p = p.clone();
        if p.end_frame() > at {
            p.file_to = p.file_to.min(p.file_from.saturating_add(at - p.start_frame));
            p.outcome = Outcome::Cut;
            if !p.fade_out.is_some_and(|(f0, _)| f0 < not_before) {
                let f0 = at.saturating_sub(hard_fade).max(not_before).min(at);
                p.fade_out = (at > f0).then(|| (f0, (at - f0) as u32));
            }
        }
        out.placed.push(p);
    }
    out
}

/// Whether timeline `n` plays exactly what `s` plays in every frame before `start`, and can
/// take over from it at `start` without anything on air changing: the same anchor frame, and
/// the same items placed before `start`, each either identical or differing only in how it
/// ends at or after `start`.
pub(crate) fn plays_alike(s: &Timeline, n: &Timeline, start: u64) -> bool {
    if s.from_frame != n.from_frame {
        return false;
    }
    let mut a = s.placed.iter().filter(|p| p.start_frame < start);
    let mut b = n.placed.iter().filter(|p| p.start_frame < start);
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(p), Some(q)) if same_until(p, q, start) => {}
            _ => return false,
        }
    }
}

fn same_until(p: &Placed, q: &Placed, start: u64) -> bool {
    let fades_later = |x: &Placed| x.end_frame() >= start && x.fade_out.is_none_or(|(f0, _)| f0 >= start);
    (&p.item_id, p.log_date, &p.path, p.version, &p.store_file) == (&q.item_id, q.log_date, &q.path, q.version, &q.store_file)
        && (p.start_frame, p.file_from, p.gain.to_bits(), &p.role) == (q.start_frame, q.file_from, q.gain.to_bits(), &q.role)
        && ((p.file_to, p.fade_out) == (q.file_to, q.fade_out) || (fades_later(p) && fades_later(q)))
}

/// The program frame of an item's scheduled time (frames before 1970 are 0).
fn item_frame(item: &Item) -> u64 {
    let ns = u128::try_from(item.time.unix_timestamp_nanos()).unwrap_or(0);
    u64::try_from(ns * FRAMES_PER_SECOND / 1_000_000_000).unwrap_or(u64::MAX)
}

fn fnv1a(bytes: impl IntoIterator<Item = u8>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A playable file as the timeline uses it.
#[derive(Debug, Clone)]
struct Clip {
    path: String,
    version: u64,
    store_file: String,
    cue_in: u64,
    /// `cue_out − cue_in`: how long it sounds.
    len: u64,
    /// `segue_at − cue_in`: when the next item starts under a cue segue.
    cue_advance: u64,
    gain: f32,
}

impl Clip {
    /// An ok row with an analysis; cue points out of order are clamped so `cue_in ≤ segue_at
    /// ≤ cue_out`.
    fn from_row(row: &Row, target_lufs: f64) -> Option<Clip> {
        let a = row.analysis.as_ref().filter(|_| row.status == Status::Ok)?;
        // An ok row without a store file should not exist: it is not playable.
        let store_file = row.store_file.clone()?;
        let cue_out = a.cue_out.max(a.cue_in);
        let segue_at = a.segue_at.clamp(a.cue_in, cue_out);
        Some(Clip {
            path: row.path.clone(),
            version: row.version,
            store_file,
            cue_in: a.cue_in,
            len: cue_out - a.cue_in,
            cue_advance: segue_at - a.cue_in,
            gain: play_gain(a.loudness_lufs, a.peak, target_lufs),
        })
    }

    fn advance(&self, segue: Segue) -> u64 {
        match segue {
            Segue::Cue => self.cue_advance,
            Segue::Cut => self.len,
        }
    }
}

enum Play {
    Command,
    File(Clip),
    Missing,
}

/// One log item of the segment, resolved.
struct Entry<'a> {
    item: &'a Item,
    log_date: Date,
    /// Odd, rising in log order (`2i + 1`); the even key before an entry is the fill placed
    /// ahead of it, and `2 × len` is the fill at the end.
    key: u64,
    frame: u64,
    play: Play,
}

/// Picks stand-ins and fill; see the module docs.
#[derive(Debug, Clone)]
struct Chooser {
    count: usize,
    cursor: usize,
    last: Option<usize>,
}

impl Chooser {
    fn rotation(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.count)
            .map(|k| (self.cursor + k) % self.count)
            .filter(|&i| self.count == 1 || self.last != Some(i))
    }

    fn take(&mut self, i: usize) -> usize {
        self.last = Some(i);
        self.cursor = (i + 1) % self.count;
        i
    }

    fn next(&mut self) -> Option<usize> {
        let i = self.rotation().next()?;
        Some(self.take(i))
    }

    /// The longest fill whose advance is at most `gap`; the first in rotation among equals.
    fn best_fit(&mut self, pool: &[Clip], gap: u64) -> Option<usize> {
        let mut best: Option<usize> = None;
        for i in self.rotation() {
            let adv = pool[i].cue_advance;
            if adv <= gap && best.is_none_or(|b| adv > pool[b].cue_advance) {
                best = Some(i);
            }
        }
        best.map(|i| self.take(i))
    }

    /// The shortest fill; the first in rotation among equals.
    fn shortest(&mut self, pool: &[Clip]) -> Option<usize> {
        let mut best: Option<usize> = None;
        for i in self.rotation() {
            if best.is_none_or(|b| pool[i].cue_advance < pool[b].cue_advance) {
                best = Some(i);
            }
        }
        best.map(|i| self.take(i))
    }
}

/// A skip that changed this timeline, with its program frame.
#[derive(Debug, Clone)]
struct ActiveSkip {
    log_date: Date,
    item_id: String,
    at: u64,
}

/// Everything decided about a segment beyond what its log says.
#[derive(Debug, Clone, Default)]
struct Decisions {
    /// Keys of entries dropped to land.
    drops: BTreeSet<u64>,
    skips: Vec<ActiveSkip>,
    /// Landing never drops an entry at or before this key (it has played).
    freeze_key: u64,
    /// A soft overrun never drops an item that starts before this frame (it has played).
    freeze_frame: u64,
}

impl Decisions {
    /// The earliest active skip's frame for this placed id.
    fn skip_for(&self, log_date: Date, item_id: &str) -> Option<u64> {
        let named = |s: &&ActiveSkip| s.log_date == log_date && s.item_id == item_id;
        self.skips.iter().filter(named).map(|s| s.at).min()
    }
}

#[derive(Debug)]
struct Slot {
    placed: Placed,
    /// Where the next item starts.
    next: u64,
    /// The key of the entry (or fill position) it was placed for.
    key: u64,
}

/// One walk of the chain.
struct State {
    /// Where the next item starts.
    c: u64,
    chooser: Chooser,
    slots: Vec<Slot>,
    dropped: Vec<Dropped>,
    fills: usize,
    /// The log item fill follows, and how many fill items follow it so far.
    prev: (String, Date),
    fill_n: u32,
}

struct Segment<'a> {
    entries: Vec<Entry<'a>>,
    pool: Vec<Clip>,
    seed_cursor: usize,
    /// The closing hard item's frame.
    closing: Option<u64>,
    from_frame: u64,
    tolerance: u64,
    hard_fade: u64,
}

impl<'a> Segment<'a> {
    fn resolve(
        items: &[(Date, &'a Item)],
        closing: Option<&Item>,
        index: &Index,
        settings: &Settings,
    ) -> Result<Segment<'a>, RenderError> {
        let (anchor_date, anchor) = items[0];
        let as_of =
            u64::try_from(anchor.time.unix_timestamp_nanos() - AS_OF_MARGIN_NS).unwrap_or(0);
        let target = settings.target_lufs;
        let usable = |row: Row| Clip::from_row(&row, target);
        let mut entries = Vec::with_capacity(items.len());
        for (i, &(log_date, item)) in items.iter().enumerate() {
            let play = if item.kind == Kind::Command {
                Play::Command
            } else {
                match &item.audio {
                    Some(path) => {
                        let row = index.lookup(path, as_of)?;
                        row.and_then(usable).map_or(Play::Missing, Play::File)
                    }
                    None => Play::Missing,
                }
            };
            let key = 2 * i as u64 + 1;
            entries.push(Entry { item, log_date, key, frame: item_frame(item), play });
        }
        let pool: Vec<Clip> = index
            .category(&settings.fill_category, as_of)?
            .into_iter()
            .filter_map(usable)
            .filter(|c| c.cue_advance > 0)
            .collect();
        let from_frame = item_frame(anchor);
        let (y, m, d) = (anchor_date.year(), u8::from(anchor_date.month()), anchor_date.day());
        let date = format!("{y:04}-{m:02}-{d:02}");
        let seed = fnv1a(date.bytes().chain(from_frame.to_le_bytes()));
        let seed_cursor = if pool.is_empty() { 0 } else { (seed % pool.len() as u64) as usize };
        Ok(Segment {
            from_frame,
            entries,
            pool,
            seed_cursor,
            closing: closing.map(item_frame),
            tolerance: u64::from(settings.tolerance_ms) * FRAMES_PER_MS,
            hard_fade: u64::from(settings.hard_fade_ms) * FRAMES_PER_MS,
        })
    }

    /// The whole timeline: land, then apply skips one by one in block order. Each skip is
    /// judged against the timeline as it stands with the skips before it applied: a skip whose
    /// item is not placed there, or has ended by the skip's frame, changes nothing.
    fn build(&self, skips: &[Skip]) -> Timeline {
        let mut dec = self.land(Decisions::default());
        for skip in self.relevant_skips(skips) {
            let now = self.run(&dec);
            let named =
                |s: &&Slot| s.placed.log_date == skip.log_date && s.placed.item_id == skip.item_id;
            let Some(slot) = now.slots.iter().find(named) else {
                continue;
            };
            let (start, next, end) = (slot.placed.start_frame, slot.next, slot.placed.end_frame());
            if skip.at >= end {
                continue;
            }
            let key = slot.key;
            let mut trial = dec.clone();
            trial.skips.push(skip.clone());
            if skip.at > start && skip.at >= next {
                // Only the tail, under the next item, is cut: nothing moves.
                dec = trial;
                continue;
            }
            trial.drops.retain(|&k| k < key);
            trial.freeze_key = trial.freeze_key.max(key);
            trial.freeze_frame = trial.freeze_frame.max(skip.at);
            dec = self.land(trial);
        }
        let st = self.run(&dec);
        let placed: Vec<Placed> = st.slots.into_iter().map(|s| s.placed).collect();
        let natural_end = || placed.iter().map(Placed::end_frame).max().unwrap_or(self.from_frame);
        let to_frame = self.closing.unwrap_or_else(natural_end);
        Timeline { placed, dropped: st.dropped, from_frame: self.from_frame, to_frame, hard_anchor: false }
    }

    /// Skips that could touch this segment, in the order they are applied: by frame, then
    /// date and id. A skip names a placed id, so its id before any `+` must be an entry's.
    fn relevant_skips(&self, skips: &[Skip]) -> Vec<ActiveSkip> {
        let mut found: Vec<ActiveSkip> = skips
            .iter()
            .filter(|s| {
                let base = s.item_id.split('+').next().unwrap_or("");
                self.entries.iter().any(|e| e.log_date == s.log_date && e.item.id == base)
            })
            .map(|s| ActiveSkip {
                log_date: s.log_date,
                item_id: s.item_id.clone(),
                at: s.from_block.saturating_mul(FRAMES_PER_BLOCK),
            })
            .filter(|s| s.at >= self.from_frame && self.closing.is_none_or(|h| s.at < h))
            .collect();
        found.sort_by(|a, b| (a.at, a.log_date, &a.item_id).cmp(&(b.at, b.log_date, &b.item_id)));
        found.dedup_by(|a, b| a.at == b.at && a.log_date == b.log_date && a.item_id == b.item_id);
        found
    }

    /// Rule 6's drop half: while the chain ends more than the tolerance after the closing item,
    /// drop the latest droppable entry after `dec.freeze_key` (never the anchor), keeping a
    /// drop only if it moves the chain's end earlier.
    fn land(&self, mut dec: Decisions) -> Decisions {
        let Some(h) = self.closing else {
            return dec;
        };
        let mut end = self.simulate(&dec).c;
        let floor = dec.freeze_key.max(self.entries[0].key);
        for e in self.entries.iter().rev() {
            if end <= h.saturating_add(self.tolerance) {
                break;
            }
            let candidate = e.key > floor
                && e.item.droppable
                && !matches!(e.play, Play::Command)
                && !dec.drops.contains(&e.key);
            if !candidate {
                continue;
            }
            let mut trial = dec.clone();
            trial.drops.insert(e.key);
            let trial_end = self.simulate(&trial).c;
            if trial_end < end {
                dec = trial;
                end = trial_end;
            }
        }
        dec
    }

    /// The chain plus rule 6's fill and cut at the closing item.
    fn run(&self, dec: &Decisions) -> State {
        let mut st = self.simulate(dec);
        let Some(h) = self.closing else {
            return st;
        };
        self.fill_to(&mut st, dec, h, 2 * self.entries.len() as u64, false);
        let slots = std::mem::take(&mut st.slots);
        for mut slot in slots {
            if slot.placed.start_frame >= h {
                let reason = DropReason::HardOverrun;
                st.dropped.push(Dropped { item_id: slot.placed.item_id, log_date: slot.placed.log_date, reason });
                continue;
            }
            if slot.placed.end_frame() > h {
                self.cut_at(&mut slot.placed, h);
            }
            st.slots.push(slot);
        }
        st
    }

    /// Walks the entries once, from the anchor's frame.
    fn simulate(&self, dec: &Decisions) -> State {
        let first = &self.entries[0];
        let mut st = State {
            c: self.from_frame,
            chooser: Chooser { count: self.pool.len(), cursor: self.seed_cursor, last: None },
            slots: Vec::new(),
            dropped: Vec::new(),
            fills: 0,
            prev: (first.item.id.clone(), first.log_date),
            fill_n: 0,
        };
        for (i, e) in self.entries.iter().enumerate() {
            let id = &e.item.id;
            if dec.drops.contains(&e.key) {
                st.dropped.push(Dropped { item_id: id.clone(), log_date: e.log_date, reason: DropReason::Droppable });
                continue;
            }
            let clip = match &e.play {
                Play::Command => {
                    follow(&mut st, id, e.log_date);
                    continue;
                }
                Play::Missing if self.pool.is_empty() => {
                    st.dropped.push(Dropped { item_id: id.clone(), log_date: e.log_date, reason: DropReason::Missing });
                    continue;
                }
                Play::File(clip) => Some(clip),
                Play::Missing => None,
            };
            if i > 0 && e.item.timing == Timing::Soft {
                self.arrive_soft(&mut st, dec, e);
            }
            let (clip, outcome) = match clip {
                Some(clip) => (clip, Outcome::AsScheduled),
                None => {
                    let pick = st.chooser.next().expect("the fill pool is not empty");
                    (&self.pool[pick], Outcome::StandIn { for_item: id.clone() })
                }
            };
            let (segue, date) = (e.item.segue, e.log_date);
            let slot = self.place(&mut st, dec, clip, segue, id.clone(), date, e.key, outcome);
            if slot.is_some() {
                follow(&mut st, id, e.log_date);
            }
        }
        st
    }

    /// Rule 5: fill ahead of a soft item reached early; drops ahead of one reached late.
    fn arrive_soft(&self, st: &mut State, dec: &Decisions, e: &Entry<'_>) {
        // The merged sequence is in time order, so this clamp is only a guard: a soft item is
        // never due before the anchor.
        let t = e.frame.max(self.from_frame);
        if st.c.saturating_add(self.tolerance) < t {
            self.fill_to(st, dec, t, e.key - 1, true);
        }
        if st.c <= t {
            st.c = t;
            return;
        }
        if st.c <= t.saturating_add(self.tolerance) {
            return;
        }
        // Late: keep up to the item playing at its time, and everything that started before
        // the latest skip's frame (it has played). Slots are in start order.
        let kept = |s: &Slot| s.placed.start_frame <= t || s.placed.start_frame < dec.freeze_frame;
        let keep = st.slots.iter().rposition(kept).map_or(0, |i| i + 1);
        for slot in st.slots.split_off(keep) {
            let reason = DropReason::SoftOverrun;
            st.dropped.push(Dropped { item_id: slot.placed.item_id, log_date: slot.placed.log_date, reason });
        }
        st.c = st.slots.last().map_or(t, |s| s.next).max(t);
    }

    /// Rule 6's fill half, aimed at frame `target`. When nothing fits, the shortest fill is
    /// added and the loop stops; ahead of a soft item (`soft`), that last fill is cut at the
    /// soft item's time here (at a hard item, [`Segment::run`] cuts everything sounding).
    fn fill_to(&self, st: &mut State, dec: &Decisions, target: u64, key: u64, soft: bool) {
        while st.c.saturating_add(self.tolerance) < target && st.fills < MAX_FILL_ITEMS {
            let gap = target - st.c;
            let (pick, fits) = match st.chooser.best_fit(&self.pool, gap) {
                Some(i) => (i, true),
                None => match st.chooser.shortest(&self.pool) {
                    Some(i) => (i, false),
                    None => return,
                },
            };
            st.fills += 1;
            st.fill_n += 1;
            let id = format!("{}+fill{}", st.prev.0, st.fill_n);
            let date = st.prev.1;
            let clip = &self.pool[pick];
            let slot = self.place(st, dec, clip, Segue::Cue, id, date, key, Outcome::Fill);
            if !fits {
                if let Some(i) = slot.filter(|_| soft) {
                    let s = &mut st.slots[i];
                    if s.placed.end_frame() > target {
                        self.cut_at(&mut s.placed, target);
                    }
                    s.next = s.next.min(target);
                    st.c = st.c.min(target);
                }
                return;
            }
        }
    }

    /// Places `clip` at the chain's current frame, applying any active skip for it. Returns
    /// the slot index, or None when a skip removed it before it started.
    #[allow(clippy::too_many_arguments)]
    fn place(
        &self,
        st: &mut State,
        dec: &Decisions,
        clip: &Clip,
        segue: Segue,
        item_id: String,
        log_date: Date,
        key: u64,
        outcome: Outcome,
    ) -> Option<usize> {
        let start = st.c;
        let mut next = start.saturating_add(clip.advance(segue));
        let mut placed = Placed {
            log_date,
            path: clip.path.clone(),
            version: clip.version,
            store_file: clip.store_file.clone(),
            start_frame: start,
            file_from: clip.cue_in,
            file_to: clip.cue_in + clip.len,
            gain: clip.gain,
            fade_out: None,
            role: outcome.clone(),
            outcome,
            item_id,
        };
        if let Some(at) = dec.skip_for(log_date, &placed.item_id) {
            if at <= start {
                st.dropped.push(Dropped { item_id: placed.item_id, log_date, reason: DropReason::Skipped });
                return None;
            }
            if at < placed.end_frame() {
                let played = (at - start).saturating_add(SKIP_FADE_FRAMES);
                let to = placed.file_from.saturating_add(played);
                placed.file_to = placed.file_to.min(to);
                placed.fade_out = Some((at, SKIP_FADE_FRAMES as u32));
                placed.outcome = Outcome::Cut;
                next = next.min(at);
            }
        }
        st.c = next;
        st.slots.push(Slot { placed, next, key });
        Some(st.slots.len() - 1)
    }

    /// Ends `placed` at frame `at` with the hard fade.
    fn cut_at(&self, placed: &mut Placed, at: u64) {
        let to = placed.file_from.saturating_add(at.saturating_sub(placed.start_frame));
        placed.file_to = placed.file_to.min(to);
        let fade = u32::try_from(self.hard_fade).unwrap_or(u32::MAX);
        placed.fade_out = Some((at.saturating_sub(self.hard_fade), fade));
        placed.outcome = Outcome::Cut;
    }
}

/// Fill placed from here on follows log item `id`.
fn follow(st: &mut State, id: &str, log_date: Date) {
    if st.prev.0 != id || st.prev.1 != log_date {
        st.prev = (id.to_string(), log_date);
        st.fill_n = 0;
    }
}
