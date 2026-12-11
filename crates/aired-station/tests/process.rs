//! The real supervisor over real programs (null sound backend): it starts everything, restarts
//! what dies, kills what hangs, survives its own death without a sound changing, and adopts
//! what is still running when it comes back.
//!
//! These tests start the programs next to `aired-station` in the target folder; build them
//! first (`cargo build --workspace`). They run one at a time (each runs one or two stations),
//! and every process a test started is killed when it ends, passing or failing ([`Cleanup`]).

use aired_library::{Index, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, publish};
use aired_media::{Shape, tone, write_wav_i16};
use aired_station::os;
use serde_json::Value;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use time::OffsetDateTime;

static SERIAL: Mutex<()> = Mutex::new(());

/// One process test at a time: each runs real stations.
fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

const PROGRAMS: [&str; 4] = ["aired-output", "aired-engine", "aired-fallback", "aired-library"];
const KINDS: [&str; 5] = ["output-main", "engine-a", "engine-b", "fallback", "library"];

fn supervisor_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_aired-station"))
}

fn exe(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// The programs the supervisor starts must have been built.
fn require_programs() {
    let dir = supervisor_exe().parent().unwrap().to_path_buf();
    for p in PROGRAMS {
        assert!(exe(&dir, p).exists(), "{} is missing: run `cargo build --workspace` first", exe(&dir, p).display());
    }
}

fn wall_ms() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64
}

fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// --- a station's content ------------------------------------------------------------------------

fn backdate(path: &Path) {
    let t = SystemTime::now() - Duration::from_secs(60);
    File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

fn write_tone(path: &Path, body_ms: u32, freq_hz: f32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let shape = Shape { lead_silence_ms: 0, body_ms, fade_out_ms: 100, tail_silence_ms: 0, freq_hz, level_dbfs: -12.0 };
    write_wav_i16(path, 48_000, 2, &tone(48_000, 2, shape)).unwrap();
    backdate(path);
}

/// A tiny station at `dir`: two 8 s tones, scanned, a log from two seconds ago for about three
/// minutes, and a fallback file.
fn make_station(dir: &Path, id: &str) {
    make_station_first(dir, id, None);
}

/// [`make_station`], the log's first item playing `first` (a file already in `audio/`) when
/// given.
fn make_station_first(dir: &Path, id: &str, first: Option<&str>) {
    write_tone(&dir.join("audio/music/one.wav"), 8_000, 440.0);
    write_tone(&dir.join("audio/music/two.wav"), 8_000, 330.0);
    write_tone(&dir.join("fallback/0001.wav"), 2_000, 550.0);
    fs::create_dir_all(dir.join("logs")).unwrap();
    let now_ns = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos() as u64;
    let mut ix = Index::open_rw(dir).unwrap();
    let report = scan_once(dir, &mut ix, Some(now_ns - 120_000_000_000));
    assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
    drop(ix);
    let start = OffsetDateTime::from_unix_timestamp((now_ns / 1_000_000_000) as i64 - 2).unwrap();
    let items = (0..24)
        .map(|i| Item {
            id: format!("i{i:03}"),
            kind: Kind::Song,
            audio: Some(match (i, first) {
                (0, Some(f)) => f.to_owned(),
                _ if i % 2 == 0 => "music/one.wav".to_owned(),
                _ => "music/two.wav".to_owned(),
            }),
            time: start,
            timing: if i == 0 { Timing::Hard } else { Timing::None },
            segue: Segue::Cue,
            droppable: false,
            hour: None,
            break_id: None,
            title: None,
            artist: None,
            command: None,
        })
        .collect();
    let log = Log { station: id.into(), date: start.date(), items };
    publish(&dir.join("state"), &log, 0).unwrap();
}

/// A temp folder with `aired.json` (runtime folder `run`, one station folder per id, each with
/// one null output that writes its tap; the control API on 127.0.0.1, any free port).
struct Rig {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    settings: PathBuf,
    rt: PathBuf,
}

impl Rig {
    fn new(ids: &[&str]) -> Rig {
        Rig::with(ids, "", make_station)
    }

    /// As [`Rig::new`], each station made by `make` and with `fields` (`"name": value, `) added
    /// to its settings.
    fn with(ids: &[&str], fields: &str, make: fn(&Path, &str)) -> Rig {
        require_programs();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let stations: Vec<String> = ids
            .iter()
            .map(|id| {
                make(&root.join(id), id);
                format!(
                    r#"{{"id": "{id}", "dir": "{id}", {fields}"outputs": [{{"name": "main", "backend": "null",
                        "device": "Null Output", "test_args": ["--tap"]}}]}}"#
                )
            })
            .collect();
        let settings = root.join("aired.json");
        // Any free port for the control API: never 8787 on the machine running the tests.
        fs::write(&settings, format!(r#"{{"runtime_dir": "run", "api": {{"port": 0}}, "stations": [{}]}}"#, stations.join(","))).unwrap();
        Rig { rt: root.join("run"), settings, root, _tmp: tmp }
    }

    /// Every played block of `station`'s main output: (block, source byte, wall ns). Source
    /// 1 = engine A, 2 = engine B, 3 = fallback, 4 = silence.
    fn taps(&self, station: &str) -> Vec<(u64, u8, u64)> {
        let bytes = fs::read(self.rt.join(station).join("output-main.tap")).unwrap_or_default();
        let u64_at = |c: &[u8], i: usize| u64::from_le_bytes(c[i..i + 8].try_into().unwrap());
        bytes.chunks_exact(32).map(|c| (u64_at(c, 0), c[8], u64_at(c, 24))).collect()
    }

    /// Adds a top-level field (`"name": value`) to the settings file.
    #[cfg(target_os = "linux")]
    fn add_setting(&self, field: &str) {
        let text = fs::read_to_string(&self.settings).unwrap();
        fs::write(&self.settings, text.replacen("{\"runtime_dir\": \"run\",", &format!("{{\"runtime_dir\": \"run\", {field},"), 1)).unwrap();
    }

    fn playing_engine(&self, station: &str) -> bool {
        self.taps(station).iter().any(|t| t.1 == 1 || t.1 == 2)
    }
}

// --- supervisors and cleanup --------------------------------------------------------------------

/// A running `aired-station`, its standard output (the event lines) and error in files.
struct Supervisor {
    child: Child,
    out: PathBuf,
    err: PathBuf,
}

impl Supervisor {
    fn events(&self) -> Vec<Value> {
        let text = fs::read_to_string(&self.out).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.err).unwrap_or_default()
    }

    /// Events `event` of `station`'s `kind`, in order.
    fn of(&self, event: &str, station: &str, kind: &str) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|e| e["event"] == event && e["station"] == station && e["kind"] == kind)
            .collect()
    }

    /// The pid of the last start or adoption of `station`'s `kind`.
    fn pid(&self, station: &str, kind: &str) -> Option<u32> {
        self.events()
            .iter()
            .filter(|e| (e["event"] == "started" || e["event"] == "adopted") && e["station"] == station && e["kind"] == kind)
            .filter_map(|e| e["pid"].as_u64())
            .last()
            .map(|p| p as u32)
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn describe(&self) -> String {
        format!("events:\n{}\nstderr:\n{}", fs::read_to_string(&self.out).unwrap_or_default(), self.stderr())
    }
}

