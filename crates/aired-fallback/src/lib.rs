//! The fallback player: the last line of defence against dead air.
//!
//! It loops ready-made 48 kHz stereo 16-bit PCM WAV files (what `aired-library prepare-fallback`
//! writes) into the FALLBACK ring. It deliberately shares no decoding code with the engines: its
//! own forty-odd-line RIFF reader, no resampler, no database. A bug or a bad file that takes both
//! engines down must not be able to take this down too.
//!
//! * [`Loop`] is the endless loop: files in name order, whole 10 ms blocks only, position =
//!   block number mod the loop length (so a restart continues where the loop would have been).
//! * [`run`] is the process: write blocks up to the playhead + look-ahead, heartbeat, and with no
//!   usable audio write nothing and look at the folder again every 30 s (wall time is used only
//!   for that housekeeping, never for audio position). Runtime trouble is reported, never a
//!   reason to exit.
//!
//! Memory safety: in the normal case (at most [`COPY_LIMIT_BYTES`] of PCM, about 23 minutes) every
//! file is read into memory at start-up, so a file that shrinks or vanishes afterwards cannot
//! hurt. Only beyond that are files memory-mapped read-only; the residual risk there is that a
//! mapped file truncated by someone else can raise SIGBUS on Unix. Fallback folders are expected
//! to be small and static, so this is accepted and documented rather than guarded.

use aired_ring::{Geometry, PlayheadWatcher, RingWriter, Role, blocks_to_render, ring_path, wall_ns};
use memmap2::Mmap;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Samples (both channels) in one 10 ms block at 48 kHz.
const BLOCK_SAMPLES: usize = 960;
const BYTES_PER_BLOCK: usize = BLOCK_SAMPLES * 2;
/// Files are copied into memory when the total is at most this much PCM (256 MB).
pub const COPY_LIMIT_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_LOOKAHEAD_BLOCKS: u64 = 30;
pub const MIN_LOOKAHEAD_BLOCKS: u64 = 10;
pub const MAX_LOOKAHEAD_BLOCKS: u64 = 50;
pub const DEFAULT_RESCAN_SECONDS: u64 = 30;
/// The events file is rotated once, to `.1`, when it would grow past this.
const EVENTS_CAP_BYTES: u64 = 10 * 1024 * 1024;
/// A file seen on a rescan must be unchanged for this long, or older than [`SETTLED_AGE`].
const STABLE_FOR: Duration = Duration::from_secs(1);
const SETTLED_AGE: Duration = Duration::from_secs(5);
/// How much of a file is read before its header is judged.
const HEADER_PROBE_BYTES: u64 = 64 * 1024;

/// Writes one line to stderr, ignoring failure. the std print macros panic when stderr is a broken pipe
/// (a supervisor whose log reader died); a panic here would be dead air.
pub fn say(msg: &str) {
    let _ = writeln!(std::io::stderr(), "{msg}");
}

// --- the header reader --------------------------------------------------------------------------

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// The tail of the PCM sub-format GUID after its first two bytes (the format tag).
const PCM_GUID_TAIL: [u8; 14] = [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71];

/// Checks the `fmt ` chunk body: 16-bit stereo 48 kHz PCM, plain or WAVE_FORMAT_EXTENSIBLE.
fn check_fmt(body: &[u8]) -> Result<(), String> {
    let bad = || "fmt chunk too short".to_string();
    let tag = u16_at(body, 0).ok_or_else(bad)?;
    let channels = u16_at(body, 2).ok_or_else(bad)?;
    let rate = u32_at(body, 4).ok_or_else(bad)?;
    let align = u16_at(body, 12).ok_or_else(bad)?;
    let bits = u16_at(body, 14).ok_or_else(bad)?;
    match tag {
        1 => {}
        0xFFFE => {
            let valid = u16_at(body, 18).ok_or_else(bad)?;
            let sub = u16_at(body, 24).ok_or_else(bad)?;
            if valid != 16 || sub != 1 || body.get(26..40) != Some(&PCM_GUID_TAIL[..]) {
                return Err("extensible format is not 16-bit PCM".into());
            }
        }
        t => return Err(format!("not PCM (format tag {t})")),
    }
    if channels != 2 {
        return Err(format!("{channels} channel(s), need 2"));
    }
    if rate != 48_000 {
        return Err(format!("{rate} Hz, need 48000"));
    }
    if bits != 16 || align != 4 {
        return Err(format!("{bits}-bit, need 16"));
    }
    Ok(())
}

