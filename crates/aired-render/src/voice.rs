//! One placed item's audio: its file's frames, always decoded in order from the file's first
//! frame, so file frame *n* is the same sample whichever frame playing started at.

use std::fs;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use aired_media::Decoder;

/// Frames per read while a voice decodes towards the frames it needs.
const STEP_FRAMES: u64 = 4_096;
/// Handed-out samples kept before the buffer is compacted.
const COMPACT_SAMPLES: usize = 96_000;
/// Decoding ahead stops this many frames past the oldest frame still kept (2 s).
const AHEAD_FRAMES: u64 = 96_000;

/// Why a voice stopped.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Failure {
    /// The file is missing, or its size or modification time is not the indexed row's.
    Mismatch,
    /// It could not be opened, failed to decode, or ended before the frames it was placed for.
    Decode(String),
}

pub(crate) struct Voice {
    path: PathBuf,
    size: u64,
    mtime_ns: u64,
    decoder: Option<Decoder>,
    /// The file frame the decoder hands out next.
    pos: u64,
    /// Decoded file frames `[buf_from, pos)`, starting at sample `head` of `buf`.
    buf: Vec<f32>,
    head: usize,
    buf_from: u64,
    /// The voice cannot produce file frames at or after this one.
    failed_from: Option<u64>,
    /// Set when the voice fails; taken once to be reported.
    failure: Option<Failure>,
    /// How many times the file was opened for decoding.
    pub(crate) opens: u64,
}

impl Voice {
    /// A voice for the file at `path`, which must still have the indexed `size` and
    /// `mtime_ns` when it is opened. Nothing is opened yet.
    pub(crate) fn new(path: PathBuf, size: u64, mtime_ns: u64) -> Voice {
        Voice {
            path,
            size,
            mtime_ns,
            decoder: None,
            pos: 0,
            buf: Vec::new(),
            head: 0,
            buf_from: 0,
            failed_from: None,
            failure: None,
            opens: 0,
        }
    }

    /// The failure not yet reported, if any.
    pub(crate) fn take_failure(&mut self) -> Option<Failure> {
        self.failure.take()
    }

    /// File frames `[n0, n1)` as interleaved stereo, or None when the voice cannot produce
    /// them all. Decodes as far as needed.
    pub(crate) fn frames(&mut self, n0: u64, n1: u64) -> Option<&[f32]> {
        self.reach(n0, n1, u64::MAX);
        if self.failed_from.is_some_and(|x| n1 > x) || self.pos < n1 || n0 < self.buf_from {
            return None;
        }
        let a = self.head + ((n0 - self.buf_from) * 2) as usize;
        let b = self.head + ((n1 - self.buf_from) * 2) as usize;
        Some(&self.buf[a..b])
    }

    /// Works towards having file frames `[n0, n1)` decoded, decoding at most `budget` frames
    /// (frames passed over on the way count too). Frames before `n0` are let go; a voice asked
    /// for frames it has already let go starts again from the file's first frame. Returns the
    /// frames decoded.
    pub(crate) fn reach(&mut self, n0: u64, n1: u64, budget: u64) -> u64 {
        if self.failed_from.is_some_and(|x| n1 > x) {
            return 0;
        }
        if (self.decoder.is_none() || n0 < self.buf_from) && !self.open(n0) {
            return 0;
        }
        self.let_go_before(n0);
        let mut spent = 0;
        while self.pos < n1 && spent < budget {
            let passing = self.pos < n0;
            let goal = if passing { n0 } else { n1 };
            let want = (goal - self.pos).min(STEP_FRAMES).min(budget - spent);
            let decoder = self.decoder.as_mut().expect("an open voice has a decoder");
            match decoder.read(&mut self.buf, want as usize) {
                Ok(0) => {
                    self.fail(self.pos, Failure::Decode("the file ends before the item does".into()));
                    break;
                }
                Ok(n) => {
                    self.pos += n as u64;
                    spent += n as u64;
                    if passing {
                        self.buf.clear();
                        self.head = 0;
                        self.buf_from = self.pos;
                    }
                }
                Err(e) => {
                    self.fail(self.pos, Failure::Decode(e.to_string()));
                    break;
                }
            }
        }
        spent
    }

    /// Decoding ahead for `prepare`: like [`Voice::reach`] for a voice not yet opened; for an
    /// open one, decodes on from where it is towards `n1`, never letting go of a frame, never
    /// re-opening, and never holding more than about 2 s past the oldest frame kept.
    pub(crate) fn reach_ahead(&mut self, n0: u64, n1: u64, budget: u64) -> u64 {
        if self.decoder.is_none() {
            return self.reach(n0, n1, budget);
        }
        if n0 < self.buf_from || self.failed_from.is_some_and(|x| self.pos >= x) {
            return 0;
        }
        let goal = n1.min(self.buf_from + AHEAD_FRAMES);
        let mut spent = 0;
        while self.pos < goal && spent < budget {
            let want = (goal - self.pos).min(STEP_FRAMES).min(budget - spent);
            let decoder = self.decoder.as_mut().expect("an open voice has a decoder");
            match decoder.read(&mut self.buf, want as usize) {
                Ok(0) => {
                    self.fail(self.pos, Failure::Decode("the file ends before the item does".into()));
                    break;
                }
                Ok(n) => {
                    self.pos += n as u64;
                    spent += n as u64;
                }
                Err(e) => {
                    self.fail(self.pos, Failure::Decode(e.to_string()));
                    break;
                }
            }
        }
        spent
    }

    /// Opens the file afresh, after checking it is still the indexed one. False when it is
    /// not, or cannot be opened (the voice then fails from `n0`).
    fn open(&mut self, n0: u64) -> bool {
        self.decoder = None;
        self.buf.clear();
        self.head = 0;
        self.buf_from = 0;
        self.pos = 0;
        let same = fs::metadata(&self.path).is_ok_and(|m| {
            let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            let mtime_ns = mtime.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
            m.len() == self.size && mtime_ns == self.mtime_ns
        });
        if !same {
            self.fail(n0, Failure::Mismatch);
            return false;
        }
        self.opens += 1;
        match Decoder::open(&self.path) {
            Ok(d) => {
                self.decoder = Some(d);
                true
            }
            Err(e) => {
                self.fail(n0, Failure::Decode(e.to_string()));
                false
            }
        }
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

    fn fail(&mut self, from: u64, why: Failure) {
        if self.failed_from.is_none_or(|x| from < x) {
            self.failed_from = Some(from);
        }
        if self.failure.is_none() {
            self.failure = Some(why);
        }
    }
}
