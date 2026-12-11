//! The block renderer: block `k` of the program, mixed from the files the timeline places.
//!
//! [`Renderer::render_block`] is a pure function of the published log versions, the index rows
//! the as-of rule selects, the skip list, the audio files and `k`. It does not depend on when the
//! process started, on which blocks were rendered before or in what order, or on
//! [`Renderer::prepare`]: two engines that never talk to each other write bit-identical blocks,
//! so the output can switch between them inaudibly. What the renderer keeps between calls (the
//! loaded logs, built segments, open decoders) is only a cache of that function.
//!
//! Which segment holds a frame, and which log versions it is built from, is the
//! [`Planner`]'s rule (a segment on air keeps the versions it started with; a newly published
//! version takes over when it ends): the renderer asks its planner and nothing else.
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
//! 3. **Voices.** Each sounding item's file frames come from its voice ([`crate::voice`]),
//!    which reads the row's Aired store file (`<station>/store/<store_file>`) at a computed
//!    offset: no codec is involved, and starting mid-file is a seek. When a voice cannot give
//!    every frame the block needs from it (store file missing or not openable, an I/O error,
//!    the file ending early), the block is not written either: silence is never written in
//!    place of programme. Nor is a block whose mix is not finite. A store file that cannot be
//!    opened or read (including an I/O error part-way) is tried again at most once per second
//!    of block time; a failure inside a file holds from its exact frame, whatever the reads.
//!    Store files are never rewritten, so nothing is compared with the index's size or time.
//! 4. **Mix.** For each frame, starting from 0.0, `sample × gain × fade` of every item sounding
//!    there is added in (start frame, item id) order, in `f32`, then the sum is clamped to
//!    ±1.0. The fade factor for `fade_out = (f0, len)` at frame `f` is 1 before `f0`,
//!    `(f0 + len − f) / len` from `f0` on (computed in `f32`), and 0 from `f0 + len`.
//! 5. **Stops** (`state/commands.jsonl`, [`crate::stopped_at`]). A stopped block is written as
//!    silence (all zeros), whatever the timeline holds, and its item events still follow the
//!    timeline. A block that is not stopped is faded when the first stopped block after it, F,
//!    starts within `hard_fade_ms` (L frames) of its frames: each clamped sample at frame `f`
//!    is multiplied by `(F × 480 − f) / L` (in `f32`) where `F × 480 − f ≤ L`, so the fade
//!    ends exactly at F's first frame. Nothing else fades: a resume plays at full level from
//!    its block, and a block between a resume and a stop less than L later starts its fade
//!    part-way. A block the timeline leaves unwritten stays unwritten while fading.
//!
//! What is read from disk, and when:
//!
//! - Logs: only published versions (`state/logs.jsonl` and `state/logs/`), never `logs/`. The
//!   versions for block `k` are those in force for the dates D − 1, D and D + 1, D being the
//!   UTC date of `k`, applied by the planner's takeover rule. A version that cannot be read or
//!   fails its fnv check counts as absent and is reported once ([`RenderEvent::LogUnreadable`]);
//!   one whose read failed is tried again at most once per second of block time.
//! - The three state lists (`logs.jsonl`, `skips.jsonl`, `commands.jsonl`) are looked at
//!   (`stat`) before every block, by [`Renderer::refresh_state`] or else by the render itself,
//!   and read only when a length changed. A list that cannot be looked at or read keeps what
//!   was read before, reported once per outage. A change drops only what it can affect from
//!   the planner's cache; a stop or resume drops nothing (the timeline is the same).
//! - The index is opened read-only when the renderer is made and, while it does not exist yet,
//!   tried again at most once per second of block time.
//! - Segments are built once and kept (a few at a time). [`Renderer::prepare`] builds a
//!   segment beyond the one holding its first block only when its anchor is at most 30 s after
//!   that block: index answers are final only once the as-of instant (anchor − 60 s) is safely
//!   in the past, and an engine renders close to real time, so 30 s ahead still leaves that
//!   instant 30 s behind.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aired_library::STORE_DIR;
use time::Date;

use crate::commands::{COMMANDS_FILE, Hold, HoldRecord, next_stop_after, read_holds, stopped_at};
use crate::planner::{Found, NewRecord, Planner, RecordKind, file_len};
use crate::timeline::{FRAMES_PER_BLOCK, Outcome, Placed, RenderError, Settings, Timeline};
use crate::voice::{DecodeObserver, Failure, Voice};

