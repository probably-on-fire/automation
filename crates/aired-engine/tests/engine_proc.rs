//! Real `aired-engine` processes against temp dirs. The test stands in for the output: it
//! publishes a playhead through a `ControlBlock` and reads the engines' rings.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use aired_library::{Index, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, log_path, to_json};
use aired_media::{Shape, tone, write_wav_i16};
use aired_render::{Renderer, Settings};
use aired_ring::{
    BlockSource, ControlBlock, Geometry, RingReader, Role, checksum, ctl_path, ring_path, wall_ns,
};
use tempfile::TempDir;
use time::macros::date;
use time::{Date, OffsetDateTime};

const STATION: &str = "test-station";
const DAY: Date = date!(2026 - 06 - 01);
/// Rows are effective long before any test's segment (2026-01-01T00:00:00Z).
const EARLY_NS: u64 = 1_767_225_600_000_000_000;
const LOOKAHEAD: u64 = 30;

fn at(h: u8, m: u8, s: u8) -> OffsetDateTime {
    DAY.with_hms(h, m, s).unwrap().assume_utc()
}

fn block(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() / 10_000_000) as u64
}

fn g() -> Geometry {
    Geometry::program(48_000)
}

// --- processes ----------------------------------------------------------------------------

/// Child processes, killed when the test ends, panicking or not.
#[derive(Default)]
struct Kids(Vec<Child>);

impl Kids {
    fn add(&mut self, c: Child) -> usize {
        self.0.push(c);
        self.0.len() - 1
    }

    fn running(&mut self, i: usize) -> bool {
        matches!(self.0[i].try_wait(), Ok(None))
    }

    fn kill(&mut self, i: usize) {
        let _ = self.0[i].kill();
        let _ = self.0[i].wait();
    }
}