/// Kills, when the test ends however it ends, every supervisor it started and every process
/// any of them reported (by pid: adopted and left-running processes are nobody's `Child`).
/// These tests run on a production server: a pid is killed only if it runs the expected
/// Aired program and started after the test began (see [`kill_test_process`]). The
/// supervisors' event files live in a folder of its own (not a rig's), so it can read them
/// whatever was dropped before it.
struct Cleanup {
    began: SystemTime,
    events_dir: tempfile::TempDir,
    sups: Vec<Supervisor>,
}

impl Default for Cleanup {
    fn default() -> Self {
        Cleanup { began: SystemTime::now(), events_dir: tempfile::tempdir().unwrap(), sups: Vec::new() }
    }
}

/// The program a kind label runs.
fn program_of(kind: &str) -> &'static str {
    if kind.starts_with("output-") {
        "aired-output"
    } else if kind.starts_with("engine-") {
        "aired-engine"
    } else if kind == "fallback" {
        "aired-fallback"
    } else {
        "aired-library"
    }
}

/// `pid`'s start time if it runs `program` and started after `began` (with slack for the
/// start-time resolution): a process of this test, safe to signal.
fn test_process(pid: u32, program: &str, began: SystemTime) -> Option<u64> {
    let recent = os::start_wall(pid).is_some_and(|t| t + Duration::from_secs(2) >= began);
    let start = os::start_time(pid)?;
    (recent && os::is_ours(pid, program, start)).then_some(start)
}

/// Kills `pid` hard if it is a process of this test (see [`test_process`]). Returns whether it
/// was killed.
fn kill_test_process(pid: u32, program: &str, began: SystemTime) -> bool {
    test_process(pid, program, began).is_some_and(|s| os::kill_if_ours(pid, program, s))
}

/// A process of this test stopped with SIGSTOP. When dropped (the test passing or failing) it
/// is continued and killed, if it is still that very process.
#[cfg(unix)]
struct Frozen {
    pid: u32,
    program: &'static str,
    start: u64,
}

#[cfg(unix)]
impl Frozen {
    /// Stops `pid` after checking it is `program` started during this test.
    fn new(pid: u32, program: &'static str, began: SystemTime) -> Frozen {
        let start = test_process(pid, program, began).unwrap_or_else(|| panic!("pid {pid} is not this test's {program}"));
        // SAFETY: plain integers; `pid` was just checked to be this test's own process.
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGSTOP) }, 0);
        Frozen { pid, program, start }
    }
}

#[cfg(unix)]
impl Drop for Frozen {
    fn drop(&mut self) {
        if os::is_ours(self.pid, self.program, self.start) {
            // SAFETY: plain integers; checked just above to be the process this test stopped.
            unsafe { libc::kill(self.pid as libc::pid_t, libc::SIGCONT) };
            os::kill_if_ours(self.pid, self.program, self.start);
        }
    }
}

impl Cleanup {
    /// Starts `aired-station --settings <rig> <extra>` from `bin` (default: the built one).
    fn start(&mut self, rig: &Rig, extra: &[&str], bin: Option<&Path>) -> usize {
        let n = self.sups.len();
        let out = self.events_dir.path().join(format!("supervisor-{n}.out"));
        let err = self.events_dir.path().join(format!("supervisor-{n}.err"));
        let mut cmd = Command::new(bin.map_or_else(supervisor_exe, Path::to_path_buf));
        cmd.arg("--settings")
            .arg(&rig.settings)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(File::create(&out).unwrap())
            .stderr(File::create(&err).unwrap());
        // Its own process group (Windows) / session, so it can be asked to stop alone.
        os::detach(&mut cmd);
        let child = cmd.spawn().unwrap();
        self.sups.push(Supervisor { child, out, err });
        n
    }

    fn sup(&mut self, n: usize) -> &mut Supervisor {
        &mut self.sups[n]
    }

    fn kill_everything(&mut self) {
        for s in &mut self.sups {
            let _ = s.child.kill();
            let _ = s.child.wait();
        }
        for s in &self.sups {
            for e in s.events() {
                let (Some(pid), Some(kind)) = (e["pid"].as_u64(), e["kind"].as_str()) else { continue };
                kill_test_process(pid as u32, program_of(kind), self.began);
            }
        }
    }

    /// Kills one process a supervisor of this test reported (the test's own fault injection).
    fn kill(&self, pid: u32, kind: &str) {
        assert!(kill_test_process(pid, program_of(kind), self.began), "{kind} (pid {pid}) was not killed");
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.kill_everything();
    }
}

/// Starts a supervisor for `rig` and waits until each station plays an engine block.
fn start_playing(c: &mut Cleanup, rig: &Rig, ids: &[&str], extra: &[&str]) -> usize {
    let n = c.start(rig, extra, None);
    let ok = wait_until(Duration::from_secs(15), || ids.iter().all(|id| rig.playing_engine(id)));
    assert!(ok, "no engine block reached the tap within 15 s\n{}", c.sup(n).describe());
    n
}

/// Taps of `station` with wall time in `from_ns..to_ns`: every one from an engine, no block
/// missing or repeated.
fn assert_all_engine(rig: &Rig, station: &str, from_ns: u64, to_ns: u64) {
    let recs: Vec<_> = rig.taps(station).into_iter().filter(|t| (from_ns..to_ns).contains(&t.2)).collect();
    let span_blocks = (to_ns - from_ns) / 10_000_000;
    assert!(recs.len() as u64 >= span_blocks * 9 / 10, "{} of {span_blocks} blocks in the tap", recs.len());
    let bad: Vec<_> = recs.iter().filter(|t| t.1 != 1 && t.1 != 2).take(5).collect();
    assert!(bad.is_empty(), "{station}: blocks not from an engine: {bad:?}");
    let gaps: Vec<_> = recs.windows(2).filter(|w| w[1].0 != w[0].0 + 1).take(5).map(|w| (w[0].0, w[1].0)).collect();
    assert!(gaps.is_empty(), "{station}: blocks missing or repeated: {gaps:?}");
}

// --- tests ----------------------------------------------------------------------------------------

#[test]
fn starts_everything_and_plays() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    let s = c.sup(n);
    for kind in KINDS {
        let started = s.of("started", "wtst", kind);
        assert_eq!(started.len(), 1, "{kind}: {}", s.describe());
        let pid = started[0]["pid"].as_u64().unwrap() as u32;
        assert!(os::alive(pid), "{kind} (pid {pid}) is not running");
    }
    // The two programs that publish their pid nowhere else wrote pid files.
    for kind in ["fallback", "library"] {
        let path = aired_proc::pid_file_path(&rig.rt, "wtst", kind);
        let ok = wait_until(Duration::from_secs(5), || {
            aired_proc::read_pid_file(&path).map(|r| r.pid) == s.pid("wtst", kind)
        });
        assert!(ok, "{} does not name the {kind}'s pid", path.display());
    }
    // Children's output goes to files, never to the supervisor.
    assert!(rig.rt.join("logs").join("wtst-engine-a.log").exists());
}

