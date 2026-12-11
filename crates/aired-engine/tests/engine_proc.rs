//! Real `aired-engine` processes against temp dirs. The test stands in for the output: it
//! publishes a playhead through a `ControlBlock` and reads the engines' rings. Where a test
//! restarts engines that died, it stands in for the supervisor too.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use aired_engine::Config;
use aired_library::{Index, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, publish};
use aired_media::{Shape, tone, write_wav_i16};
use aired_render::{Hold, HoldRecord, Renderer, Settings, Skip, append_hold, append_skip, read_skips};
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

/// Child processes, killed when the test ends, panicking or not. Declare it after whatever
/// owns the temp dirs, so the children are gone before the dirs are removed.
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
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setrlimit is async-signal-safe and touches no memory of ours. No core dumps
        // from the engines the tests make abort on purpose.
        unsafe {
            cmd.pre_exec(|| {
                let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                libc::setrlimit(libc::RLIMIT_CORE, &none);
                Ok(())
            });
        }
    }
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

/// Keeps engines running as a supervisor would: whichever has died is started again.
struct Supervisor {
    rt: PathBuf,
    station: PathBuf,
    extra: Vec<String>,
    roles: Vec<(&'static str, usize)>,
    deaths: usize,
    kids: Kids,
}

impl Supervisor {
    fn new(rt: &Path, station: &Path, extra: &[&str], roles: &[&'static str]) -> Supervisor {
        let mut s = Supervisor {
            rt: rt.to_path_buf(),
            station: station.to_path_buf(),
            extra: extra.iter().map(|s| s.to_string()).collect(),
            roles: Vec::new(),
            deaths: 0,
            kids: Kids::default(),
        };
        for &role in roles {
            let i = s.spawn(role);
            s.roles.push((role, i));
        }
        s
    }

    fn spawn(&mut self, role: &str) -> usize {
        let extra: Vec<&str> = self.extra.iter().map(String::as_str).collect();
        self.kids.add(engine_cmd(&self.rt, &self.station, role, &extra).spawn().unwrap())
    }

    /// Restarts every engine that has died; returns how many did.
    fn tend(&mut self) -> usize {
        let mut died = 0;
        for n in 0..self.roles.len() {
            let (role, i) = self.roles[n];
            if !self.kids.running(i) {
                died += 1;
                self.roles[n].1 = self.spawn(role);
            }
        }
        self.deaths += died;
        died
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

/// Writes a station at `dir`: two 30 s tones, scanned, and (unless `with_log` is false) the
/// day's log: "one", "two" and "three" (one's file again) from 10:00:00.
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
        publish(&dir.join("state"), &day_log(), 0).unwrap();
    }
}

/// The day's log: "one", "two" and "three" (one's file again) from 10:00:00.
fn day_log() -> Log {
    let items = vec![
        song("one", "music/one.wav", at(10, 0, 0), Timing::Hard),
        song("two", "music/two.wav", at(10, 0, 0), Timing::None),
        song("three", "music/one.wav", at(10, 0, 0), Timing::None),
    ];
    Log { station: STATION.into(), date: DAY, items }
}

fn events_of(station: &Path, role: &str) -> Vec<serde_json::Value> {
    let path = station.join("state").join(format!("engine-{role}.events.jsonl"));
    let Ok(text) = fs::read_to_string(path) else { return Vec::new() };
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn kinds_of(station: &Path, role: &str) -> Vec<String> {
    events_of(station, role).iter().map(|e| e["kind"].as_str().unwrap_or("").to_string()).collect()
}

fn crashes_of(station: &Path) -> Vec<serde_json::Value> {
    let Ok(text) = fs::read_to_string(station.join("state/crashes.jsonl")) else { return Vec::new() };
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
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
        events_of(&self.station, role)
    }

    fn kinds(&self, role: &str) -> Vec<String> {
        kinds_of(&self.station, role)
    }

    /// What block `k` should hold, from a renderer in this process.
    fn expected(&self, r: &mut Renderer, k: u64) -> Option<u64> {
        let mut out = vec![0.0f32; g().block_samples()];
        r.render_block(k, &mut out).unwrap().then(|| checksum(&out))
    }

    /// The first block in which item `id` sounds (no skips yet).
    fn first_block_of(&self, id: &str) -> u64 {
        let mut r = reference_renderer(&self.station);
        let mut out = vec![0.0f32; g().block_samples()];
        let from = block(at(10, 0, 20));
        (from..from + 3_000)
            .find(|&k| {
                r.render_block(k, &mut out).unwrap();
                r.sounding(k).iter().any(|(_, i)| i == id)
            })
            .unwrap_or_else(|| panic!("{id} never sounds"))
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
    kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    // Normally well under a second; the bound is loose so a loaded machine cannot fail it.
    let all_ahead = || (p..p + LOOKAHEAD).all(|k| read_sum(&a, k).is_some());
    assert!(wait_until(Duration::from_secs(10), all_ahead), "not 30 blocks ahead");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(read_sum(&a, p + LOOKAHEAD), None, "wrote past playhead + look-ahead");
    let mut r = reference_renderer(&s.station);
    for k in p..p + LOOKAHEAD {
        assert_eq!(read_sum(&a, k), s.expected(&mut r, k), "block {k}");
    }
    let kinds = s.kinds("a");
    assert_eq!(kinds.first().map(String::as_str), Some("started"), "{kinds:?}");
    let started = &s.events("a")[0];
    assert_eq!(started["role"], "a");
    assert_eq!(started["lookahead_blocks"], 30);
    assert_eq!(started["block"], p, "the start-up block is the playhead's");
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
    let mut r = reference_renderer(&s.station);
    let mut compared = BTreeSet::new();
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
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
    std::thread::sleep(Duration::from_millis(1_500));
    // Killed mid-item (item "one" plays from 10:00:00 for about 30 s).
    kids.kill(ia);
    let restarted_at = ph.now();
    kids.add(engine(&s.rt, &s.station, "a"));
    std::thread::sleep(Duration::from_millis(100));
    let b = ring(&s.rt, Role::EngineB);
    // Blocks past what the killed engine could have written come from the new one.
    let first_new = restarted_at + LOOKAHEAD;
    let mut compared = BTreeSet::new();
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
    // A kill lands between decoder calls nearly always (then nothing is recorded); one crash
    // record at most, and one never skips.
    assert!(crashes_of(&s.station).len() <= 1);
    assert!(!s.station.join("state/skips.jsonl").exists());
}

#[test]
fn single_engine_killed_mid_item_twice_while_idle_skips_nothing() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    let mut ia = kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    for run in 1..=2 {
        assert!(wait_until(Duration::from_secs(10), || count(&s.kinds("a"), "started") == run));
        assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
        std::thread::sleep(Duration::from_millis(500));
        kids.kill(ia);
        ia = kids.add(engine(&s.rt, &s.station, "a"));
    }
    assert!(wait_until(Duration::from_secs(10), || count(&s.kinds("a"), "started") == 3));
    assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
    assert!(kids.running(ia));
    // The record names an item only during a decoder call (microseconds for a WAV block), so
    // a kill from outside almost never finds one: no crash is pinned on a healthy item.
    assert!(read_skips(&s.station.join("state")).unwrap().is_empty());
    let crashes = crashes_of(&s.station);
    assert!(crashes.len() <= 1, "{crashes:?}");
    // Every run started, and each later one found the record idle (or one crash at most).
    assert_eq!(count(&s.kinds("a"), "started"), 3);
}

#[test]
fn crash_during_predecode_names_the_next_item_not_the_current() {
    let s = Setup::new(true);
    let two = s.first_block_of("two");
    let start = two - 300;
    let ph = Playhead::running(&s.rt, start);
    let mut kids = Kids::default();
    let ia = kids.add(engine_cmd(&s.rt, &s.station, "a", &["--test-abort-on-item", "two"]).spawn().unwrap());
    let a = ring(&s.rt, Role::EngineA);
    let mut wrote_one = false;
    let died = wait_until(Duration::from_secs(10), || {
        let p = ph.now();
        wrote_one |= (p..p + LOOKAHEAD).any(|k| k < two && read_sum(&a, k).is_some());
        !kids.running(ia)
    });
    assert!(died, "the engine never decoded item two");
    let died_at = ph.now();
    // It died while "one" was on air and "two" still about to start: decoding ahead.
    assert!(wrote_one, "item one was never written");
    assert!(died_at < two, "died at {died_at}, two starts at {two}");
    kids.add(engine(&s.rt, &s.station, "a"));
    assert!(wait_until(Duration::from_secs(5), || !crashes_of(&s.station).is_empty()));
    let crashes = crashes_of(&s.station);
    assert_eq!(crashes.len(), 1, "{crashes:?}");
    assert_eq!((crashes[0]["role"].as_str(), crashes[0]["item_id"].as_str()), (Some("a"), Some("two")));
    assert!(read_skips(&s.station.join("state")).unwrap().is_empty(), "one crash skips nothing");
    assert!(wait_until(Duration::from_secs(2), || count(&s.kinds("a"), "crash_recorded") == 1));
}

#[test]
fn abort_on_item_in_both_engines_twice_skips_it_and_recovers() {
    let s = Setup::new(true);
    let two = s.first_block_of("two");
    let start = two - 300;
    // What "one" sounds like to its end with nothing skipped.
    let mut r = reference_renderer(&s.station);
    let reference: HashMap<u64, Option<u64>> = (start..two).map(|k| (k, s.expected(&mut r, k))).collect();
    let ph = Playhead::running(&s.rt, start);
    let mut sup = Supervisor::new(&s.rt, &s.station, &["--test-abort-on-item", "two"], &["a", "b"]);
    let (a, b) = (ring(&s.rt, Role::EngineA), ring(&s.rt, Role::EngineB));
    let state = s.station.join("state");
    let check_one = |p: u64| {
        for k in p.max(start)..(p + LOOKAHEAD).min(two) {
            for (name, ring) in [("a", &a), ("b", &b)] {
                if let Some(sum) = read_sum(ring, k) {
                    assert_eq!(Some(sum), reference[&k], "engine {name}: item one changed at block {k}");
                }
            }
        }
    };
    // Both engines die on "two" until the crashes skip it.
    let skipped = wait_until(Duration::from_secs(10), || {
        sup.tend();
        check_one(ph.now());
        !read_skips(&state).unwrap().is_empty()
    });
    assert!(skipped, "no skip after {} deaths", sup.deaths);
    assert!(sup.deaths >= 2, "only {} deaths", sup.deaths);
    // A skip takes effect 1 s after it is decided. If "two" was already on air by then (the
    // crashes came late), it plays, and crashes the engines, until that block.
    let deaths = sup.deaths;
    let from = read_skips(&state).unwrap().iter().map(|s| s.from_block).min().unwrap();
    // An engine started just before that block may still die on the last of it, once.
    let mut last_death = Instant::now();
    assert!(wait_until(Duration::from_secs(10), || {
        if sup.tend() > 0 {
            last_death = Instant::now();
        }
        check_one(ph.now());
        ph.now() > from + 50 && last_death.elapsed() > Duration::from_millis(1_500)
    }));
    // From then on both keep running, agree block for block, and never die again.
    let settled = sup.deaths;
    let mut compared = BTreeSet::new();
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        sup.tend();
        let p = ph.now();
        check_one(p);
        for k in p..p + LOOKAHEAD {
            if compared.contains(&k) {
                continue;
            }
            if let (Some(x), Some(y)) = (read_sum(&a, k), read_sum(&b, k)) {
                assert_eq!(x, y, "engines differ at block {k}");
                compared.insert(k);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(sup.deaths, settled, "an engine died once the skip was in effect (before: {deaths})");
    assert!(compared.len() >= 150, "only {} blocks compared", compared.len());
    let skips = read_skips(&state).unwrap();
    assert!(skips.iter().all(|s| s.item_id == "two" && s.log_date == DAY), "{skips:?}");
    let crashes = crashes_of(&s.station);
    assert!(crashes.iter().all(|c| c["item_id"] == "two"), "{crashes:?}");
    assert!(crashes.len() >= 2, "{crashes:?}");
}

/// Regression (found by the Task 11 harness): engines started less than SKIP_DELAY before a
/// skip's `from_block`, with the skipped item on the air, die on it only while it still sounds,
/// and are seen dead then. They abort at once; before the fix the kernel's core-dump helper
/// (apport) kept each aborted engine a zombie for 1 to 2 s, so its death was seen well after
/// `from_block`, as if it had decoded the item there.
#[test]
fn engines_started_just_before_a_skip_never_die_after_its_from_block() {
    let s = Setup::new(true);
    let two = s.first_block_of("two");
    // "two" is 2 s in when the engines start, and is cut 0.9 s later: still inside one
    // SKIP_DELAY (1 s), but with room for two engine processes to start and reach their first
    // decode on a loaded host (it was 0.5 s, which could flake: no death seen at all).
    let p0 = two + 200;
    let from = p0 + 90;
    let state = s.station.join("state");
    fs::create_dir_all(&state).unwrap();
    append_skip(&state, &Skip { log_date: DAY, item_id: "two".into(), from_block: from }).unwrap();
    // The last block "two" sounds in: its 20 ms fade-out starts at the skip.
    let mut r = reference_renderer(&s.station);
    let mut out = vec![0.0f32; g().block_samples()];
    let last = (from - 10..from + 10)
        .filter(|&k| {
            r.render_block(k, &mut out).unwrap();
            r.sounding(k).iter().any(|(_, i)| i == "two")
        })
        .max()
        .unwrap();
    assert!((from..from + 3).contains(&last), "two sounds to {last}, skip at {from}");
    let ph = Playhead::running(&s.rt, p0);
    let mut sup = Supervisor::new(&s.rt, &s.station, &["--test-abort-on-item", "two"], &["a", "b"]);
    let mut seen_dead_at = Vec::new();
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        let died = sup.tend();
        seen_dead_at.extend(std::iter::repeat_n(ph.now(), died));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(ph.now() > from + 300, "the playhead did not get past the skip");
    assert!(!seen_dead_at.is_empty(), "no engine decoded two while it sounded");
    // Seen dead within 200 ms of the last block two sounds in (polling and start-up time).
    assert!(seen_dead_at.iter().all(|&k| k <= last + 20), "deaths seen at {seen_dead_at:?}, two ends at {last}");
    // The engines then run on: both write ahead of the playhead.
    let (a, b) = (ring(&s.rt, Role::EngineA), ring(&s.rt, Role::EngineB));
    let p = ph.now();
    assert!(wait_until(Duration::from_secs(2), || [&a, &b].iter().all(|x| read_sum(x, p + 5).is_some())));
    assert_eq!(sup.tend(), 0, "an engine died long after the skip");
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
    assert!(
        wait_until(Duration::from_secs(2), || count(&kinds_of(&station, "a"), "station_dir_unavailable") >= 1),
        "{:?}",
        kinds_of(&station, "a")
    );
    assert_eq!(kinds_of(&station, "a").first().map(String::as_str), Some("started"));
    // Stopped before the temp dir goes.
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
    conn.pragma_update(None, "user_version", 2).unwrap(); // the current schema version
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

/// SIGTERM and SIGHUP are Unix-only; on Windows a clean stop comes from the console (Ctrl-C,
/// Ctrl-Break, close or shutdown), which a test cannot send to a child without a console of
/// its own.
#[cfg(unix)]
#[test]
fn clean_stop_removes_marker() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    for (n, sig) in [libc::SIGTERM, libc::SIGHUP].into_iter().enumerate() {
        let mut kids = Kids::default();
        let ia = kids.add(engine_cmd(&s.rt, &s.station, "a", &["--target-lufs", "-16"]).spawn().unwrap());
        let a = ring(&s.rt, Role::EngineA);
        // This run has started (its stop handlers are in place) and is writing.
        assert!(wait_until(Duration::from_secs(10), || count(&s.kinds("a"), "started") == n + 1));
        assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
        let pid = kids.0[ia].id() as libc::pid_t;
        // SAFETY: sends a signal to our own child, which is still running (not yet reaped).
        assert_eq!(unsafe { libc::kill(pid, sig) }, 0);
        let mut status = None;
        assert!(wait_until(Duration::from_secs(3), || {
            status = kids.0[ia].try_wait().unwrap();
            status.is_some()
        }));
        assert_eq!(status.unwrap().code(), Some(0), "signal {sig}");
        let rec = aired_engine::InflightRecord::open(&s.station.join("state"), "a").unwrap();
        assert_eq!(rec.decoding(), None, "a clean stop leaves the record idle");
        assert_eq!(s.kinds("a").last().map(String::as_str), Some("stopped"));
        assert_eq!(count(&s.kinds("a"), "stopped"), n + 1);
    }
    assert!(crashes_of(&s.station).is_empty());
}

#[test]
fn never_writes_backwards_after_stall() {
    let s = Setup::new(true);
    let p = block(at(10, 0, 2));
    let ph = Playhead::fixed(&s.rt, p);
    let mut kids = Kids::default();
    kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(10), || (p..p + LOOKAHEAD).all(|k| read_sum(&a, k).is_some())));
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
    // An output that comes back a little behind (less than the ring holds) gets nothing below
    // what was written.
    ph.hold(q - 20);
    std::thread::sleep(Duration::from_millis(300));
    for k in q - 20..q {
        assert_eq!(read_sum(&a, k), None, "block {k} written backwards");
    }
    for k in q..q + LOOKAHEAD {
        assert!(read_sum(&a, k).is_some(), "block {k} lost");
    }
    assert_eq!(count(&s.kinds("a"), "playhead_reset"), 0);
    // One that comes back further behind than the ring holds is followed from its playhead.
    let r = p - 100;
    ph.hold(r);
    assert!(wait_until(Duration::from_secs(2), || (r..r + LOOKAHEAD).all(|k| read_sum(&a, k).is_some())));
    assert!(wait_until(Duration::from_secs(2), || count(&s.kinds("a"), "playhead_reset") == 1));
}

/// A slow machine: every decoder call takes 8 ms longer (`--test-decode-delay-us`), so one
/// read of a few thousand frames costs more than the engine may spend between blocks. The
/// engine's decoding ahead is sliced by time, so the ring never runs dry while it is the only
/// engine, across several item changes (each opens and decodes a new file ahead), and what it
/// writes is still exactly the reference. (With the decode-ahead bounded by audio, 2 s per
/// call, one call at an item change took the whole look-ahead.)
#[test]
fn slow_decoder_never_starves_the_ring() {
    let tmp = tempfile::tempdir().unwrap();
    let (rt, station) = (tmp.path().join("run"), tmp.path().join("station"));
    for sub in ["audio/music", "logs"] {
        fs::create_dir_all(station.join(sub)).unwrap();
    }
    let mut items = Vec::new();
    for i in 0..8 {
        let path = station.join(format!("audio/music/s{i}.wav"));
        let shape = Shape {
            lead_silence_ms: 0,
            body_ms: 1_500,
            fade_out_ms: 100,
            tail_silence_ms: 0,
            freq_hz: 300.0 + 50.0 * i as f32,
            level_dbfs: -12.0,
        };
        write_wav_i16(&path, 48_000, 2, &tone(48_000, 2, shape)).unwrap();
        backdate(&path);
        let timing = if i == 0 { Timing::Hard } else { Timing::None };
        items.push(song(&format!("s{i}"), &format!("music/s{i}.wav"), at(10, 0, 0), timing));
    }
    let mut ix = Index::open_rw(&station).unwrap();
    let report = scan_once(&station, &mut ix, Some(EARLY_NS));
    assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
    drop(ix);
    publish(&station.join("state"), &Log { station: STATION.into(), date: DAY, items }, 0).unwrap();

    let first = block(at(10, 0, 0));
    let ph = Playhead::running(&rt, first);
    let mut kids = Kids::default();
    kids.add(engine_cmd(&rt, &station, "a", &["--test-decode-delay-us", "8000"]).spawn().unwrap());
    let a = ring(&rt, Role::EngineA);
    // Start-up (opening the first file) may miss the first blocks; from 1 s on, the block about
    // to play is always there.
    assert!(wait_until(Duration::from_secs(5), || ph.now() >= first + 100));
    let mut reference = reference_renderer(&station);
    let (mut checked, mut missing) = (BTreeSet::new(), Vec::new());
    while ph.now() < first + 1_000 {
        let k = ph.now() + 2;
        if checked.insert(k) {
            match read_sum(&a, k) {
                Some(sum) => {
                    let mut out = vec![0.0f32; g().block_samples()];
                    assert!(reference.render_block(k, &mut out).unwrap(), "block {k}: the reference has none");
                    assert_eq!(sum, checksum(&out), "block {k}");
                }
                None => missing.push(k - first),
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(checked.len() > 500, "only {} blocks checked", checked.len());
    assert!(missing.is_empty(), "blocks (from 10:00:00) not in the ring when due: {missing:?}");
}

/// Opening a control file another output is still setting up can wait about a second. That
/// must not hold up the loop: here opening one output's file takes 1.5 s while another output
/// plays, and the engine keeps writing ahead of it throughout.
#[test]
fn main_loop_keeps_writing_while_a_control_file_is_slow_to_open() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let stop = Arc::new(AtomicBool::new(false));
    struct StopOnDrop(Arc<AtomicBool>, Option<JoinHandle<()>>);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
            if let Some(t) = self.1.take() {
                let _ = t.join();
            }
        }
    }
    let cfg = Config {
        runtime_dir: s.rt.clone(),
        station: STATION.into(),
        role: Role::EngineA,
        station_dir: s.station.clone(),
        lookahead_blocks: LOOKAHEAD,
        target_lufs: -18.0,
        abort_on_item: None,
        decode_delay: None,
    };
    let thread = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let open: aired_engine::ControlOpener = Arc::new(|p: &Path| {
                if p.file_name().is_some_and(|n| n == "output-slow.ctl") {
                    std::thread::sleep(Duration::from_millis(1_500));
                }
                ControlBlock::open(p).ok()
            });
            aired_engine::run_with_opener(&cfg, &stop, "test", open);
        })
    };
    let _engine = StopOnDrop(stop, Some(thread));
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 10).is_some()));
    let slow = ControlBlock::open(&ctl_path(&s.rt, STATION, "slow").unwrap()).unwrap();
    slow.publish(ph.now() - 10, wall_ns());
    let end = Instant::now() + Duration::from_millis(2_500);
    let mut samples = 0;
    while Instant::now() < end {
        let p = ph.now();
        let missing: Vec<u64> = (p + 2..p + 10).filter(|&k| read_sum(&a, k).is_none()).collect();
        assert!(missing.is_empty(), "the engine fell behind: blocks {missing:?} missing at playhead {p}");
        samples += 1;
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(samples > 100);
}