impl Drop for Kids {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn engine_cmd(rt: &Path, station_dir: &Path, role: &str, extra: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aired-engine"));
    cmd.arg("--runtime-dir")
        .arg(rt)
        .args(["--station", STATION, "--role", role])
        .arg("--station-dir")
        .arg(station_dir)
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn engine(rt: &Path, station_dir: &Path, role: &str) -> Child {
    engine_cmd(rt, station_dir, role, &[]).spawn().unwrap()
}

/// Polls `f` every 10 ms until it is true or `timeout` passes.
fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// --- the stand-in output ------------------------------------------------------------------

/// Publishes a playhead the way an output does: either running in real time from a start
/// block, or held at one block.
struct Playhead {
    value: Arc<AtomicU64>,
    running_from: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Playhead {
    fn start(rt: &Path, first: u64, running: bool) -> Playhead {
        let ctl = ControlBlock::open(&ctl_path(rt, STATION, "test").unwrap()).unwrap();
        let value = Arc::new(AtomicU64::new(first));
        let running_from = Arc::new(AtomicU64::new(first));
        let run = Arc::new(AtomicBool::new(running));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (value, running_from, run, stop) =
                (value.clone(), running_from.clone(), run.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut t0 = Instant::now();
                let mut was_running = false;
                while !stop.load(Ordering::SeqCst) {
                    let running = run.load(Ordering::SeqCst);
                    if running && !was_running {
                        t0 = Instant::now();
                    }
                    was_running = running;
                    if running {
                        let elapsed = t0.elapsed().as_millis() as u64 / 10;
                        value.store(running_from.load(Ordering::SeqCst) + elapsed, Ordering::SeqCst);
                    }
                    ctl.publish(value.load(Ordering::SeqCst), wall_ns());
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
        };
        let p = Playhead { value, running_from, running: run, stop, thread: Some(thread) };
        // The control file holds a playhead before any engine starts.
        assert!(wait_until(Duration::from_secs(2), || ControlBlock::open(&ctl_path(rt, STATION, "test").unwrap())
            .unwrap()
            .snapshot()
            .is_some()));
        p
    }

    fn running(rt: &Path, first: u64) -> Playhead {
        Playhead::start(rt, first, true)
    }

    fn fixed(rt: &Path, at: u64) -> Playhead {
        Playhead::start(rt, at, false)
    }

    fn now(&self) -> u64 {
        self.value.load(Ordering::SeqCst)
    }

    /// Holds the playhead at `block`.
    fn hold(&self, block: u64) {
        self.running.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(5));
        self.value.store(block, Ordering::SeqCst);
        self.running_from.store(block, Ordering::SeqCst);
    }
}

impl Drop for Playhead {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// --- rings --------------------------------------------------------------------------------

fn ring(rt: &Path, role: Role) -> RingReader {
    let path = ring_path(rt, STATION, role).unwrap();
    let mut reader = None;
    assert!(
        wait_until(Duration::from_secs(5), || {
            reader = if path.exists() { RingReader::open(&path, g()).ok() } else { None };
            reader.is_some()
        }),
        "ring {} never appeared",
        path.display()
    );
    reader.unwrap()
}

/// The checksum of block `k` in a ring, if it holds that block.
fn read_sum(r: &RingReader, k: u64) -> Option<u64> {
    let mut out = vec![0.0f32; g().block_samples()];
    r.read_block(k, &mut out).then(|| checksum(&out))
}

// --- stations -----------------------------------------------------------------------------

/// Sets a file's modification time a minute into the past, so a scan takes it.
fn backdate(path: &Path) {
    let t = SystemTime::now() - Duration::from_secs(60);
    File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

fn song(id: &str, audio: &str, time: OffsetDateTime, timing: Timing) -> Item {
    Item {
        id: id.into(),
        kind: Kind::Song,
        audio: Some(audio.into()),
        time,
        timing,
        segue: Segue::Cue,
        droppable: false,
        hour: None,
        break_id: None,
        title: None,
        artist: None,
        command: None,
    }
}

/// Writes a station at `dir`: two 30 s tones from 10:00:00, scanned, and the day's log (unless
/// `with_log` is false).
fn build_station(dir: &Path, with_log: bool) {
    for sub in ["audio", "logs"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
    }
    for (name, freq_hz) in [("one", 440.0), ("two", 330.0)] {
        let path = dir.join("audio/music").join(format!("{name}.wav"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let shape = Shape {
            lead_silence_ms: 100,
            body_ms: 30_000,
            fade_out_ms: 200,
            tail_silence_ms: 100,
            freq_hz,
            level_dbfs: -12.0,
        };
        write_wav_i16(&path, 48_000, 2, &tone(48_000, 2, shape)).unwrap();
        backdate(&path);
    }
    let mut ix = Index::open_rw(dir).unwrap();
    let report = scan_once(dir, &mut ix, Some(EARLY_NS));
    assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
    drop(ix);
    if with_log {
        write_log(dir);
    }
}

fn write_log(dir: &Path) {
    let items = vec![
        song("one", "music/one.wav", at(10, 0, 0), Timing::Hard),
        song("two", "music/two.wav", at(10, 0, 0), Timing::None),
    ];
    let log = Log { station: STATION.into(), date: DAY, items };
    fs::write(log_path(dir, DAY), to_json(&log)).unwrap();
}

/// A runtime dir and a station dir with audio, index and (optionally) a log.
struct Setup {
    _tmp: TempDir,
    rt: PathBuf,
    station: PathBuf,
}

impl Setup {
    fn new(with_log: bool) -> Setup {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path().join("run");
        let station = tmp.path().join("station");
        build_station(&station, with_log);
        Setup { _tmp: tmp, rt, station }
    }

    fn events(&self, role: &str) -> Vec<serde_json::Value> {
        let path = self.station.join("state").join(format!("engine-{role}.events.jsonl"));
        let Ok(text) = fs::read_to_string(path) else { return Vec::new() };
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn kinds(&self, role: &str) -> Vec<String> {
        self.events(role).iter().map(|e| e["kind"].as_str().unwrap_or("").to_string()).collect()
    }

    /// What block `k` should hold, from a renderer in this process.
    fn expected(&self, r: &mut Renderer, k: u64) -> Option<u64> {
        let mut out = vec![0.0f32; g().block_samples()];
        r.render_block(k, &mut out).unwrap().then(|| checksum(&out))
    }
}

fn count(kinds: &[String], kind: &str) -> usize {
    kinds.iter().filter(|k| *k == kind).count()
}

// --- tests --------------------------------------------------------------------------------

#[test]
fn engine_writes_blocks_ahead_of_playhead() {
    let s = Setup::new(true);
    let p = block(at(10, 0, 1));
    let _ph = Playhead::fixed(&s.rt, p);
    let mut kids = Kids::default();
    let started = Instant::now();
    kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    let all_ahead = || (p..p + LOOKAHEAD).all(|k| read_sum(&a, k).is_some());
    assert!(wait_until(Duration::from_secs(2).saturating_sub(started.elapsed()), all_ahead), "not 30 blocks ahead within 2 s");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(read_sum(&a, p + LOOKAHEAD), None, "wrote past playhead + look-ahead");
    let mut r = Renderer::new(&s.station, Settings::default()).unwrap();
    for k in p..p + LOOKAHEAD {
        assert_eq!(read_sum(&a, k), s.expected(&mut r, k), "block {k}");
    }
    let kinds = s.kinds("a");
    assert_eq!(kinds.first().map(String::as_str), Some("started"), "{kinds:?}");
    let started = &s.events("a")[0];
    assert_eq!(started["role"], "a");
    assert_eq!(started["lookahead_blocks"], 30);
    assert!(started["pid"].as_u64().is_some() && started["priority"].as_str().is_some(), "{started}");
    assert_eq!(count(&kinds, "render_error"), 0, "{kinds:?}");
}

#[test]
fn two_engines_write_identical_blocks() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    kids.add(engine(&s.rt, &s.station, "a"));
    kids.add(engine(&s.rt, &s.station, "b"));
    let (a, b) = (ring(&s.rt, Role::EngineA), ring(&s.rt, Role::EngineB));
    let mut r = Renderer::new(&s.station, Settings::default()).unwrap();
    let mut compared = std::collections::BTreeSet::new();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        let p = ph.now();
        for k in p..p + LOOKAHEAD {
            if compared.contains(&k) {
                continue;
            }
            if let (Some(x), Some(y)) = (read_sum(&a, k), read_sum(&b, k)) {
                assert_eq!(x, y, "engines differ at block {k}");
                if k % 25 == 0 {
                    assert_eq!(Some(x), s.expected(&mut r, k), "block {k}");
                }
                compared.insert(k);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compared.len() >= 300, "only {} blocks compared", compared.len());
}

#[test]
fn killed_engine_rejoins_identically() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    let ia = kids.add(engine(&s.rt, &s.station, "a"));
    kids.add(engine(&s.rt, &s.station, "b"));
    let marker = s.station.join("state/inflight-a.json");
    assert!(wait_until(Duration::from_secs(5), || marker.exists()), "no in-flight marker");
    std::thread::sleep(Duration::from_millis(1_500));
    // Killed mid-item (item "one" plays from 10:00:00 for about 30 s).
    kids.kill(ia);
    assert!(marker.exists(), "a kill leaves the marker");
    let restarted_at = ph.now();
    kids.add(engine(&s.rt, &s.station, "a"));
    std::thread::sleep(Duration::from_millis(100));
    let (a, b) = (ring(&s.rt, Role::EngineA), ring(&s.rt, Role::EngineB));
    // Blocks past what the killed engine could have written come from the new one.
    let first_new = restarted_at + LOOKAHEAD;
    let mut compared = std::collections::BTreeSet::new();
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        let p = ph.now();
        for k in p.max(first_new)..p + LOOKAHEAD {
            if compared.contains(&k) {
                continue;
            }
            if let (Some(x), Some(y)) = (read_sum(&a, k), read_sum(&b, k)) {
                assert_eq!(x, y, "restarted engine differs at block {k}");
                compared.insert(k);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compared.len() >= 200, "only {} blocks compared", compared.len());
    // One crash recorded for the item that was playing; one crash skips nothing.
    let crashes = fs::read_to_string(s.station.join("state/crashes.jsonl")).unwrap();
    let crashes: Vec<serde_json::Value> = crashes.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(crashes.len(), 1, "{crashes:?}");
    assert_eq!((crashes[0]["role"].as_str(), crashes[0]["item_id"].as_str()), (Some("a"), Some("one")));
    assert!(!s.station.join("state/skips.jsonl").exists());
    assert!(count(&s.kinds("a"), "crash_recorded") == 1, "{:?}", s.kinds("a"));
}

#[test]
fn no_log_writes_nothing_and_reports() {
    let s = Setup::new(false);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    let ia = kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        let p = ph.now();
        for k in p.saturating_sub(64)..p + 64 {
            assert_eq!(read_sum(&a, k), None, "block {k} written without a log");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(kids.running(ia));
    assert!(wait_until(Duration::from_secs(1), || count(&s.kinds("a"), "no_log") == 1));
    std::thread::sleep(Duration::from_millis(200));
    let kinds = s.kinds("a");
    assert_eq!(count(&kinds, "no_log"), 1, "{kinds:?}");
    assert!(!s.station.join("state/inflight-a.json").exists());
}

#[test]
fn engine_survives_missing_station_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = tmp.path().join("run");
    let station = tmp.path().join("station");
    let ph = Playhead::running(&rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    let mut cmd = engine_cmd(&rt, &station, "a", &[]);
    cmd.stderr(Stdio::piped());
    let ia = kids.add(cmd.spawn().unwrap());
    let a = ring(&rt, Role::EngineA);
    std::thread::sleep(Duration::from_millis(1_200));
    assert!(kids.running(ia), "engine exited without its station dir");
    let p = ph.now();
    assert!((p..p + LOOKAHEAD).all(|k| read_sum(&a, k).is_none()));
    assert!(!station.exists(), "the engine must not create a missing station dir");
    // The station appears (built aside, then moved into place in one step).
    let aside = tmp.path().join("aside");
    build_station(&aside, true);
    fs::rename(&aside, &station).unwrap();
    let playing = wait_until(Duration::from_secs(6), || {
        let p = ph.now();
        (p + 5..p + 25).all(|k| read_sum(&a, k).is_some())
    });
    assert!(playing, "engine did not start playing once the station dir appeared");
    let s = Setup { _tmp: tmp, rt, station };
    assert!(wait_until(Duration::from_secs(2), || count(&s.kinds("a"), "station_dir_unavailable") >= 1), "{:?}", s.kinds("a"));
    assert_eq!(s.kinds("a").first().map(String::as_str), Some("started"));
    kids.kill(ia);
    let mut stderr = String::new();
    use std::io::Read;
    kids.0[ia].stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    assert!(stderr.contains("station dir"), "stderr: {stderr}");
}

#[test]
fn err_from_renderer_leaves_block_unwritten() {
    let s = Setup::new(true);
    // An index the renderer opens (right schema version) but cannot query: no tables.
    for f in ["library.sqlite", "library.sqlite-wal", "library.sqlite-shm"] {
        let _ = fs::remove_file(s.station.join(f));
    }
    let conn = rusqlite::Connection::open(s.station.join("library.sqlite")).unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    drop(conn);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    let ia = kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    let end = Instant::now() + Duration::from_millis(1_500);
    while Instant::now() < end {
        let p = ph.now();
        for k in p..p + LOOKAHEAD {
            assert_eq!(read_sum(&a, k), None, "block {k} written despite a render error");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(kids.running(ia), "a render error must not stop the engine");
    assert!(wait_until(Duration::from_secs(1), || count(&s.kinds("a"), "render_error") >= 1));
    let errors: Vec<_> = s.events("a").into_iter().filter(|e| e["kind"] == "render_error").collect();
    // The same error, block after block, is reported once a minute.
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0]["error"].as_str().is_some_and(|e| !e.is_empty()));
}

#[test]
fn lookahead_out_of_range_is_exit_2() {
    let tmp = tempfile::tempdir().unwrap();
    for bad in ["9", "51", "0", "x"] {
        let status = engine_cmd(&tmp.path().join("run"), tmp.path(), "a", &["--lookahead-blocks", bad])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(2), "--lookahead-blocks {bad}");
    }
    for bad_args in [&["--target-lufs", "nan"][..], &["--target-lufs", "loud"][..]] {
        let status = engine_cmd(&tmp.path().join("run"), tmp.path(), "a", bad_args).status().unwrap();
        assert_eq!(status.code(), Some(2), "{bad_args:?}");
    }
    let status = Command::new(env!("CARGO_BIN_EXE_aired-engine"))
        .args(["--runtime-dir", "x", "--station", "Bad Id", "--role", "a", "--station-dir", "y"])
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2), "bad station id");
}

/// SIGTERM is Unix-only; on Windows a clean stop comes from the console (Ctrl-C or close),
/// which a test cannot send to a child without a console of its own.
#[cfg(unix)]
#[test]
fn clean_stop_removes_marker() {
    let s = Setup::new(true);
    let _ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    let ia = kids.add(engine_cmd(&s.rt, &s.station, "a", &["--target-lufs", "-16"]).spawn().unwrap());
    let marker = s.station.join("state/inflight-a.json");
    assert!(wait_until(Duration::from_secs(5), || marker.exists()), "no in-flight marker");
    let pid = kids.0[ia].id() as libc::pid_t;
    // SAFETY: sends a signal to our own child, which is still running (not yet reaped).
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let mut status = None;
    assert!(wait_until(Duration::from_secs(3), || {
        status = kids.0[ia].try_wait().unwrap();
        status.is_some()
    }));
    assert_eq!(status.unwrap().code(), Some(0));
    assert!(!marker.exists(), "a clean stop deletes the in-flight marker");
    assert_eq!(s.kinds("a").last().map(String::as_str), Some("stopped"));
    // A restart after a clean stop records no crash.
    assert!(!s.station.join("state/crashes.jsonl").exists());
}

#[test]
fn never_writes_backwards_after_stall() {
    let s = Setup::new(true);
    let p = block(at(10, 0, 2));
    let ph = Playhead::fixed(&s.rt, p);
    let mut kids = Kids::default();
    kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(3), || (p..p + LOOKAHEAD).all(|k| read_sum(&a, k).is_some())));
    // The playhead leaps a second on, as it does when the engine stalled for a second: the
    // engine goes on from the new playhead, not from where it stopped.
    let q = p + 100;
    ph.hold(q);
    assert!(wait_until(Duration::from_secs(2), || (q..q + LOOKAHEAD).all(|k| read_sum(&a, k).is_some())));
    std::thread::sleep(Duration::from_millis(200));
    for k in p + LOOKAHEAD..q {
        assert_eq!(read_sum(&a, k), None, "block {k} was already in the past");
    }
    assert_eq!(read_sum(&a, q + LOOKAHEAD), None);
    // An output that comes back behind (a lower playhead) gets nothing below what was written.
    ph.hold(p + 50);
    std::thread::sleep(Duration::from_millis(300));
    for k in p + 50..q {
        assert_eq!(read_sum(&a, k), None, "block {k} written backwards");
    }
    for k in q..q + LOOKAHEAD {
        assert!(read_sum(&a, k).is_some(), "block {k} lost");
    }
}