#[test]
fn dead_engine_is_restarted_in_100_ms() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    let pid = c.sup(n).pid("wtst", "engine-a").unwrap();
    c.kill(pid, "engine-a");
    let s = c.sup(n);
    let ok = wait_until(Duration::from_secs(5), || s.of("started", "wtst", "engine-a").len() == 2);
    assert!(ok, "engine A was not restarted\n{}", s.describe());
    let died = s.of("died", "wtst", "engine-a");
    assert_eq!(died.len(), 1, "{}", s.describe());
    let started = &s.of("started", "wtst", "engine-a")[1];
    let gap = started["wall_ms"].as_u64().unwrap() - died[0]["wall_ms"].as_u64().unwrap();
    assert!((95..=250).contains(&gap), "restarted {gap} ms after its death was seen");
    assert_ne!(started["pid"].as_u64().unwrap() as u32, pid);
}

/// An engine that exits as soon as it starts (a stand-in program in a copy of the program
/// folder) is restarted at the back-off steps, and the crash loop is reported.
#[cfg(unix)]
#[test]
fn crash_loop_backs_off() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let bin = rig.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let real = supervisor_exe().parent().unwrap().to_path_buf();
    fs::copy(supervisor_exe(), exe(&bin, "aired-station")).unwrap();
    for p in ["aired-output", "aired-fallback", "aired-library"] {
        symlink(exe(&real, p), exe(&bin, p)).unwrap();
    }
    let fake = exe(&bin, "aired-engine");
    fs::write(&fake, "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let mut c = Cleanup::default();
    let n = c.start(&rig, &[], Some(&exe(&bin, "aired-station")));
    let s = c.sup(n);
    let ok = wait_until(Duration::from_secs(20), || s.of("started", "wtst", "engine-a").len() >= 7);
    assert!(ok, "engine A was not restarted 6 times\n{}", s.describe());
    let died = s.of("died", "wtst", "engine-a");
    let started = s.of("started", "wtst", "engine-a");
    assert!(died.iter().all(|d| d["code"] == 3), "{died:?}");
    for i in 0..6 {
        let gap = started[i + 1]["wall_ms"].as_u64().unwrap() - died[i]["wall_ms"].as_u64().unwrap();
        let want = aired_station::procs::backoff(i as u32 + 1).as_millis() as u64;
        assert!(
            gap + 5 >= want && gap <= want + 200,
            "restart {} came {gap} ms after the death, expected {want} ms\n{}",
            i + 1,
            s.describe()
        );
    }
    let looped = s.of("crash_loop", "wtst", "engine-a");
    assert_eq!(looped.len(), 1, "{}", s.describe());
    // Reported at the third death in a minute.
    assert!(looped[0]["wall_ms"].as_u64() >= died[2]["wall_ms"].as_u64());
    assert!(looped[0]["wall_ms"].as_u64() < started[3]["wall_ms"].as_u64());
    // The engines' fault does not touch the others.
    assert_eq!(s.of("started", "wtst", "output-main").len(), 1);
    assert_eq!(s.of("started", "wtst", "fallback").len(), 1);
}

#[cfg(unix)]
#[test]
fn hung_engine_is_killed() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    let pid = c.sup(n).pid("wtst", "engine-a").unwrap();
    let _frozen = Frozen::new(pid, "aired-engine", c.began);
    let frozen_at = wall_ms();
    let s = c.sup(n);
    let ok = wait_until(Duration::from_secs(20), || !s.of("hang_killed", "wtst", "engine-a").is_empty());
    assert!(ok, "the stopped engine was not killed\n{}", s.describe());
    let killed = s.of("hang_killed", "wtst", "engine-a")[0]["wall_ms"].as_u64().unwrap();
    // 5 s without a heartbeat (the engine had been up long enough for its grace to matter
    // only if it started under 10 s ago).
    assert!(killed >= frozen_at + 4_800 && killed <= frozen_at + 12_000, "killed {} ms after the stop", killed - frozen_at);
    let ok = wait_until(Duration::from_secs(5), || s.of("started", "wtst", "engine-a").len() == 2);
    assert!(ok, "engine A was not restarted\n{}", s.describe());
    assert!(!os::alive(pid), "the hung engine is still there");
    // A hang kill is not marked deliberate: it counts against the file it was reading.
    let kills = fs::read_to_string(rig.root.join("wtst/state/kills.jsonl")).unwrap_or_default();
    assert!(!kills.contains("\"role\":\"a\""), "{kills}");
}

#[test]
fn supervisor_death_changes_nothing() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    std::thread::sleep(Duration::from_secs(1));
    let pids: Vec<u32> = KINDS.iter().map(|k| c.sup(n).pid("wtst", k).unwrap()).collect();
    let s = c.sup(n);
    s.child.kill().unwrap();
    s.child.wait().unwrap();
    let killed_ns = wall_ms() * 1_000_000;
    std::thread::sleep(Duration::from_millis(5_300));
    assert_all_engine(&rig, "wtst", killed_ns, killed_ns + 5_000_000_000);
    for (kind, pid) in KINDS.iter().zip(&pids) {
        assert!(os::alive(*pid), "{kind} (pid {pid}) died with the supervisor");
    }
}

#[test]
fn restart_adopts() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let first = start_playing(&mut c, &rig, &["wtst"], &[]);
    // Each program has published its pid before the supervisor dies.
    let ok = wait_until(Duration::from_secs(5), || {
        ["fallback", "library"].iter().all(|k| aired_proc::read_pid_file(&aired_proc::pid_file_path(&rig.rt, "wtst", k)).is_some())
    });
    assert!(ok);
    let pids: Vec<u32> = KINDS.iter().map(|k| c.sup(first).pid("wtst", k).unwrap()).collect();
    c.sup(first).child.kill().unwrap();
    c.sup(first).child.wait().unwrap();

    // The second supervisor adopts everything, starts nothing; asked to stop with
    // --leave-running, it leaves everything running.
    let second = c.start(&rig, &["--leave-running"], None);
    let s = c.sup(second);
    let ok = wait_until(Duration::from_secs(5), || KINDS.iter().all(|k| !s.of("adopted", "wtst", k).is_empty()));
    assert!(ok, "not everything was adopted\n{}", s.describe());
    std::thread::sleep(Duration::from_secs(1));
    for (kind, pid) in KINDS.iter().zip(&pids) {
        assert_eq!(s.of("adopted", "wtst", kind)[0]["pid"].as_u64(), Some(u64::from(*pid)), "{kind}");
        assert!(s.of("started", "wtst", kind).is_empty(), "{kind} was started again\n{}", s.describe());
        assert!(os::alive(*pid), "{kind} (pid {pid})");
    }
    assert!(os::ask_child_to_stop(&mut s.child));
    assert!(wait_until(Duration::from_secs(5), || !s.running()), "the supervisor did not stop");
    assert!(s.child.wait().unwrap().success());
    std::thread::sleep(Duration::from_millis(500));
    for (kind, pid) in KINDS.iter().zip(&pids) {
        assert!(os::alive(*pid), "--leave-running stopped {kind}");
    }

    // A third one adopts them again.
    let third = c.start(&rig, &[], None);
    let s = c.sup(third);
    let ok = wait_until(Duration::from_secs(5), || KINDS.iter().all(|k| !s.of("adopted", "wtst", k).is_empty()));
    assert!(ok, "not everything was adopted the second time\n{}", s.describe());
    let killed_ns = wall_ms() * 1_000_000;
    std::thread::sleep(Duration::from_millis(1_300));
    assert_all_engine(&rig, "wtst", killed_ns, killed_ns + 1_000_000_000);
}