/// Why a header scan did not produce a range.
enum Scan {
    Bad(String),
    /// The bytes given end before the header does, but the file is longer: read more.
    More,
}

/// Walks the RIFF chunks of `bytes` (only ever forward, every offset checked) and returns the
/// byte range of the PCM data, rounded down to whole 10 ms blocks. A `data` size larger than the
/// file means "to the end of the file". Never panics, whatever the bytes.
pub fn parse_wav_header(bytes: &[u8]) -> Result<std::ops::Range<usize>, String> {
    scan_header(bytes, bytes.len()).map_err(|e| match e {
        Scan::Bad(why) => why,
        Scan::More => "truncated".to_string(),
    })
}

/// [`parse_wav_header`] over the first bytes of a file that is `total` bytes long.
fn scan_header(bytes: &[u8], total: usize) -> Result<std::ops::Range<usize>, Scan> {
    let bad = |s: &str| Scan::Bad(s.to_string());
    // The bytes needed run to `end`: more to read if the file has them, else the file is cut off.
    let lack = |end: Option<usize>| match end {
        Some(e) if e <= total && bytes.len() < total => Scan::More,
        _ => Scan::Bad("truncated".to_string()),
    };
    if bytes.len() < 12 {
        return Err(lack(Some(12)));
    }
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(bad("not a RIFF/WAVE file"));
    }
    let mut pos = 12usize;
    let mut fmt_ok = false;
    loop {
        let (Some(id), Some(size)) = (bytes.get(pos..pos.saturating_add(4)), u32_at(bytes, pos.saturating_add(4))) else {
            return Err(lack(pos.checked_add(8)));
        };
        let body = pos + 8; // cannot overflow: u32_at succeeded, so pos + 8 <= len
        let size = size as usize;
        match id {
            b"fmt " => {
                let end = body.checked_add(size).ok_or_else(|| bad("truncated fmt chunk"))?;
                let chunk = bytes.get(body..end).ok_or_else(|| lack(Some(end)))?;
                check_fmt(chunk).map_err(Scan::Bad)?;
                fmt_ok = true;
            }
            b"data" => {
                if !fmt_ok {
                    return Err(bad("data chunk before fmt chunk"));
                }
                let avail = total.saturating_sub(body);
                let len = size.min(avail) / BYTES_PER_BLOCK * BYTES_PER_BLOCK;
                if len == 0 {
                    return Err(bad("no audio (shorter than one 10 ms block)"));
                }
                return Ok(body..body.saturating_add(len));
            }
            _ => {}
        }
        // Chunks are padded to an even size.
        let next = body.checked_add(size).and_then(|p| p.checked_add(size & 1));
        match next {
            Some(n) if n <= bytes.len() => pos = n,
            other => return Err(lack(other)),
        }
    }
}

// --- the loop -----------------------------------------------------------------------------------

enum Store {
    Owned(Vec<u8>),
    Mapped(Mmap),
}

struct Clip {
    store: Store,
    /// The PCM bytes inside the store.
    range: std::ops::Range<usize>,
    /// Blocks before this file in the loop.
    first_block: u64,
    blocks: u64,
}

impl Clip {
    fn bytes(&self) -> &[u8] {
        let all: &[u8] = match &self.store {
            Store::Owned(v) => v,
            Store::Mapped(m) => m,
        };
        &all[self.range.clone()]
    }
}

/// Remembers what a rescan saw, so a file still being copied in is not locked in half-written.
#[derive(Default)]
pub struct StabilityGate {
    seen: HashMap<String, (u64, Option<SystemTime>, Instant)>,
}

