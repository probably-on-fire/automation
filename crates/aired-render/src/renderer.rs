//! The block renderer: block `k` of the program, mixed from the files the timeline places.
//!
//! [`Renderer::render_block`] is a pure function of the log files, the index rows the as-of
//! rule selects, the skip list, the audio files and `k`. It does not depend on when the
//! process started, on which blocks were rendered before or in what order, or on
//! [`Renderer::prepare`]: two engines that never talk to each other write bit-identical blocks,
//! so the output can switch between them inaudibly. What the renderer keeps between calls (the
//! loaded logs, built segments, open decoders) is only a cache of that function.
//!
//! How block `k` (program frames `[k × 480, k × 480 + 480)`) is made:
//!
//! 1. **Segments.** The block's frames are walked segment by segment: the segment holding its
//!    first frame, then, while that segment ends inside the block, the one starting there (a
//!    hard event need not fall on a block boundary). Each placed item contributes only inside
//!    its own segment's `[from_frame, to_frame)`.
//! 2. **Gaps.** A frame no placed item covers is part of a gap: the whole run of uncovered
//!    program frames around it, followed across segment boundaries in both directions. A run
//!    no longer than the tolerance is written as silence. A longer run, a run with nothing
//!    scheduled before or after it, or frames no segment holds, leave the block unwritten
//!    (`Ok(false)`): the other engine or the fallback player covers it. A run's length comes
//!    from the timeline alone. A run that would have to be followed into a segment anchored
//!    more than 30 s after the block's first frame counts as long.
//! 3. **Voices.** Each sounding item's file frames come from its voice ([`crate::voice`]). When
//!    a voice cannot give every frame the block needs from it (file missing or changed since
//!    it was indexed, a decode error, the file ending early), the block is not written either:
//!    silence is never written in place of programme. Nor is a block whose mix is not finite.
//!    A file that cannot be opened or read as the indexed one (including an I/O error part-way)
//!    is tried again at most once per second of block time, from its first frame; a failure
//!    inside a file holds from its exact frame, whatever the reads. An open file is checked
//!    once per second of block time against the indexed size and modification time.
//! 4. **Mix.** For each frame, starting from 0.0, `sample × gain × fade` of every item sounding
//!    there is added in (start frame, item id) order, in `f32`, then the sum is clamped to
//!    ±1.0. The fade factor for `fade_out = (f0, len)` at frame `f` is 1 before `f0`,
//!    `(f0 + len − f) / len` from `f0` on (computed in `f32`), and 0 from `f0 + len`.
//!
//! What is read from disk, and when:
//!
//! - Logs: for block `k` the logs dated D − 1, D and D + 1, D being the UTC date of `k`
//!   (whichever exist). They are loaded when D changes; a date whose file was absent (or
//!   unreadable) is looked at again at most once per second of block time, and the set is
//!   reloaded when that file appears (or changes). A log that fails to parse, or whose date is
//!   not its file name's, counts as absent and is reported once per file state
//!   ([`RenderEvent::LogUnreadable`]). Replacing a log already loaded is not supported here: a
//!   loaded log's file is looked at once per second of block time, and a change of its size or
//!   modification time is reported ([`RenderEvent::LogChanged`]) but not loaded.
//! - The index is opened read-only when first needed, retried at most once per second of block
//!   time until it exists.
//! - `state/skips.jsonl` is looked at on every call and re-read when its size changes; the
//!   segments are then rebuilt.
//! - Segments are built once and kept (a few at a time). [`Renderer::prepare`] builds a
//!   segment beyond the one holding its first block only when its anchor is at most 30 s after
//!   that block: index answers are final only once the as-of instant (anchor − 60 s) is safely
//!   in the past, and an engine renders close to real time, so 30 s ahead still leaves that
//!   instant 30 s behind.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use aired_library::Index;
use aired_log::{Log, log_path};
use time::{Date, OffsetDateTime};

use crate::skips::{SKIPS_FILE, Skip, read_skips};
use crate::timeline::{
    FRAMES_PER_BLOCK, Outcome, Placed, RenderError, Settings, Timeline, segment_containing,
};
use crate::voice::{DecodeObserver, Failure, Voice};

