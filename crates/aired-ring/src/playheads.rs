//! The furthest playhead of a station's outputs, read without ever blocking the caller.
//!
//! Opening a control file another process is still setting up can wait about a second (the
//! init handshake's takeover wait), and listing a folder or checking a path is disk I/O. So a
//! helper thread does all of that: every 500 ms it lists the station's runtime folder, opens new
//! `output-*.ctl` files, and checks that each path it opened still names the file it mapped
//! (a folder removed and made again, a file replaced). It hands opened files, and paths to
//! forget, to the owner over a channel. The owner's [`Playheads::latest`] only reads snapshots
//! of files already open: bounded atomic reads, never stale, never blocking.
//!
//! The owner looks after the helper once a second: if the thread has ended (a panic in an
//! opener, a failed spawn) or has made no progress for [`HELPER_STALL`], a new one is started and
//! the old one is told to stop (a thread stuck in a system call cannot be killed; it is left,
//! and at most [`MAX_ABANDONED`] such threads are kept before no more are started).

use crate::ControlBlock;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often the helper lists the folder and checks the files it opened.
const RELIST_EVERY: Duration = Duration::from_millis(500);
/// How often the owner looks after the helper.
const SUPERVISE_EVERY: Duration = Duration::from_secs(1);
/// A helper that has not finished a listing for this long is replaced.
pub const HELPER_STALL: Duration = Duration::from_secs(5);
/// Helpers given up on that may still be running; no new one is started past this many.
pub const MAX_ABANDONED: usize = 4;

/// Opens one output's control file (None: not usable yet, tried again at the next listing).
/// Normally `ControlBlock::open`; tests put a slow or failing one in its place.
pub type ControlOpener = Arc<dyn Fn(&Path) -> Option<ControlBlock> + Send + Sync>;

/// Something the owner may want to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayheadNote {
    /// A control file was opened again because its path names another file now.
    ControlReopened(PathBuf),
    /// A control file this reader had open is gone from its path.
    ControlGone(PathBuf),
    /// The helper thread was replaced; the text says why.
    HelperRestarted(&'static str),
    /// The helper thread could not be started (or replaced); the text says why.
    HelperUnavailable(String),
}

enum Found {
    Opened(PathBuf, Arc<ControlBlock>),
    Gone(PathBuf),
}

struct Helper {
    handle: JoinHandle<()>,
    stop: Arc<AtomicBool>,
    /// Finished listings.
    ticks: Arc<AtomicU64>,
}

/// See the module docs.
pub struct Playheads {
    dir: PathBuf,
    open: ControlOpener,
    rx: Receiver<Found>,
    blocks: HashMap<PathBuf, Arc<ControlBlock>>,
    /// Paths reported gone, so finding one again counts as a reopen.
    gone: HashSet<PathBuf>,
    helper: Option<Helper>,
    abandoned: Vec<Helper>,
    last_ticks: u64,
    ticks_moved_at: Instant,
    supervised_at: Instant,
    notes: Vec<PlayheadNote>,
}

impl Playheads {
    /// Reads the playheads of station `station`'s outputs under `runtime`.
    pub fn new(runtime: &Path, station: &str) -> Result<Playheads, crate::RingError> {
        let dir = crate::station_dir(runtime, station)?;
        Ok(Playheads::with_opener(dir, Arc::new(|p: &Path| ControlBlock::open(p).ok())))
    }

    /// Reads the control files in `dir` (a station's runtime folder), opened with `open`.
    pub fn with_opener(dir: PathBuf, open: ControlOpener) -> Playheads {
        let (_, rx) = mpsc::channel();
        let mut p = Playheads {
            dir,
            open,
            rx,
            blocks: HashMap::new(),
            gone: HashSet::new(),
            helper: None,
            abandoned: Vec::new(),
            last_ticks: 0,
            ticks_moved_at: Instant::now(),
            supervised_at: Instant::now(),
            notes: Vec::new(),
        };
        p.spawn_helper();
        p
    }

    /// The highest published playhead block, or None if no output has published (or every
    /// one was busy publishing just now). Never blocks.
    pub fn latest(&mut self) -> Option<u64> {
        self.take_found();
        if self.supervised_at.elapsed() >= SUPERVISE_EVERY {
            self.supervised_at = Instant::now();
            self.supervise();
        }
        self.blocks.values().filter_map(|c| c.snapshot()).map(|s| s.playhead_block).max()
    }

    /// What happened since the last call, for the owner's log.
    pub fn take_notes(&mut self) -> Vec<PlayheadNote> {
        std::mem::take(&mut self.notes)
    }

