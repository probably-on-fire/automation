//! One placed item's audio: its file's frames, always decoded in order from the file's first
//! frame, so file frame *n* is the same sample whichever frame playing started at.
//!
//! Two kinds of trouble, treated differently:
//!
//! - **The file cannot be read as the indexed one** (missing, its size or modification time
//!   changed, opening it fails, or reading it fails with an I/O error). That may pass, so the
//!   voice is only *unavailable*: a render that needs it tries again at most once per second of
//!   block time (from the next second on), reopening the file and decoding from its first
//!   frame, so once the file opens and matches, frames come out exactly as always. A failed
//!   open made for `prepare` is not remembered, so `prepare` never decides what a render gets.
//!   An I/O error closes the decoder whoever was reading (a render, or `prepare` reading
//!   ahead): the frames decoded before it are still handed out, and the file is not reopened
//!   within that second of block time. The error is a fact about the disk at that moment, not
//!   a choice of `prepare`'s: it can only turn a block from written into not written.
//! - **The file fails inside**: a decode error, or the file ending before the item does. The
//!   decoder hands out every frame before the failure whatever the read sizes, so the first
//!   frame the voice cannot give depends on the file alone; the voice fails from exactly there,
//!   for good.
//!
//! An open voice checks once per second of block time (at the first frames a render asks of
//! it in that second) that its file still has the indexed size and modification time. If not,
//! the file was replaced or rewritten since it was indexed: everything decoded is thrown away
//! and the voice is unavailable, as above, so audio from a file that no longer matches is
//! never handed out after that check.
//!
//! It also checks after every read from the decoder, before any frame of that read is kept:
//! a file rewritten in place shows a new size or modification time by then, so on a local
//! disk no frame decoded from rewritten bytes is ever handed out (a network share caching file
//! attributes can still show the old ones for a while). On a mismatch the voice closes and
//! drops everything decoded, as for the per-second check, and is not reopened within that
//! second of block time. One `stat` per read: a render reads 4 096 frames at a time and
//! `prepare` 1 024, so about 50 a second per playing voice.

use std::fs;
use std::path::PathBuf;
use std::time::{Instant, UNIX_EPOCH};

use aired_media::{Decoder, MediaError};
use time::Date;

/// Whether a call into the decoder is about to start or has just returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodePhase {
    Begin,
    End,
}

/// Told about every call into the decoder for an item: `Begin` just before it, `End` just
/// after it returns (whether it succeeded or not). A call that panics gets no `End`.
pub type DecodeObserver = Box<dyn FnMut(DecodePhase, Date, &str)>;

/// Frames per read while a render decodes towards the frames it needs.
const STEP_FRAMES: u64 = 4_096;
/// Frames per read while `prepare` decodes ahead: small, so the wall-clock budget it checks
/// between reads is overrun by little (one read of 1 024 frames is a few ms of work at worst).
const PREPARE_STEP_FRAMES: u64 = 1_024;
/// Handed-out samples kept before the buffer is compacted.
const COMPACT_SAMPLES: usize = 96_000;
/// `prepare` decodes at most this far past the oldest frame it must keep (2 s).
const AHEAD_FRAMES: u64 = 96_000;

/// Why a voice gives no frames.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Failure {
    /// The file is missing, or its size or modification time is not the indexed row's.
    Mismatch,
    /// The file could not be opened.
    Open(String),
    /// It failed to decode, or ended before the frames it was placed for.
    Decode(String),
    /// Reading it failed with an I/O error (not its content): tried again next second.
    Io(String),
    /// The voice is further behind the frames asked for than a render may decode
    /// (a catch-up after a restart or a reopen): `prepare` catches it up, a slice at a time.
    Behind,
}