/// The runtime folder (rings, control files) and the state folder are removed and made again
/// under a running engine, as a service manager or a tmp cleaner can do: the engine notices
/// within about a second, opens its ring and in-flight record again, follows the new control
/// file, and writes ahead of the playhead again.
#[test]
fn removed_runtime_and_state_folders_are_followed() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    let ia = kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
    let state = s.station.join("state");
    assert!(wait_until(Duration::from_secs(10), || aired_engine::inflight_path(&state, "a").exists()));
    let now = ph.now();
    drop(ph);
    fs::remove_dir_all(&s.rt).unwrap();
    fs::remove_dir_all(&state).unwrap();
    // The published logs went with the state folder. The supervisor publishes again what is
    // in logs/; here the test does.
    publish(&state, &day_log(), 0).unwrap();
    // The output comes back: a fresh control file in a fresh folder.
    let ph = Playhead::running(&s.rt, now);
    let t0 = Instant::now();
    let path = ring_path(&s.rt, STATION, Role::EngineA).unwrap();
    let back = wait_until(Duration::from_secs(8), || {
        let p = ph.now();
        RingReader::open(&path, g()).is_ok_and(|r| (p + 2..p + 20).all(|k| read_sum(&r, k).is_some()))
    });
    assert!(back, "the engine never wrote into the new ring");
    assert!(t0.elapsed() < Duration::from_secs(4), "took {:?}", t0.elapsed());
    assert!(kids.running(ia));
    // The new ring holds what the engine renders, and the record is back in the new state folder.
    let r = RingReader::open(&path, g()).unwrap();
    let mut renderer = reference_renderer(&s.station);
    let p = ph.now();
    for k in p + 2..p + 10 {
        if let Some(sum) = read_sum(&r, k) {
            assert_eq!(Some(sum), s.expected(&mut renderer, k), "block {k}");
        }
    }
    assert!(wait_until(Duration::from_secs(3), || aired_engine::inflight_path(&state, "a").exists()));
    let reopened = || {
        s.events("a")
            .iter()
            .filter(|e| e["kind"] == "mapping_reopened")
            .map(|e| e["file"].as_str().unwrap_or("").to_string())
            .collect::<BTreeSet<_>>()
    };
    assert!(
        wait_until(Duration::from_secs(4), || reopened().len() == 4),
        "{:?}",
        s.kinds("a")
    );
    assert_eq!(reopened(), ["control", "inflight", "ring", "status"].into_iter().map(String::from).collect());
    assert!(wait_until(Duration::from_secs(3), || aired_engine::read_status(&state, "a").is_some()));
}