/// Ctrl-C (SIGTERM here) at the supervisor stops every process politely, engines marked as
/// killed on purpose, and the supervisor exits.
#[cfg(unix)]
#[test]
fn polite_stop_stops_everything() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    let pids: Vec<u32> = KINDS.iter().map(|k| c.sup(n).pid("wtst", k).unwrap()).collect();
    let s = c.sup(n);
    assert!(os::ask_child_to_stop(&mut s.child));
    assert!(wait_until(Duration::from_secs(8), || !s.running()), "the supervisor did not stop\n{}", s.describe());
    assert!(s.child.wait().unwrap().success(), "{}", s.describe());
    for (kind, pid) in KINDS.iter().zip(&pids) {
        assert!(!os::alive(*pid), "{kind} (pid {pid}) is still running");
    }
    let kills = fs::read_to_string(rig.root.join("wtst/state/kills.jsonl")).unwrap_or_default();
    assert!(kills.contains("\"role\":\"a\"") && kills.contains("\"role\":\"b\""), "{kills}");
    // Clean stops removed the pid files.
    for kind in ["fallback", "library"] {
        assert!(!aired_proc::pid_file_path(&rig.rt, "wtst", kind).exists(), "{kind}.pid left behind");
    }
}

#[test]
fn second_instance_refuses() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let first = c.start(&rig, &[], None);
    let ok = wait_until(Duration::from_secs(10), || c.sups[first].events().iter().any(|e| e["event"] == "supervisor_started"));
    assert!(ok, "{}", c.sup(first).describe());
    let second = c.start(&rig, &[], None);
    let s = c.sup(second);
    assert!(wait_until(Duration::from_secs(5), || !s.running()), "the second supervisor kept running");
    let status = s.child.wait().unwrap();
    assert!(!status.success());
    assert!(s.stderr().contains("already running"), "{}", s.stderr());
    assert!(s.events().iter().all(|e| e["event"] != "started"), "{}", s.describe());
    assert!(c.sup(first).running(), "the first supervisor stopped");
}

#[test]
fn two_stations_are_separate() {
    let _serial = serial();
    let rig = Rig::new(&["one", "two"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["one", "two"], &[]);
    std::thread::sleep(Duration::from_millis(500));
    let s = c.sup(n);
    let pids: Vec<u32> = KINDS.iter().map(|k| s.pid("one", k).unwrap()).collect();
    let s = &c.sups[n];
    let killed_ns = wall_ms() * 1_000_000;
    for (kind, pid) in KINDS.iter().zip(&pids) {
        c.kill(*pid, kind);
    }
    std::thread::sleep(Duration::from_millis(5_300));
    let two: Vec<_> = rig.taps("two").into_iter().filter(|t| t.2 >= killed_ns).collect();
    assert!(two.len() >= 450, "{} blocks", two.len());
    assert!(two.iter().all(|t| t.1 != 3), "station two played fallback while station one was down");
    assert_all_engine(&rig, "two", killed_ns, killed_ns + 5_000_000_000);
    // Station one came back; station two was never touched.
    for kind in KINDS {
        assert_eq!(s.of("started", "one", kind).len(), 2, "one {kind}\n{}", s.describe());
        assert_eq!(s.of("started", "two", kind).len(), 1, "two {kind}\n{}", s.describe());
    }
}

/// The rows of what aired written so far for `station`, from every day file.
fn aired_rows(rig: &Rig, station: &str) -> Vec<Value> {
    let dir = rig.root.join(station).join("state").join("aired");
    let mut out = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().extension().is_some_and(|x| x == "jsonl") {
            let text = fs::read_to_string(e.path()).unwrap_or_default();
            out.extend(text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()));
        }
    }
    out
}

/// The record of what aired, kept by the supervisor while the station plays its three-minute
/// log with both engines killed once part-way: one row per item, and each row's time on air
/// is exactly the engine blocks the output's tap shows in its range.
#[test]
fn record_matches_tap() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    std::thread::sleep(Duration::from_secs(60));
    let s = c.sup(n);
    let (a, b) = (s.pid("wtst", "engine-a").unwrap(), s.pid("wtst", "engine-b").unwrap());
    c.kill(a, "engine-a");
    c.kill(b, "engine-b");
    // The log's 24 items each get their row once their end is recorded.
    let all_in = wait_until(Duration::from_secs(170), || aired_rows(&rig, "wtst").len() >= 24);
    let rows = aired_rows(&rig, "wtst");
    assert!(all_in, "{} rows: {rows:#?}\n{}", rows.len(), c.sup(n).describe());
    std::thread::sleep(Duration::from_secs(1));
    let mut ids: Vec<&str> = rows.iter().map(|r| r["item_id"].as_str().unwrap()).collect();
    ids.sort_unstable();
    let want: Vec<String> = (0..24).map(|i| format!("i{i:03}")).collect();
    assert_eq!(ids, want, "one row per item, none twice");
    let taps = rig.taps("wtst");
    for r in &rows {
        let (from, to) = (r["start_block"].as_u64().unwrap(), r["end_block"].as_u64().unwrap());
        let engine = taps.iter().filter(|t| (from..to).contains(&t.0) && (t.1 == 1 || t.1 == 2)).count() as u64;
        assert_eq!(r["on_air_ms"].as_u64(), Some(engine * 10), "{r}");
    }
    let hit: Vec<&Value> = rows.iter().filter(|r| r["faults"].as_array().unwrap().iter().any(|f| f.as_str().unwrap().starts_with("fallback"))).collect();
    assert!(!hit.is_empty(), "no row shows the fallback of the kill: {rows:#?}");
    // Every item past the start played wholly from an engine except where the kill hit.
    let later = rows.iter().filter(|r| r["item_id"] != "i000" && !hit.contains(r));
    for r in later {
        assert_eq!((r["aired"].as_bool(), r["ended"].as_str()), (Some(true), Some("complete")), "{r}");
    }
}