/// The endless loop over the folder's WAV files.
pub struct Loop {
    clips: Vec<Clip>,
    total: u64,
    skipped: Vec<(String, String)>,
}

struct Found {
    name: String,
    path: PathBuf,
    size: u64,
    mtime: Option<SystemTime>,
    /// Set when the file is listed as skipped without being looked at.
    refused: Option<String>,
}

impl Loop {
    /// Reads `*.wav` from `audio_dir`, sorted by name. Unusable files are skipped and listed
    /// (name, reason). A missing or unreadable folder is an empty loop.
    pub fn open(audio_dir: &Path) -> Loop {
        Loop::open_inner(audio_dir, COPY_LIMIT_BYTES, None)
    }

    /// Like [`Loop::open`] with the copy-into-memory threshold given (0 forces memory mapping).
    pub fn open_with_copy_limit(audio_dir: &Path, copy_limit: u64) -> Loop {
        Loop::open_inner(audio_dir, copy_limit, None)
    }

    /// A rescan: a file is accepted only if it is older than 5 s, or its size and modification
    /// time are unchanged since a look made at least 1 s earlier (`now` is when this look was
    /// made). Others are skipped as "still being written".
    pub fn open_gated(audio_dir: &Path, gate: &mut StabilityGate, now: Instant) -> Loop {
        Loop::open_inner(audio_dir, COPY_LIMIT_BYTES, Some((gate, now)))
    }

    fn open_inner(audio_dir: &Path, copy_limit: u64, mut gate: Option<(&mut StabilityGate, Instant)>) -> Loop {
        let mut files: Vec<Found> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(audio_dir) {
            for e in rd.flatten() {
                let path = e.path();
                if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav")) {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_symlink() {
                    files.push(Found { name, path, size: 0, mtime: None, refused: Some("symlink".into()) });
                } else if ft.is_file() {
                    let Ok(meta) = e.metadata() else { continue };
                    files.push(Found { name, path, size: meta.len(), mtime: meta.modified().ok(), refused: None });
                }
            }
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));
        let wanted: u64 = files.iter().filter(|f| f.refused.is_none()).fold(0, |t, f| t.saturating_add(f.size));
        let copy = wanted <= copy_limit;
        if let Some((g, _)) = gate.as_mut() {
            g.seen.retain(|n, _| files.iter().any(|f| &f.name == n));
        }
        let mut lp = Loop { clips: Vec::new(), total: 0, skipped: Vec::new() };
        for f in files {
            if let Some(why) = f.refused {
                lp.skipped.push((f.name, why));
                continue;
            }
            if let Some((g, now)) = gate.as_mut() {
                if !settled(g, &f, *now) {
                    lp.skipped.push((f.name, "still being written".into()));
                    continue;
                }
            }
            match load_clip(&f.path, f.size, copy, lp.total) {
                Ok(clip) => {
                    lp.total = lp.total.saturating_add(clip.blocks);
                    lp.clips.push(clip);
                }
                Err(why) => lp.skipped.push((f.name, why)),
            }
        }
        lp
    }

    pub fn total_blocks(&self) -> u64 {
        self.total
    }

    /// Files that were not usable, with the reason, in name order.
    pub fn skipped(&self) -> &[(String, String)] {
        &self.skipped
    }

    /// Block `index` of the endless loop (position = index mod total) into `out`, which must be
    /// 960 samples. False if the loop is empty or `out` has the wrong size.
    pub fn block(&self, index: u64, out: &mut [f32]) -> bool {
        if self.total == 0 || out.len() != BLOCK_SAMPLES {
            return false;
        }
        let pos = index % self.total;
        let i = self.clips.partition_point(|c| c.first_block.saturating_add(c.blocks) <= pos);
        let Some(clip) = self.clips.get(i) else { return false };
        let start = usize::try_from(pos.saturating_sub(clip.first_block))
            .unwrap_or(usize::MAX)
            .saturating_mul(BYTES_PER_BLOCK);
        let Some(src) = start.checked_add(BYTES_PER_BLOCK).and_then(|e| clip.bytes().get(start..e)) else {
            return false;
        };
        for (o, s) in out.iter_mut().zip(src.chunks_exact(2)) {
            *o = f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0;
        }
        true
    }
}