    /// How many control files are open (a test hook).
    #[doc(hidden)]
    pub fn open_count(&self) -> usize {
        self.blocks.len()
    }

    fn take_found(&mut self) {
        while let Ok(f) = self.rx.try_recv() {
            match f {
                Found::Opened(path, c) => {
                    if self.gone.remove(&path) {
                        self.notes.push(PlayheadNote::ControlReopened(path.clone()));
                    }
                    self.blocks.insert(path, c);
                }
                Found::Gone(path) => {
                    if self.blocks.remove(&path).is_some() {
                        self.notes.push(PlayheadNote::ControlGone(path.clone()));
                        if self.gone.len() < 1024 {
                            self.gone.insert(path);
                        }
                    }
                }
            }
        }
    }

    fn supervise(&mut self) {
        self.abandoned.retain(|h| !h.handle.is_finished());
        let why = match &self.helper {
            None => Some("not running"),
            Some(h) if h.handle.is_finished() => Some("finished"),
            Some(h) => {
                let ticks = h.ticks.load(Ordering::Relaxed);
                if ticks != self.last_ticks {
                    self.last_ticks = ticks;
                    self.ticks_moved_at = Instant::now();
                    None
                } else if self.ticks_moved_at.elapsed() >= HELPER_STALL {
                    Some("stalled")
                } else {
                    None
                }
            }
        };
        let Some(why) = why else { return };
        if self.abandoned.len() >= MAX_ABANDONED {
            self.ticks_moved_at = Instant::now();
            return;
        }
        if let Some(old) = self.helper.take() {
            old.stop.store(true, Ordering::Relaxed);
            if !old.handle.is_finished() {
                self.abandoned.push(old);
            }
        }
        self.notes.push(PlayheadNote::HelperRestarted(why));
        self.spawn_helper();
    }

    fn spawn_helper(&mut self) {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let ticks = Arc::new(AtomicU64::new(0));
        let (dir, open, s, t) = (self.dir.clone(), self.open.clone(), stop.clone(), ticks.clone());
        // Files already open are offered again by the new helper and replace ours; any it does
        // not find are reported gone after its first listing.
        let known: Vec<PathBuf> = self.blocks.keys().cloned().collect();
        let spawned = std::thread::Builder::new()
            .name("aired-control-files".into())
            .spawn(move || helper(&dir, &open, &tx, &s, &t, known));
        self.rx = rx;
        self.last_ticks = 0;
        self.ticks_moved_at = Instant::now();
        match spawned {
            Ok(handle) => self.helper = Some(Helper { handle, stop, ticks }),
            Err(e) => self.notes.push(PlayheadNote::HelperUnavailable(e.to_string())),
        }
    }
}