/// Linux: the pids running `program` whose command line names a path under `root` (this
/// test's processes only), sorted.
#[cfg(target_os = "linux")]
fn running_under(root: &Path, program: &str) -> Vec<u32> {
    let root = root.to_string_lossy().into_owned();
    let mut pids: Vec<u32> = fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| os::alive(pid) && os::name_is(pid, program))
        .filter(|pid| fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| String::from_utf8_lossy(&c).contains(&root)))
        .collect();
    pids.sort_unstable();
    pids
}

/// Whether engine `role` of `station` in `rig` has a status record naming `pid` with a
/// heartbeat newer than 2 s.
#[cfg(target_os = "linux")]
fn engine_fresh(rig: &Rig, station: &str, role: &str, pid: u32) -> bool {
    aired_engine::read_status(&rig.root.join(station).join("state"), role)
        .is_some_and(|s| s.pid == pid && wall_ms().saturating_sub(s.heartbeat_ms) <= 2_000)
}

/// The supervisor dies as soon as it has started everything, before (at least) one engine has
/// a fresh heartbeat: the next one adopts every process through its child record and starts no
/// second copy. (Tried up to three times for a moment where an engine is not fresh yet.)
#[cfg(target_os = "linux")]
#[test]
fn early_supervisor_death_leaves_no_second_copies() {
    let _serial = serial();
    // Every try's rig is kept (declared before the Cleanup, so dropped after it) until the
    // test ends, however it ends.
    let mut rigs: Vec<Rig> = Vec::new();
    let mut attempt = None;
    let mut c = Cleanup::default();
    for _ in 0..3 {
        rigs.push(Rig::new(&["wtst"]));
        let rig = rigs.last().unwrap();
        let first = c.start(&rig, &[], None);
        let mut pids = Vec::new();
        let ok = wait_until(Duration::from_secs(5), || {
            pids = KINDS.iter().filter_map(|k| c.sups[first].pid("wtst", k)).collect();
            pids.len() == KINDS.len()
        });
        assert!(ok, "{}", c.sup(first).describe());
        c.sup(first).child.kill().unwrap();
        c.sup(first).child.wait().unwrap();
        let stale: Vec<&str> =
            [("a", pids[1]), ("b", pids[2])].into_iter().filter(|(r, p)| !engine_fresh(rig, "wtst", r, *p)).map(|(r, _)| r).collect();
        if !stale.is_empty() {
            attempt = Some((rigs.len() - 1, pids, stale));
            break;
        }
        c.kill_everything();
    }
    let Some((at, pids, stale)) = attempt.as_ref() else {
        panic!("in three tries the supervisor never died before an engine's first heartbeat")
    };
    let rig = &rigs[*at];
    eprintln!("engines without a fresh heartbeat when the supervisor died: {stale:?}");

    let second = c.start(rig, &[], None);
    let s = c.sup(second);
    let ok = wait_until(Duration::from_secs(5), || KINDS.iter().all(|k| !s.of("adopted", "wtst", k).is_empty()));
    assert!(ok, "not everything was adopted\n{}", s.describe());
    // Give anything that would start a second copy time to do it.
    std::thread::sleep(Duration::from_secs(3));
    for (kind, pid) in KINDS.iter().zip(pids) {
        assert_eq!(s.pid("wtst", kind), Some(*pid), "{kind}\n{}", s.describe());
        assert!(s.of("started", "wtst", kind).is_empty(), "{kind} started again\n{}", s.describe());
    }
    let mut engines = vec![pids[1], pids[2]];
    engines.sort_unstable();
    assert_eq!(running_under(&rig.root, "aired-engine"), engines);
    assert_eq!(running_under(&rig.root, "aired-output"), vec![pids[0]]);
    assert_eq!(running_under(&rig.root, "aired-fallback"), vec![pids[3]]);
    assert_eq!(running_under(&rig.root, "aired-library"), vec![pids[4]]);
    assert!(wait_until(Duration::from_secs(5), || rig.playing_engine("wtst")), "no engine block reached the tap");
}

/// An engine stalled when the supervisor restarts is adopted (not duplicated), killed for a
/// hang after its grace, and replaced by exactly one new engine.
#[cfg(unix)]
#[test]
fn stalled_engine_is_adopted_then_replaced() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let first = start_playing(&mut c, &rig, &["wtst"], &[]);
    let pid = c.sup(first).pid("wtst", "engine-a").unwrap();
    c.sup(first).child.kill().unwrap();
    c.sup(first).child.wait().unwrap();
    let _frozen = Frozen::new(pid, "aired-engine", c.began);
    // Long enough that its heartbeat is no longer fresh.
    std::thread::sleep(Duration::from_millis(2_500));

    let second = c.start(&rig, &[], None);
    let s = c.sup(second);
    let ok = wait_until(Duration::from_secs(5), || !s.of("adopted", "wtst", "engine-a").is_empty());
    assert!(ok, "the stalled engine was not adopted\n{}", s.describe());
    let adopted = &s.of("adopted", "wtst", "engine-a")[0];
    assert_eq!(adopted["pid"].as_u64(), Some(u64::from(pid)));
    assert!(s.of("started", "wtst", "engine-a").is_empty(), "a second engine A was started\n{}", s.describe());
    let ok = wait_until(Duration::from_secs(16), || !s.of("hang_killed", "wtst", "engine-a").is_empty());
    assert!(ok, "the stalled engine was not killed\n{}", s.describe());
    let after = s.of("hang_killed", "wtst", "engine-a")[0]["wall_ms"].as_u64().unwrap()
        - adopted["wall_ms"].as_u64().unwrap();
    assert!((9_800..=12_000).contains(&after), "killed {after} ms after its adoption (grace 10 s)");
    assert!(wait_until(Duration::from_secs(5), || s.of("started", "wtst", "engine-a").len() == 1));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(s.of("started", "wtst", "engine-a").len(), 1, "{}", s.describe());
    assert!(!os::alive(pid), "the stalled engine is still there");
    #[cfg(target_os = "linux")]
    assert_eq!(running_under(&rig.root, "aired-engine").len(), 2);
}

/// Writes an engine status record (the engine's 64-byte format) for `station`'s `role` naming
/// `pid`, with a heartbeat `age_ms` old: what a dead engine leaves behind.
fn plant_status(rig: &Rig, station: &str, role: &str, pid: u32, age_ms: u64) {
    let state = rig.root.join(station).join("state");
    let mut b = vec![0u8; aired_engine::STATUS_SIZE];
    b[0..4].copy_from_slice(b"AIST");
    b[4..8].copy_from_slice(&1u32.to_le_bytes());
    b[8..16].copy_from_slice(&2u64.to_le_bytes());
    b[16..24].copy_from_slice(&7u64.to_le_bytes());
    b[24..28].copy_from_slice(&pid.to_le_bytes());
    b[40..48].copy_from_slice(&(wall_ms() - age_ms).to_le_bytes());
    fs::write(aired_engine::status_path(&state, role), b).unwrap();
    assert_eq!(aired_engine::read_status(&state, role).map(|s| s.pid), Some(pid));
}