/// True if the file may be used now; records what this look saw.
fn settled(gate: &mut StabilityGate, f: &Found, now: Instant) -> bool {
    let old = f.mtime.and_then(|m| SystemTime::now().duration_since(m).ok()).is_some_and(|age| age >= SETTLED_AGE);
    let prev = gate.seen.get(&f.name).copied();
    match prev {
        Some((size, mtime, first)) if size == f.size && mtime == f.mtime => {
            old || now.saturating_duration_since(first) >= STABLE_FOR
        }
        _ => {
            gate.seen.insert(f.name.clone(), (f.size, f.mtime, now));
            old
        }
    }
}

fn load_clip(path: &Path, size: u64, copy: bool, first_block: u64) -> Result<Clip, String> {
    let (store, range) = if copy {
        use std::io::Read;
        let mut file = std::fs::File::open(path).map_err(|e| format!("cannot open: {e}"))?;
        // Judge the header from the first bytes before reading the rest.
        let mut bytes = Vec::new();
        Read::by_ref(&mut file).take(HEADER_PROBE_BYTES).read_to_end(&mut bytes).map_err(|e| format!("cannot read: {e}"))?;
        let total = usize::try_from(size).unwrap_or(usize::MAX);
        if let Err(Scan::Bad(why)) = scan_header(&bytes, total) {
            return Err(why);
        }
        file.read_to_end(&mut bytes).map_err(|e| format!("cannot read: {e}"))?;
        let range = parse_wav_header(&bytes)?;
        (Store::Owned(bytes), range)
    } else {
        let file = std::fs::File::open(path).map_err(|e| format!("cannot open: {e}"))?;
        // SAFETY: read-only mapping. The documented residual risk (module docs) is another
        // process truncating the file while mapped; this path is only taken for folders beyond
        // the copy limit.
        let map = unsafe { Mmap::map(&file) }.map_err(|e| format!("cannot map: {e}"))?;
        let range = parse_wav_header(&map)?;
        (Store::Mapped(map), range)
    };
    let blocks = (range.len() / BYTES_PER_BLOCK) as u64;
    Ok(Clip { store, range, first_block, blocks })
}

// --- the process --------------------------------------------------------------------------------

pub struct Config {
    pub runtime_dir: PathBuf,
    pub station: String,
    pub audio_dir: PathBuf,
    pub lookahead_blocks: u64,
    pub rescan: Duration,
    pub timing: Timing,
}

/// How long the main loop waits before it decides the playhead thread is in trouble.
#[derive(Clone, Copy)]
pub struct Timing {
    /// No completed playhead read for this long: report and respawn the thread.
    pub stall_after: Duration,
    /// Between attempts to build a new playhead source.
    pub respawn_every: Duration,
    /// Reads complete but the playhead does not move for this long: report (diagnosis only).
    pub no_playhead_after: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            stall_after: Duration::from_secs(5),
            respawn_every: Duration::from_secs(5),
            no_playhead_after: Duration::from_secs(10),
        }
    }
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Events go to `<audio-dir>/../state/fallback.events.jsonl` when that folder exists, and
/// always to stderr. The file is rotated once, to `.1`, past [`EVENTS_CAP_BYTES`].
struct Events {
    file: Option<PathBuf>,
    cap: u64,
    /// After a failed rotation, the file just keeps growing until this moment.
    rotate_retry_at: Cell<Option<Instant>>,
}

impl Events {
    fn new(audio_dir: &Path, cap: u64) -> Events {
        let state = audio_dir.join("..").join("state");
        Events { file: state.is_dir().then(|| state.join("fallback.events.jsonl")), cap, rotate_retry_at: Cell::new(None) }
    }