pub(crate) struct Voice {
    path: PathBuf,
    /// The placed item this voice plays, as the decode observer names it.
    log_date: Date,
    item_id: String,
    size: u64,
    mtime_ns: u64,
    decoder: Option<Decoder>,
    /// The file frame the decoder hands out next.
    pos: u64,
    /// Decoded file frames `[buf_from, pos)`, starting at sample `head` of `buf`.
    buf: Vec<f32>,
    head: usize,
    buf_from: u64,
    /// The first file frame the file cannot give (a decode error or an early end), and why.
    broken: Option<(u64, String)>,
    /// The second of block time of a render's failed open, and why it failed.
    unavailable: Option<(u64, Failure)>,
    /// The second of block time of `prepare`'s last failed open.
    prepare_tried: Option<u64>,
    /// The second of block time an I/O error, or the file changing under a read, closed the
    /// decoder (whether a render or `prepare` was reading), and why: no reopen before the next
    /// second.
    read_error: Option<(u64, Failure)>,
    /// The second of block time of the call now reading, for `read_step`.
    reading_second: u64,
    /// The second of block time a render last checked the file still matches.
    checked_second: Option<u64>,
    /// The first frame of the latest render's request: `prepare` never lets go of it.
    rendered_from: Option<u64>,
    /// How many times the file was opened for decoding.
    pub(crate) opens: u64,
    /// A test hook: the next read fails with an I/O error (see `Renderer::inject_read_error`).
    pub(crate) fail_next_read: bool,
}

impl Voice {
    /// A voice for the file at `path`, which must still have the indexed `size` and
    /// `mtime_ns` when it is opened. Nothing is opened yet.
    pub(crate) fn new(path: PathBuf, size: u64, mtime_ns: u64, log_date: Date, item_id: String) -> Voice {
        Voice {
            path,
            log_date,
            item_id,
            size,
            mtime_ns,
            decoder: None,
            pos: 0,
            buf: Vec::new(),
            head: 0,
            buf_from: 0,
            broken: None,
            unavailable: None,
            prepare_tried: None,
            read_error: None,
            reading_second: 0,
            checked_second: None,
            rendered_from: None,
            opens: 0,
            fail_next_read: false,
        }
    }

    /// File frames `[n0, n1)` as interleaved stereo, for a render of block time `second`;
    /// decodes as far as needed, or, with `limit`, refuses ([`Failure::Behind`]) when that
    /// would mean decoding more than `limit` frames. Err when the voice cannot give them all.
    pub(crate) fn frames(
        &mut self,
        n0: u64,
        n1: u64,
        second: u64,
        limit: Option<u64>,
        obs: &mut Option<DecodeObserver>,
    ) -> Result<&[f32], Failure> {
        self.check_broken(n1)?;
        // Within the second a render's open failed in, the voice stays unavailable even if
        // `prepare` has opened the file since: what a render gets never depends on `prepare`.
        if let Some((tried, why)) = &self.unavailable {
            if *tried == second {
                return Err(why.clone());
            }
        }
        // Once per second: is the file still the indexed one? Keyed on the render's second of
        // block time, never on the clock or on how many calls came before.
        let holds_frames = self.decoder.is_some() || self.pos > self.buf_from;
        if holds_frames && self.checked_second != Some(second) {
            self.checked_second = Some(second);
            if !self.file_matches() {
                self.close();
                self.unavailable = Some((second, Failure::Mismatch));
                return Err(Failure::Mismatch);
            }
        }
        let buffered = n0 >= self.buf_from && n1 <= self.pos;
        if n0 < self.buf_from || (self.decoder.is_none() && !buffered) {
            // Within the second an I/O error closed the decoder (even while `prepare` read
            // ahead), the file is not reopened: from the next second on it is, and `prepare`
            // gets to decode it from the start in slices rather than one render doing it all.
            if let Some((at, why)) = &self.read_error {
                if *at == second {
                    let why = why.clone();
                    self.unavailable = Some((second, why.clone()));
                    return Err(why);
                }
            }
            if let Err(why) = self.open(obs) {
                self.unavailable = Some((second, why.clone()));
                return Err(why);
            }
            self.checked_second = Some(second);
            self.unavailable = None;
        }
        // A long catch-up (a restart mid-item, a reopen) is `prepare`'s, in slices: a render
        // only says the voice is not there yet. The limit is in frames, so whether a render
        // refuses depends on what was decoded before, never on how long anything took.
        self.rendered_from = Some(n0);
        if limit.is_some_and(|limit| n1.saturating_sub(self.pos) > limit) {
            // `prepare` then decodes towards these frames, not towards an older render's.
            return Err(Failure::Behind);
        }
        if self.decoder.is_some() {
            self.reading_second = second;
            self.advance(n0, n1, None, obs);
        }
        self.check_broken(n1)?;
        if self.pos < n1 {
            // An I/O error, or the file changing, closed the decoder short of the frames asked for.
            let why = self.read_error.as_ref().map_or(Failure::Io(String::new()), |e| e.1.clone());
            self.unavailable = Some((second, why.clone()));
            return Err(why);
        }
        let a = self.head + ((n0 - self.buf_from) * 2) as usize;
        let b = self.head + ((n1 - self.buf_from) * 2) as usize;
        Ok(&self.buf[a..b])
    }