/// SIGHUP, SIGTERM and Ctrl-C (SIGINT) all stop the engine cleanly; stderr can be a pipe nobody
/// reads.
#[cfg(unix)]
#[test]
fn sigint_stops_cleanly_with_an_unread_stderr_pipe() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    let mut cmd = engine_cmd(&s.rt, &s.station, "a", &[]);
    cmd.stderr(Stdio::piped());
    let ia = kids.add(cmd.spawn().unwrap());
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
    assert!(wait_until(Duration::from_secs(10), || count(&s.kinds("a"), "started") == 1));
    let pid = kids.0[ia].id() as libc::pid_t;
    // SAFETY: sends a signal to our own child, which is still running (not yet reaped).
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let mut status = None;
    assert!(wait_until(Duration::from_secs(4), || {
        status = kids.0[ia].try_wait().unwrap();
        status.is_some()
    }));
    assert_eq!(status.unwrap().code(), Some(0));
    assert_eq!(s.kinds("a").last().map(String::as_str), Some("stopped"));
}

/// A renderer as the offline reference runs it.
fn reference_renderer(station: &Path) -> Renderer {
    Renderer::new(station, Settings::default()).unwrap()
}

// --- state read before every block, stops, the status record, kills, dumps ----------------

/// Blocks `from..to` of a ring as checksums, None where a block is not there (yet).
fn sums(r: &RingReader, from: u64, to: u64) -> Vec<Option<u64>> {
    (from..to).map(|k| read_sum(r, k)).collect()
}