/// Interleaved stereo samples in one block.
const BLOCK_SAMPLES: usize = 2 * FRAMES_PER_BLOCK as usize;
const BLOCKS_PER_SECOND: u64 = 100;
const FRAMES_PER_SECOND: u64 = 48_000;
/// How far past a block a segment may be built for it (see the module docs).
const AHEAD_LIMIT_FRAMES: u64 = 30 * FRAMES_PER_SECOND;
/// `prepare` looks at most this many blocks ahead, so a voice holds about 2 s decoded ahead.
const MAX_PREPARE_BLOCKS: u64 = 200;
/// The wall-clock time one `prepare` call may spend decoding, unless set otherwise.
pub const DEFAULT_PREPARE_BUDGET: Duration = Duration::from_millis(5);
/// The most frames a render decodes for one voice, unless set otherwise: more than that is a
/// catch-up, which `prepare` does in slices (0.2 s of audio; a render that keeps up with its
/// blocks decodes one read of 4 096 frames at a time).
pub const DEFAULT_RENDER_DECODE_LIMIT: u64 = 9_600;
/// Built segments kept.
const CACHED_SEGMENTS: usize = 8;

/// Something the renderer noticed. Events never change what is rendered. Run events (`NoLog`,
/// `Gap`) and item events (`ItemStart`, `ItemEnd`, `StandIn`) come from blocks rendered in
/// rising order (a block at or before one already rendered adds none); item events follow the
/// timeline, whether the block was written or not; a voice failure is
/// reported by the first rendered block it leaves unwritten, once per item and kind of failure;
/// unreadable logs once per file state.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderEvent {
    /// Nothing to play from: no log for the block's date or the days either side, or no
    /// library index yet. Once per run of such blocks.
    NoLog { block: u64 },
    /// Frames no item covers; `long` when the block was not written. Once per run of blocks
    /// with a gap.
    Gap { block: u64, long: bool },
    /// The block holds the item's first frame.
    ItemStart { block: u64, log_date: Date, item_id: String },
    /// The block holds the item's last frame.
    ItemEnd { block: u64, log_date: Date, item_id: String },
    /// A stand-in for `item_id` (whose own file was missing) starts in the block.
    StandIn { block: u64, log_date: Date, item_id: String, path: String },
    /// The item's file could not be opened (blocks needing it are not written until a later
    /// try, at most once per second of block time, opens it), or it failed to decode or ended
    /// early (blocks needing it from that exact frame on are not written).
    DecodeFailed { block: u64, log_date: Date, item_id: String, path: String, reason: String },
    /// The item's file is missing or no longer the one indexed; blocks needing it are not
    /// written until a later try (at most once per second of block time) finds it matching.
    FileMismatch { block: u64, log_date: Date, item_id: String, path: String },
    /// The log file for `log_date` could not be read; it counts as absent.
    LogUnreadable { block: u64, log_date: Date, reason: String },
    /// The skip list could not be read: the previous list stays in force and the read is tried
    /// again at the next refresh. Once per outage.
    SkipsUnreadable { block: u64, reason: String },
    /// The file of a loaded log changed (size or modification time; or it is gone). The log as
    /// loaded stays in use until the set of logs is next loaded (the UTC date changes): engines
    /// started before and after the change may play different logs. Once per change.
    LogChanged { block: u64, log_date: Date },
    /// A segment has no hard item to anchor it: it is anchored on the first item of the loaded
    /// logs, which moves when the set of loaded logs changes. Once per segment; `block` holds
    /// the segment's first frame.
    NoHardAnchor { block: u64 },
}

/// Which placed item a voice plays.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct VoiceKey {
    log_date: Date,
    item_id: String,
    start_frame: u64,
    path: String,
    version: u64,
}

impl VoiceKey {
    fn of(p: &Placed) -> VoiceKey {
        VoiceKey {
            log_date: p.log_date,
            item_id: p.item_id.clone(),
            start_frame: p.start_frame,
            path: p.path.clone(),
            version: p.version,
        }
    }
}

/// What a log file looked like: (size, modification time ns); None when absent.
type FileState = Option<(u64, u64)>;

/// The logs loaded for one UTC date D: D − 1, D and D + 1.
#[derive(Default)]
struct LogSet {
    day: Option<Date>,
    logs: Vec<Log>,
    /// Dates of the set with no usable log, and what their file looked like.
    missing: Vec<(Date, FileState)>,
    /// Dates of the loaded logs, and what their file looked like when last looked at.
    loaded: Vec<(Date, FileState)>,
    /// The second of block time the missing files were last looked at.
    checked_second: u64,
    /// The earliest item frame of the set.
    first_frame: Option<u64>,
}

/// The part `[lo, hi)` of a block that one segment holds.
struct Piece {
    tl: Arc<Timeline>,
    lo: u64,
    hi: u64,
}