    /// `fields` is already-formatted JSON members (may be empty).
    fn emit(&self, kind: &str, fields: &str) {
        let sep = if fields.is_empty() { "" } else { "," };
        let line = format!("{{\"wall_ns\":{},\"kind\":{}{sep}{fields}}}", wall_ns(), json_str(kind));
        say(&format!("aired-fallback: {line}"));
        let Some(path) = &self.file else { return };
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let may_rotate = self.rotate_retry_at.get().is_none_or(|t| Instant::now() >= t);
        if may_rotate && len > 0 && len.saturating_add(line.len() as u64 + 1) > self.cap {
            let mut old = path.as_os_str().to_owned();
            old.push(".1");
            let old = PathBuf::from(old);
            // Windows cannot rename over an existing file.
            let _ = std::fs::remove_file(&old);
            match std::fs::rename(path, &old) {
                Ok(()) => self.rotate_retry_at.set(None),
                Err(e) => {
                    // Keep appending (never lose the ability to write) and try again in a minute.
                    self.rotate_retry_at.set(Some(Instant::now() + Duration::from_secs(60)));
                    say(&format!("aired-fallback: cannot rotate {}: {e}", path.display()));
                }
            }
        }
        let r = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| writeln!(f, "{line}"));
        if let Err(e) = r {
            say(&format!("aired-fallback: cannot write {}: {e}", path.display()));
        }
    }
}

/// Reports each skipped (file, reason) once per run, and the loop's state when `status`.
fn announce(events: &Events, lp: &Loop, reported: &mut HashSet<(String, String)>, status: bool) {
    for (name, why) in lp.skipped() {
        if reported.insert((name.clone(), why.clone())) {
            events.emit("file_skipped", &format!("\"file\":{},\"reason\":{}", json_str(name), json_str(why)));
        }
    }
    if !status {
        return;
    }
    if lp.total_blocks() == 0 {
        events.emit("no_audio", "\"detail\":\"no usable WAV files; looking again later\"");
    } else {
        events.emit("audio_loaded", &format!("\"blocks\":{},\"skipped\":{}", lp.total_blocks(), lp.skipped().len()));
    }
}

/// Where the output's playhead comes from. `PlayheadWatcher::max_playhead` can block for about a
/// second while another process sets up a control file, so it is only ever called from the
/// watcher thread; the trait lets a test supply a slow one.
pub trait PlayheadSource: Send {
    /// The furthest playhead block over all outputs; None means no new information.
    fn playhead_block(&mut self) -> Option<u64>;
}

impl PlayheadSource for PlayheadWatcher {
    fn playhead_block(&mut self) -> Option<u64> {
        self.max_playhead().map(|s| s.playhead_block)
    }
}

/// Builds a fresh playhead source; None if it cannot be built right now. Called from the main
/// loop at start-up and whenever the playhead thread has to be replaced.
pub type SourceFactory = Box<dyn FnMut() -> Option<Box<dyn PlayheadSource>> + Send>;

/// What one watcher thread publishes. A replaced thread keeps its own (abandoned) copy.
#[derive(Default)]
struct SharedPlayhead {
    block: AtomicU64,
    have: AtomicBool,
    /// Incremented on every completed read, whether or not it returned a playhead.
    ticks: AtomicU64,
    /// Reads that panicked (the thread carries on).
    panics: AtomicU64,
}

struct Watcher {
    shared: Arc<SharedPlayhead>,
    done: Arc<AtomicBool>,
}

impl Watcher {
    fn stop(&self) {
        self.done.store(true, Ordering::Relaxed);
    }
}

