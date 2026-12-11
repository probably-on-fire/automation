//! Core logic of the output process: block selection, the device-buffer cursor, the start rule
//! and tap records. Everything on the audio path here is allocation-free.

pub mod clock;

pub use aired_ring::checksum;
use aired_ring::{BlockSource, ControlBlock, Geometry, PlayheadSnapshot, RingReader};
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

/// Where the output took a block from. The discriminant is the byte stored in tap records.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    EngineA = 1,
    EngineB = 2,
    Fallback = 3,
    Silence = 4,
}

impl Source {
    /// The source whose byte is `b` (the byte in tap records and in the control block's
    /// source field): 1 engine A, 2 engine B, 3 fallback, 4 silence. None for any other byte
    /// (0 is what a control block holds before its first block).
    pub fn from_u8(b: u8) -> Option<Source> {
        match b {
            1 => Some(Source::EngineA),
            2 => Some(Source::EngineB),
            3 => Some(Source::Fallback),
            4 => Some(Source::Silence),
            _ => None,
        }
    }

    /// The name in `source` events: `a`, `b`, `fallback` or `silence`.
    pub fn name(self) -> &'static str {
        match self {
            Source::EngineA => "a",
            Source::EngineB => "b",
            Source::Fallback => "fallback",
            Source::Silence => "silence",
        }
    }

    /// The source a `source` event names (the inverse of [`Source::name`]).
    pub fn from_name(name: &str) -> Option<Source> {
        [Source::EngineA, Source::EngineB, Source::Fallback, Source::Silence].into_iter().find(|s| s.name() == name)
    }
}

/// What [`select_block`] chose and the peak of the block it built.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Selected {
    pub source: Source,
    /// Peak absolute sample of the even (left) and odd (right) samples of the interleaved
    /// block, after the live mix and the clamp: what goes on towards the card.
    pub peak_l: f32,
    pub peak_r: f32,
}

/// Builds block `index` into `out`: engine A, else engine B, else the fallback, else silence
/// (with `force_fallback`: the fallback first, then A, then B, then silence); then adds the
/// live block if `live` has it. Finally every finite sample is clamped to [-1.0, 1.0] and
/// every NaN or ±infinity becomes 0.0, so an engine bug can never send non-finite values or
/// full-scale DC to the card. The peaks are taken in that same last pass.
///
/// `out` and `scratch` are both `block_samples()` long; `scratch` receives the live block.
/// A source that fails part-way may scribble on `out`; the next source or the silence path
/// overwrites all of it. No allocation, no locks, no I/O.
#[allow(clippy::too_many_arguments)]
pub fn select_block(
    index: u64,
    a: Option<&dyn BlockSource>,
    b: Option<&dyn BlockSource>,
    fallback: Option<&dyn BlockSource>,
    live: Option<&dyn BlockSource>,
    force_fallback: bool,
    out: &mut [f32],
    scratch: &mut [f32],
) -> Selected {
    debug_assert_eq!(out.len(), scratch.len(), "select_block: out and scratch differ in length");
    let order = if force_fallback {
        [(fallback, Source::Fallback), (a, Source::EngineA), (b, Source::EngineB)]
    } else {
        [(a, Source::EngineA), (b, Source::EngineB), (fallback, Source::Fallback)]
    };
    let mut chosen = Source::Silence;
    for (src, tag) in order {
        if let Some(src) = src {
            if src.read_block(index, out) {
                chosen = tag;
                break;
            }
        }
    }
    if chosen == Source::Silence {
        out.fill(0.0);
    }
    if let Some(live) = live {
        if live.read_block(index, scratch) {
            for (o, l) in out.iter_mut().zip(scratch.iter()) {
                *o += *l;
            }
        }
    }
    let mut peak = [0.0f32; 2];
    for (i, o) in out.iter_mut().enumerate() {
        *o = if o.is_finite() { o.clamp(-1.0, 1.0) } else { 0.0 };
        let p = &mut peak[i & 1];
        *p = p.max(o.abs());
    }
    Selected { source: chosen, peak_l: peak[0], peak_r: peak[1] }
}

/// The start of a run of consecutive blocks from one source, handed from the audio callback to
/// the main thread, which writes it as a `source` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceChange {
    pub block: u64,
    pub source: Source,
    /// Hand-overs that failed just before this one (the queue was full): what played between
    /// the previous change and this block is not known.
    pub lost_before: u64,
    /// The block fetched just before this one, when this one does not follow it (a clock
    /// jump, forwards or backwards): the previous run ended with it.
    pub after: Option<u64>,
    /// The first hand-over of a stream (a new process, or the device opened again).
    pub start: bool,
}

/// The audio callback's side of the source record: tells which fetched blocks start a run.
#[derive(Debug, Default)]
pub struct SourceRuns {
    /// The last block fetched, and its source.
    last: Option<(u64, Source)>,
    /// Failed hand-overs since the last one that got through.
    lost: u64,
    /// A hand-over has got through.
    sent_any: bool,
}

impl SourceRuns {
    pub fn new() -> SourceRuns {
        SourceRuns::default()
    }

    /// Block `index` was fetched from `source`. If it starts a run (the first block, another
    /// source than the block before, or not the block after the last one: a jump, which also
    /// names that last block in `after`), a [`SourceChange`] goes to `send`. When `send`
    /// refuses it (a full queue), the loss is counted and the next block is sent whatever its
    /// source, carrying the count. Returns false when a hand-over failed. No allocation.
    pub fn fetched(&mut self, index: u64, source: Source, send: &mut dyn FnMut(SourceChange) -> bool) -> bool {
        let prev = self.last;
        let follows = prev.is_some_and(|(k, _)| index == k.wrapping_add(1));
        let continues = follows && prev.is_some_and(|(_, s)| s == source);
        self.last = Some((index, source));
        if continues && self.lost == 0 {
            return true;
        }
        let after = if follows { None } else { prev.map(|(k, _)| k) };
        let change = SourceChange { block: index, source, lost_before: self.lost, after, start: !self.sent_any };
        if send(change) {
            self.lost = 0;
            self.sent_any = true;
            true
        } else {
            self.lost = self.lost.saturating_add(1);
            false
        }
    }
}

/// A run of consecutive blocks played from one source, as read back from the events file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceRun {
    pub from_block: u64,
    /// The block after the run's last one (exclusive).
    pub to_block: u64,
    pub source: Source,
}