pub struct Renderer {
    station_dir: PathBuf,
    settings: Settings,
    index: Option<Index>,
    index_tried_second: Option<u64>,
    logs: LogSet,
    skips: Vec<Skip>,
    skips_len: Option<u64>,
    /// The last read of the skip list failed (reported once per outage).
    skips_failing: bool,
    /// Built segments, most recently used last. Their `placed` is sorted in mix order.
    segments: Vec<Arc<Timeline>>,
    /// Frames at or after this one belong to no segment (past the end of the last one).
    none_from: Option<u64>,
    voices: HashMap<VoiceKey, Voice>,
    /// Opens done by voices since dropped.
    retired_opens: u64,
    events: Vec<RenderEvent>,
    /// (item, kind of failure) already reported, and log file states reported unreadable.
    reported_items: HashSet<(VoiceKey, u8)>,
    reported_logs: HashSet<(Date, FileState)>,
    /// First frames of the segments reported as having no hard anchor.
    reported_unanchored: HashSet<u64>,
    /// Told about every call into the decoder (see [`Renderer::set_decode_observer`]).
    observer: Option<DecodeObserver>,
    /// A test hook: the item whose voice's next read fails with an I/O error.
    read_fault: Option<String>,
    /// Wall-clock time per `prepare` call; frames a render may decode per voice (None: any).
    prepare_budget: Duration,
    render_decode_limit: Option<u64>,
    /// The latest render left its block unwritten only because a voice was still behind.
    waiting: bool,
    /// The latest block that produced run and item events, and the latest block of the
    /// current no-log run and gap run.
    events_through: Option<u64>,
    nolog_through: Option<u64>,
    gap_through: Option<u64>,
}

impl Renderer {
    /// A renderer for the station at `station_dir`. Nothing needs to exist yet: until the
    /// index and a log appear, blocks are not written ([`RenderEvent::NoLog`]).
    pub fn new(station_dir: &Path, settings: Settings) -> Result<Renderer, RenderError> {
        Ok(Renderer {
            station_dir: station_dir.to_path_buf(),
            settings,
            index: None,
            index_tried_second: None,
            logs: LogSet::default(),
            skips: Vec::new(),
            skips_len: None,
            skips_failing: false,
            segments: Vec::new(),
            none_from: None,
            voices: HashMap::new(),
            retired_opens: 0,
            events: Vec::new(),
            reported_items: HashSet::new(),
            reported_logs: HashSet::new(),
            reported_unanchored: HashSet::new(),
            observer: None,
            read_fault: None,
            prepare_budget: DEFAULT_PREPARE_BUDGET,
            render_decode_limit: Some(DEFAULT_RENDER_DECODE_LIMIT),
            waiting: false,
            events_through: None,
            nolog_through: None,
            gap_through: None,
        })
    }