fn spawn_watcher(mut source: Box<dyn PlayheadSource>) -> Option<Watcher> {
    let shared = Arc::new(SharedPlayhead::default());
    let done = Arc::new(AtomicBool::new(false));
    let (sh, dn) = (Arc::clone(&shared), Arc::clone(&done));
    std::thread::Builder::new()
        .name("aired-fallback-playhead".into())
        .spawn(move || {
            while !dn.load(Ordering::Relaxed) {
                // A panic inside the source must not end the thread.
                let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| source.playhead_block()));
                match read {
                    Ok(Some(b)) => {
                        sh.block.store(b, Ordering::Relaxed);
                        sh.have.store(true, Ordering::Release);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        sh.panics.fetch_add(1, Ordering::Relaxed);
                    }
                }
                sh.ticks.fetch_add(1, Ordering::Release);
                std::thread::sleep(Duration::from_millis(2));
            }
        })
        .ok()?;
    Some(Watcher { shared, done })
}

/// Runs until `stop` is set. Never returns early on runtime errors.
pub fn run(cfg: &Config, stop: &AtomicBool) {
    let (dir, station) = (cfg.runtime_dir.clone(), cfg.station.clone());
    let factory: SourceFactory = Box::new(move || {
        let w = PlayheadWatcher::new(&dir, &station).ok()?;
        Some(Box::new(w) as Box<dyn PlayheadSource>)
    });
    run_with_source(cfg, stop, factory);
}

