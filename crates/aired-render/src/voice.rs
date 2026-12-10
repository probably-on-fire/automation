//! One placed item's audio: frames read from its Aired store file (`<station>/store/<file>`),
//! a plain 48 kHz stereo WAV that [`aired_media::StoreReader`] reads at computed offsets. File
//! frame *n* is the same sample whichever frame playing started at, and starting mid-file is a
//! seek, not a decode from the start. Nothing here decodes a codec: sources were converted
//! once, at import.
//!
//! Two kinds of trouble, treated differently:
//!
//! - **The store file cannot be read** (missing, opening it fails, or reading it fails with an
//!   I/O error). That may pass, so the voice is only *unavailable*: a render that needs it
//!   tries again at most once per second of block time (from the next second on), reopening
//!   the file. A failed open made for `prepare` is not remembered beyond its own second, so
//!   `prepare` never decides what a render gets. An I/O error closes the file whoever was
//!   reading (a render, or `prepare`): it is not reopened within that second of block time.
//! - **The file fails inside**: the file ends before the item does, or its content cannot be
//!   read. The voice fails from exactly the first frame the file cannot give, for good: that
//!   frame depends on the file alone, whatever the read sizes.
//!
//! Store files are never rewritten (a changed source gets a new store file), so no size or
//! modification-time check applies: a file that opens is the indexed one.

use std::path::PathBuf;

use aired_media::{MediaError, StoreReader};
use time::Date;

/// Whether a call into a store file is about to start or has just returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodePhase {
    Begin,
    End,
}

/// Told about every open of and read from a store file for an item: `Begin` just before it,
/// `End` just after it returns (whether it succeeded or not). A call that panics gets no
/// `End`.
pub type DecodeObserver = Box<dyn FnMut(DecodePhase, Date, &str)>;

/// Why a voice gives no frames.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Failure {
    /// The store file is missing or cannot be opened as a store file.
    Mismatch,
    /// The file ends before the frames it was placed for, or its content cannot be read.
    Decode(String),
    /// Reading it failed with an I/O error (not its content): tried again next second.
    Io(String),
}

pub(crate) struct Voice {
    path: PathBuf,
    /// The placed item this voice plays, as the decode observer names it.
    log_date: Date,
    item_id: String,
    reader: Option<StoreReader>,
    /// The frames of the latest read.
    buf: Vec<f32>,
    /// The first file frame the file cannot give (it ends, or its content fails), and why.
    broken: Option<(u64, String)>,
    /// The second of block time of a render's failed open, and why it failed.
    unavailable: Option<(u64, Failure)>,
    /// The second of block time of `prepare`'s last failed open.
    prepare_tried: Option<u64>,
    /// The second of block time an I/O error closed the file, and why: no reopen before the
    /// next second.
    read_error: Option<(u64, Failure)>,
    /// How many times the store file was opened.
    pub(crate) opens: u64,
    /// A test hook: the next read fails with an I/O error (see `Renderer::inject_read_error`).
    pub(crate) fail_next_read: bool,
}

impl Voice {
    /// A voice for the store file at `path`. Nothing is opened yet.
    pub(crate) fn new(path: PathBuf, log_date: Date, item_id: String) -> Voice {
        Voice {
            path,
            log_date,
            item_id,
            reader: None,
            buf: Vec::new(),
            broken: None,
            unavailable: None,
            prepare_tried: None,
            read_error: None,
            opens: 0,
            fail_next_read: false,
        }
    }

    /// File frames `[n0, n1)` as interleaved stereo, for a render of block time `second`.
    /// Err when the voice cannot give them all.
    pub(crate) fn frames(
        &mut self,
        n0: u64,
        n1: u64,
        second: u64,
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
        if self.reader.is_none() {
            // Within the second an I/O error closed the file, it is not reopened.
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
            self.unavailable = None;
        }
        if let Err(why) = self.read(n0, n1, second, obs) {
            if matches!(why, Failure::Io(_)) {
                self.unavailable = Some((second, why.clone()));
            }
            return Err(why);
        }
        Ok(&self.buf)
    }

    /// `prepare` for block time `second`: makes sure the store file is open, which is all the
    /// work there is ahead of a seek. Returns whether it did any work, and whether it has more to
    /// do (never: opening is a single step).
    pub(crate) fn prepare(&mut self, second: u64, obs: &mut Option<DecodeObserver>) -> (bool, bool) {
        if self.reader.is_some() {
            return (false, false);
        }
        let tried = |t: Option<u64>| t == Some(second);
        let failed_in = [self.prepare_tried, self.unavailable.as_ref().map(|u| u.0), self.read_error.as_ref().map(|e| e.0)];
        if failed_in.into_iter().any(tried) {
            return (false, false);
        }
        if self.open(obs).is_err() {
            self.prepare_tried = Some(second);
        }
        (true, false)
    }

    fn check_broken(&self, n1: u64) -> Result<(), Failure> {
        match &self.broken {
            Some((at, why)) if n1 > *at => Err(Failure::Decode(why.clone())),
            _ => Ok(()),
        }
    }

    /// Reads file frames `[n0, n1)` into `buf`. The file ending first marks the voice broken
    /// from the first frame the file cannot give; an I/O error closes the file.
    fn read(&mut self, n0: u64, n1: u64, second: u64, obs: &mut Option<DecodeObserver>) -> Result<(), Failure> {
        let Some(reader) = self.reader.as_mut() else {
            return Err(Failure::Mismatch);
        };
        let want = (n1 - n0) as usize * 2;
        self.buf.clear();
        self.buf.resize(want, 0.0);
        tell(obs, DecodePhase::Begin, self.log_date, &self.item_id);
        let mut got = 0;
        let read = loop {
            if std::mem::take(&mut self.fail_next_read) {
                break Err(MediaError::Io(std::io::Error::other("injected read error")));
            }
            if got == want {
                break Ok(());
            }
            match reader.read_at(n0 + (got / 2) as u64, &mut self.buf[got..]) {
                Ok(0) => break Ok(()),
                Ok(n) => got += n * 2,
                Err(e) => break Err(e),
            }
        };
        tell(obs, DecodePhase::End, self.log_date, &self.item_id);
        let why = match read {
            Ok(()) if got == want => return Ok(()),
            Ok(()) => "the file ends before the item does".to_string(),
            Err(MediaError::Io(e)) => {
                self.reader = None;
                let why = Failure::Io(format!("i/o error: {e}"));
                self.read_error = Some((second, why.clone()));
                return Err(why);
            }
            Err(e) => e.to_string(),
        };
        self.broken = Some((n0 + (got / 2) as u64, why.clone()));
        Err(Failure::Decode(why))
    }

    /// Opens the store file.
    fn open(&mut self, obs: &mut Option<DecodeObserver>) -> Result<(), Failure> {
        self.read_error = None;
        self.opens += 1;
        tell(obs, DecodePhase::Begin, self.log_date, &self.item_id);
        let opened = StoreReader::open(&self.path);
        tell(obs, DecodePhase::End, self.log_date, &self.item_id);
        self.reader = Some(opened.map_err(|_| Failure::Mismatch)?);
        Ok(())
    }
}

/// Calls the observer, if there is one. No guard sends `End` on unwinding: a call that panics
/// leaves the observer at `Begin`, which is what a crash record needs.
fn tell(obs: &mut Option<DecodeObserver>, phase: DecodePhase, log_date: Date, item_id: &str) {
    if let Some(f) = obs {
        f(phase, log_date, item_id);
    }
}