    /// Fills `out` (960 samples: 480 stereo frames) with block `block` and returns true; or
    /// returns false and leaves `out` untouched when the block is not to be written: no log,
    /// a gap longer than the tolerance, an item whose file cannot give its frames, or (see
    /// [`Renderer::set_render_decode_limit`]) an item whose voice is not caught up yet
    /// ([`Renderer::waiting`] then says so). A written block is the same whatever came before.
    pub fn render_block(&mut self, block: u64, out: &mut [f32]) -> Result<bool, RenderError> {
        assert_eq!(out.len(), BLOCK_SAMPLES, "render_block: a block is {BLOCK_SAMPLES} samples");
        self.waiting = false;
        self.refresh(block);
        let fresh = self.events_through.is_none_or(|t| block > t);
        if fresh {
            self.events_through = Some(block);
        }
        if self.logs.logs.is_empty() || self.index.is_none() {
            if fresh {
                if self.nolog_through.is_none_or(|t| t + 1 != block) {
                    self.events.push(RenderEvent::NoLog { block });
                }
                self.nolog_through = Some(block);
            }
            self.drop_voices(&HashSet::new(), block_frames(block).1);
            return Ok(false);
        }
        let (b0, b1) = block_frames(block);
        let (pieces, complete) = self.pieces(b0, b1)?;
        if fresh {
            self.item_events(block, &pieces);
        }
        let gap = if complete { self.gap_in(b0, &pieces)? } else { Some(true) };
        if let Some(long) = gap {
            if fresh {
                if self.gap_through.is_none_or(|t| t + 1 != block) {
                    self.events.push(RenderEvent::Gap { block, long });
                }
                self.gap_through = Some(block);
            }
        }
        if gap == Some(true) {
            self.drop_voices(&HashSet::new(), b1);
            return Ok(false);
        }

        // Every item sounding in the block, in mix order, with its frames here.
        let sounding: Vec<(&Placed, u64, u64)> = pieces
            .iter()
            .flat_map(|piece| piece.tl.placed.iter().map(move |p| (piece, p)))
            .map(|(piece, p)| (p, piece.lo.max(p.start_frame), piece.hi.min(end_frame(p))))
            .filter(|&(_, lo, hi)| lo < hi)
            .collect();
        let keep: HashSet<VoiceKey> = sounding.iter().map(|(p, _, _)| VoiceKey::of(p)).collect();
        let second = block / BLOCKS_PER_SECOND;
        let limit = self.render_decode_limit;
        let mut acc = [0.0f32; BLOCK_SAMPLES];
        for &(p, lo, hi) in &sounding {
            let key = VoiceKey::of(p);
            let n0 = p.file_from + (lo - p.start_frame);
            let (voice, obs) = self.voice(&key, p);
            let samples = match voice.frames(n0, n0 + (hi - lo), second, limit, obs) {
                Ok(samples) => samples,
                Err(Failure::Behind) => {
                    self.waiting = true;
                    self.drop_voices(&keep, b1);
                    return Ok(false);
                }
                Err(why) => {
                    self.report_failure(&key, why, block);
                    self.drop_voices(&keep, b1);
                    return Ok(false);
                }
            };
            for (j, pair) in samples.chunks_exact(2).enumerate() {
                let f = lo + j as u64;
                let fade = fade_factor(p.fade_out, f);
                let i = ((f - b0) * 2) as usize;
                acc[i] += pair[0] * p.gain * fade;
                acc[i + 1] += pair[1] * p.gain * fade;
            }
        }
        self.drop_voices(&keep, b1);
        // The library rejects files with non-finite samples; should one get through anyway,
        // the block is not written rather than carrying NaN or infinity.
        if !acc.iter().all(|a| a.is_finite()) {
            return Ok(false);
        }
        for (o, a) in out.iter_mut().zip(acc.iter()) {
            *o = a.clamp(-1.0, 1.0);
        }
        Ok(true)
    }

    /// Opens and decodes ahead what blocks `block ..= block + ahead` (at most 200 blocks
    /// ahead) will need, for at most about the prepare budget of wall-clock time
    /// ([`Renderer::set_prepare_budget`], 5 ms by default; checked between decoder reads, which
    /// are small, and after at least one read, so every call makes progress). It changes only
    /// how soon [`Renderer::render_block`] can answer, never its answer: the clock decides how
    /// much is decoded ahead in this call, never what any frame is.
    ///
    /// Returns true when it stopped for the budget with more to do (an engine restarted in the
    /// middle of a long item catches up this way, a slice at a time, between renders and
    /// heartbeats); false when everything it could do for these blocks is done.
    pub fn prepare(&mut self, block: u64, ahead: u64) -> bool {
        let deadline = Instant::now() + self.prepare_budget;
        self.refresh(block);
        if self.logs.logs.is_empty() || self.index.is_none() {
            return false;
        }
        let (lo, _) = block_frames(block);
        let (_, hi) = block_frames(block.saturating_add(ahead.min(MAX_PREPARE_BLOCKS)));
        let second = block / BLOCKS_PER_SECOND;
        let mut worked = false;
        let mut f = lo;
        while f < hi {
            if f > lo.saturating_add(AHEAD_LIMIT_FRAMES) {
                break;
            }
            let Ok(Some(tl)) = self.segment_at(f) else {
                break;
            };
            let seg_hi = hi.min(tl.to_frame);
            for p in &tl.placed {
                let (from, to) = (f.max(p.start_frame), seg_hi.min(end_frame(p)));
                if from >= to {
                    continue;
                }
                // Every call does some work (one open or read) before it looks at the clock.
                if worked && Instant::now() >= deadline {
                    return true;
                }
                let key = VoiceKey::of(p);
                let n0 = p.file_from + (from - p.start_frame);
                let (voice, obs) = self.voice(&key, p);
                let (did, more) = voice.prepare(n0, n0 + (to - from), deadline, second, obs);
                worked |= did;
                if more {
                    return true;
                }
            }
            f = tl.to_frame;
        }
        false
    }