/// [`run`] with the way to make a playhead source supplied.
///
/// The playhead thread is supervised: if its reads stop completing (a hang, or the source cannot
/// be built) the main loop reports `playhead_thread_stalled` and builds a new source and thread.
/// A hung thread cannot be killed, so it is abandoned (leaked) with its own shared state.
pub fn run_with_source(cfg: &Config, stop: &AtomicBool, mut factory: SourceFactory) {
    let g = Geometry::program(48_000);
    let events = Events::new(&cfg.audio_dir, EVENTS_CAP_BYTES);
    let mut reported = HashSet::new();
    let mut lp = Loop::open(&cfg.audio_dir);
    announce(&events, &lp, &mut reported, true);
    let mut last_scan = Instant::now();
    let mut gate = StabilityGate::default();

    let t = cfg.timing;
    let mut watcher: Option<Watcher> = factory().and_then(spawn_watcher);
    let mut last_ticks = 0u64;
    let mut ticks_moved_at = Instant::now();
    let mut next_respawn = Instant::now() + t.respawn_every;
    let mut stalled = false;
    let mut panics_seen = 0u64;
    // The last playhead heard from any thread, and when it last changed.
    let mut playhead: Option<u64> = None;
    let mut playhead_moved_at = Instant::now();
    let mut no_playhead = false;

    let mut writer: Option<RingWriter> = None;
    let mut buf = vec![0.0f32; g.block_samples()];
    let mut next_unrendered = 0u64;
    let mut trouble_at: Option<Instant> = None;

    while !stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        // --- supervise the playhead thread ---
        if let Some(w) = &watcher {
            let ticks = w.shared.ticks.load(Ordering::Acquire);
            if ticks != last_ticks {
                last_ticks = ticks;
                ticks_moved_at = now;
                if stalled {
                    stalled = false;
                    events.emit("playhead_thread_recovered", "");
                }
            }
            let panics = w.shared.panics.load(Ordering::Relaxed);
            if panics != panics_seen {
                panics_seen = panics;
                events.emit("playhead_read_panicked", &format!("\"count\":{panics}"));
            }
            if w.shared.have.load(Ordering::Acquire) {
                let b = w.shared.block.load(Ordering::Relaxed);
                if playhead != Some(b) {
                    playhead = Some(b);
                    playhead_moved_at = now;
                    if no_playhead {
                        no_playhead = false;
                        events.emit("playhead_back", &format!("\"playhead\":{b}"));
                    }
                }
            }
        }
        if now.saturating_duration_since(ticks_moved_at) >= t.stall_after {
            if !stalled {
                stalled = true;
                events.emit("playhead_thread_stalled", &format!("\"seconds\":{}", t.stall_after.as_secs()));
            }
            if now >= next_respawn {
                next_respawn = now + t.respawn_every;
                if let Some(fresh) = factory().and_then(spawn_watcher) {
                    if let Some(old) = watcher.replace(fresh) {
                        old.stop();
                    }
                    last_ticks = 0;
                    panics_seen = 0;
                    ticks_moved_at = now;
                }
            }
        } else if !no_playhead && now.saturating_duration_since(playhead_moved_at) >= t.no_playhead_after {
            // Reads complete, but the playhead is absent or not moving: for diagnosis only.
            no_playhead = true;
            events.emit("no_playhead", &format!("\"last\":{}", playhead.map_or(-1, |p| i64::try_from(p).unwrap_or(i64::MAX))));
        }

        if writer.is_none() {
            // Retry (at most once a second) whatever could not be opened; report once per outage.
            if trouble_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                match open_ring(cfg, g) {
                    Ok(w) => (writer, trouble_at) = (Some(w), None),
                    Err(e) => {
                        if trouble_at.is_none() {
                            events.emit("ring_unavailable", &format!("\"error\":{}", json_str(&e)));
                        }
                        trouble_at = Some(Instant::now());
                    }
                }
            }
        }
        if lp.total_blocks() == 0 && last_scan.elapsed() >= cfg.rescan {
            let now = Instant::now();
            last_scan = now;
            lp = Loop::open_gated(&cfg.audio_dir, &mut gate, now);
            announce(&events, &lp, &mut reported, lp.total_blocks() > 0);
        }
        if let Some(w) = writer.as_mut() {
            w.heartbeat();
            if let Some(ph) = playhead.filter(|_| lp.total_blocks() > 0) {
                if next_unrendered > ph.saturating_add(u64::from(g.slots)) {
                    // The playhead is further behind than the ring remembers (the output
                    // restarted): what was written is gone, so start again from the playhead.
                    events.emit("playhead_reset", &format!("\"was\":{next_unrendered},\"playhead\":{ph}"));
                    next_unrendered = ph;
                } else if next_unrendered != 0 && next_unrendered < ph {
                    events.emit("stall", &format!("\"from\":{next_unrendered},\"to\":{ph}"));
                }
                for index in blocks_to_render(ph, next_unrendered, cfg.lookahead_blocks) {
                    if lp.block(index, &mut buf) {
                        w.write_block(index, &buf);
                    }
                    next_unrendered = index.saturating_add(1);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if let Some(w) = &watcher {
        w.stop();
    }
}

fn open_ring(cfg: &Config, g: Geometry) -> Result<RingWriter, String> {
    let path = ring_path(&cfg.runtime_dir, &cfg.station, Role::Fallback).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    RingWriter::open(&path, g).map_err(|e| format!("cannot open ring {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_rotate_once_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio");
        std::fs::create_dir_all(&audio).unwrap();
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        let ev = Events::new(&audio, 300);
        for i in 0..12 {
            ev.emit("tick", &format!("\"n\":{i}"));
        }
        let main = dir.path().join("state/fallback.events.jsonl");
        let old = dir.path().join("state/fallback.events.jsonl.1");
        let size = |p: &Path| std::fs::metadata(p).unwrap().len();
        assert!(size(&main) <= 300 && size(&old) <= 300);
        assert!(!dir.path().join("state/fallback.events.jsonl.1.1").exists());
        // The newest event is in the live file.
        assert!(std::fs::read_to_string(&main).unwrap().contains("\"n\":11"));
    }

    #[cfg(unix)]
    #[test]
    fn failed_rotation_keeps_appending() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio");
        std::fs::create_dir_all(&audio).unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(state.join("fallback.events.jsonl.1")).unwrap();
        std::fs::write(state.join("fallback.events.jsonl.1/keep"), b"x").unwrap();
        let ev = Events::new(&audio, 100);
        for i in 0..10 {
            ev.emit("tick", &format!("\"n\":{i}"));
        }
        let text = std::fs::read_to_string(state.join("fallback.events.jsonl")).unwrap();
        assert_eq!(text.lines().count(), 10, "nothing lost, nothing truncated");
        assert!(ev.rotate_retry_at.get().is_some());
    }
}
