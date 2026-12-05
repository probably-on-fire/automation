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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Samples (both channels) in one 10 ms block at 48 kHz.
const BLOCK_SAMPLES: usize = 960;
const BYTES_PER_BLOCK: usize = BLOCK_SAMPLES * 2;
/// Files are copied into memory when the total is at most this much PCM (256 MB).
pub const COPY_LIMIT_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_LOOKAHEAD_BLOCKS: u64 = 30;
pub const MIN_LOOKAHEAD_BLOCKS: u64 = 10;
pub const MAX_LOOKAHEAD_BLOCKS: u64 = 50;
pub const DEFAULT_RESCAN_SECONDS: u64 = 30;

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

/// Walks the RIFF chunks of `bytes` (only ever forward, every offset checked) and returns the
/// byte range of the PCM data, rounded down to whole 10 ms blocks. A `data` size larger than the
/// file means "to the end of the file". Never panics, whatever the bytes.
pub fn parse_wav_header(bytes: &[u8]) -> Result<std::ops::Range<usize>, String> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("not a RIFF/WAVE file".into());
    }
    let mut pos = 12usize;
    let mut fmt_ok = false;
    loop {
        let (Some(id), Some(size)) = (bytes.get(pos..pos.saturating_add(4)), u32_at(bytes, pos.saturating_add(4))) else {
            return Err("truncated: no data chunk".into());
        };
        let body = pos + 8; // cannot overflow: u32_at succeeded, so pos + 8 <= len
        let size = size as usize;
        match id {
            b"fmt " => {
                let end = body.checked_add(size).filter(|&e| e <= bytes.len()).ok_or("truncated fmt chunk")?;
                check_fmt(&bytes[body..end])?;
                fmt_ok = true;
            }
            b"data" => {
                if !fmt_ok {
                    return Err("data chunk before fmt chunk".into());
                }
                let avail = bytes.len() - body;
                let len = size.min(avail) / BYTES_PER_BLOCK * BYTES_PER_BLOCK;
                if len == 0 {
                    return Err("no audio (shorter than one 10 ms block)".into());
                }
                return Ok(body..body + len);
            }
            _ => {}
        }
        // Chunks are padded to an even size.
        pos = body
            .checked_add(size)
            .and_then(|p| p.checked_add(size & 1))
            .filter(|&p| p <= bytes.len())
            .ok_or("truncated chunk")?;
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

/// The endless loop over the folder's WAV files.
pub struct Loop {
    clips: Vec<Clip>,
    total: u64,
    skipped: Vec<(String, String)>,
}

impl Loop {
    /// Reads `*.wav` from `audio_dir`, sorted by name. Unusable files are skipped and listed
    /// (name, reason). A missing or unreadable folder is an empty loop.
    pub fn open(audio_dir: &Path) -> Loop {
        Loop::open_with_copy_limit(audio_dir, COPY_LIMIT_BYTES)
    }

    /// Like [`Loop::open`] with the copy-into-memory threshold given (0 forces memory mapping).
    pub fn open_with_copy_limit(audio_dir: &Path, copy_limit: u64) -> Loop {
        let mut files: Vec<(String, PathBuf, u64)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(audio_dir) {
            for e in rd.flatten() {
                let path = e.path();
                let is_wav = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav"));
                let Ok(meta) = e.metadata() else { continue };
                if is_wav && meta.is_file() {
                    files.push((e.file_name().to_string_lossy().into_owned(), path, meta.len()));
                }
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        let copy = files.iter().map(|f| f.2).sum::<u64>() <= copy_limit;
        let mut lp = Loop { clips: Vec::new(), total: 0, skipped: Vec::new() };
        for (name, path, _) in files {
            match load_clip(&path, copy, lp.total) {
                Ok(clip) => {
                    lp.total += clip.blocks;
                    lp.clips.push(clip);
                }
                Err(why) => lp.skipped.push((name, why)),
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
        let i = self.clips.partition_point(|c| c.first_block + c.blocks <= pos);
        let Some(clip) = self.clips.get(i) else { return false };
        let start = usize::try_from(pos - clip.first_block).unwrap_or(usize::MAX).saturating_mul(BYTES_PER_BLOCK);
        let Some(src) = start.checked_add(BYTES_PER_BLOCK).and_then(|e| clip.bytes().get(start..e)) else {
            return false;
        };
        for (o, s) in out.iter_mut().zip(src.chunks_exact(2)) {
            *o = f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0;
        }
        true
    }
}

fn load_clip(path: &Path, copy: bool, first_block: u64) -> Result<Clip, String> {
    let (store, range) = if copy {
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read: {e}"))?;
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
/// always to stderr.
struct Events {
    file: Option<PathBuf>,
}

impl Events {
    fn new(audio_dir: &Path) -> Events {
        let state = audio_dir.join("..").join("state");
        Events { file: state.is_dir().then(|| state.join("fallback.events.jsonl")) }
    }

    /// `fields` is already-formatted JSON members (may be empty).
    fn emit(&self, kind: &str, fields: &str) {
        let sep = if fields.is_empty() { "" } else { "," };
        let line = format!("{{\"wall_ns\":{},\"kind\":{}{sep}{fields}}}", wall_ns(), json_str(kind));
        eprintln!("aired-fallback: {line}");
        if let Some(path) = &self.file {
            use std::io::Write;
            let r = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut f| writeln!(f, "{line}"));
            if let Err(e) = r {
                eprintln!("aired-fallback: cannot write {}: {e}", path.display());
            }
        }
    }
}

fn announce(events: &Events, lp: &Loop) {
    for (name, why) in lp.skipped() {
        events.emit("file_skipped", &format!("\"file\":{},\"reason\":{}", json_str(name), json_str(why)));
    }
    if lp.total_blocks() == 0 {
        events.emit("no_audio", "\"detail\":\"no usable WAV files; looking again later\"");
    } else {
        events.emit("audio_loaded", &format!("\"blocks\":{},\"skipped\":{}", lp.total_blocks(), lp.skipped().len()));
    }
}

/// Runs until `stop` is set. Never returns early on runtime errors.
pub fn run(cfg: &Config, stop: &AtomicBool) {
    let g = Geometry::program(48_000);
    let events = Events::new(&cfg.audio_dir);
    let mut lp = Loop::open(&cfg.audio_dir);
    announce(&events, &lp);
    let mut last_scan = Instant::now();

    let mut writer: Option<RingWriter> = None;
    let mut watcher: Option<PlayheadWatcher> = None;
    let mut buf = vec![0.0f32; g.block_samples()];
    let mut playhead: Option<u64> = None;
    let mut next_unrendered = 0u64;
    let mut trouble_at: Option<Instant> = None;

    while !stop.load(Ordering::SeqCst) {
        if writer.is_none() || watcher.is_none() {
            // Retry (at most once a second) whatever could not be opened; report once a minute.
            if trouble_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                match open_ring(cfg, g) {
                    Ok((w, p)) => (writer, watcher, trouble_at) = (Some(w), Some(p), None),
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
            last_scan = Instant::now();
            lp = Loop::open(&cfg.audio_dir);
            if lp.total_blocks() > 0 {
                announce(&events, &lp);
            }
        }
        if let (Some(w), Some(p)) = (writer.as_mut(), watcher.as_mut()) {
            w.heartbeat();
            // None means no new information: keep the last playhead.
            if let Some(s) = p.max_playhead() {
                playhead = Some(s.playhead_block);
            }
            if let Some(ph) = playhead.filter(|_| lp.total_blocks() > 0) {
                let todo = blocks_to_render(ph, next_unrendered, cfg.lookahead_blocks);
                if todo.start == ph && next_unrendered != 0 && next_unrendered < ph {
                    events.emit("stall", &format!("\"from\":{next_unrendered},\"to\":{ph}"));
                }
                for index in todo {
                    if lp.block(index, &mut buf) {
                        w.write_block(index, &buf);
                    }
                    next_unrendered = index + 1;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn open_ring(cfg: &Config, g: Geometry) -> Result<(RingWriter, PlayheadWatcher), String> {
    let path = ring_path(&cfg.runtime_dir, &cfg.station, Role::Fallback).map_err(|e| e.to_string())?;
    let watcher = PlayheadWatcher::new(&cfg.runtime_dir, &cfg.station).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let writer = RingWriter::open(&path, g).map_err(|e| format!("cannot open ring {}: {e}", path.display()))?;
    Ok((writer, watcher))
}