/// Reads the source record out of the output's events-file lines (both files of a rotation,
/// the older `.1` first, can be chained) and returns its runs, in file order, each with an
/// explicit end, following the reading rule in the aired-output program's docs (`main.rs`).
/// What is not known (a `source_unknown` hole) is simply absent. Lines that are not JSON (a
/// torn last line), other events and unknown source names are skipped.
///
/// File order is play order. After a backward clock jump, or a restart with the clock stepped
/// back, later runs can cover block numbers an earlier run already covered: both were played,
/// one after the other. Do not sort, merge or deduplicate runs by block number.
pub fn source_runs(lines: impl Iterator<Item = String>) -> Vec<SourceRun> {
    /// The open run: its first block, source, and the last block known to have played in it.
    struct Open {
        from: u64,
        source: Source,
        last: u64,
    }
    let close = |runs: &mut Vec<SourceRun>, o: Open, end: u64| {
        // A run holds at least its first block.
        runs.push(SourceRun { from_block: o.from, to_block: end.max(o.from.saturating_add(1)), source: o.source });
    };
    let mut runs = Vec::new();
    let mut open: Option<Open> = None;
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        let block = v["block"].as_u64();
        let source = v["source"].as_str().and_then(Source::from_name);
        match v["kind"].as_str() {
            Some("source") => {
                let (Some(block), Some(source)) = (block, source) else { continue };
                if let Some(o) = open.take() {
                    let end = if v["start"].as_bool() == Some(true) {
                        o.last.saturating_add(1)
                    } else if let Some(k) = v["after"].as_u64() {
                        k.saturating_add(1)
                    } else {
                        block
                    };
                    close(&mut runs, o, end);
                }
                open = Some(Open { from: block, source, last: block });
            }
            Some("source_at") => {
                if let (Some(o), Some(block)) = (open.as_mut(), block) {
                    if source == Some(o.source) {
                        o.last = o.last.max(block);
                    }
                }
            }
            Some("source_unknown") => {
                if let Some(o) = open.take() {
                    let end = o.last.saturating_add(1);
                    close(&mut runs, o, end);
                }
            }
            _ => {}
        }
    }
    if let Some(o) = open.take() {
        let end = o.last.saturating_add(1);
        close(&mut runs, o, end);
    }
    runs
}

/// One played block, as written to the tap file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapRecord {
    pub block_index: u64,
    pub source: Source,
    pub checksum: u64,
    pub wall_ns: u64,
}

/// Size of one tap record on disk.
pub const TAP_RECORD_BYTES: usize = 32;

impl TapRecord {
    /// 32 bytes, little-endian: block_index | source as u8 + 7 zero bytes | checksum | wall_ns.
    pub fn to_bytes(&self) -> [u8; TAP_RECORD_BYTES] {
        let mut b = [0u8; TAP_RECORD_BYTES];
        b[0..8].copy_from_slice(&self.block_index.to_le_bytes());
        b[8] = self.source as u8;
        b[16..24].copy_from_slice(&self.checksum.to_le_bytes());
        b[24..32].copy_from_slice(&self.wall_ns.to_le_bytes());
        b
    }

    fn from_bytes(b: &[u8; TAP_RECORD_BYTES]) -> Option<TapRecord> {
        let u64_at = |i: usize| {
            let mut w = [0u8; 8];
            w.copy_from_slice(&b[i..i + 8]);
            u64::from_le_bytes(w)
        };
        Some(TapRecord {
            block_index: u64_at(0),
            source: Source::from_u8(b[8])?,
            checksum: u64_at(16),
            wall_ns: u64_at(24),
        })
    }
}

/// Parses a tap file. A trailing partial record is ignored. Parsing stops at the first record
/// whose source byte is not 1–4: everything from there on is treated as corrupt, and the records
/// before it are returned. Never panics.
pub fn read_taps(bytes: &[u8]) -> Vec<TapRecord> {
    let mut recs = Vec::with_capacity(bytes.len() / TAP_RECORD_BYTES);
    for chunk in bytes.chunks_exact(TAP_RECORD_BYTES) {
        let Ok(raw) = <&[u8; TAP_RECORD_BYTES]>::try_from(chunk) else { break };
        let Some(rec) = TapRecord::from_bytes(raw) else { break };
        recs.push(rec);
    }
    recs
}

/// The block an output starts at. With no previous playhead: the wall clock in blocks,
/// `now_ns / block_ns`. Otherwise the previous playhead plus the blocks elapsed since it,
/// so a restart skips the gap. A clock stepped backwards never rewinds (no time elapsed);
/// all arithmetic saturates. A zero `block_ns` is treated as 1.
pub fn start_block(prev: Option<PlayheadSnapshot>, now_ns: u64, block_ns: u64) -> u64 {
    let block_ns = block_ns.max(1);
    match prev {
        None => now_ns / block_ns,
        Some(p) => p
            .playhead_block
            .saturating_add(now_ns.saturating_sub(p.playhead_wall_ns) / block_ns),
    }
}

/// Where the programme is at wall time `now_ns`: the block that contains it and the frame
/// within that block (rounded down). Saturates instead of overflowing.
pub fn on_clock(now_ns: u64, g: Geometry) -> (u64, usize) {
    let frame = u128::from(now_ns) * u128::from(g.sample_rate) / 1_000_000_000;
    let bf = u128::from(g.block_frames.max(1));
    let block = u64::try_from(frame / bf).unwrap_or(u64::MAX);
    let skip = usize::try_from(frame % bf).unwrap_or(0);
    (block, skip)
}

/// Where a stream starts: the block [`start_block`] chooses and the frame within it. When
/// that block is the one the wall clock is in (always on a first start), the start is
/// part-way into it, at the frame matching the clock; otherwise (a previous playhead says
/// another block, e.g. a clock stepped back, which never rewinds) at its first frame.
pub fn start_position(prev: Option<PlayheadSnapshot>, now_ns: u64, g: Geometry) -> (u64, usize) {
    let block = start_block(prev, now_ns, g.block_ns());
    let (clock_block, skip) = on_clock(now_ns, g);
    (block, if block == clock_block { skip } else { 0 })
}

/// Feeds a device buffer of any size from a stream of fixed-size blocks, carrying the
/// part-used block from one callback to the next.
pub struct Cursor {
    block: Vec<f32>,
    /// Frames per block and samples per block frame.
    block_frames: usize,
    block_channels: usize,
    /// Next frame to play from `block`; `>= block_frames` means a new block is needed.
    pos: usize,
    next_index: u64,
    /// Frames of the next fetched block to skip (a restart part-way into a block).
    skip: usize,
    device_channels: usize,
    first_channel: usize,
}

impl Cursor {
    /// A cursor whose first `next` call asks for `first_block`. `first_channel` is 0-based;
    /// left goes to `first_channel`, right to `first_channel + 1`.
    ///
    /// Panics unless `first_channel + 2 <= device_channels`.
    pub fn new(first_block: u64, g: Geometry, device_channels: u16, first_channel: u16) -> Cursor {
        assert!(
            u32::from(first_channel) + 2 <= u32::from(device_channels),
            "channels {}-{} (0-based) are not on a {device_channels}-channel device",
            first_channel,
            u32::from(first_channel) + 1,
        );
        let block_frames = g.block_frames as usize;
        Cursor {
            block: vec![0.0; g.block_samples()],
            block_frames,
            block_channels: usize::from(g.channels),
            pos: block_frames,
            next_index: first_block,
            skip: 0,
            device_channels: usize::from(device_channels),
            first_channel: usize::from(first_channel),
        }
    }