fn late_states(s: &Setup, role: &str) -> Vec<serde_json::Value> {
    s.events(role).into_iter().filter(|e| e["kind"] == "late_state").collect()
}

/// A skip written 400 ms ahead of the playhead (100 ms past what the engine has rendered) is
/// read before the engine renders the block it changes: no `late_state`, and every block the
/// engine writes is the reference render with the skip.
#[test]
fn engine_sees_a_skip_written_100_ms_ahead() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let mut kids = Kids::default();
    kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
    std::thread::sleep(Duration::from_millis(500));
    // What the blocks would be without the skip (a renderer reads the skip list before every
    // block, so this is worked out before the skip is written, over a range wide enough that
    // the skip's block, chosen after it, lies inside whatever the working-out took).
    let base = ph.now() + LOOKAHEAD;
    let mut plain = reference_renderer(&s.station);
    let unskipped: HashMap<u64, Option<u64>> = (base..base + 1500).map(|k| (k, s.expected(&mut plain, k))).collect();
    let from = ph.now() + LOOKAHEAD + 10;
    assert!(from + 600 <= base + 1500, "working out the reference took too long");
    append_skip(&s.station.join("state"), &Skip { log_date: DAY, item_id: "one".into(), from_block: from }).unwrap();
    let mut reference = reference_renderer(&s.station);
    let (mut compared, mut changed) = (BTreeSet::new(), 0);
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        let p = ph.now();
        for k in p..p + LOOKAHEAD {
            if k < from - 20 || compared.contains(&k) {
                continue;
            }
            if let Some(sum) = read_sum(&a, k) {
                let want = s.expected(&mut reference, k);
                assert_eq!(Some(sum), want, "block {k} (skip from {from})");
                if k > from + 2 && unskipped.get(&k).is_some_and(|u| *u != want) {
                    changed += 1;
                }
                compared.insert(k);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(compared.len() >= 150, "only {} blocks compared", compared.len());
    assert!(changed >= 100, "the skip changed only {changed} blocks");
    assert_eq!(late_states(&s, "a"), Vec::<serde_json::Value>::new());
}

/// A record whose `from_block` the engine has already rendered: one `late_state` naming it,
/// and the ring holds the reference render (with the record) from that block on.
#[test]
fn late_record_is_rerendered() {
    let s = Setup::new(true);
    let p = block(at(10, 0, 5));
    let _ph = Playhead::fixed(&s.rt, p);
    let mut kids = Kids::default();
    kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(10), || (p..p + LOOKAHEAD).all(|k| read_sum(&a, k).is_some())));
    let state = s.station.join("state");
    let before = sums(&a, p, p + LOOKAHEAD);

    // A skip of the item on air, from a block already in the ring.
    append_skip(&state, &Skip { log_date: DAY, item_id: "one".into(), from_block: p + 10 }).unwrap();
    let mut reference = reference_renderer(&s.station);
    let want: Vec<Option<u64>> = (p..p + LOOKAHEAD).map(|k| s.expected(&mut reference, k)).collect();
    assert_ne!(want[15..], before[15..], "the skip changes nothing: the test tests nothing");
    assert_eq!(want[..10], before[..10]);
    let rerendered = wait_until(Duration::from_secs(3), || sums(&a, p, p + LOOKAHEAD) == want);
    assert!(rerendered, "ring {:?}\nwant {want:?}", sums(&a, p, p + LOOKAHEAD));
    assert!(wait_until(Duration::from_secs(2), || late_states(&s, "a").len() == 1));
    let late = &late_states(&s, "a")[0];
    assert_eq!((late["record"].as_str(), late["from_block"].as_u64()), (Some("skip"), Some(p + 10)), "{late}");

    // A stop, also late: silence from its block.
    append_hold(&state, &HoldRecord { kind: Hold::Stop, from_block: p + 20 }).unwrap();
    let mut silence = want.clone();
    let zero = aired_ring::checksum(&vec![0.0f32; g().block_samples()]);
    let mut reference = reference_renderer(&s.station);
    for (i, k) in (p..p + LOOKAHEAD).enumerate() {
        silence[i] = s.expected(&mut reference, k);
        if k >= p + 20 {
            assert_eq!(silence[i], Some(zero));
        }
    }
    assert!(wait_until(Duration::from_secs(3), || sums(&a, p, p + LOOKAHEAD) == silence));
    assert!(wait_until(Duration::from_secs(2), || late_states(&s, "a").len() == 2));
    let late = &late_states(&s, "a")[1];
    assert_eq!((late["record"].as_str(), late["from_block"].as_u64()), (Some("stop"), Some(p + 20)), "{late}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(late_states(&s, "a").len(), 2);
}