    /// Decodes ahead towards file frames `[n0, n1)` for `prepare` at block time `second`,
    /// stopping once the wall clock passes `deadline` (checked between reads, after at least
    /// one). Returns whether it did any work (opened the file or read from it), and whether it
    /// stopped for the deadline with more to do. It never lets go
    /// of a frame the latest render asked for, never re-opens a voice that holds frames, and
    /// decodes at most about 2 s past the oldest frame it keeps, so it changes only how much
    /// decoding is left for the render.
    pub(crate) fn prepare(
        &mut self,
        n0: u64,
        n1: u64,
        deadline: Instant,
        second: u64,
        obs: &mut Option<DecodeObserver>,
    ) -> (bool, bool) {
        let mut worked = false;
        if self.decoder.is_none() {
            let tried = |t: Option<u64>| t == Some(second);
            let failed_in = [self.prepare_tried, self.unavailable.as_ref().map(|u| u.0), self.read_error.as_ref().map(|e| e.0)];
            if failed_in.into_iter().any(tried) {
                return (false, false);
            }
            worked = true;
            if self.open(obs).is_err() {
                self.prepare_tried = Some(second);
                return (true, false);
            }
        }
        let keep = self.rendered_from.map_or(n0, |r| r.min(n0));
        if keep < self.buf_from {
            return (worked, false);
        }
        self.reading_second = second;
        let goal = n1.min(keep.saturating_add(AHEAD_FRAMES));
        let before = (self.pos, self.broken.is_some(), self.decoder.is_some());
        self.advance(keep, goal, Some(deadline), obs);
        worked |= before != (self.pos, self.broken.is_some(), self.decoder.is_some());
        let goal = self.broken.as_ref().map_or(goal, |(at, _)| goal.min(*at));
        (worked, self.decoder.is_some() && self.pos < goal)
    }

    fn check_broken(&self, n1: u64) -> Result<(), Failure> {
        match &self.broken {
            Some((at, why)) if n1 > *at => Err(Failure::Decode(why.clone())),
            _ => Ok(()),
        }
    }

    /// Lets go of frames before `keep`, then decodes until frame `goal`, the frame the file
    /// fails at, or (with a `deadline`, checked after each read) the wall clock passing
    /// `deadline`, passing over (not keeping) frames before `keep`. A failure inside the file
    /// marks the voice broken from that exact frame. The read sizes never change the samples.
    fn advance(&mut self, keep: u64, goal: u64, deadline: Option<Instant>, obs: &mut Option<DecodeObserver>) {
        self.let_go_before(keep);
        let goal = self.broken.as_ref().map_or(goal, |(at, _)| goal.min(*at));
        let step = if deadline.is_some() { PREPARE_STEP_FRAMES } else { STEP_FRAMES };
        while self.pos < goal {
            let passing = self.pos < keep;
            let to = if passing { keep } else { goal };
            let want = (to - self.pos).min(step);
            if self.read_step(want, passing, obs).is_none() {
                break;
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                break;
            }
        }
    }