    /// Sets the wall-clock time one [`Renderer::prepare`] call may spend (see there). It
    /// changes only how much is decoded ahead per call, never what a block holds.
    pub fn set_prepare_budget(&mut self, budget: Duration) {
        self.prepare_budget = budget;
    }

    /// Sets how many frames a render may decode for one voice (default
    /// [`DEFAULT_RENDER_DECODE_LIMIT`]). A voice further behind than that (an engine restarted
    /// in the middle of an item, a file reopened) leaves the block unwritten, with
    /// [`Renderer::waiting`] true, while `prepare` catches it up in slices: a render never does
    /// a long catch-up in one call. None lets a render decode as far as it needs, which an
    /// offline render (a reference, a test) wants and a real-time engine does not.
    pub fn set_render_decode_limit(&mut self, frames: Option<u64>) {
        self.render_decode_limit = frames;
    }

    /// Whether the latest [`Renderer::render_block`] left its block unwritten only because a
    /// voice was not caught up yet: calling `prepare` and rendering the block again may write
    /// it (and then writes exactly what it always would have).
    pub fn waiting(&self) -> bool {
        self.waiting
    }

    /// The items with at least one frame in `block`, in mix order: (log date, item id).
    pub fn sounding(&self, block: u64) -> Vec<(Date, String)> {
        let Some(index) = &self.index else {
            return Vec::new();
        };
        let day = day_of(block);
        let fresh_logs;
        let (logs, cached): (&[Log], &[Arc<Timeline>]) = if self.logs.day == Some(day) {
            (&self.logs.logs, &self.segments)
        } else {
            fresh_logs = read_log_set(&self.station_dir, day).0;
            (&fresh_logs, &[])
        };
        let (b0, b1) = block_frames(block);
        let mut found = Vec::new();
        let mut f = b0;
        while f < b1 {
            let tl = match cached.iter().find(|t| t.from_frame <= f && f < t.to_frame) {
                Some(t) => t.clone(),
                None => match segment_containing(f, logs, index, &self.skips, &self.settings) {
                    Ok(Some(t)) => Arc::new(sorted(t)),
                    _ => break,
                },
            };
            let hi = b1.min(tl.to_frame);
            for p in &tl.placed {
                if f.max(p.start_frame) < hi.min(end_frame(p)) {
                    found.push((p.log_date, p.item_id.clone()));
                }
            }
            f = hi;
        }
        found
    }

    /// Has `obs` told about every call into the decoder for an item: [`DecodePhase::Begin`]
    /// just before it (opening the file, or reading from it) and [`DecodePhase::End`] just after
    /// it returns, whether it succeeded or not, with the item's log date and id (a stand-in or
    /// fill item's own id). A call that panics gets no `End`. An engine uses this to record which
    /// item it was decoding if it dies. The observer never changes what is rendered.
    ///
    /// [`DecodePhase::Begin`]: crate::DecodePhase::Begin
    /// [`DecodePhase::End`]: crate::DecodePhase::End
    pub fn set_decode_observer(&mut self, obs: Box<dyn FnMut(crate::DecodePhase, Date, &str)>) {
        self.observer = Some(obs);
    }

    /// Events since the last call, oldest first.
    pub fn take_events(&mut self) -> Vec<RenderEvent> {
        std::mem::take(&mut self.events)
    }

    /// Makes the next read from the file of item `item_id` (by a render or by `prepare`) fail
    /// with an I/O error, as a network share's hiccup would (a test hook).
    #[doc(hidden)]
    pub fn inject_read_error(&mut self, item_id: &str) {
        self.read_fault = Some(item_id.to_string());
    }

    /// How many times audio files were opened for decoding (a test hook).
    #[doc(hidden)]
    pub fn files_opened(&self) -> u64 {
        self.retired_opens + self.voices.values().map(|v| v.opens).sum::<u64>()
    }

    // --- what is on disk ---------------------------------------------------------------