/// Two runs killed on purpose while decoding (the mark written each time, as the supervisor
/// does before it kills): no crash, no skip. Without the mark: two crashes, and the item is
/// skipped, as before.
#[test]
fn deliberate_kill_is_not_a_crash() {
    for marked in [true, false] {
        let s = Setup::new(true);
        let two = s.first_block_of("two");
        let ph = Playhead::running(&s.rt, two - 300);
        let state = s.station.join("state");
        let mut kids = Kids::default();
        let mut run_ids = Vec::new();
        let mut a = None;
        for run in 1..=2 {
            // Killed inside a decoder call for "two" (which it reads ahead of time).
            let i = kids.add(engine_cmd(&s.rt, &s.station, "a", &["--test-abort-on-item", "two"]).spawn().unwrap());
            a.get_or_insert_with(|| ring(&s.rt, Role::EngineA));
            assert!(wait_until(Duration::from_secs(10), || !kids.running(i)), "run {run} never decoded two");
            let status = aired_engine::read_status(&state, "a").expect("the run wrote its status record");
            assert!(!run_ids.contains(&status.run_id), "run {run} left no status of its own");
            run_ids.push(status.run_id);
            if marked {
                aired_engine::mark_deliberate_kill(&state, "a", status.run_id).unwrap();
            }
        }
        // A third run finds the second one's record.
        let i = kids.add(engine(&s.rt, &s.station, "a"));
        assert!(wait_until(Duration::from_secs(10), || count(&s.kinds("a"), "started") == 3));
        let a = a.unwrap();
        assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
        assert!(kids.running(i));
        let (crashes, skips) = (crashes_of(&s.station), read_skips(&state).unwrap());
        if marked {
            assert!(crashes.is_empty(), "{crashes:?}");
            assert!(skips.is_empty(), "{skips:?}");
            assert_eq!(count(&s.kinds("a"), "crash_recorded"), 0);
        } else {
            assert_eq!(crashes.len(), 2, "{crashes:?}");
            assert_eq!(skips.len(), 1, "{skips:?}");
            assert_eq!(skips[0].item_id, "two");
        }
    }
}