/// Interleaved stereo samples in one block.
const BLOCK_SAMPLES: usize = 2 * FRAMES_PER_BLOCK as usize;
const BLOCKS_PER_SECOND: u64 = 100;
const FRAMES_PER_SECOND: u64 = 48_000;
/// How far past a block a segment may be built for it (see the module docs).
const AHEAD_LIMIT_FRAMES: u64 = 30 * FRAMES_PER_SECOND;
/// `prepare` looks at most this many blocks ahead, so a voice holds about 2 s read ahead.
const MAX_PREPARE_BLOCKS: u64 = 200;
/// The wall-clock time one `prepare` call may spend reading ahead, unless set otherwise. A
/// render itself never waits on it: it reads store files at computed offsets, so starting
/// mid-file is one seek and there is no catch-up.
pub const DEFAULT_PREPARE_BUDGET: Duration = Duration::from_millis(5);

/// Something the renderer noticed. Events never change what is rendered. Run events (`NoLog`,
/// `Gap`) and item events (`ItemStart`, `ItemEnd`, `StandIn`) come from blocks rendered in
/// rising order (a block at or before one already rendered adds none); item events follow the
/// timeline, whether the block was written or not; a voice failure is
/// reported by the first rendered block it leaves unwritten, once per item and kind of failure;
/// an unreadable log version once.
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
    /// The item's store file could not be read (an I/O error: blocks needing it are not
    /// written until a later try, at most once per second of block time, succeeds), or it ended
    /// early or failed inside (blocks needing it from that exact frame on are not written).
    DecodeFailed { block: u64, log_date: Date, item_id: String, path: String, reason: String },
    /// The item's store file is missing or cannot be opened as one; blocks needing it are not
    /// written until a later try (at most once per second of block time) opens it.
    FileMismatch { block: u64, log_date: Date, item_id: String, path: String },
    /// Published version `version` of the log for `log_date` could not be read, or failed its
    /// fnv check: it counts as absent, and the version before it is used.
    LogUnreadable { block: u64, log_date: Date, version: u32, reason: String },
    /// The skip list could not be read: the previous list stays in force and the read is tried
    /// again at the next refresh. Once per outage.
    SkipsUnreadable { block: u64, reason: String },
    /// The stop / resume list could not be looked at or read: as for the skip list.
    CommandsUnreadable { block: u64, reason: String },
    /// The list of published log versions could not be looked at or read: as for the skip
    /// list.
    LogListUnreadable { block: u64, reason: String },
    /// The first block of a run of stopped blocks rendered in rising order (or the first block
    /// a renderer rendered, if stopped). Once per run.
    Stopped { block: u64 },
    /// The first block not stopped after a run of stopped ones. Once per run.
    Resumed { block: u64 },
    /// A segment has no hard item to anchor it: it is anchored on the first item of the logs in
    /// force, which moves when the set of logs changes. Once per segment; `block` holds the
    /// segment's first frame.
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

/// The part `[lo, hi)` of a block that one segment holds.
struct Piece {
    tl: Arc<Timeline>,
    /// The segment's first frame here: later than `tl.from_frame` when it was joined part-way.
    from: u64,
    lo: u64,
    hi: u64,
}

pub struct Renderer {
    station_dir: PathBuf,
    settings: Settings,
    /// Which segment holds a frame (it keeps the built segments).
    planner: Planner,
    /// The second of block time the index and versions that failed to read were last tried.
    checked_second: Option<u64>,
    /// The stop / resume list, its length when last read (None: not there), and whether it is
    /// failing to read now.
    holds: Vec<HoldRecord>,
    holds_len: Option<u64>,
    holds_failing: bool,
    /// The state lists were looked at by `refresh_state` since the last render.
    state_fresh: bool,
    /// The latest block rendered or prepared (stamps events `refresh_state` raises).
    at_block: u64,
    /// Records read since `take_new_records` was last called.
    new_records: Vec<NewRecord>,
    voices: HashMap<VoiceKey, Voice>,
    /// Opens done by voices since dropped.
    retired_opens: u64,
    events: Vec<RenderEvent>,
    /// (item, kind of failure) already reported.
    reported_items: HashSet<(VoiceKey, u8)>,
    /// Told about every call into the decoder (see [`Renderer::set_decode_observer`]).
    observer: Option<DecodeObserver>,
    /// A test hook: the item whose voice's next read fails with an I/O error.
    read_fault: Option<String>,
    /// Wall-clock time per `prepare` call.
    prepare_budget: Duration,
    /// The latest block that produced run and item events, and the latest block of the
    /// current no-log run and gap run.
    events_through: Option<u64>,
    nolog_through: Option<u64>,
    gap_through: Option<u64>,
    /// Whether the latest block that produced events was stopped.
    stopped_through: Option<bool>,
}