    /// One read of up to `want` frames; frames passed over are dropped at once. Returns the
    /// frames read, or None when the file fails (the voice is then broken from the frame
    /// reached) or reading it fails with an I/O error (the decoder is then closed; the frames
    /// decoded so far stay, and a later open decodes from the file's first frame again).
    fn read_step(&mut self, want: u64, passing: bool, obs: &mut Option<DecodeObserver>) -> Option<u64> {
        let Some(decoder) = self.decoder.as_mut() else {
            return None;
        };
        tell(obs, DecodePhase::Begin, self.log_date, &self.item_id);
        let read = if std::mem::take(&mut self.fail_next_read) {
            Err(MediaError::Io(std::io::Error::other("injected read error")))
        } else {
            decoder.read(&mut self.buf, want as usize)
        };
        tell(obs, DecodePhase::End, self.log_date, &self.item_id);
        // Before anything from this read is kept: is the file still the indexed one? A rewrite
        // in place that landed before the read shows here, whatever the read returned (a
        // rewritten file may fail to decode, which must not count against the file).
        if !self.file_matches() {
            self.close();
            self.read_error = Some((self.reading_second, Failure::Mismatch));
            return None;
        }
        let why = match read {
            Ok(0) => "the file ends before the item does".to_string(),
            Ok(n) => {
                self.pos += n as u64;
                if passing {
                    self.buf.clear();
                    self.head = 0;
                    self.buf_from = self.pos;
                }
                return Some(n as u64);
            }
            Err(MediaError::Io(e)) => {
                self.decoder = None;
                self.read_error = Some((self.reading_second, Failure::Io(format!("i/o error: {e}"))));
                return None;
            }
            Err(e) => e.to_string(),
        };
        self.broken = Some((self.pos, why));
        None
    }

    /// Whether the file still has the indexed size and modification time.
    fn file_matches(&self) -> bool {
        fs::metadata(&self.path).is_ok_and(|m| {
            let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            let mtime_ns = mtime.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
            m.len() == self.size && mtime_ns == self.mtime_ns
        })
    }

    /// Closes the decoder and throws away every decoded frame.
    fn close(&mut self) {
        self.decoder = None;
        self.rendered_from = None;
        self.buf.clear();
        self.head = 0;
        self.buf_from = 0;
        self.pos = 0;
    }

    /// Opens the file afresh after checking it is still the indexed one.
    fn open(&mut self, obs: &mut Option<DecodeObserver>) -> Result<(), Failure> {
        self.close();
        if !self.file_matches() {
            return Err(Failure::Mismatch);
        }
        self.read_error = None;
        self.opens += 1;
        tell(obs, DecodePhase::Begin, self.log_date, &self.item_id);
        let opened = Decoder::open(&self.path);
        tell(obs, DecodePhase::End, self.log_date, &self.item_id);
        self.decoder = Some(opened.map_err(|e| Failure::Open(e.to_string()))?);
        Ok(())
    }

    /// Drops decoded frames before `n0`.
    fn let_go_before(&mut self, n0: u64) {
        if n0 >= self.pos {
            self.buf.clear();
            self.head = 0;
            self.buf_from = self.pos;
        } else if n0 > self.buf_from {
            self.head += ((n0 - self.buf_from) * 2) as usize;
            self.buf_from = n0;
            if self.head >= COMPACT_SAMPLES {
                self.buf.drain(..self.head);
                self.head = 0;
            }
        }
    }
}

/// Calls the observer, if there is one. No guard sends `End` on unwinding: a decoder call that
/// panics leaves the observer at `Begin`, which is what a crash record needs.
fn tell(obs: &mut Option<DecodeObserver>, phase: DecodePhase, log_date: Date, item_id: &str) {
    if let Some(f) = obs {
        f(phase, log_date, item_id);
    }
}