    /// Brings the logs, the index and the skip list up to date for `block`.
    fn refresh(&mut self, block: u64) {
        let second = block / BLOCKS_PER_SECOND;
        let day = day_of(block);
        if self.logs.day != Some(day) {
            self.load_logs(day, block);
        } else if self.logs.checked_second != second {
            self.logs.checked_second = second;
            let dir = &self.station_dir;
            let changed =
                self.logs.missing.iter().any(|(d, was)| file_state(&log_path(dir, *d)) != *was);
            if changed {
                self.load_logs(day, block);
            } else {
                for (date, was) in &mut self.logs.loaded {
                    let now = file_state(&log_path(dir, *date));
                    if now != *was {
                        *was = now;
                        self.events.push(RenderEvent::LogChanged { block, log_date: *date });
                    }
                }
            }
        }
        if self.index.is_none() && self.index_tried_second != Some(second) {
            self.index_tried_second = Some(second);
            self.index = Index::open_ro(&self.station_dir).ok();
        }
        let state_dir = self.station_dir.join("state");
        let len = fs::metadata(state_dir.join(SKIPS_FILE)).ok().map(|m| m.len());
        if len != self.skips_len {
            // A failed read keeps the list (and its length) as it was, so the next refresh
            // tries again: a list read as empty would let the engines disagree.
            match read_skips(&state_dir) {
                Ok(skips) => {
                    self.skips_len = len;
                    self.skips = skips;
                    self.skips_failing = false;
                    self.forget_segments();
                }
                Err(e) => {
                    if !self.skips_failing {
                        self.skips_failing = true;
                        self.events.push(RenderEvent::SkipsUnreadable { block, reason: e.to_string() });
                    }
                }
            }
        }
    }

    fn load_logs(&mut self, day: Date, block: u64) {
        let (logs, missing, unreadable, loaded) = read_log_set(&self.station_dir, day);
        for (date, state, reason) in unreadable {
            if self.reported_logs.insert((date, state)) {
                self.events.push(RenderEvent::LogUnreadable { block, log_date: date, reason });
            }
        }
        let first_frame =
            logs.iter().flat_map(|l| l.items.iter()).map(|i| time_frame(i.time)).min();
        let checked_second = block / BLOCKS_PER_SECOND;
        self.logs = LogSet { day: Some(day), logs, missing, loaded, checked_second, first_frame };
        self.forget_segments();
    }

    fn forget_segments(&mut self) {
        self.segments.clear();
        self.none_from = None;
    }

    // --- segments and gaps -------------------------------------------------------------

    /// The segment holding program frame `f`, built once and kept.
    fn segment_at(&mut self, f: u64) -> Result<Option<Arc<Timeline>>, RenderError> {
        if let Some(i) = self.segments.iter().position(|t| t.from_frame <= f && f < t.to_frame) {
            let tl = self.segments.remove(i);
            self.segments.push(tl.clone());
            return Ok(Some(tl));
        }
        let Some(index) = &self.index else {
            return Ok(None);
        };
        let before_first = self.logs.first_frame.is_none_or(|first| f < first);
        if before_first || self.none_from.is_some_and(|n| f >= n) {
            return Ok(None);
        }
        match segment_containing(f, &self.logs.logs, index, &self.skips, &self.settings)? {
            Some(tl) => {
                if !tl.hard_anchor && self.reported_unanchored.insert(tl.from_frame) {
                    self.events.push(RenderEvent::NoHardAnchor { block: tl.from_frame / FRAMES_PER_BLOCK });
                }
                let tl = Arc::new(sorted(tl));
                if self.segments.len() == CACHED_SEGMENTS {
                    self.segments.remove(0);
                }
                self.segments.push(tl.clone());
                Ok(Some(tl))
            }
            None => {
                // Past the end of the last segment, and so is every later frame.
                self.none_from = Some(self.none_from.map_or(f, |n| n.min(f)));
                Ok(None)
            }
        }
    }

    /// The segments holding frames `[b0, b1)`, in order, and whether they hold all of them
    /// (false when, from some frame on, no segment does).
    fn pieces(&mut self, b0: u64, b1: u64) -> Result<(Vec<Piece>, bool), RenderError> {
        let mut pieces = Vec::new();
        let mut f = b0;
        while f < b1 {
            let Some(tl) = self.segment_at(f)? else {
                return Ok((pieces, false));
            };
            let hi = b1.min(tl.to_frame);
            pieces.push(Piece { tl, lo: f, hi });
            f = hi;
        }
        Ok((pieces, true))
    }

    /// Whether the block has uncovered frames: None for none, Some(long) otherwise.
    fn gap_in(&mut self, b0: u64, pieces: &[Piece]) -> Result<Option<bool>, RenderError> {
        let tolerance = u64::from(self.settings.tolerance_ms) * (FRAMES_PER_SECOND / 1_000);
        let mut gap = None;
        for piece in pieces {
            for (a, c) in uncovered(&piece.tl) {
                if c <= piece.lo || a >= piece.hi {
                    continue;
                }
                gap = Some(false);
                if self.run_is_long(b0, &piece.tl, a, c, tolerance)? {
                    return Ok(Some(true));
                }
            }
        }
        Ok(gap)
    }