impl Renderer {
    /// A renderer for the station at `station_dir`. Nothing needs to exist yet: until the
    /// index and a log appear, blocks are not written ([`RenderEvent::NoLog`]).
    pub fn new(station_dir: &Path, settings: Settings) -> Result<Renderer, RenderError> {
        let mut r = Renderer {
            station_dir: station_dir.to_path_buf(),
            planner: Planner::open(station_dir, settings.clone())?,
            settings,
            checked_second: None,
            holds: Vec::new(),
            holds_len: None,
            holds_failing: false,
            state_fresh: false,
            at_block: 0,
            new_records: Vec::new(),
            voices: HashMap::new(),
            retired_opens: 0,
            events: Vec::new(),
            reported_items: HashSet::new(),
            observer: None,
            read_fault: None,
            prepare_budget: DEFAULT_PREPARE_BUDGET,
            events_through: None,
            nolog_through: None,
            gap_through: None,
            stopped_through: None,
        };
        r.refresh_holds(0);
        // What is there at the start is not news.
        r.new_records.clear();
        Ok(r)
    }

    /// Fills `out` (960 samples: 480 stereo frames) with block `block` and returns true; or
    /// returns false and leaves `out` untouched when the block is not to be written: no log,
    /// a gap longer than the tolerance, or an item whose store file cannot give its frames. A
    /// stopped block is always written (silence). A written block is the same whatever came
    /// before.
    pub fn render_block(&mut self, block: u64, out: &mut [f32]) -> Result<bool, RenderError> {
        assert_eq!(out.len(), BLOCK_SAMPLES, "render_block: a block is {BLOCK_SAMPLES} samples");
        self.at_block = block;
        if !std::mem::take(&mut self.state_fresh) {
            self.refresh_files(block);
        }
        self.refresh_second(block);
        let fresh = self.events_through.is_none_or(|t| block > t);
        if fresh {
            self.events_through = Some(block);
        }
        let stopped = stopped_at(&self.holds, block);
        if fresh {
            self.hold_events(block, stopped);
        }
        let (b0, b1) = block_frames(block);
        if stopped {
            // Silence, written; the timeline moves on underneath (its item events too).
            if fresh {
                if !self.has_logs(block) {
                    self.note_no_log(block);
                } else if let Ok((pieces, _)) = self.pieces(b0, b1) {
                    self.item_events(block, &pieces);
                }
            }
            self.drop_voices(&HashSet::new(), b1);
            out.fill(0.0);
            return Ok(true);
        }
        if !self.has_logs(block) {
            if fresh {
                self.note_no_log(block);
            }
            self.drop_voices(&HashSet::new(), b1);
            return Ok(false);
        }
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
        let mut acc = [0.0f32; BLOCK_SAMPLES];
        for &(p, lo, hi) in &sounding {
            let key = VoiceKey::of(p);
            let n0 = p.file_from + (lo - p.start_frame);
            let (voice, obs) = self.voice(&key, p);
            let samples = match voice.frames(n0, n0 + (hi - lo), second, obs) {
                Ok(samples) => samples,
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
        self.stop_fade(block, out);
        Ok(true)
    }

    /// Whether `block` is stopped, by the stop / resume list as last read.
    pub fn stopped(&self, block: u64) -> bool {
        stopped_at(&self.holds, block)
    }

    /// Looks at the three state lists (`logs.jsonl`, `skips.jsonl`, `commands.jsonl`) with one
    /// `stat` each and reads those whose length changed. True when what they hold changed. The
    /// next [`Renderer::render_block`] then does not look again. What was read new is kept for
    /// [`Renderer::take_new_records`].
    pub fn refresh_state(&mut self) -> bool {
        let changed = self.refresh_files(self.at_block);
        self.state_fresh = true;
        changed
    }

    /// The records (list entries, skips, stops and resumes) read since the last call, not
    /// counting those there when the renderer was made, oldest first.
    pub fn take_new_records(&mut self) -> Vec<NewRecord> {
        self.new_records.append(&mut self.planner.take_new_records());
        std::mem::take(&mut self.new_records)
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
        self.at_block = block;
        self.refresh_files(block);
        self.refresh_second(block);
        if !self.has_logs(block) {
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
            let Ok(Some(Found { tl, .. })) = self.segment_at(f) else {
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
                let (voice, obs) = self.voice(&key, p);
                let (did, more) = voice.prepare(second, obs);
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

    /// The items with at least one frame in `block`, in mix order: (log date, item id).
    pub fn sounding(&mut self, block: u64) -> Vec<(Date, String)> {
        let (b0, b1) = block_frames(block);
        let mut found = Vec::new();
        let mut f = b0;
        while f < b1 {
            let Ok(Some(Found { tl, .. })) = self.segment_at(f) else {
                break;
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

    /// How many stretches were built so far (a test hook: what a change costs).
    #[doc(hidden)]
    pub fn stretch_builds(&self) -> u64 {
        self.planner.stretch_builds()
    }

    // --- what is on disk ---------------------------------------------------------------

    /// Looks at the three state lists and reads those whose length changed. True when one
    /// changed.
    fn refresh_files(&mut self, block: u64) -> bool {
        let list = self.planner.refresh_list(block);
        let skips = self.planner.refresh_skips(block);
        let holds = self.refresh_holds(block);
        self.events.append(&mut self.planner.take_events());
        self.new_records.append(&mut self.planner.take_new_records());
        list || skips || holds
    }

    /// Once per second of block time: opens the index if it is not open yet, and tries again
    /// the log versions whose read failed.
    fn refresh_second(&mut self, block: u64) {
        let second = block / BLOCKS_PER_SECOND;
        if self.checked_second != Some(second) {
            self.checked_second = Some(second);
            self.planner.retry_absent();
            self.planner.open_index();
            self.events.append(&mut self.planner.take_events());
        }
    }

    /// Re-reads the stop / resume list when its length changed. True when it changed. Nothing
    /// in the planner depends on it.
    fn refresh_holds(&mut self, block: u64) -> bool {
        let state = self.station_dir.join("state");
        let read = file_len(&state.join(COMMANDS_FILE)).and_then(|len| {
            if len == self.holds_len {
                return Ok(None);
            }
            read_holds(&state).map(|holds| Some((len, holds)))
        });
        let (len, holds) = match read {
            Ok(None) => {
                self.holds_failing = false;
                return false;
            }
            Ok(Some(found)) => found,
            Err(e) => {
                // The length is not taken, so the next look tries again.
                if !self.holds_failing {
                    self.holds_failing = true;
                    self.events.push(RenderEvent::CommandsUnreadable { block, reason: e.to_string() });
                }
                return false;
            }
        };
        self.holds_len = len;
        self.holds_failing = false;
        if holds == self.holds {
            return false;
        }
        let old = std::mem::replace(&mut self.holds, holds);
        // A stop or resume can change the fade of the blocks before it.
        let fade_blocks = self.fade_frames().div_ceil(FRAMES_PER_BLOCK);
        let record = |h: &HoldRecord| NewRecord {
            kind: match h.kind {
                Hold::Stop => RecordKind::Stop,
                Hold::Resume => RecordKind::Resume,
            },
            from_block: h.from_block,
            changes_from: h.from_block.saturating_sub(fade_blocks),
        };
        let added: Vec<NewRecord> = if self.holds.starts_with(&old) {
            self.holds[old.len()..].iter().map(record).collect()
        } else {
            self.holds.iter().filter(|h| !old.contains(h)).map(record).collect()
        };
        self.new_records.extend(added);
        true
    }

    /// The fade before a stop, in frames.
    fn fade_frames(&self) -> u64 {
        u64::from(self.settings.hard_fade_ms) * (FRAMES_PER_SECOND / 1_000)
    }

    /// The stop and resume events for a block rendered in rising order.
    fn hold_events(&mut self, block: u64, stopped: bool) {
        match (self.stopped_through, stopped) {
            (Some(true), false) => self.events.push(RenderEvent::Resumed { block }),
            (None | Some(false), true) => self.events.push(RenderEvent::Stopped { block }),
            _ => {}
        }
        self.stopped_through = Some(stopped);
    }

    /// A no-log block rendered in rising order: one event per run.
    fn note_no_log(&mut self, block: u64) {
        if self.nolog_through.is_none_or(|t| t + 1 != block) {
            self.events.push(RenderEvent::NoLog { block });
        }
        self.nolog_through = Some(block);
    }

    /// Fades the written block `block` (not stopped) towards the stop that follows it within
    /// the hard fade, if one does (see the module docs).
    fn stop_fade(&self, block: u64, out: &mut [f32]) {
        let len = self.fade_frames();
        if len == 0 {
            return;
        }
        let within = 1 + len.div_ceil(FRAMES_PER_BLOCK);
        let Some(stop) = next_stop_after(&self.holds, block, within) else {
            return;
        };
        let end = stop.saturating_mul(FRAMES_PER_BLOCK);
        let b0 = block_frames(block).0;
        for (j, pair) in out.chunks_exact_mut(2).enumerate() {
            let f = b0 + j as u64;
            if end - f <= len {
                let g = (end - f) as f32 / len as f32;
                pair[0] *= g;
                pair[1] *= g;
            }
        }
    }

    /// Whether there is anything to play from: the index, and a log version in force or a
    /// stretch still on air from a date no longer read.
    fn has_logs(&mut self, block: u64) -> bool {
        let has = self.planner.has_index() && self.planner.has_logs(block);
        self.events.append(&mut self.planner.take_events());
        has
    }

    // --- segments and gaps -------------------------------------------------------------

    /// The segment holding program frame `f`, by the planner's rule.
    fn segment_at(&mut self, f: u64) -> Result<Option<Found>, RenderError> {
        let found = self.planner.found_at(f);
        self.events.append(&mut self.planner.take_events());
        found
    }

    /// The segments holding frames `[b0, b1)`, in order, and whether they hold all of them
    /// (false when, from some frame on, no segment does).
    fn pieces(&mut self, b0: u64, b1: u64) -> Result<(Vec<Piece>, bool), RenderError> {
        let mut pieces = Vec::new();
        let mut f = b0;
        while f < b1 {
            let Some(Found { from, tl, .. }) = self.segment_at(f)? else {
                return Ok((pieces, false));
            };
            let hi = b1.min(tl.to_frame);
            pieces.push(Piece { tl, from, lo: f, hi });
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
                if c <= piece.lo || a >= piece.hi || c <= piece.from {
                    continue;
                }
                gap = Some(false);
                let a = a.max(piece.from);
                if self.run_is_long(b0, &piece.tl, piece.from, a, c, tolerance)? {
                    return Ok(Some(true));
                }
            }
        }
        Ok(gap)
    }

    /// Whether the uncovered run `[a, c)` of segment `tl` (which holds frames from `from` on),
    /// followed into the segments after and before it while it reaches their edges, is longer
    /// than `tolerance` frames.
    #[allow(clippy::too_many_arguments)]
    fn run_is_long(
        &mut self,
        b0: u64,
        tl: &Timeline,
        from: u64,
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
            let Some(Found { from, tl: seg, .. }) = self.segment_at(next)? else {
                return Ok(true);
            };
            // A segment joined part-way holds frames only from `from` on.
            let covered = coverage(&seg).into_iter().filter(|&(_, e)| e > from).map(|(s, _)| s.max(from)).next();
            let lead = covered.unwrap_or(seg.to_frame) - from;
            len += lead;
            open = lead == seg.to_frame - from;
            next = seg.to_frame;
        }
        let (mut open, mut prev) = (a <= from, from);
        while open && len <= tolerance {
            if prev == 0 {
                return Ok(true);
            }
            let Some(Found { from, tl: seg, .. }) = self.segment_at(prev - 1)? else {
                return Ok(true);
            };
            let last_covered = coverage(&seg).last().map_or(from, |&(_, e)| e.max(from));
            let trail = seg.to_frame - last_covered;
            len += trail;
            open = trail == seg.to_frame - from;
            prev = from;
        }
        Ok(len > tolerance)
    }

    // --- voices and events -------------------------------------------------------------

    /// The voice for a placed item (made when first needed), and the decode observer.
    fn voice(&mut self, key: &VoiceKey, p: &Placed) -> (&mut Voice, &mut Option<DecodeObserver>) {
        let path = self.station_dir.join(STORE_DIR).join(&p.store_file);
        let voice = self
            .voices
            .entry(key.clone())
            .or_insert_with(|| Voice::new(path, p.log_date, p.item_id.clone()));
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
            Failure::Decode(reason) => (2, Some(reason)),
            Failure::Io(reason) => (3, Some(reason)),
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