/// Station two's status record (left from before, say a reboot) names a pid that is now
/// station one's live engine: station two's engine is started, not waited for.
#[test]
fn a_stale_record_naming_another_stations_engine_does_not_block() {
    let _serial = serial();
    let one = Rig::new(&["wone"]);
    let two = Rig::new(&["wtwo"]);
    let mut c = Cleanup::default();
    let first = start_playing(&mut c, &one, &["wone"], &[]);
    let theirs = c.sup(first).pid("wone", "engine-a").unwrap();
    plant_status(&two, "wtwo", "a", theirs, 10_000);

    let second = start_playing(&mut c, &two, &["wtwo"], &[]);
    let s = c.sup(second);
    assert!(s.of("unknown", "wtwo", "engine-a").is_empty(), "{}", s.describe());
    let started = s.of("started", "wtwo", "engine-a");
    assert_eq!(started.len(), 1, "{}", s.describe());
    assert_ne!(started[0]["pid"].as_u64(), Some(u64::from(theirs)));
    assert!(os::alive(theirs), "station one's engine was touched");
    assert_eq!(c.sup(first).of("started", "wone", "engine-a").len(), 1);
}

/// An engine of this station with no child record (its supervisor died before writing it): it
/// shows it is this station's by its command line, so it is reported as unknown (again and
/// again), never signalled, and no second engine A is started.
#[cfg(target_os = "linux")]
#[test]
fn a_genuine_orphan_is_waited_for_and_never_touched() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let first = start_playing(&mut c, &rig, &["wtst"], &[]);
    let orphan = c.sup(first).pid("wtst", "engine-a").unwrap();
    c.sup(first).child.kill().unwrap();
    c.sup(first).child.wait().unwrap();
    fs::remove_file(rig.rt.join("wtst").join("engine-a.child")).unwrap();
    rig.add_setting("\"test_unknown_repeat_ms\": 1000");

    let second = c.start(&rig, &[], None);
    let s = c.sup(second);
    let ok = wait_until(Duration::from_secs(5), || s.of("unknown", "wtst", "engine-a").len() >= 3);
    assert!(ok, "the orphan was not reported again and again\n{}", s.describe());
    assert!(s.of("unknown", "wtst", "engine-a").iter().all(|e| e["pid"].as_u64() == Some(u64::from(orphan))));
    assert!(s.of("started", "wtst", "engine-a").is_empty(), "a second engine A was started\n{}", s.describe());
    assert!(s.of("adopted", "wtst", "engine-a").is_empty());
    assert_eq!(running_under(&rig.root, "aired-engine").len(), 2);
    // A polite stop stops what it adopted, and leaves the orphan alone.
    assert!(os::ask_child_to_stop(&mut s.child));
    assert!(wait_until(Duration::from_secs(8), || !s.running()), "the supervisor did not stop\n{}", s.describe());
    std::thread::sleep(Duration::from_millis(300));
    assert!(os::alive(orphan), "the orphan was signalled");
    assert!(!os::alive(c.sup(first).pid("wtst", "engine-b").unwrap()), "the adopted engine B was not stopped");
}

// --- alarms and the silence watch -------------------------------------------------------------

/// Every line of `station`'s alarm history.
fn alarm_lines(rig: &Rig, station: &str) -> Vec<Value> {
    let text = fs::read_to_string(rig.root.join(station).join("state").join("alarms.jsonl")).unwrap_or_default();
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// The history lines of `key`: (event, wall time).
fn alarm_events(rig: &Rig, station: &str, key: &str) -> Vec<(String, OffsetDateTime)> {
    alarm_lines(rig, station)
        .iter()
        .filter(|l| l["key"] == key)
        .map(|l| {
            let at = OffsetDateTime::parse(l["time"].as_str().unwrap(), &time::format_description::well_known::Rfc3339).unwrap();
            (l["event"].as_str().unwrap().to_owned(), at)
        })
        .collect()
}

/// Both engines killed once the start-up grace (15 s) is over, and again each time they are
/// started, four times (so the restart back-off keeps them off air for about 2 s: one kill is
/// covered by the look-ahead and a 100 ms restart): the main output plays the fallback,
/// `on-fallback` is raised (saying both engines stopped) and cleared once the restarted
/// engines have played for 2 s.
#[test]
fn killing_both_engines_raises_and_clears_on_fallback() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let began = Instant::now();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    std::thread::sleep(Duration::from_secs(16).saturating_sub(began.elapsed()));
    // (The test's log is a few minutes long with nothing after it: `log-runs-out` is true.)
    let normal: Vec<_> = alarm_lines(&rig, "wtst").into_iter().filter(|l| l["key"] != "log-runs-out").collect();
    assert!(normal.is_empty(), "alarms while playing normally: {normal:?}");
    let killed_at = wall_ms();
    for round in 1..=4 {
        for kind in ["engine-a", "engine-b"] {
            let s = c.sup(n);
            let started = wait_until(Duration::from_secs(5), || s.of("started", "wtst", kind).len() >= round);
            assert!(started, "{kind} was not started again\n{}", s.describe());
            let pid = s.pid("wtst", kind).unwrap();
            c.kill(pid, kind);
        }
    }
    let raised = wait_until(Duration::from_secs(10), || !alarm_events(&rig, "wtst", "on-fallback").is_empty());
    let fallback_after = rig.taps("wtst").iter().filter(|t| t.2 / 1_000_000 > killed_at && t.1 == 3).count();
    assert!(raised, "on-fallback was not raised ({fallback_after} fallback blocks): {:?}\n{}", alarm_lines(&rig, "wtst"), c.sup(n).describe());
    let line = alarm_lines(&rig, "wtst").into_iter().find(|l| l["key"] == "on-fallback").unwrap();
    assert_eq!(line["severity"], "critical");
    assert!(line["text"].as_str().unwrap().contains("both engines stopped"), "{line}");
    let cleared = wait_until(Duration::from_secs(20), || alarm_events(&rig, "wtst", "on-fallback").len() == 2);
    assert!(cleared, "on-fallback was not cleared: {:?}", alarm_lines(&rig, "wtst"));
    let ev = alarm_events(&rig, "wtst", "on-fallback");
    assert_eq!(ev[1].0, "cleared");
    // Cleared only once the engines have played again for 2 s.
    let taps = rig.taps("wtst");
    let last_fallback = taps.iter().filter(|t| t.2 / 1_000_000 > killed_at && t.1 == 3).map(|t| t.2).last().unwrap();
    let cleared_ns = ev[1].1.unix_timestamp_nanos() as u64;
    let after = cleared_ns.saturating_sub(last_fallback) / 1_000_000;
    assert!(cleared_ns >= last_fallback + 1_900_000_000, "cleared {after} ms after the engines were back");
    // Whatever else came and went (`engine-down` only if one was off for over 2 s), the crash
    // loop the kills made is the only alarm left active (with `log-runs-out`, see above).
    std::thread::sleep(Duration::from_secs(2));
    let lines = alarm_lines(&rig, "wtst");
    let mut keys: Vec<&str> = lines.iter().filter_map(|l| l["key"].as_str()).collect();
    keys.sort_unstable();
    keys.dedup();
    for k in keys.iter().filter(|k| !k.starts_with("crash-loop:") && **k != "log-runs-out") {
        assert_eq!(alarm_events(&rig, "wtst", k).len() % 2, 0, "{k} left active: {lines:?}");
    }
    assert!(keys.contains(&"crash-loop:engine-a"), "{keys:?}");
}