#[test]
fn status_record_advances() {
    let s = Setup::new(true);
    let ph = Playhead::running(&s.rt, block(at(10, 0, 1)));
    let state = s.station.join("state");
    let mut kids = Kids::default();
    let ia = kids.add(engine(&s.rt, &s.station, "a"));
    let a = ring(&s.rt, Role::EngineA);
    assert!(wait_until(Duration::from_secs(10), || read_sum(&a, ph.now() + 5).is_some()));
    // Written at start (before the first block), then about every 100 ms.
    let mut first = None;
    assert!(wait_until(Duration::from_secs(2), || {
        first = aired_engine::read_status(&state, "a");
        first.is_some_and(|st| st.next_unrendered > 0)
    }));
    let first = first.unwrap();
    let started = s.events("a").into_iter().find(|e| e["kind"] == "started").unwrap();
    assert_eq!(first.pid, kids.0[ia].id());
    assert_eq!(Some(first.run_id), started["run_id"].as_u64());
    assert!(!first.stopped);
    let now_ms = wall_ns() / 1_000_000;
    assert!(first.heartbeat_ms <= now_ms && now_ms - first.heartbeat_ms < 1_000, "{first:?} at {now_ms}");
    let p = ph.now();
    assert!(first.next_unrendered + 50 >= p && first.next_unrendered <= p + LOOKAHEAD + 1, "{first:?} at playhead {p}");
    std::thread::sleep(Duration::from_millis(600));
    let later = aired_engine::read_status(&state, "a").unwrap();
    assert_eq!((later.run_id, later.pid), (first.run_id, first.pid));
    assert!(later.next_unrendered >= first.next_unrendered + 40, "{first:?} then {later:?}");
    assert!(later.heartbeat_ms >= first.heartbeat_ms + 400, "{first:?} then {later:?}");
    // Stopped at the playhead, once the playhead gets to the stop.
    let stop_at = ph.now() + LOOKAHEAD + 10;
    append_hold(&state, &HoldRecord { kind: Hold::Stop, from_block: stop_at }).unwrap();
    assert!(wait_until(Duration::from_secs(3), || aired_engine::read_status(&state, "a").is_some_and(|st| st.stopped)));
    assert!(ph.now() >= stop_at);
    // The other role's record was never written, and reading it does not make one.
    assert_eq!(aired_engine::read_status(&state, "b"), None);
    assert!(!aired_engine::status_path(&state, "b").exists());
}