    /// Fills interleaved `out` (`device_channels` wide) frame by frame, calling
    /// `next(index, block)` whenever the current block is used up. Left/right go to
    /// `first_channel`/`first_channel + 1`, zero to every other channel. A trailing partial
    /// frame is left untouched. A mono block plays on both channels; a geometry with no
    /// frames or no channels plays silence and never calls `next`. No allocation.
    pub fn fill(&mut self, out: &mut [f32], next: &mut dyn FnMut(u64, &mut [f32])) {
        let fc = self.first_channel;
        for frame in out.chunks_exact_mut(self.device_channels) {
            frame.fill(0.0);
            let Some((left, right)) = self.next_frame(next) else { continue };
            if let Some([l, r]) = frame.get_mut(fc..fc + 2) {
                *l = left;
                *r = right;
            }
        }
    }

    /// The next programme frame as (left, right), fetching a block when the current one is
    /// used up; None (and no fetch) for a geometry with no frames or no channels.
    fn next_frame(&mut self, next: &mut dyn FnMut(u64, &mut [f32])) -> Option<(f32, f32)> {
        if self.block_frames == 0 || self.block_channels == 0 {
            return None;
        }
        if self.pos >= self.block_frames {
            next(self.next_index, &mut self.block);
            self.next_index = self.next_index.saturating_add(1);
            self.pos = std::mem::take(&mut self.skip).min(self.block_frames - 1);
        }
        let base = self.pos * self.block_channels;
        let left = self.block.get(base).copied().unwrap_or(0.0);
        let right = if self.block_channels > 1 { self.block.get(base + 1).copied().unwrap_or(0.0) } else { left };
        self.pos += 1;
        Some((left, right))
    }

    /// Fills interleaved stereo `out` with programme frames, calling `next` as [`Cursor::fill`]
    /// does (a mono block plays on both channels; an empty geometry gives silence). A trailing
    /// odd sample is left untouched. No allocation.
    pub fn fill_program(&mut self, out: &mut [f32], next: &mut dyn FnMut(u64, &mut [f32])) {
        for frame in out.chunks_exact_mut(2) {
            let (l, r) = self.next_frame(next).unwrap_or((0.0, 0.0));
            frame[0] = l;
            frame[1] = r;
        }
    }

    /// Writes stereo `program` frames into interleaved `out` (`device_channels` wide) as
    /// [`Cursor::fill`] places them: left/right on `first_channel`/`first_channel + 1`, zero
    /// on every other channel, as many frames as both hold. A trailing partial frame of `out`
    /// is left untouched. No allocation.
    pub fn route(&self, program: &[f32], out: &mut [f32]) {
        let fc = self.first_channel;
        for (frame, p) in out.chunks_exact_mut(self.device_channels).zip(program.chunks_exact(2)) {
            frame.fill(0.0);
            if let Some(pair) = frame.get_mut(fc..fc + 2) {
                pair.copy_from_slice(p);
            }
        }
    }

    /// Like [`Cursor::restart_at`], but block `index` is played from its frame `skip` (a
    /// skip past its end plays only its last frame). No allocation.
    pub fn restart_at_frame(&mut self, index: u64, skip: usize) {
        self.restart_at(index);
        self.skip = skip;
    }

    /// The index the next `next` call will ask for.
    pub fn next_unfetched(&self) -> u64 {
        self.next_index
    }

    /// Drops the rest of the current block; the next `next` call asks for `index`. No
    /// allocation: safe in the audio callback (the output uses it to choose its start block in
    /// the first callback, once the device is really playing).
    pub fn restart_at(&mut self, index: u64) {
        self.next_index = index;
        self.pos = self.block_frames;
        self.skip = 0;
    }
}

// --- what the audio callback reads, swappable while it runs --------------------------------

/// The four rings and the control block the audio callback uses, each replaceable by the main
/// thread while the stream plays (a file removed and made again is opened anew) without a lock
/// on the audio path.
///
/// Each slot is an atomic pointer to a value the main thread owns. The callback brackets its
/// use with [`Live::enter`], which counts it in `active`; [`Live::set_source`] and
/// [`Live::set_control`] swap a pointer and keep the old value in `retired`, and
/// [`Live::reclaim`] frees retired values only after seeing `active == 0` at a moment after the
/// swap. Every operation on `ptrs`/`active` is `SeqCst`, so a callback that loaded an old
/// pointer did its increment before the swap and its decrement before that zero was seen.
pub struct Live {
    /// Engine A, engine B, fallback, live; null = absent.
    sources: [AtomicPtr<RingReader>; 4],
    /// Never null.
    control: AtomicPtr<ControlBlock>,
    active: AtomicUsize,
    /// Swapped out, waiting until no callback can hold them. Main thread only.
    retired: Mutex<Vec<Retired>>,
}

enum Retired {
    Source(*mut RingReader),
    Control(*mut ControlBlock),
}

// SAFETY: the raw pointers are owned boxes, freed only by `reclaim` (once no callback can be
// using them) or `Drop`; RingReader and ControlBlock are themselves Send + Sync.
unsafe impl Send for Retired {}

fn into_ptr<T>(v: Option<T>) -> *mut T {
    v.map_or(std::ptr::null_mut(), |v| Box::into_raw(Box::new(v)))
}

/// What one audio callback sees. Valid until dropped.
pub struct LiveGuard<'a> {
    live: &'a Live,
}

impl Live {
    pub fn new(sources: [Option<RingReader>; 4], control: ControlBlock) -> Live {
        Live {
            sources: sources.map(|s| AtomicPtr::new(into_ptr(s))),
            control: AtomicPtr::new(into_ptr(Some(control))),
            active: AtomicUsize::new(0),
            retired: Mutex::new(Vec::new()),
        }
    }