    /// Whether the uncovered run `[a, c)` of segment `tl`, followed into the segments after
    /// and before it while it reaches their edges, is longer than `tolerance` frames.
    fn run_is_long(
        &mut self,
        b0: u64,
        tl: &Timeline,
        a: u64,
        c: u64,
        tolerance: u64,
    ) -> Result<bool, RenderError> {
        let mut len = c - a;
        let (mut open, mut next) = (c == tl.to_frame, tl.to_frame);
        while open && len <= tolerance {
            if next > b0.saturating_add(AHEAD_LIMIT_FRAMES) {
                return Ok(true);
            }
            let Some(seg) = self.segment_at(next)? else {
                return Ok(true);
            };
            let lead = coverage(&seg).first().map_or(seg.to_frame, |&(s, _)| s) - seg.from_frame;
            len += lead;
            open = lead == seg.to_frame - seg.from_frame;
            next = seg.to_frame;
        }
        let (mut open, mut prev) = (a == tl.from_frame, tl.from_frame);
        while open && len <= tolerance {
            if prev == 0 {
                return Ok(true);
            }
            let Some(seg) = self.segment_at(prev - 1)? else {
                return Ok(true);
            };
            let trail = seg.to_frame - coverage(&seg).last().map_or(seg.from_frame, |&(_, e)| e);
            len += trail;
            open = trail == seg.to_frame - seg.from_frame;
            prev = seg.from_frame;
        }
        Ok(len > tolerance)
    }

    // --- voices and events -------------------------------------------------------------

    /// The voice for a placed item (made when first needed), and the decode observer.
    fn voice(&mut self, key: &VoiceKey, p: &Placed) -> (&mut Voice, &mut Option<DecodeObserver>) {
        let path = self.station_dir.join("audio").join(&p.path);
        let voice = self.voices.entry(key.clone()).or_insert_with(|| {
            Voice::new(path, p.size, p.mtime_ns, p.log_date, p.item_id.clone())
        });
        if self.read_fault.as_deref() == Some(p.item_id.as_str()) {
            self.read_fault = None;
            voice.fail_next_read = true;
        }
        (voice, &mut self.observer)
    }

    /// Reports why a voice failed a rendered block, once per item and kind of failure.
    fn report_failure(&mut self, key: &VoiceKey, why: Failure, block: u64) {
        // The kind of failure, and its reason (none for a file that no longer matches).
        let (kind, reason) = match why {
            Failure::Mismatch => (0, None),
            Failure::Open(reason) => (1, Some(reason)),
            Failure::Decode(reason) => (2, Some(reason)),
            Failure::Io(reason) => (3, Some(reason)),
            Failure::Behind => return,
        };
        if !self.reported_items.insert((key.clone(), kind)) {
            return;
        }
        let (log_date, item_id, path) = (key.log_date, key.item_id.clone(), key.path.clone());
        self.events.push(match reason {
            None => RenderEvent::FileMismatch { block, log_date, item_id, path },
            Some(reason) => RenderEvent::DecodeFailed { block, log_date, item_id, path, reason },
        });
    }

    fn item_events(&mut self, block: u64, pieces: &[Piece]) {
        for piece in pieces {
            let inside = |f: u64| f >= piece.lo && f < piece.hi;
            for p in &piece.tl.placed {
                let log_date = p.log_date;
                if inside(p.start_frame) {
                    let item_id = p.item_id.clone();
                    self.events.push(RenderEvent::ItemStart { block, log_date, item_id });
                    if let Outcome::StandIn { for_item } = &p.outcome {
                        let (item_id, path) = (for_item.clone(), p.path.clone());
                        self.events.push(RenderEvent::StandIn { block, log_date, item_id, path });
                    }
                }
                if end_frame(p) > p.start_frame && inside(end_frame(p) - 1) {
                    let item_id = p.item_id.clone();
                    self.events.push(RenderEvent::ItemEnd { block, log_date, item_id });
                }
            }
        }
    }

    /// Keeps the voices of items sounding in this block and of those starting within the next
    /// 2 s; runs after every block, written or not.
    fn drop_voices(&mut self, used: &HashSet<VoiceKey>, b1: u64) {
        let soon = b1.saturating_add(MAX_PREPARE_BLOCKS * FRAMES_PER_BLOCK);
        let mut retired = 0;
        self.voices.retain(|k, v| {
            let keep = used.contains(k) || (k.start_frame >= b1 && k.start_frame < soon);
            if !keep {
                retired += v.opens;
            }
            keep
        });
        self.retired_opens += retired;
    }
}