/// A station whose first item is 300 ms of tone, 14 s of digital silence and 300 ms of tone.
fn make_silent_first(dir: &Path, id: &str) {
    let path = dir.join("audio/music/quiet.wav");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let beep = |tail| Shape { lead_silence_ms: 0, body_ms: 300, fade_out_ms: 0, tail_silence_ms: tail, freq_hz: 440.0, level_dbfs: -12.0 };
    let mut samples = tone(48_000, 2, beep(SILENT_MS));
    samples.extend(tone(48_000, 2, beep(0)));
    write_wav_i16(&path, 48_000, 2, &samples).unwrap();
    backdate(&path);
    make_station_first(dir, id, Some("music/quiet.wav"));
}

const SILENT_MS: u32 = 14_000;

/// Silence on air for `silence_seconds` (3 here) switches every output to the fallback until
/// the engines are heard again: fallback blocks reach the tap about 3 s into the silence and
/// stop within 3 s of the sound coming back; the `silence` alarm is raised and cleared, and
/// the forced fallback is not reported as `on-fallback`.
#[test]
fn silent_file_goes_to_fallback() {
    let _serial = serial();
    let rig = Rig::with(&["wtst"], r#""silence_seconds": 3, "#, make_silent_first);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    // The log starts at its first item: the tone, then the silence, from 30 blocks in.
    let published = aired_log::read_published(&rig.root.join("wtst/state")).unwrap();
    let log = aired_log::load_version(&rig.root.join("wtst/state"), &published[0]).unwrap();
    let silent_from = log.items[0].start_block() + 30;
    let sound_back = silent_from + u64::from(SILENT_MS) / 10;
    let done = wait_until(Duration::from_secs(40), || rig.taps("wtst").iter().any(|t| t.0 >= sound_back + 600));
    assert!(done, "the tap did not get past the silence\n{}", c.sup(n).describe());
    let taps = rig.taps("wtst");
    let first_engine = taps.iter().find(|t| t.1 == 1 || t.1 == 2).unwrap().0;
    // Before the engines' first block the output plays the fallback while they start.
    let fallback: Vec<u64> = taps.iter().filter(|t| t.1 == 3 && t.0 > first_engine).map(|t| t.0).collect();
    assert!(!fallback.is_empty(), "no fallback block in the tap");
    let (first, last) = (fallback[0], *fallback.last().unwrap());
    // Silence is counted from when it was first seen on air (the engines' first block, or the
    // silence's start if later): 3 s, plus up to a second for the window and the looks.
    let quiet_from = first_engine.max(silent_from);
    assert!((quiet_from + 290..=quiet_from + 450).contains(&first), "first fallback block {} blocks into the silence", first - quiet_from);
    assert!(last < sound_back + 300, "fallback until {} blocks after the sound came back", last - sound_back);
    // Between the two, all fallback; after it, the engines again.
    assert!(taps.iter().filter(|t| (first..=last).contains(&t.0)).all(|t| t.1 == 3));
    assert!(taps.iter().filter(|t| t.0 > last).all(|t| t.1 == 1 || t.1 == 2));
    let silence = alarm_events(&rig, "wtst", "silence");
    let events: Vec<&str> = silence.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(events, ["raised", "cleared"], "{:?}", alarm_lines(&rig, "wtst"));
    assert!(alarm_events(&rig, "wtst", "on-fallback").is_empty(), "{:?}", alarm_lines(&rig, "wtst"));
}


// --- the control API ------------------------------------------------------------------------------

/// Every played block of `station`'s main output with its checksum: (block, source, checksum,
/// wall ns).
fn taps_full(rig: &Rig, station: &str) -> Vec<(u64, u8, u64, u64)> {
    let bytes = fs::read(rig.rt.join(station).join("output-main.tap")).unwrap_or_default();
    let u64_at = |c: &[u8], i: usize| u64::from_le_bytes(c[i..i + 8].try_into().unwrap());
    bytes.chunks_exact(32).map(|c| (u64_at(c, 0), c[8], u64_at(c, 16), u64_at(c, 24))).collect()
}

fn now_ns() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos() as u64
}

/// The API of a running supervisor: its port (from `run/api-port`) and token.
struct ApiClient {
    port: u16,
    token: String,
}

impl ApiClient {
    fn of(rig: &Rig) -> ApiClient {
        let port_file = rig.rt.join("api-port");
        assert!(wait_until(Duration::from_secs(10), || fs::read_to_string(&port_file).is_ok_and(|t| t.trim().parse::<u16>().is_ok())));
        let port = fs::read_to_string(&port_file).unwrap().trim().parse().unwrap();
        let token = fs::read_to_string(rig.rt.join("api-token")).unwrap().trim().to_owned();
        ApiClient { port, token }
    }

    /// (status, body as JSON, wall ns when the answer was in).
    fn call(&self, method: &str, path: &str, body: &str) -> (u16, Value, u64) {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.token,
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let at = now_ns();
        let text = String::from_utf8(raw).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null), at)
    }

    fn command(&self, station: &str, body: &str) -> (u16, Value, u64) {
        self.call("POST", &format!("/api/v1/stations/{station}/commands"), body)
    }
}

/// Every engine block in `taps` is the block the reference renderer makes of the station as
/// it is now (its skips and stops included); returns how many were compared.
fn assert_engine_blocks_are_reference(rig: &Rig, station: &str, taps: &[(u64, u8, u64, u64)]) -> usize {
    let mut reference = aired_render::Renderer::new(&rig.root.join(station), aired_render::Settings::default()).unwrap();
    let mut out = vec![0.0f32; 960];
    let mut compared = 0;
    for t in taps.iter().filter(|t| t.1 == 1 || t.1 == 2) {
        out.iter_mut().for_each(|x| *x = 0.0);
        reference.render_block(t.0, &mut out).unwrap();
        assert_eq!(t.2, aired_ring::checksum(&out), "block {} (source {}) is not the reference's", t.0, t.1);
        compared += 1;
    }
    compared
}