    /// Audio thread: wait-free, no allocation.
    pub fn enter(&self) -> LiveGuard<'_> {
        self.active.fetch_add(1, Ordering::SeqCst);
        LiveGuard { live: self }
    }

    /// Main thread: puts `reader` (or nothing) in source slot `i` (0..4).
    pub fn set_source(&self, i: usize, reader: Option<RingReader>) {
        let Some(slot) = self.sources.get(i) else { return };
        let old = slot.swap(into_ptr(reader), Ordering::SeqCst);
        if !old.is_null() {
            self.retire(Retired::Source(old));
        }
    }

    /// Main thread: replaces the control block.
    pub fn set_control(&self, control: ControlBlock) {
        let old = self.control.swap(into_ptr(Some(control)), Ordering::SeqCst);
        self.retire(Retired::Control(old));
    }

    fn retire(&self, r: Retired) {
        if let Ok(mut v) = self.retired.lock() {
            v.push(r);
        }
    }

    /// Main thread: frees what was swapped out, if no callback is running right now. Returns
    /// how many values are still waiting.
    pub fn reclaim(&self) -> usize {
        let Ok(mut v) = self.retired.lock() else { return 0 };
        if v.is_empty() || self.active.load(Ordering::SeqCst) != 0 {
            return v.len();
        }
        for r in v.drain(..) {
            // SAFETY: each pointer came from Box::into_raw, was swapped out of its slot before
            // `active` was seen at 0, so no callback holds it, and it is freed only here.
            unsafe {
                match r {
                    Retired::Source(p) => drop(Box::from_raw(p)),
                    Retired::Control(p) => drop(Box::from_raw(p)),
                }
            }
        }
        0
    }

    /// Main thread: the current reader in slot `i`, to check it against its path. The
    /// reference is valid until the slot is next replaced (only the main thread replaces).
    pub fn source(&self, i: usize) -> Option<&RingReader> {
        let p = self.sources.get(i)?.load(Ordering::SeqCst);
        // SAFETY: only the main thread swaps or frees, and it is the caller.
        unsafe { p.as_ref() }
    }

    /// Main thread: the current control block (see [`Live::source`]).
    pub fn control(&self) -> &ControlBlock {
        let p = self.control.load(Ordering::SeqCst);
        // SAFETY: never null (set from a box in `new`/`set_control`); only the main thread
        // swaps or frees, and it is the caller.
        unsafe { &*p }
    }
}

impl LiveGuard<'_> {
    /// Source slot `i` for this callback.
    pub fn source(&self, i: usize) -> Option<&RingReader> {
        let p = self.live.sources.get(i)?.load(Ordering::SeqCst);
        // SAFETY: the guard is counted in `active`, so nothing loaded now is freed before it
        // is dropped (see the type docs).
        unsafe { p.as_ref() }
    }

    /// The control block for this callback.
    pub fn control(&self) -> &ControlBlock {
        let p = self.live.control.load(Ordering::SeqCst);
        // SAFETY: never null; protected by the guard as above.
        unsafe { &*p }
    }
}