impl Drop for Playheads {
    fn drop(&mut self) {
        if let Some(h) = &self.helper {
            h.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// The helper thread's loop. `known` are the paths the owner holds from an earlier helper.
fn helper(
    dir: &Path,
    open: &ControlOpener,
    tx: &Sender<Found>,
    stop: &AtomicBool,
    ticks: &AtomicU64,
    mut known: Vec<PathBuf>,
) {
    let mut opened: HashMap<PathBuf, Arc<ControlBlock>> = HashMap::new();
    while !stop.load(Ordering::Relaxed) {
        // Forget what has gone or been replaced; a replacement is opened below.
        let gone: Vec<PathBuf> = opened.iter().filter(|(p, c)| !c.still_at(p)).map(|(p, _)| p.clone()).collect();
        for p in gone {
            opened.remove(&p);
            if tx.send(Found::Gone(p)).is_err() {
                return;
            }
        }
        // A missing folder just means no output has started yet.
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        for path in entries.map(|e| e.path()) {
            let is_ctl = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("output-") && n.ends_with(".ctl"));
            if !is_ctl || opened.contains_key(&path) {
                continue;
            }
            // An opener that panics ends this thread; the owner starts another.
            let Some(c) = open(&path) else { continue };
            let c = Arc::new(c);
            if tx.send(Found::Opened(path.clone(), c.clone())).is_err() {
                return;
            }
            opened.insert(path, c);
        }
        for p in known.drain(..) {
            if !opened.contains_key(&p) && tx.send(Found::Gone(p)).is_err() {
                return;
            }
        }
        ticks.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(RELIST_EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctl_path;

    fn wait_for(mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn finds_the_highest_playhead_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let a = ControlBlock::open(&ctl_path(dir.path(), "s1", "a").unwrap()).unwrap();
        a.publish(100, 1);
        let slow = ctl_path(dir.path(), "s1", "slow").unwrap();
        let opener: ControlOpener = Arc::new(|p: &Path| {
            if p.file_name().is_some_and(|n| n == "output-slow.ctl") {
                std::thread::sleep(Duration::from_millis(1_500));
            }
            ControlBlock::open(p).ok()
        });
        let mut ph = Playheads::with_opener(dir.path().join("s1"), opener);
        assert!(wait_for(|| ph.latest() == Some(100)));
        let b = ControlBlock::open(&slow).unwrap();
        b.publish(200, 1);
        // While the slow file is being opened, every read returns at once with what is open.
        let t0 = Instant::now();
        let mut slowest = Duration::ZERO;
        while t0.elapsed() < Duration::from_millis(1_000) {
            let t = Instant::now();
            assert_eq!(ph.latest(), Some(100));
            slowest = slowest.max(t.elapsed());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(slowest < Duration::from_millis(50), "a read took {slowest:?}");
        assert!(wait_for(|| ph.latest() == Some(200)));
    }

    #[test]
    fn replaced_folder_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        let old = ControlBlock::open(&path).unwrap();
        old.publish(500, 1);
        let mut ph = Playheads::new(dir.path(), "s1").unwrap();
        assert!(wait_for(|| ph.latest() == Some(500)));
        // The runtime folder is removed and made again; the output creates a fresh file.
        std::fs::remove_dir_all(dir.path().join("s1")).unwrap();
        let fresh = ControlBlock::open(&path).unwrap();
        fresh.publish(900, 1);
        old.publish(501, 1);
        assert!(wait_for(|| ph.latest() == Some(900)));
        assert_eq!(ph.open_count(), 1);
        let notes = ph.take_notes();
        assert!(notes.contains(&PlayheadNote::ControlGone(path.clone())), "{notes:?}");
        assert!(notes.contains(&PlayheadNote::ControlReopened(path)), "{notes:?}");
    }

    #[test]
    fn version_1_file_waits_until_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        crate::control::tests::write_v1(&path);
        let mut ph = Playheads::new(dir.path(), "s1").unwrap();
        // Listed but not usable: no playhead, and nothing misread from the old layout.
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(ph.latest(), None);
        assert_eq!(ph.open_count(), 0);
        // The output moves the old file aside and makes a version 2 one.
        std::fs::rename(&path, dir.path().join("s1").join("output-main.ctl.stale-1")).unwrap();
        let fresh = ControlBlock::open(&path).unwrap();
        fresh.publish(900, 1);
        assert!(wait_for(|| ph.latest() == Some(900)));
        assert_eq!(ph.open_count(), 1);
    }

    #[test]
    fn helper_that_dies_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        let c = ControlBlock::open(&path).unwrap();
        c.publish(42, 1);
        let calls = Arc::new(AtomicU64::new(0));
        let n = calls.clone();
        let opener: ControlOpener = Arc::new(move |p: &Path| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("test: the opener blew up");
            }
            ControlBlock::open(p).ok()
        });
        // Keep the panic message out of the test output.
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut ph = Playheads::with_opener(dir.path().join("s1"), opener);
        let found = wait_for(|| ph.latest() == Some(42));
        std::panic::set_hook(hook);
        assert!(found, "the replacement helper never found the file");
        assert!(ph.take_notes().contains(&PlayheadNote::HelperRestarted("finished")));
    }

    #[test]
    fn helper_that_hangs_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = ctl_path(dir.path(), "s1", "main").unwrap();
        let c = ControlBlock::open(&path).unwrap();
        c.publish(7, 1);
        let calls = Arc::new(AtomicU64::new(0));
        let n = calls.clone();
        let release = Arc::new(AtomicBool::new(false));
        let r = release.clone();
        let opener: ControlOpener = Arc::new(move |p: &Path| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                // Hangs until the test ends.
                while !r.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            ControlBlock::open(p).ok()
        });
        let mut ph = Playheads::with_opener(dir.path().join("s1"), opener);
        let end = Instant::now() + HELPER_STALL + Duration::from_secs(4);
        let mut found = false;
        while Instant::now() < end && !found {
            found = ph.latest() == Some(7);
            std::thread::sleep(Duration::from_millis(20));
        }
        release.store(true, Ordering::SeqCst);
        assert!(found, "the stalled helper was not replaced");
        assert!(ph.take_notes().contains(&PlayheadNote::HelperRestarted("stalled")));
    }
}