/// A skip through the API is heard within half a second of its answer: the next item's first
/// block reaches the tap within 500 ms, and every engine block played, before and after, is
/// exactly the reference render of the log with that skip.
#[test]
fn skip_is_heard_within_half_a_second() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    let api = ApiClient::of(&rig);
    std::thread::sleep(Duration::from_secs(2));
    let (status, answer, answered_at) = api.command("wtst", r#"{"command": "skip", "who": "test", "reason": "checking the skip"}"#);
    assert_eq!(status, 200, "{answer}\n{}", c.sup(n).describe());
    let from = answer["from_block"].as_u64().unwrap();
    // Where the timeline now starts the next item.
    let mut planner = aired_render::Planner::open(&rig.root.join("wtst"), aired_render::Settings::default()).unwrap();
    let stretch = planner.stretch_holding(from * 480).unwrap().unwrap();
    let next = stretch.timeline.placed.iter().find(|p| p.start_frame >= from * 480).expect("an item after the skip");
    let next_block = next.start_frame / 480;
    assert!(next_block <= from + 5, "the next item starts {} blocks after from_block", next_block - from);
    let done = wait_until(Duration::from_secs(10), || taps_full(&rig, "wtst").iter().any(|t| t.0 >= next_block + 300));
    assert!(done, "the tap did not get past the skip\n{}", c.sup(n).describe());
    let taps = taps_full(&rig, "wtst");
    let heard = taps.iter().find(|t| t.0 == next_block).expect("the next item's first block in the tap");
    assert!(heard.1 == 1 || heard.1 == 2, "the next item's first block came from source {}", heard.1);
    let ms = (heard.3 as f64 - answered_at as f64) / 1e6;
    eprintln!("the next item was heard {ms:.0} ms after the answer (from_block {from}, next item at block {next_block})");
    assert!(heard.3 <= answered_at + 500_000_000, "the next item was heard {ms:.0} ms after the answer");
    let compared = assert_engine_blocks_are_reference(&rig, "wtst", &taps);
    assert!(compared > 500, "{compared} blocks compared");
    // The audit holds the command; the token is nowhere in it.
    let (status, audit, _) = api.call("GET", "/api/v1/stations/wtst/audit", "");
    assert_eq!(status, 200);
    let lines = audit["audit"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "{audit}");
    assert_eq!((lines[0]["command"].as_str(), lines[0]["result"].as_str(), lines[0]["from_block"].as_u64()), (Some("skip"), Some("done"), Some(from)));
    let audit_text = fs::read_to_string(rig.root.join("wtst/state/audit.jsonl")).unwrap();
    assert!(!audit_text.contains(&api.token));
    let events = fs::read_to_string(&c.sup(n).out).unwrap();
    assert!(!events.contains(&api.token) && !c.sup(n).stderr().contains(&api.token));
    assert!(c.sup(n).events().iter().any(|e| e["event"] == "api_started" && e["address"] == "127.0.0.1"));
}

/// Stop is silence the engines play (not the fallback), and resume rejoins the programme where
/// the log is by then: every engine block matches the reference render with the stop and
/// resume.
#[test]
fn stop_is_engine_silence_and_resume_rejoins() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    let api = ApiClient::of(&rig);
    std::thread::sleep(Duration::from_secs(2));
    let (status, stop, _) = api.command("wtst", r#"{"command": "stop", "who": "test", "reason": "checking stop"}"#);
    assert_eq!(status, 200, "{stop}\n{}", c.sup(n).describe());
    let (status, again, _) = api.command("wtst", r#"{"command": "stop", "who": "test", "reason": "twice"}"#);
    assert_eq!(status, 409, "{again}");
    std::thread::sleep(Duration::from_secs(3));
    let (status, resume, _) = api.command("wtst", r#"{"command": "resume", "who": "test", "reason": "checking resume"}"#);
    assert_eq!(status, 200, "{resume}\n{}", c.sup(n).describe());
    let (stopped_from, resumed_from) = (stop["from_block"].as_u64().unwrap(), resume["from_block"].as_u64().unwrap());
    assert!(resumed_from > stopped_from + 200, "{stopped_from}..{resumed_from}");
    let done = wait_until(Duration::from_secs(10), || taps_full(&rig, "wtst").iter().any(|t| t.0 >= resumed_from + 300));
    assert!(done, "the tap did not get past the resume\n{}", c.sup(n).describe());
    let taps = taps_full(&rig, "wtst");
    let zero = aired_ring::checksum(&[0.0f32; 960]);
    let quiet: Vec<_> = taps.iter().filter(|t| (stopped_from..resumed_from - 5).contains(&t.0)).collect();
    assert!(quiet.len() as u64 >= (resumed_from - 5 - stopped_from) * 9 / 10, "{} blocks of the stop in the tap", quiet.len());
    let bad: Vec<_> = quiet.iter().filter(|t| !(t.1 == 1 || t.1 == 2) || t.2 != zero).take(5).collect();
    assert!(bad.is_empty(), "blocks of the stop that are not engine silence: {bad:?}");
    let after = taps.iter().filter(|t| t.0 >= resumed_from + 5 && t.0 < resumed_from + 300);
    assert!(after.clone().all(|t| (t.1 == 1 || t.1 == 2) && t.2 != zero), "the programme did not come back after the resume");
    let compared = assert_engine_blocks_are_reference(&rig, "wtst", &taps);
    assert!(compared > 800, "{compared} blocks compared");
}

/// The status route answers what is on air now and next, the outputs and the engines.
#[test]
fn status_has_now_and_next() {
    let _serial = serial();
    let rig = Rig::new(&["wtst"]);
    let mut c = Cleanup::default();
    let n = start_playing(&mut c, &rig, &["wtst"], &[]);
    let api = ApiClient::of(&rig);
    let mut last = Value::Null;
    let ok = wait_until(Duration::from_secs(10), || {
        let (status, body, _) = api.call("GET", "/api/v1/stations/wtst/status", "");
        last = body;
        // The first statuses may come before the output's control file is open.
        status == 200
            && last["now"]["item_id"].is_string()
            && last["outputs"][0]["running"] == true
            && matches!(last["outputs"][0]["source"].as_str(), Some("a" | "b"))
            && last["engines"].as_array().is_some_and(|e| e.iter().all(|e| e["running"] == true))
    });
    assert!(ok, "{last:#}\n{}", c.sup(n).describe());
    assert_eq!(last["station"], "wtst");
    let next = last["next"].as_array().unwrap();
    assert!(!next.is_empty() && next.iter().all(|i| i["progress_ms"] == 0), "{last:#}");
    assert!(last["now"]["progress_ms"].as_i64().unwrap() > 0, "{last:#}");
    assert!(last["playhead_block"].is_u64(), "{last:#}");
    assert_eq!(last["stopped"], false);
    assert!(matches!(last["outputs"][0]["source"].as_str(), Some("a" | "b")), "{last:#}");
    let engines = last["engines"].as_array().unwrap();
    assert!(engines.iter().filter(|e| e["running"] == true).count() >= 2, "{last:#}");
    let (status, stations, _) = api.call("GET", "/api/v1/stations", "");
    assert_eq!((status, stations["stations"].clone()), (200, serde_json::json!(["wtst"])));
}
