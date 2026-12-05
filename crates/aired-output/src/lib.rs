//! Core logic of the output process: block selection, the device-buffer cursor, the start rule
//! and tap records. Everything on the audio path here is allocation-free.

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
    fn from_u8(b: u8) -> Option<Source> {
        match b {
            1 => Some(Source::EngineA),
            2 => Some(Source::EngineB),
            3 => Some(Source::Fallback),
            4 => Some(Source::Silence),
            _ => None,
        }
    }
}

/// Builds block `index` into `out`: engine A, else engine B, else the fallback, else silence;
/// then adds the live block if `live` has it. Finally every finite sample is clamped to
/// [-1.0, 1.0] and every NaN or ±infinity becomes 0.0, so an engine bug can never send
/// non-finite values or full-scale DC to the card.
///
/// `out` and `scratch` are both `block_samples()` long; `scratch` receives the live block.
/// A source that fails part-way may scribble on `out`; the next source or the silence path
/// overwrites all of it. No allocation, no locks, no I/O.
pub fn select_block(
    index: u64,
    a: Option<&dyn BlockSource>,
    b: Option<&dyn BlockSource>,
    fallback: Option<&dyn BlockSource>,
    live: Option<&dyn BlockSource>,
    out: &mut [f32],
    scratch: &mut [f32],
) -> Source {
    debug_assert_eq!(out.len(), scratch.len(), "select_block: out and scratch differ in length");
    let order = [(a, Source::EngineA), (b, Source::EngineB), (fallback, Source::Fallback)];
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
    for o in out.iter_mut() {
        *o = if o.is_finite() { o.clamp(-1.0, 1.0) } else { 0.0 };
    }
    chosen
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
            if self.block_frames == 0 || self.block_channels == 0 {
                continue;
            }
            if self.pos >= self.block_frames {
                next(self.next_index, &mut self.block);
                self.next_index = self.next_index.saturating_add(1);
                self.pos = 0;
            }
            let base = self.pos * self.block_channels;
            let left = self.block.get(base).copied().unwrap_or(0.0);
            let right = if self.block_channels > 1 {
                self.block.get(base + 1).copied().unwrap_or(0.0)
            } else {
                left
            };
            if let Some([l, r]) = frame.get_mut(fc..fc + 2) {
                *l = left;
                *r = right;
            }
            self.pos += 1;
        }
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
        let s = select_block(7, Some(&a), Some(&b), None, None, &mut out, &mut scratch);
        assert_eq!(s, Source::EngineA);
        assert!(out.iter().all(|&x| x == 0.1));
    }

    #[test]
    fn falls_to_b_then_fallback_then_silence() {
        let (a, b, f) = (src(0.1, &[1, 2]), src(0.2, &[1, 3]), src(0.3, &[1, 4]));
        let (mut out, mut scratch) = bufs();
        let mut sel = |k, out: &mut [f32]| select_block(k, Some(&a), Some(&b), Some(&f), None, out, &mut scratch);
        assert_eq!(sel(3, &mut out), Source::EngineB);
        assert!(out.iter().all(|&x| x == 0.2));
        assert_eq!(sel(4, &mut out), Source::Fallback);
        assert!(out.iter().all(|&x| x == 0.3));
        assert_eq!(sel(5, &mut out), Source::Silence);
        assert!(out.iter().all(|&x| x == 0.0));
        // Missing sources count as misses.
        assert_eq!(select_block(9, None, None, None, None, &mut out, &mut scratch), Source::Silence);
        assert!(out.iter().all(|&x| x == 0.0));
    }

    #[test]
    fn live_is_added_and_clamped() {
        let live = src(0.3, &[1, 2]);
        let (mut out, mut scratch) = bufs();
        let hi = src(0.9, &[1]);
        assert_eq!(select_block(1, Some(&hi), None, None, Some(&live), &mut out, &mut scratch), Source::EngineA);
        assert!(out.iter().all(|&x| x == 1.0));
        let lo = src(-0.2, &[2]);
        select_block(2, Some(&lo), None, None, Some(&live), &mut out, &mut scratch);
        assert!(out.iter().all(|&x| (x - 0.1).abs() <= 1e-7), "{}", out[0]);
        // Live with no program: added to silence. Live missing: program untouched.
        select_block(2, None, None, None, Some(&live), &mut out, &mut scratch);
        assert!(out.iter().all(|&x| x == 0.3));
        select_block(1, Some(&src(-1.5, &[1])), None, None, Some(&src(0.3, &[])), &mut out, &mut scratch);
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
        assert_eq!(select_block(0, Some(&a), None, None, None, &mut out, &mut scratch), Source::EngineA);
        for chunk in out.chunks_exact(6) {
            assert_eq!(chunk, [0.0, 0.0, 0.0, 1.0, -0.5, -1.0]);
        }
        check(&out);
        // Program -inf plus live +inf is NaN before the final pass: silence. A finite pair
        // next to it is added and clamped normally.
        let a = Pattern(vec![f32::NEG_INFINITY, 0.9]);
        let live = Pattern(vec![f32::INFINITY, 0.3]);
        select_block(0, Some(&a), None, None, Some(&live), &mut out, &mut scratch);
        for chunk in out.chunks_exact(2) {
            assert_eq!(chunk, [0.0, 1.0]);
        }
        check(&out);
        // Non-finite live on top of finite program, and on top of silence.
        let live = Pattern(vec![f32::NAN, 0.25]);
        select_block(0, Some(&Pattern(vec![0.5])), None, None, Some(&live), &mut out, &mut scratch);
        for chunk in out.chunks_exact(2) {
            assert_eq!(chunk, [0.0, 0.75]);
        }
        select_block(0, None, None, None, Some(&live), &mut out, &mut scratch);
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