impl Drop for LiveGuard<'_> {
    fn drop(&mut self) {
        self.live.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // Nobody else holds `self` now: free everything.
        for slot in &self.sources {
            let p = slot.swap(std::ptr::null_mut(), Ordering::SeqCst);
            if !p.is_null() {
                // SAFETY: from Box::into_raw, and no guard can exist (we are being dropped).
                unsafe { drop(Box::from_raw(p)) };
            }
        }
        let p = self.control.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if !p.is_null() {
            // SAFETY: as above.
            unsafe { drop(Box::from_raw(p)) };
        }
        self.active.store(0, Ordering::SeqCst);
        self.reclaim();
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use aired_ring::{Role, RingWriter, ctl_path, ring_path};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn files(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
        (ring_path(dir, "s1", Role::EngineA).unwrap(), ctl_path(dir, "s1", "main").unwrap())
    }

    #[test]
    fn retired_values_wait_for_the_callback() {
        let dir = tempfile::tempdir().unwrap();
        let (ring, ctl) = files(dir.path());
        let g = Geometry::program(48_000);
        let mut w = RingWriter::open(&ring, g).unwrap();
        w.write_block(5, &vec![0.5; g.block_samples()]);
        let live = Live::new([Some(RingReader::open(&ring, g).unwrap()), None, None, None], ControlBlock::open(&ctl).unwrap());
        let guard = live.enter();
        let held = guard.source(0).unwrap();
        live.set_source(0, None);
        live.set_control(ControlBlock::open(&ctl).unwrap());
        // The callback still holds the old reader: nothing is freed yet, and it still reads.
        assert_eq!(live.reclaim(), 2);
        let mut out = vec![0.0; g.block_samples()];
        assert!(held.read_block(5, &mut out));
        drop(guard);
        assert_eq!(live.reclaim(), 0);
        // A new callback sees the new state.
        assert!(live.enter().source(0).is_none());
        assert!(live.source(0).is_none());
    }

    #[test]
    fn swapping_while_callbacks_run_is_safe() {
        let dir = tempfile::tempdir().unwrap();
        let (ring, ctl) = files(dir.path());
        let g = Geometry::program(48_000);
        let mut w = RingWriter::open(&ring, g).unwrap();
        for k in 0..64 {
            w.write_block(k, &vec![k as f32 / 100.0; g.block_samples()]);
        }
        let live = Arc::new(Live::new([None, None, None, None], ControlBlock::open(&ctl).unwrap()));
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (live, stop) = (live.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut out = vec![0.0; g.block_samples()];
                let mut reads = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let guard = live.enter();
                    if let Some(r) = guard.source(0) {
                        if r.read_block(reads % 64, &mut out) {
                            reads += 1;
                        }
                    }
                    guard.control().publish(reads, 1);
                }
                reads
            })
        };
        for _ in 0..300 {
            live.set_source(0, Some(RingReader::open(&ring, g).unwrap()));
            live.set_control(ControlBlock::open(&ctl).unwrap());
            live.reclaim();
        }
        stop.store(true, Ordering::Relaxed);
        assert!(reader.join().unwrap() > 0);
        assert_eq!(live.reclaim(), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aired_testsource::{Signal, render_block};
    use std::cell::RefCell;

    const G: fn() -> Geometry = || Geometry::program(48_000);

    /// Has every block in `have`, filled with `value`.
    struct Const {
        value: f32,
        have: Vec<u64>,
    }

    impl BlockSource for Const {
        fn read_block(&self, index: u64, out: &mut [f32]) -> bool {
            if self.have.contains(&index) {
                out.fill(self.value);
                true
            } else {
                out.fill(f32::NAN); // scribble, like a read that failed part-way
                false
            }
        }
    }

    fn src(value: f32, have: &[u64]) -> Const {
        Const { value, have: have.to_vec() }
    }

    fn bufs() -> (Vec<f32>, Vec<f32>) {
        (vec![0.5; G().block_samples()], vec![0.0; G().block_samples()])
    }

    #[test]
    fn prefers_engine_a() {
        let (a, b) = (src(0.1, &[7]), src(0.2, &[7]));
        let (mut out, mut scratch) = bufs();
        let s = select_block(7, Some(&a), Some(&b), None, None, false, &mut out, &mut scratch);
        assert_eq!(s.source, Source::EngineA);
        assert!(out.iter().all(|&x| x == 0.1));
    }

    #[test]
    fn falls_to_b_then_fallback_then_silence() {
        let (a, b, f) = (src(0.1, &[1, 2]), src(0.2, &[1, 3]), src(0.3, &[1, 4]));
        let (mut out, mut scratch) = bufs();
        let mut sel = |k, out: &mut [f32]| select_block(k, Some(&a), Some(&b), Some(&f), None, false, out, &mut scratch).source;
        assert_eq!(sel(3, &mut out), Source::EngineB);
        assert!(out.iter().all(|&x| x == 0.2));
        assert_eq!(sel(4, &mut out), Source::Fallback);
        assert!(out.iter().all(|&x| x == 0.3));
        assert_eq!(sel(5, &mut out), Source::Silence);
        assert!(out.iter().all(|&x| x == 0.0));
        // Missing sources count as misses.
        assert_eq!(select_block(9, None, None, None, None, false, &mut out, &mut scratch).source, Source::Silence);
        assert!(out.iter().all(|&x| x == 0.0));
    }

    /// A control block with a force-fallback lease until wall ms `until`.
    fn leased(until: u64) -> (tempfile::TempDir, ControlBlock) {
        let dir = tempfile::tempdir().unwrap();
        let ctl = ControlBlock::open(&aired_ring::ctl_path(dir.path(), "s1", "main").unwrap()).unwrap();
        ctl.set_force_fallback_until(until);
        (dir, ctl)
    }

    #[test]
    fn force_fallback_wins_when_fallback_ready() {
        let (a, b, f) = (src(0.1, &[1, 2]), src(0.2, &[1, 2]), src(0.3, &[1]));
        let (mut out, mut scratch) = bufs();
        let (_dir, ctl) = leased(10_000);
        let s = select_block(1, Some(&a), Some(&b), Some(&f), None, ctl.force_fallback(9_000), &mut out, &mut scratch);
        assert_eq!(s.source, Source::Fallback);
        assert!(out.iter().all(|&x| x == 0.3));
        // The lease has run out (nobody cleared it): engine A as always.
        let s = select_block(1, Some(&a), Some(&b), Some(&f), None, ctl.force_fallback(10_000), &mut out, &mut scratch);
        assert_eq!(s.source, Source::EngineA);
    }

    #[test]
    fn force_fallback_without_fallback_uses_engine() {
        let (a, b, f) = (src(0.1, &[1]), src(0.2, &[1, 2]), src(0.3, &[]));
        let (mut out, mut scratch) = bufs();
        let (_dir, ctl) = leased(10_000);
        let force = ctl.force_fallback(9_000);
        assert!(force);
        // The fallback lacks the block: engine A, then B, then silence, as unforced.
        assert_eq!(select_block(1, Some(&a), Some(&b), Some(&f), None, force, &mut out, &mut scratch).source, Source::EngineA);
        assert!(out.iter().all(|&x| x == 0.1));
        assert_eq!(select_block(2, Some(&a), Some(&b), Some(&f), None, force, &mut out, &mut scratch).source, Source::EngineB);
        assert_eq!(select_block(2, Some(&a), Some(&b), None, None, force, &mut out, &mut scratch).source, Source::EngineB);
        assert_eq!(select_block(3, Some(&a), Some(&b), Some(&f), None, force, &mut out, &mut scratch).source, Source::Silence);
    }

    #[test]
    fn peaks_are_per_channel_after_the_mix_and_clamp() {
        let (mut out, mut scratch) = bufs();
        // Left 0.5, right -0.75.
        let a = Pattern(vec![0.5, -0.75, -0.25, 0.1]);
        let s = select_block(0, Some(&a), None, None, None, false, &mut out, &mut scratch);
        assert_eq!((s.peak_l, s.peak_r), (0.5, 0.75));
        // Live added on top and clamped; NaN counts as the silence it becomes.
        let live = Pattern(vec![0.75, f32::NAN]);
        let s = select_block(0, Some(&a), None, None, Some(&live), false, &mut out, &mut scratch);
        assert_eq!((s.peak_l, s.peak_r), (1.0, 0.0));
        let s = select_block(0, None, None, None, None, false, &mut out, &mut scratch);
        assert_eq!((s.source, s.peak_l, s.peak_r), (Source::Silence, 0.0, 0.0));
    }

    #[test]
    fn source_bytes_and_names_are_stable() {
        for (s, b, n) in [
            (Source::EngineA, 1u8, "a"),
            (Source::EngineB, 2, "b"),
            (Source::Fallback, 3, "fallback"),
            (Source::Silence, 4, "silence"),
        ] {
            assert_eq!(s as u8, b);
            assert_eq!(Source::from_u8(b), Some(s));
            assert_eq!(s.name(), n);
        }
        assert_eq!(Source::from_u8(0), None);
        assert_eq!(Source::from_u8(5), None);
    }

    fn sent(runs: &mut SourceRuns, blocks: &[(u64, Source)]) -> Vec<(u64, Source, Option<u64>, bool)> {
        let mut sent = Vec::new();
        for &(k, s) in blocks {
            assert!(runs.fetched(k, s, &mut |c| {
                sent.push((c.block, c.source, c.after, c.start));
                true
            }));
        }
        sent
    }

    #[test]
    fn source_runs_send_only_changes() {
        use Source::*;
        let mut runs = SourceRuns::new();
        let got = sent(&mut runs, &[(10, EngineA), (11, EngineA), (12, Fallback), (13, Fallback), (14, EngineA), (15, EngineA)]);
        // The first block (marked as a start), then each change; each follows the block before.
        assert_eq!(got, [(10, EngineA, None, true), (12, Fallback, None, false), (14, EngineA, None, false)]);
    }

    #[test]
    fn source_runs_name_the_block_before_a_jump() {
        use Source::*;
        let mut runs = SourceRuns::new();
        // Forward: same source, but block 20 does not follow 11: a new run, after 11.
        let got = sent(&mut runs, &[(10, EngineA), (11, EngineA), (20, EngineA), (21, Fallback)]);
        assert_eq!(got, [(10, EngineA, None, true), (20, EngineA, Some(11), false), (21, Fallback, None, false)]);
        // Backward: block 5 after 21.
        let got = sent(&mut runs, &[(22, Fallback), (5, Fallback), (6, Fallback)]);
        assert_eq!(got, [(5, Fallback, Some(22), false)]);
    }

    #[test]
    fn source_runs_report_a_full_queue() {
        let mut runs = SourceRuns::new();
        let mut sent = Vec::new();
        let mut room = true;
        use Source::*;
        let fetch = |runs: &mut SourceRuns, k, s, room: bool, sent: &mut Vec<SourceChange>| {
            runs.fetched(k, s, &mut |c| {
                if room {
                    sent.push(c);
                }
                room
            })
        };
        assert!(fetch(&mut runs, 1, EngineA, room, &mut sent));
        room = false;
        // A change that cannot be handed over: lost, and so is every block until one gets through.
        assert!(!fetch(&mut runs, 2, Fallback, room, &mut sent));
        assert!(!fetch(&mut runs, 3, Fallback, room, &mut sent));
        room = true;
        // The next block is sent although its source did not change, carrying the count.
        assert!(fetch(&mut runs, 4, Fallback, room, &mut sent));
        assert!(fetch(&mut runs, 5, Fallback, room, &mut sent));
        let got: Vec<(u64, Source, u64)> = sent.iter().map(|c| (c.block, c.source, c.lost_before)).collect();
        assert_eq!(got, [(1, EngineA, 0), (4, Fallback, 2)]);
    }

    /// One events-file line.
    fn ev(kind: &str, members: &str) -> String {
        format!("{{\"wall_ns\":1,\"kind\":\"{kind}\"{members}}}")
    }

    fn src_ev(block: u64, source: &str, extra: &str) -> String {
        ev("source", &format!(",\"block\":{block},\"source\":\"{source}\"{extra}"))
    }

    fn at_ev(block: u64, source: &str) -> String {
        ev("source_at", &format!(",\"block\":{block},\"source\":\"{source}\""))
    }

    fn run(from_block: u64, to_block: u64, source: Source) -> SourceRun {
        SourceRun { from_block, to_block, source }
    }

    fn runs_of(lines: &[String]) -> Vec<SourceRun> {
        source_runs(lines.iter().cloned())
    }

    #[test]
    fn source_runs_parse_plain_changes() {
        use Source::*;
        let lines = [
            ev("opened", ",\"detail\":\"x\""),
            src_ev(100, "a", ",\"start\":true"),
            at_ev(140, "a"),
            src_ev(150, "fallback", ""),
            src_ev(170, "b", ""),
            src_ev(171, "silence", ""),
            at_ev(300, "silence"),
        ];
        // The last run ends after the last block named (a checkpoint here).
        assert_eq!(runs_of(&lines), [run(100, 150, EngineA), run(150, 170, Fallback), run(170, 171, EngineB), run(171, 301, Silence)]);
    }

    #[test]
    fn source_runs_parse_jumps() {
        use Source::*;
        // Forward: A played 100..=120, then 700 onwards.
        let lines = [src_ev(100, "a", ",\"start\":true"), src_ev(700, "a", ",\"after\":120"), at_ev(750, "a")];
        assert_eq!(runs_of(&lines), [run(100, 121, EngineA), run(700, 751, EngineA)]);
        // Backward: A played 100..=900, then from 300 again (the next event's block is lower).
        let lines = [src_ev(100, "a", ",\"start\":true"), at_ev(600, "a"), src_ev(300, "a", ",\"after\":900"), src_ev(310, "fallback", "")];
        assert_eq!(runs_of(&lines), [run(100, 901, EngineA), run(300, 310, EngineA), run(310, 311, Fallback)]);
    }

    #[test]
    fn source_runs_parse_a_reopen_and_a_crash() {
        use Source::*;
        // A device reopened: the stream's end was checkpointed at 260; the new stream starts.
        let lines = [src_ev(100, "a", ",\"start\":true"), at_ev(260, "a"), ev("device_lost", ",\"detail\":\"x\""), src_ev(400, "a", ",\"start\":true")];
        assert_eq!(runs_of(&lines), [run(100, 261, EngineA), run(400, 401, EngineA)]);
        // A crash: the last word from the old process is the checkpoint at 1000 (or a later
        // event's block); the restarted process starts its own record.
        let lines = [
            src_ev(100, "a", ",\"start\":true"),
            at_ev(500, "a"),
            at_ev(1000, "a"),
            src_ev(1040, "fallback", ""),
            src_ev(5000, "b", ",\"start\":true"),
        ];
        assert_eq!(runs_of(&lines), [run(100, 1040, EngineA), run(1040, 1041, Fallback), run(5000, 5001, EngineB)]);
    }

    #[test]
    fn source_runs_leave_out_what_was_lost() {
        use Source::*;
        // The queue overflowed: what played after the checkpoint at 130 and before 400 is
        // unknown, so A's run ends at 130 and nothing covers the hole.
        let lines = [
            src_ev(100, "a", ",\"start\":true"),
            at_ev(130, "a"),
            ev("source_unknown", ",\"block\":400,\"lost\":12"),
            src_ev(400, "fallback", ""),
            at_ev(450, "fallback"),
            // A stream that ended with hand-overs lost: its last run ends at its last word.
            ev("source_unknown", ",\"lost\":3,\"last_block\":470"),
        ];
        assert_eq!(runs_of(&lines), [run(100, 131, EngineA), run(400, 451, Fallback)]);
    }

    #[test]
    fn source_runs_ignore_a_torn_last_line_and_strangers() {
        use Source::*;
        let mut lines = vec![src_ev(100, "a", ",\"start\":true"), src_ev(120, "b", ""), src_ev(130, "live", ""), at_ev(140, "b")];
        let torn = src_ev(150, "fallback", "");
        lines.push(torn[..torn.len() - 9].to_owned());
        // "live" is not a source: the line is skipped like any line that is not understood.
        assert_eq!(runs_of(&lines), [run(100, 120, EngineA), run(120, 141, EngineB)]);
    }

    #[test]
    fn live_is_added_and_clamped() {
        let live = src(0.3, &[1, 2]);
        let (mut out, mut scratch) = bufs();
        let hi = src(0.9, &[1]);
        assert_eq!(select_block(1, Some(&hi), None, None, Some(&live), false, &mut out, &mut scratch).source, Source::EngineA);
        assert!(out.iter().all(|&x| x == 1.0));
        let lo = src(-0.2, &[2]);
        select_block(2, Some(&lo), None, None, Some(&live), false, &mut out, &mut scratch);
        assert!(out.iter().all(|&x| (x - 0.1).abs() <= 1e-7), "{}", out[0]);
        // Live with no program: added to silence. Live missing: program untouched.
        select_block(2, None, None, None, Some(&live), false, &mut out, &mut scratch);
        assert!(out.iter().all(|&x| x == 0.3));
        select_block(1, Some(&src(-1.5, &[1])), None, None, Some(&src(0.3, &[])), false, &mut out, &mut scratch);
        assert!(out.iter().all(|&x| x == -1.0));
    }

    /// Returns a fixed block pattern for every index.
    struct Pattern(Vec<f32>);

    impl BlockSource for Pattern {
        fn read_block(&self, _index: u64, out: &mut [f32]) -> bool {
            for (o, p) in out.iter_mut().zip(self.0.iter().cycle()) {
                *o = *p;
            }
            true
        }
    }

    #[test]
    fn non_finite_samples_become_silence() {
        let (mut out, mut scratch) = bufs();
        let check = |out: &[f32]| {
            assert!(out.iter().all(|x| x.is_finite() && (-1.0..=1.0).contains(x)), "{out:?}");
        };
        // Pattern per 6 samples: NaN, +inf, -inf, 2.0, -0.5, -3.0.
        let a = Pattern(vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.0, -0.5, -3.0]);
        assert_eq!(select_block(0, Some(&a), None, None, None, false, &mut out, &mut scratch).source, Source::EngineA);
        for chunk in out.chunks_exact(6) {
            assert_eq!(chunk, [0.0, 0.0, 0.0, 1.0, -0.5, -1.0]);
        }
        check(&out);
        // Program -inf plus live +inf is NaN before the final pass: silence. A finite pair
        // next to it is added and clamped normally.
        let a = Pattern(vec![f32::NEG_INFINITY, 0.9]);
        let live = Pattern(vec![f32::INFINITY, 0.3]);
        select_block(0, Some(&a), None, None, Some(&live), false, &mut out, &mut scratch);
        for chunk in out.chunks_exact(2) {
            assert_eq!(chunk, [0.0, 1.0]);
        }
        check(&out);
        // Non-finite live on top of finite program, and on top of silence.
        let live = Pattern(vec![f32::NAN, 0.25]);
        select_block(0, Some(&Pattern(vec![0.5])), None, None, Some(&live), false, &mut out, &mut scratch);
        for chunk in out.chunks_exact(2) {
            assert_eq!(chunk, [0.0, 0.75]);
        }
        select_block(0, None, None, None, Some(&live), false, &mut out, &mut scratch);
        for chunk in out.chunks_exact(2) {
            assert_eq!(chunk, [0.0, 0.25]);
        }
        check(&out);
    }

    fn sample_records() -> Vec<TapRecord> {
        vec![
            TapRecord { block_index: 1, source: Source::EngineA, checksum: 0xdead_beef, wall_ns: 10 },
            TapRecord { block_index: u64::MAX, source: Source::Fallback, checksum: u64::MAX, wall_ns: 0 },
            TapRecord { block_index: 3, source: Source::Silence, checksum: 7, wall_ns: 1 << 62 },
        ]
    }

    #[test]
    fn tap_roundtrip_and_partial_tail() {
        let recs = sample_records();
        let mut bytes = Vec::new();
        for r in &recs {
            bytes.extend_from_slice(&r.to_bytes());
        }
        assert_eq!(bytes.len(), 96);
        // Layout: index, source + 7 zero bytes, checksum, wall_ns.
        assert_eq!(&bytes[0..8], &1u64.to_le_bytes());
        assert_eq!(&bytes[8..16], &[1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&bytes[16..24], &0xdead_beefu64.to_le_bytes());
        assert_eq!(&bytes[24..32], &10u64.to_le_bytes());
        bytes.extend_from_slice(&[9, 9, 9, 9, 9]);
        assert_eq!(read_taps(&bytes), recs);
        assert_eq!(read_taps(&[]), vec![]);
        assert_eq!(read_taps(&bytes[..31]), vec![]);
    }

    #[test]
    fn read_taps_stops_at_unknown_source() {
        let recs = sample_records();
        for bad in [0u8, 5, 255] {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&recs[0].to_bytes());
            let mut corrupt = recs[1].to_bytes();
            corrupt[8] = bad;
            bytes.extend_from_slice(&corrupt);
            bytes.extend_from_slice(&recs[2].to_bytes());
            assert_eq!(read_taps(&bytes), vec![recs[0]], "source byte {bad}");
        }
    }

    #[test]
    fn start_block_first_start_uses_wall_clock() {
        assert_eq!(start_block(None, 1_000_000_000_000, 10_000_000), 100_000);
    }

    fn prev() -> Option<PlayheadSnapshot> {
        Some(PlayheadSnapshot { playhead_block: 500, playhead_wall_ns: 1_000_000_000 })
    }

    #[test]
    fn start_block_skips_the_gap() {
        assert_eq!(start_block(prev(), 1_000_000_000 + 350_000_000, 10_000_000), 535);
    }

    #[test]
    fn start_block_clock_stepped_back_never_rewinds() {
        assert_eq!(start_block(prev(), 999_999_999, 10_000_000), 500);
        assert_eq!(start_block(prev(), 0, 10_000_000), 500);
    }

    #[test]
    fn start_block_clock_jumped_an_hour() {
        assert_eq!(start_block(prev(), 1_000_000_000 + 3_600_000_000_000, 10_000_000), 500 + 360_000);
        // Absurd values saturate instead of overflowing; a zero block length counts as 1 ns.
        let top = Some(PlayheadSnapshot { playhead_block: u64::MAX - 1, playhead_wall_ns: 0 });
        assert_eq!(start_block(top, u64::MAX, 1), u64::MAX);
        assert_eq!(start_block(prev(), u64::MAX, 0), 500 + (u64::MAX - 1_000_000_000));
        assert_eq!(start_block(None, 5, 0), 5);
    }

    #[test]
    fn fill_handles_odd_chunk_sizes() {
        let g = G();
        let first = 1_000;
        let mut cur = Cursor::new(first, g, 4, 2);
        let calls = RefCell::new(Vec::new());
        let mut next = |k: u64, block: &mut [f32]| {
            calls.borrow_mut().push(k);
            render_block(Signal::Program, k, g, block);
        };
        let chunks = [1usize, 479, 481, 1000, 441];
        let mut got = Vec::new();
        for frames in chunks {
            let mut buf = vec![f32::NAN; frames * 4];
            cur.fill(&mut buf, &mut next);
            for frame in buf.chunks_exact(4) {
                assert_eq!(frame[0].to_bits(), 0, "channel 0 must be zero");
                assert_eq!(frame[1].to_bits(), 0, "channel 1 must be zero");
                got.push(frame[2]);
                got.push(frame[3]);
            }
        }
        let total: usize = chunks.iter().sum();
        let calls = calls.into_inner();
        let n_blocks = total.div_ceil(g.block_frames as usize) as u64;
        assert_eq!(calls, (first..first + n_blocks).collect::<Vec<_>>());
        let mut want = Vec::new();
        let mut block = vec![0.0; g.block_samples()];
        for k in first..first + n_blocks {
            render_block(Signal::Program, k, g, &mut block);
            want.extend_from_slice(&block);
        }
        want.truncate(total * 2);
        assert_eq!(got.len(), want.len());
        assert!(got.iter().zip(&want).all(|(a, b)| a.to_bits() == b.to_bits()), "samples differ");
    }

    #[test]
    fn next_unfetched_advances_per_block() {
        let g = G();
        let bf = g.block_frames as usize;
        let mut cur = Cursor::new(42, g, 2, 0);
        let mut next = |_k: u64, block: &mut [f32]| block.fill(0.25);
        assert_eq!(cur.next_unfetched(), 42);
        let mut buf = vec![0.0; 2];
        cur.fill(&mut buf, &mut next);
        assert_eq!(cur.next_unfetched(), 43);
        let mut buf = vec![0.0; (bf - 1) * 2];
        cur.fill(&mut buf, &mut next);
        assert_eq!(cur.next_unfetched(), 43, "block 42 exactly used up, 43 not fetched yet");
        let mut buf = vec![0.0; 2];
        cur.fill(&mut buf, &mut next);
        assert_eq!(cur.next_unfetched(), 44);
        let mut buf = vec![0.0; 3 * bf * 2];
        cur.fill(&mut buf, &mut next);
        assert_eq!(cur.next_unfetched(), 47);
        assert!(buf.iter().all(|&x| x == 0.25));
    }

    #[test]
    fn restart_at_drops_the_current_block() {
        let g = G();
        let bf = g.block_frames as usize;
        let mut cur = Cursor::new(0, g, 2, 0);
        let calls = RefCell::new(Vec::new());
        let mut next = |k: u64, block: &mut [f32]| {
            calls.borrow_mut().push(k);
            block.fill(k as f32);
        };
        // Half of block 0 played, then the start is moved to 1000.
        let mut buf = vec![0.0; bf]; // bf / 2 frames
        cur.fill(&mut buf, &mut next);
        cur.restart_at(1000);
        assert_eq!(cur.next_unfetched(), 1000);
        let mut buf = vec![0.0; 2 * bf * 2];
        cur.fill(&mut buf, &mut next);
        assert_eq!(calls.into_inner(), vec![0, 1000, 1001]);
        assert!(buf[..bf * 2].iter().all(|&x| x == 1000.0));
        assert!(buf[bf * 2..].iter().all(|&x| x == 1001.0));
    }

    #[test]
    fn fill_ignores_trailing_partial_frame() {
        let g = G();
        let mut cur = Cursor::new(0, g, 3, 1);
        let mut next = |_k: u64, block: &mut [f32]| block.fill(0.5);
        let mut buf = vec![9.0; 3 * 2 + 2];
        cur.fill(&mut buf, &mut next);
        assert_eq!(buf, [0.0, 0.5, 0.5, 0.0, 0.5, 0.5, 9.0, 9.0]);
    }

    #[test]
    fn on_clock_finds_the_frame_of_now() {
        let g = G();
        // 12.345 678 s: block 1234, frame 5.678 ms * 48 = 272 (rounded down).
        assert_eq!(on_clock(12_345_678_000, g), (1234, 272));
        assert_eq!(on_clock(0, g), (0, 0));
        assert_eq!(on_clock(10_000_000, g), (1, 0));
        let g44 = Geometry::program(44_100);
        assert_eq!(on_clock(10_005_000_000, g44), (1000, 220));
        // No overflow at the end of time.
        let (b, s) = on_clock(u64::MAX, g);
        assert_eq!(b, u64::MAX / 10_000_000);
        assert!(s < 480);
    }

    #[test]
    fn start_position_is_on_the_clock_unless_the_playhead_says_otherwise() {
        let g = G();
        let now = 1_000_000_000 + 3_456_789;
        // A first start: part-way into the block of now.
        assert_eq!(start_position(None, now, g), (100, 165));
        // A restart whose playhead lands on the same block: on the clock too.
        let prev = Some(PlayheadSnapshot { playhead_block: 99, playhead_wall_ns: 990_000_000 });
        assert_eq!(start_position(prev, now, g), (100, 165));
        // A playhead one block ahead (the restart rule's documented skip): its block, from frame 0.
        let prev = Some(PlayheadSnapshot { playhead_block: 100, playhead_wall_ns: 990_000_000 });
        assert_eq!(start_position(prev, now, g), (101, 0));
        // A clock stepped back never rewinds.
        let prev = Some(PlayheadSnapshot { playhead_block: 500, playhead_wall_ns: 5_000_000_000 });
        assert_eq!(start_position(prev, now, g), (500, 0));
    }

    #[test]
    fn restart_at_frame_skips_into_the_block() {
        let g = G();
        let bf = g.block_frames as usize;
        let mut cur = Cursor::new(0, g, 2, 0);
        let calls = RefCell::new(Vec::new());
        let mut next = |k: u64, block: &mut [f32]| {
            calls.borrow_mut().push(k);
            for (i, s) in block.iter_mut().enumerate() {
                *s = (k * 10_000 + i as u64 / 2) as f32;
            }
        };
        cur.restart_at_frame(7, 100);
        let mut buf = vec![0.0; (bf - 100 + 2) * 2];
        cur.fill(&mut buf, &mut next);
        assert_eq!(calls.into_inner(), vec![7, 8]);
        assert_eq!(&buf[..2], &[70_100.0, 70_100.0]);
        assert_eq!(&buf[(bf - 101) * 2..(bf - 100) * 2], &[70_479.0, 70_479.0]);
        assert_eq!(&buf[(bf - 100) * 2..], &[80_000.0, 80_000.0, 80_001.0, 80_001.0]);
        // A skip past the end of the block plays its last frame.
        let mut cur = Cursor::new(0, g, 2, 0);
        cur.restart_at_frame(3, 10_000);
        let mut buf = vec![0.0; 2];
        cur.fill(&mut buf, &mut |k, b: &mut [f32]| b.fill(k as f32));
        assert_eq!(buf, [3.0, 3.0]);
        assert_eq!(cur.next_unfetched(), 4);
    }

    #[test]
    fn fill_program_and_route_match_fill() {
        let g = G();
        let first = 2_000;
        let mut next = |k: u64, block: &mut [f32]| render_block(Signal::Program, k, g, block);
        let mut a = Cursor::new(first, g, 4, 1);
        let mut b = Cursor::new(first, g, 4, 1);
        for frames in [1usize, 479, 481, 1000, 441] {
            let mut want = vec![f32::NAN; frames * 4];
            a.fill(&mut want, &mut next);
            let mut program = vec![f32::NAN; frames * 2];
            b.fill_program(&mut program, &mut next);
            let mut got = vec![f32::NAN; frames * 4 + 3];
            b.route(&program, &mut got);
            assert!(want.iter().zip(&got).all(|(x, y)| x.to_bits() == y.to_bits()), "{frames} frames");
            assert!(got[frames * 4..].iter().all(|x| x.is_nan()), "trailing partial frame untouched");
        }
        assert_eq!(a.next_unfetched(), b.next_unfetched());
    }

    #[test]
    #[should_panic]
    fn cursor_new_rejects_channels_off_the_device() {
        let _ = Cursor::new(0, G(), 2, 1);
    }

    #[test]
    #[should_panic]
    fn cursor_new_rejects_huge_first_channel() {
        let _ = Cursor::new(0, G(), u16::MAX, u16::MAX);
    }
}