/// Linux: an engine runs with crash dumps off (core-size limit 0, not dumpable: its `/proc`
/// files belong to root) unless given `--crash-dumps`, which leaves the limits it was started
/// with. One that aborts is gone (reaped) within 500 ms of entering the decoder call that kills
/// it, and leaves no core file.
#[cfg(target_os = "linux")]
#[test]
fn dumps_are_off_by_default() {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;
    let s = Setup::new(true);
    let two = s.first_block_of("two");
    let _ph = Playhead::running(&s.rt, two - 150);
    let cwd = tempfile::tempdir().unwrap();
    // A limit the engine must lower: 1 MiB, where the test harness may have 0.
    let spawn = |extra: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aired-engine"));
        cmd.arg("--runtime-dir")
            .arg(&s.rt)
            .args(["--station", STATION, "--role", "a"])
            .arg("--station-dir")
            .arg(&s.station)
            .args(extra)
            .current_dir(cwd.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: getrlimit and setrlimit are async-signal-safe and touch no memory of ours.
        unsafe {
            cmd.pre_exec(|| {
                let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                libc::getrlimit(libc::RLIMIT_CORE, &mut lim);
                lim.rlim_cur = lim.rlim_max.min(1 << 20);
                libc::setrlimit(libc::RLIMIT_CORE, &lim);
                Ok(())
            });
        }
        cmd.spawn().unwrap()
    };
    let core_limit = |pid: u32| -> Option<String> {
        let text = fs::read_to_string(format!("/proc/{pid}/limits")).ok()?;
        let line = text.lines().find(|l| l.starts_with("Max core file size"))?;
        Some(line.split_whitespace().skip(4).take(2).collect::<Vec<_>>().join(" "))
    };
    let owner = |pid: u32| fs::metadata(format!("/proc/{pid}/status")).map(|m| m.uid()).unwrap();
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    for (extra, want_limit, want_owner) in [(&[][..], "0 0", 0), (&["--crash-dumps"][..], "1048576 unlimited", me)] {
        let mut kids = Kids::default();
        // Counted before the spawn: a quick engine can write `started` before the next line runs.
        let n = count(&s.kinds("a"), "started");
        let i = kids.add(spawn(extra));
        assert!(wait_until(Duration::from_secs(10), || count(&s.kinds("a"), "started") > n), "{extra:?}: never started");
        let pid = kids.0[i].id();
        let mut want = want_limit.to_string();
        if want_limit != "0 0" {
            let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // SAFETY: getrlimit writes into the struct it is given.
            unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut lim) };
            if lim.rlim_max != libc::RLIM_INFINITY {
                want = format!("{} {}", lim.rlim_max.min(1 << 20), lim.rlim_max);
            }
        }
        assert_eq!(core_limit(pid).as_deref(), Some(want.as_str()), "{extra:?}");
        assert_eq!(owner(pid), want_owner, "{extra:?}: /proc/{pid}/status owner");
        kids.kill(i);
    }
    // Dies in a decoder call for "two", read ahead: gone within 500 ms, no core file. The
    // child is waited for by a thread blocked in `wait`, which notes the moment it returns, so
    // the time measured runs from the abort (the record naming "two", seen within about a
    // millisecond) to the reap, however busy the machine is between the test's own looks.
    let state = s.station.join("state");
    let child = spawn(&["--test-abort-on-item", "two"]);
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let mut child = child;
        let status = child.wait();
        let _ = tx.send((Instant::now(), status));
    });
    let mut entered = None;
    let mut reaped = None;
    let end = Instant::now() + Duration::from_secs(20);
    while reaped.is_none() && Instant::now() < end {
        if entered.is_none()
            && aired_engine::InflightRecord::open(&state, "a").is_ok_and(|r| r.decoding().is_some_and(|d| d.1 == "two"))
        {
            entered = Some(Instant::now());
        }
        if let Ok((at, status)) = rx.try_recv() {
            reaped = Some((at, status.unwrap()));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if reaped.is_none() {
        // Not reaped yet, so the pid is still this child's: kill it before failing.
        // SAFETY: plain integers; an unreaped child's pid cannot have been reused.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
    waiter.join().unwrap();
    let (at, status) = reaped.expect("the engine never died");
    // A quick abort can fall between two looks; the record outlives the process, so it still
    // says where it died. A dump helper would keep it unreaped for a second or more with the
    // record naming "two", which the loop above sees.
    let entered = entered.unwrap_or_else(|| {
        let rec = aired_engine::InflightRecord::open(&state, "a").unwrap();
        assert_eq!(rec.decoding().map(|d| d.1), Some("two".to_string()), "the record never named two");
        at
    });
    let took = at.saturating_duration_since(entered);
    assert!(took < Duration::from_millis(500), "reaped {took:?} after the abort");
    use std::os::unix::process::ExitStatusExt;
    // No dump was even started (the kernel sets this flag when it hands one to a helper).
    assert!(!status.core_dumped(), "a core dump was taken");
    assert_eq!(status.signal(), Some(libc::SIGABRT));
    let cores: Vec<_> = fs::read_dir(cwd.path()).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
    assert!(cores.is_empty(), "left {cores:?}");
}