/// Program frames `[k × 480, k × 480 + 480)`.
fn block_frames(block: u64) -> (u64, u64) {
    let b0 = block.saturating_mul(FRAMES_PER_BLOCK);
    (b0, b0.saturating_add(FRAMES_PER_BLOCK))
}

/// The UTC date of a block.
fn day_of(block: u64) -> Date {
    let seconds = i64::try_from(block / BLOCKS_PER_SECOND).unwrap_or(i64::MAX);
    OffsetDateTime::from_unix_timestamp(seconds).map_or(Date::MAX, |t| t.date())
}

/// The program frame of an instant (0 before 1970), as the timeline counts it.
fn time_frame(t: OffsetDateTime) -> u64 {
    let ns = u128::try_from(t.unix_timestamp_nanos()).unwrap_or(0);
    u64::try_from(ns * u128::from(FRAMES_PER_SECOND) / 1_000_000_000).unwrap_or(u64::MAX)
}

fn end_frame(p: &Placed) -> u64 {
    p.start_frame.saturating_add(p.file_to - p.file_from)
}

fn fade_factor(fade: Option<(u64, u32)>, f: u64) -> f32 {
    match fade {
        Some((f0, len)) if f >= f0 => {
            let end = f0 + u64::from(len);
            if f >= end { 0.0 } else { (end - f) as f32 / len as f32 }
        }
        _ => 1.0,
    }
}

/// A timeline with its items in mix order: (start frame, item id).
fn sorted(mut tl: Timeline) -> Timeline {
    tl.placed.sort_by(|a, b| (a.start_frame, &a.item_id).cmp(&(b.start_frame, &b.item_id)));
    tl
}

/// The frames of the segment its items cover, as sorted disjoint runs inside
/// `[from_frame, to_frame)`.
fn coverage(tl: &Timeline) -> Vec<(u64, u64)> {
    let mut spans: Vec<(u64, u64)> = tl
        .placed
        .iter()
        .map(|p| (p.start_frame.max(tl.from_frame), end_frame(p).min(tl.to_frame)))
        .filter(|(s, e)| s < e)
        .collect();
    spans.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

/// The runs of the segment no item covers.
fn uncovered(tl: &Timeline) -> Vec<(u64, u64)> {
    let mut runs = Vec::new();
    let mut at = tl.from_frame;
    for (s, e) in coverage(tl) {
        if s > at {
            runs.push((at, s));
        }
        at = e;
    }
    if at < tl.to_frame {
        runs.push((at, tl.to_frame));
    }
    runs
}

fn file_state(path: &Path) -> FileState {
    let m = fs::metadata(path).ok()?;
    let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    Some((m.len(), mtime.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))))
}

/// A log date without a usable log, with what its file looked like and why it is unusable.
type Unreadable = (Date, FileState, String);

/// What [`read_log_set`] found: the logs, the dates without one and what their file looked
/// like, the unreadable files among those, and the dates of the logs with their file's state.
type LogSetRead = (Vec<Log>, Vec<(Date, FileState)>, Vec<Unreadable>, Vec<(Date, FileState)>);

/// The logs dated `day` − 1, `day` and `day` + 1 that exist and parse; the dates without one
/// and what their file looked like; the unreadable files among those; and what the files of
/// the logs read looked like.
fn read_log_set(station_dir: &Path, day: Date) -> LogSetRead {
    let mut logs = Vec::new();
    let mut missing = Vec::new();
    let mut unreadable = Vec::new();
    let mut loaded = Vec::new();
    for date in [day.previous_day(), Some(day), day.next_day()].into_iter().flatten() {
        let path = log_path(station_dir, date);
        let state = file_state(&path);
        if state.is_none() {
            missing.push((date, None));
            continue;
        }
        let parsed = fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|json| aired_log::parse(&json).map_err(|e| e.to_string()))
            .and_then(|log| {
                if log.date == date {
                    Ok(log)
                } else {
                    Err(format!("the file holds the log for {}", log.date))
                }
            });
        match parsed {
            Ok(log) => {
                loaded.push((date, state));
                logs.push(log);
            }
            Err(reason) => {
                missing.push((date, state));
                unreadable.push((date, state, reason));
            }
        }
    }
    (logs, missing, unreadable, loaded)
}
