//! `station-run`: the proof run of the whole station runtime. It starts the real supervisor
//! (`aired-station`) with two generated stations, injects a timetable of faults and commands
//! through the processes and the control API, and fails unless the evidence backs every claim.
//!
//! Station one (`station-one`, on `--backend`/`--device`, with `--test-clock-file`) takes the
//! faults and the commands; station two (`station-two`, always the null backend, its pretend
//! card 300 ppm fast) takes the silence test and must otherwise be untouched. The run's clock
//! starts when both play an engine block; the faults lie between 20 s and the run's end less
//! 40 s, at the fractions in [`TIMETABLE`] (12 minutes: the seconds in brackets):
//!
//! kill engine A (20), kill engine B (40), freeze A 3 s (60), freeze B 3 s (80), kill both
//! (100), freeze both 3 s (120), kill the output (140), freeze the output 300 ms (160), kill
//! engine A and the supervisor, start a new supervisor 3 s later (180), skip sent twice with
//! one request id (200), play now (211), stop (225) and resume 10 s later, drop a changed log
//! for the stretch after next (258), drop an invalid log (277) and delete it 15 s later,
//! overwrite the source file on air (317), step station one's clock +0.5 s (330, slewed),
//! and -8 s (561, a jump). Station two plays a file with 12 s of silence as the hard item of
//! its third segment (360 s after the log's start, a segment being a quarter of the run):
//! its silence watch is set to 5 s, and 1 s after the forced fallback is seen the supervisor
//! is killed and a new one started 2 s later. The run ends with a polite stop.
//!
//! Then a short second run (Unix): one station whose engines are started with
//! `--test-abort-on-item crash-item` (through a program folder of its own whose `aired-engine`
//! is a two-line script), under the supervisor: the item must be skipped and air go on.
//!
//! The checks are listed in the result's `checks` (`pass`, `fail`, `known_failure`,
//! `not_judged`); the rules are in `checks.rs` and in [`analyse`]. A run shorter than 12
//! minutes may leave a check `not_judged` (the +0.5 s slew needs 160 s, the changed log's
//! stretch must play); a 12-minute run fails on any. The generated content and the runtime
//! folder are deleted at the end; the taps and reference checksums are kept under
//! `<results-dir>/artefacts/<result name>/`.

mod checks;
mod plan;
mod rig;

use super::stopping;
use aired_bakeoff::analyze::{Expected, Reference, timing};
use aired_bakeoff::content::render_reference;
use aired_bakeoff::procs::{BINARIES, read_events, stale_binaries};
use aired_bakeoff::results::{self, timestamp};
use aired_bakeoff::station::RunDir;
use aired_output::{Source, TapRecord, read_taps};
use aired_ring::{ControlBlock, ctl_path, events_path, tap_path};
use checks::*;
use plan::LogPlan;
use rig::{Answer, Api, Rig, wall_ns};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const S1: &str = "station-one";
const S2: &str = "station-two";
#[cfg(unix)]
const S3: &str = "station-three";
const KINDS: [&str; 5] = ["output-main", "engine-a", "engine-b", "fallback", "library"];
const FRAMES_PER_NS_NUM: u64 = 48;
const FRAMES_PER_BLOCK: u64 = 480;
/// Station two's card error.
const RATE_PPM: f64 = 300.0;
/// The two clock steps of station one (total offsets).
const STEP_UP_NS: i64 = 500_000_000;
const STEP_DOWN_NS: i64 = STEP_UP_NS - 8_000_000_000;
/// Within this of the clock counts as on it.
const ON_CLOCK_NS: u64 = 20_000_000;
/// A command must be heard within the station's look-ahead plus this of its request: the
/// supervisor puts it 100 ms past what the engines can have rendered, and has 100 ms to take
/// it, plan it and write it. 500 ms in all at the usual look-ahead of 300 ms.
const HEARD_PAST_LOOKAHEAD_MS: f64 = 200.0;
const SKIP_CHECK: &str = "skip heard within the look-ahead + 200 ms of the request";
const PLAY_NOW_CHECK: &str = "play now starts the item within the look-ahead + 200 ms of the request";
const STOP_CHECK: &str = "stop is engine-written silence (after a 50 ms fade) until the resume; both heard within the look-ahead + 200 ms";
const CRASH_CHECK: &str = "crash item skipped under the supervisor after two crash episodes; air goes on";
/// The silence watch lets the fallback go at the look that finds the programme back (a tenth
/// of a second of sound in a row, nothing silent prepared after it) with its first block at
/// or just ahead of the playhead (looks are 100 ms apart): the fallback may last at most
/// 0.3 s into the sound.
const SILENCE_RELEASE_BLOCKS: u64 = 30;
/// And it reads the engines 100 ms ahead of the air, so the fallback may end up to that much
/// (and a look's rounding) before the first audible block; the engines' own silence fills it.
const SILENCE_RELEASE_EARLY_BLOCKS: u64 = 12;
/// Whether engine `role`'s status record in `state_dir` has a heartbeat under 2 s old at
/// `wall_ms`.
#[cfg(unix)]
fn aired_engine_status_fresh(state_dir: &Path, role: &str, wall_ms: u64) -> bool {
    aired_station::status::engine_heartbeat_ms(state_dir, role).is_some_and(|hb| wall_ms.abs_diff(hb) <= 2_000)
}

/// Why a check that needs a count of the running processes is not judged.
const NO_PROCESS_LIST: &str = "the running processes cannot be listed on this system (Linux reads /proc, Windows asks tasklist)";

#[derive(clap::Args)]
pub struct StationRunArgs {
    /// Length of the run from the first engine block; 3 or more.
    #[arg(long, default_value_t = 12.0, value_parser = super::failover::positive)]
    pub minutes: f64,
    /// Station one's sound: null on rvc-125; cpal or portaudio on a PC with a card. Station
    /// two is always the null backend.
    #[arg(long, default_value = "null", value_parser = ["cpal", "portaudio", "null"])]
    pub backend: String,
    #[arg(long)]
    pub host_api: Option<String>,
    #[arg(long, default_value = "Null Output")]
    pub device: String,
    #[arg(long, default_value_t = 256)]
    pub period_frames: u32,
    /// Default: bakeoff-results/<hostname>.
    #[arg(long)]
    pub results_dir: Option<PathBuf>,
    /// Skip the second, crash-item run.
    #[arg(long)]
    pub no_crash_run: bool,
}

/// What happens when, as a fraction of the time between 20 s and the run's end less 40 s.
const TIMETABLE: [(f64, &str); 17] = [
    (0.00, "kill-engine-a"),
    (0.03, "kill-engine-b"),
    (0.06, "freeze-engine-a"),
    (0.09, "freeze-engine-b"),
    (0.12, "kill-both-engines"),
    (0.15, "freeze-both-engines"),
    (0.18, "kill-output"),
    (0.21, "freeze-output"),
    (0.24, "kill-supervisor-and-engine-a"),
    (0.27, "skip"),
    (0.2867, "play-now"),
    (0.31, "stop"),
    (0.36, "log-change"),
    (0.39, "log-invalid"),
    (0.45, "overwrite-source"),
    (0.47, "clock-step-up"),
    (0.82, "clock-step-down"),
];

#[derive(Clone, Debug)]
struct Due {
    at: Instant,
    step: String,
}

/// A command sent through the API.
#[derive(Clone, Debug)]
struct Cmd {
    answer: Answer,
    request_id: String,
}

impl Cmd {
    fn from_block(&self) -> Option<u64> {
        self.answer.body["from_block"].as_u64()
    }
}

#[derive(Clone, Debug)]
struct SupKill {
    why: String,
    killed_ns: u64,
    /// (station, kind) that were down when it was killed (started, not adopted, afterwards).
    down: Vec<(String, String)>,
    /// The pid of every (station, kind) just before.
    pids_before: BTreeMap<(String, String), u32>,
    /// The supervisor started after it, and when.
    next: Option<(usize, u64)>,
    /// Processes by (station, kind) some seconds after the restart (Linux).
    count: Option<BTreeMap<(String, String), Vec<u32>>>,
}

/// What the run did, for the analysis.
#[derive(Default)]
struct Facts {
    /// Every step: name, wall ns, Ok(detail) or Err(why).
    steps: Vec<(String, u64, Result<Value, String>)>,
    faults: BTreeMap<String, u64>,
    skip: Option<Cmd>,
    skip_again: Option<Cmd>,
    play_now: Option<(Cmd, String)>,
    stop: Option<Cmd>,
    resume: Option<Cmd>,
    /// (date, version, from_block, takeover frame, changed segment)
    log_change: Option<(String, u32, u64, u64, u64)>,
    /// (file, dropped ns, deleted ns, published before, published at delete)
    log_invalid: Option<(String, u64, Option<u64>, usize, Option<usize>)>,
    /// (path, old store file, wall ns, frame)
    overwrite: Option<(String, String, u64, u64)>,
    clock_steps: Vec<(u64, i64)>,
    sup_kills: Vec<SupKill>,
    silence_kill_ns: Option<u64>,
    clock: [Vec<(u64, i64)>; 2],
}

/// One station of the run.
struct St {
    id: &'static str,
    dir: PathBuf,
    plan: LogPlan,
    tap: PathBuf,
    ctl: PathBuf,
    events: PathBuf,
}

impl St {
    fn taps(&self) -> Vec<TapRecord> {
        read_taps(&std::fs::read(&self.tap).unwrap_or_default())
    }

    fn playing_engine(&self) -> bool {
        self.taps().iter().any(|r| checks::is_engine(r.source))
    }

    fn planner(&self) -> Result<aired_render::Planner, String> {
        aired_render::Planner::open(&self.dir, aired_render::Settings::default()).map_err(|e| e.to_string())
    }
}

fn frame_at(ns: u64) -> u64 {
    ns / 1_000_000 * FRAMES_PER_NS_NUM
}

fn date_text(d: time::Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day())
}

/// Bytes under `p` (0 if it is not there).
fn du(p: &Path) -> u64 {
    let Ok(m) = std::fs::symlink_metadata(p) else { return 0 };
    if m.is_dir() {
        std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| du(&e.path())).sum()
    } else {
        m.len()
    }
}

/// The run's clock: when it began and how long it lasts.
struct Clock {
    play: Instant,
    span_from: f64,
    span: f64,
}

impl Clock {
    fn at(&self, fraction: f64) -> Instant {
        self.play + Duration::from_secs_f64(self.span_from + fraction * self.span)
    }
}

pub fn station_run(args: &StationRunArgs) -> Result<bool, String> {
    if args.minutes < 3.0 {
        return Err("--minutes must be 3 or more".into());
    }
    // One run at a time, and never alongside a station: nothing of Aired may be running.
    let running = rig::aired_running()?;
    if !running.is_empty() {
        let list: Vec<String> = running.iter().map(|(p, n)| format!("{n} (pid {p})")).collect();
        return Err(format!("refusing to run: Aired programs are already running: {}", list.join(", ")));
    }
    let mut bins: Vec<&str> = BINARIES.to_vec();
    bins.push("aired-station");
    let stale = stale_binaries(&bins);
    if !stale.is_empty() {
        return Err(format!("the programs are not up to date; run `cargo build --workspace` first:\n  {}", stale.join("\n  ")));
    }
    let results = results::results_dir(args.results_dir.as_deref());
    std::fs::create_dir_all(&results).map_err(|e| format!("cannot create {}: {e}", results.display()))?;
    let started_ns = wall_ns();
    let stamp = timestamp(started_ns);
    let run_dir = RunDir::create(&results, &stamp)?;
    let root = run_dir.path().to_path_buf();

    // --- content -----------------------------------------------------------------------------
    let t_gen = Instant::now();
    let mut audio_bytes = 0;
    for (id, freq, quiet) in [(S1, 300.0, false), (S2, 520.0, true)] {
        audio_bytes += plan::write_audio(&root.join(id), freq, quiet)?;
    }
    let generate_s = t_gen.elapsed().as_secs_f64();
    let t_scan = Instant::now();
    for id in [S1, S2] {
        plan::scan(&root.join(id), &stopping)?;
    }
    let scan_s = t_scan.elapsed().as_secs_f64();
    let segment_s = ((args.minutes * 15.0).round() as u64).max(30);
    let now_s = (wall_ns() / 1_000_000_000) as i64 - 2;
    let t0 = time::OffsetDateTime::from_unix_timestamp(now_s).map_err(|e| e.to_string())?;
    let segments = ((args.minutes * 60.0) as u64).div_ceil(segment_s) + 3;
    let mut stations = Vec::new();
    for (id, quiet) in [(S1, false), (S2, true)] {
        let dir = root.join(id);
        let plan = LogPlan { station: id.into(), t0, segment_s, segments, quiet, crash_item: false, changed_from: None };
        plan::write_and_publish(&dir, &plan.logs())?;
        let rt = root.join("run");
        let e = |e: aired_ring::RingError| e.to_string();
        stations.push(St {
            id,
            tap: tap_path(&rt, id, "main").map_err(e)?,
            ctl: ctl_path(&rt, id, "main").map_err(e)?,
            events: events_path(&rt, id, "main").map_err(e)?,
            dir,
            plan,
        });
    }

    // --- settings ------------------------------------------------------------------------------
    let clock_file = root.join("station-one.clock");
    std::fs::write(&clock_file, "0").map_err(|e| e.to_string())?;
    let mut s1_out = json!({
        "name": "main", "backend": args.backend, "device": args.device, "period_frames": args.period_frames,
        "test_args": ["--tap", "--test-clock-file", clock_file.display().to_string()],
    });
    if let Some(h) = &args.host_api {
        s1_out["host_api"] = json!(h);
    }
    let s2_out = json!({
        "name": "main", "backend": "null", "device": "Null Output", "first_channel": 3,
        "test_args": ["--tap", "--test-rate-ppm", RATE_PPM.to_string()],
    });
    let settings = json!({
        "runtime_dir": "run",
        "api": { "listen": "127.0.0.1", "port": 0 },
        "stations": [
            { "id": S1, "dir": S1, "outputs": [s1_out] },
            { "id": S2, "dir": S2, "silence_seconds": 5, "outputs": [s2_out] },
        ],
    });
    let settings_path = root.join("aired.json");
    std::fs::write(&settings_path, serde_json::to_string_pretty(&settings).unwrap_or_default()).map_err(|e| e.to_string())?;
    let mut rig = Rig::new(&root, settings_path, root.join("run"), rig::programs_dir())?;

    // --- start ---------------------------------------------------------------------------------
    rig.start_supervisor()?;
    let t_start = Instant::now();
    while !stations.iter().all(St::playing_engine) {
        if stopping() || t_start.elapsed() > Duration::from_secs(40) {
            let events: Vec<String> = rig.all_events().iter().map(Value::to_string).collect();
            return Err(format!("the stations did not play an engine block within 40 s; supervisor events:\n{}", events.join("\n")));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let play = Instant::now();
    let play_ns = wall_ns();
    let duration = Duration::from_secs_f64(args.minutes * 60.0);
    let clock = Clock { play, span_from: 20.0, span: args.minutes * 60.0 - 60.0 };
    println!(
        "aired-bakeoff station-run: playing; {} min, segments of {segment_s} s, logs from {t0}; runtime folder {}",
        args.minutes,
        root.display()
    );
    let mut due: Vec<Due> = TIMETABLE.iter().map(|(f, s)| Due { at: clock.at(*f), step: (*s).to_owned() }).collect();
    let mut facts = Facts::default();
    let quiet_ns = u64::try_from(stations[1].plan.anchor(plan::QUIET_SEGMENT).unix_timestamp_nanos()).unwrap_or(0);
    let silent_from_ns = quiet_ns + u64::from(plan::BEEP_MS) * 1_000_000;
    let mut api: Option<Api> = None;
    let mut next_sample = Instant::now();

    // --- the run -------------------------------------------------------------------------------
    while !stopping() && play.elapsed() < duration {
        due.sort_by_key(|d| d.at);
        while due.first().is_some_and(|d| d.at <= Instant::now()) {
            let d = due.remove(0);
            let at = wall_ns();
            let res = step(&d.step, &mut rig, &mut api, &stations, &clock_file, &mut facts, &mut due);
            match &res {
                Ok(v) => println!("aired-bakeoff station-run: +{:.1} s {} {v}", play.elapsed().as_secs_f64(), d.step),
                Err(e) => eprintln!("aired-bakeoff station-run: +{:.1} s {} FAILED: {e}", play.elapsed().as_secs_f64(), d.step),
            }
            facts.steps.push((d.step.clone(), at, res));
        }
        // Station two's silence: once the forced fallback is on air, kill the supervisor.
        if facts.silence_kill_ns.is_none() && wall_ns() > silent_from_ns + 3_000_000_000 {
            let forced = ControlBlock::open_existing(&stations[1].ctl).ok().map(|c| c.levels().2) == Some(Source::Fallback as u8);
            if forced {
                due.push(Due { at: Instant::now() + Duration::from_secs(1), step: "kill-supervisor-in-silence".into() });
                facts.silence_kill_ns = Some(0);
            }
        }
        if Instant::now() >= next_sample {
            next_sample += Duration::from_secs(1);
            for (i, st) in stations.iter().enumerate() {
                if let Ok(c) = ControlBlock::open_existing(&st.ctl) {
                    facts.clock[i].push((wall_ns(), c.clock().0));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let interrupted = stopping();
    // Whatever is still due (a thaw, a start) is done now, so nothing is left frozen.
    for d in due.iter().filter(|d| d.step.starts_with("thaw") || d.step.starts_with("start-supervisor")) {
        let res = step(&d.step, &mut rig, &mut api, &stations, &clock_file, &mut facts, &mut Vec::new());
        facts.steps.push((d.step.clone(), wall_ns(), res));
    }
    let end_ns = wall_ns();
    let current = rig.current();
    let stopped_politely = rig.stop_supervisor(current, Duration::from_secs(30));
    let left = wait_until_gone(&rig, Duration::from_secs(10));
    rig.kill_everything();
    let left_after_kill = rig.processes().map(|p| p.len());
    println!("aired-bakeoff station-run: stopped (politely: {stopped_politely}); analysing");

    // --- analysis ------------------------------------------------------------------------------
    let mut checks: Vec<Check> = Vec::new();
    let mut figures = serde_json::Map::new();
    checks.push(Check::judge(
        "every step was carried out",
        facts.steps.iter().all(|s| s.2.is_ok()),
        facts.steps.iter().filter_map(|s| s.2.as_ref().err().map(|e| format!("{}: {e}", s.0))).collect::<Vec<_>>().join("; "),
    ));
    checks.push(polite_stop_check("the polite stop left nothing running", stopped_politely, left.as_ref(), left_after_kill));
    let artefacts = analyse(&stations, &rig, &facts, play_ns, end_ns, args, &mut checks, &mut figures);
    let disk = json!({
        "station_one_bytes": du(&root.join(S1)),
        "station_two_bytes": du(&root.join(S2)),
        "station_one_store_bytes": du(&root.join(S1).join("store")),
        "station_two_store_bytes": du(&root.join(S2).join("store")),
        "runtime_bytes": du(&root.join("run")),
        "total_bytes": du(&root),
        "generated_audio_bytes": audio_bytes,
    });
    drop(rig);

    // --- the crash-item run --------------------------------------------------------------------
    let crash = if args.no_crash_run || interrupted {
        checks.push(Check::not_judged(CRASH_CHECK, "not run (--no-crash-run or interrupted)"));
        Value::Null
    } else {
        crash_run(&root.join("crash"), &mut checks)
    };
    let crash_disk = du(&root.join("crash"));

    let failed: Vec<&Check> = checks.iter().filter(|c| c.result == "fail").collect();
    let short = args.minutes < 12.0;
    // In a full-length run every check must be judged, but for these named allowances.
    let allowed = |c: &Check| -> Option<&'static str> {
        if c.name == CRASH_CHECK && args.no_crash_run {
            Some("--no-crash-run was given")
        } else if c.name == CRASH_CHECK && !cfg!(unix) {
            Some("the crash run needs a Unix shell script as the engine")
        } else if !cfg!(any(target_os = "linux", windows)) && c.detail.starts_with(NO_PROCESS_LIST) {
            Some("this system's processes cannot be listed (only Linux and Windows are supported)")
        } else {
            None
        }
    };
    let allowances: Vec<Value> = checks
        .iter()
        .filter(|c| c.result == "not_judged")
        .filter_map(|c| allowed(c).map(|why| json!({ "check": c.name, "why": why })))
        .collect();
    let unjudged: Vec<&Check> = checks.iter().filter(|c| c.result == "not_judged" && allowed(c).is_none()).collect();
    let mut failures: Vec<String> = failed.iter().map(|c| format!("{}: {}", c.name, c.detail)).collect();
    if !short {
        failures.extend(unjudged.iter().map(|c| format!("{} was not judged: {}", c.name, c.detail)));
    }
    if interrupted {
        failures.push("interrupted".into());
    }
    let result = json!({
        "test": "station-run",
        "host": results::host(),
        "started_wall_ns": started_ns,
        "playing_wall_ns": play_ns,
        "ended_wall_ns": end_ns,
        "interrupted": interrupted,
        "settings": {
            "minutes": args.minutes,
            "backend": args.backend,
            "host_api": args.host_api,
            "device": args.device,
            "period_frames": args.period_frames,
            "segment_s": segment_s,
            "log_start": t0.unix_timestamp(),
            "station_two_rate_ppm": RATE_PPM,
            "aired_settings": settings,
            "timetable": TIMETABLE.iter().map(|(f, s)| json!({"step": s, "at_s": clock.span_from + f * clock.span})).collect::<Vec<_>>(),
        },
        "steps": facts.steps.iter().map(|(n, at, r)| json!({
            "step": n, "wall_ns": at, "at_s": at.saturating_sub(play_ns) as f64 / 1e9,
            "ok": r.is_ok(), "detail": r.as_ref().map_or_else(|e| json!(e), Clone::clone),
        })).collect::<Vec<_>>(),
        "checks": checks,
        "not_judged_allowed": allowances,
        "failures": failures,
        "error": if failures.is_empty() { Value::Null } else { json!(failures.join("; ")) },
        "figures": figures,
        "crash_run": crash,
        "disk": disk,
        "crash_run_disk_bytes": crash_disk,
        "speed": { "generate_s": generate_s, "scan_s": scan_s },
    });
    let name = results::file_name("station-run", &args.backend, args.host_api.as_deref(), &stamp);
    let out = results::write(&results, &name, &result)?;
    match results::keep_artefacts(&results, &out, &artefacts) {
        Ok(dir) => println!("aired-bakeoff station-run: taps and references kept in {}", dir.display()),
        Err(e) => eprintln!("aired-bakeoff station-run: could not keep the taps: {e}"),
    }
    drop(run_dir);
    for c in &checks {
        println!("{:<14} {}: {}", c.result, c.name, c.detail);
    }
    for a in &allowances {
        println!("not judged, allowed: {}: {}", a["check"], a["why"]);
    }
    println!("aired-bakeoff station-run: results in {}", out.display());
    for f in &failures {
        eprintln!("aired-bakeoff station-run: FAILED: {f}");
    }
    Ok(failures.is_empty())
}

/// The supervisor exited within its grace after being asked to stop, and no Aired process of
/// the run was left (`left`: the processes after it; `after_kill`: the count after the
/// clean-up, when taken). Not judged where processes cannot be listed (`left` None).
fn polite_stop_check(name: &str, stopped: bool, left: Option<&Proc4>, after_kill: Option<usize>) -> Check {
    match left {
        None if stopped => Check::not_judged(name, format!("{NO_PROCESS_LIST}; the supervisor did exit when asked")),
        None => Check::judge(name, false, "the supervisor did not exit when asked"),
        Some(l) => Check::judge(
            name,
            stopped && l.is_empty() && after_kill.unwrap_or(0) == 0,
            format!("stopped politely: {stopped}; left after the stop: {l:?}; after the clean-up: {after_kill:?}"),
        ),
    }
}

type Proc4 = Vec<(u32, String, String, String)>;

fn wait_until_gone(rig: &Rig, d: Duration) -> Option<Vec<(u32, String, String, String)>> {
    let end = Instant::now() + d;
    loop {
        let p = rig.processes()?;
        if p.iter().all(|x| x.1 == "aired-station") || Instant::now() >= end {
            return Some(p);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn api_of<'a>(api: &'a mut Option<Api>, rt: &Path) -> Result<&'a Api, String> {
    if api.is_none() {
        *api = Some(Api::of(rt, Duration::from_secs(15))?);
    }
    api.as_ref().ok_or_else(|| "no API".to_owned())
}

fn command(api: &Api, station: &str, mut body: Value, request_id: &str) -> Result<Cmd, String> {
    body["who"] = json!("station-run");
    body["request_id"] = json!(request_id);
    let answer = api.command(station, &body)?;
    if answer.status != 200 {
        return Err(format!("{} answered {}: {}", body["command"], answer.status, answer.body));
    }
    Ok(Cmd { answer, request_id: request_id.to_owned() })
}

fn write_clock(file: &Path, ns: i64) -> Result<(), String> {
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, ns.to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, file).map_err(|e| e.to_string())
}

/// Every (station, kind)'s pid now.
fn all_pids(rig: &Rig) -> BTreeMap<(String, String), u32> {
    let mut m = BTreeMap::new();
    for st in [S1, S2] {
        for k in KINDS {
            if let Some(p) = rig.pid(st, k) {
                m.insert((st.to_owned(), k.to_owned()), p);
            }
        }
    }
    m
}

/// Carries out one step of the timetable; what it did, or why not.
#[allow(clippy::too_many_arguments)]
fn step(
    name: &str,
    rig: &mut Rig,
    api: &mut Option<Api>,
    stations: &[St],
    clock_file: &Path,
    facts: &mut Facts,
    due: &mut Vec<Due>,
) -> Result<Value, String> {
    let now = Instant::now();
    let s1 = &stations[0];
    let mut later = |after: Duration, step: String| due.push(Due { at: now + after, step });
    let fault = |facts: &mut Facts| {
        facts.faults.insert(name.to_owned(), wall_ns());
    };
    match name {
        "kill-engine-a" | "kill-engine-b" => {
            fault(facts);
            let pid = rig.kill(S1, &name["kill-".len()..])?;
            Ok(json!({ "pid": pid }))
        }
        "freeze-engine-a" | "freeze-engine-b" => {
            fault(facts);
            let pid = rig.freeze(S1, &name["freeze-".len()..])?;
            later(Duration::from_secs(3), format!("thaw {pid}"));
            Ok(json!({ "pid": pid, "ms": 3000 }))
        }
        "kill-both-engines" => {
            fault(facts);
            let a = rig.kill(S1, "engine-a")?;
            let b = rig.kill(S1, "engine-b")?;
            Ok(json!({ "pids": [a, b] }))
        }
        "freeze-both-engines" => {
            fault(facts);
            let a = rig.freeze(S1, "engine-a")?;
            let b = rig.freeze(S1, "engine-b");
            later(Duration::from_secs(3), format!("thaw {a}"));
            let b = b?;
            later(Duration::from_secs(3), format!("thaw {b}"));
            Ok(json!({ "pids": [a, b], "ms": 3000 }))
        }
        "kill-output" => {
            fault(facts);
            Ok(json!({ "pid": rig.kill(S1, "output-main")? }))
        }
        "freeze-output" => {
            fault(facts);
            let pid = rig.freeze(S1, "output-main")?;
            later(Duration::from_millis(300), format!("thaw {pid}"));
            Ok(json!({ "pid": pid, "ms": 300 }))
        }
        n if n.starts_with("thaw ") => {
            let pid: u32 = n[5..].parse().map_err(|_| "bad pid".to_owned())?;
            rig.thaw(pid);
            Ok(json!({ "pid": pid }))
        }
        "kill-supervisor-and-engine-a" | "kill-supervisor-in-silence" => {
            let pids_before = all_pids(rig);
            let mut down = Vec::new();
            let mut detail = json!({});
            if name == "kill-supervisor-and-engine-a" {
                fault(facts);
                detail["engine_a_pid"] = json!(rig.kill(S1, "engine-a")?);
                down.push((S1.to_owned(), "engine-a".to_owned()));
            }
            let killed_ns = rig.kill_supervisor(rig.current())?;
            if name == "kill-supervisor-in-silence" {
                facts.silence_kill_ns = Some(killed_ns);
            }
            *api = None;
            let _ = std::fs::remove_file(rig.rt.join("api-port"));
            let wait = if down.is_empty() { 2 } else { 3 };
            facts.sup_kills.push(SupKill { why: name.into(), killed_ns, down, pids_before, next: None, count: None });
            later(Duration::from_secs(wait), "start-supervisor".into());
            later(Duration::from_secs(wait + 6), "count-processes".into());
            detail["down_s"] = json!(wait);
            Ok(detail)
        }
        "start-supervisor" => {
            let n = rig.start_supervisor()?;
            if let Some(k) = facts.sup_kills.last_mut() {
                k.next = Some((n, wall_ns()));
            }
            Ok(json!({ "supervisor": n }))
        }
        "count-processes" => {
            let p = rig.processes();
            let mut m: BTreeMap<(String, String), Vec<u32>> = BTreeMap::new();
            for (pid, _, st, kind) in p.iter().flatten() {
                if kind != "supervisor" {
                    m.entry((st.clone(), kind.clone())).or_default().push(*pid);
                }
            }
            if let Some(k) = facts.sup_kills.last_mut() {
                k.count = p.is_some().then(|| m.clone());
            }
            Ok(json!(m.iter().map(|((s, k), v)| format!("{s} {k}: {v:?}")).collect::<Vec<_>>()))
        }
        "skip" => {
            let api = api_of(api, &rig.rt)?;
            let body = json!({ "command": "skip", "reason": "proof run: skip" });
            let first = command(api, S1, body.clone(), "skip-1")?;
            let again = command(api, S1, body, "skip-1")?;
            let d = json!({ "from_block": first.from_block(), "again": again.answer.body });
            facts.skip = Some(first);
            facts.skip_again = Some(again);
            Ok(d)
        }
        "play-now" => {
            let api = api_of(api, &rig.rt)?;
            let frame = frame_at(wall_ns());
            let mut planner = s1.planner()?;
            let st = planner.stretch_holding(frame).map_err(|e| e.to_string())?.ok_or("no stretch on air")?;
            let ahead = frame + 300 * FRAMES_PER_BLOCK;
            let candidates: Vec<&aired_render::Placed> = st
                .timeline
                .placed
                .iter()
                .filter(|p| p.start_frame > ahead && p.start_frame < st.to_frame && p.role == aired_render::Outcome::AsScheduled)
                .collect();
            let p = candidates.get(1).or(candidates.first()).ok_or("no item of the stretch on air left to play")?;
            let body = json!({ "command": "play_now", "item_id": p.item_id, "log_date": date_text(p.log_date), "reason": "proof run: play now" });
            let c = command(api, S1, body, "play-now-1")?;
            let d = json!({ "item_id": p.item_id, "scheduled_block": p.start_frame / FRAMES_PER_BLOCK, "from_block": c.from_block() });
            facts.play_now = Some((c, p.item_id.clone()));
            Ok(d)
        }
        "stop" => {
            let api = api_of(api, &rig.rt)?;
            let c = command(api, S1, json!({ "command": "stop", "reason": "proof run: stop" }), "stop-1")?;
            let d = json!({ "from_block": c.from_block() });
            facts.stop = Some(c);
            later(Duration::from_secs(10), "resume".into());
            Ok(d)
        }
        "resume" => {
            let api = api_of(api, &rig.rt)?;
            let c = command(api, S1, json!({ "command": "resume", "reason": "proof run: resume" }), "resume-1")?;
            let d = json!({ "from_block": c.from_block() });
            facts.resume = Some(c);
            Ok(d)
        }
        "log-change" => {
            let frame = frame_at(wall_ns()) + 300 * FRAMES_PER_BLOCK;
            let mut planner = s1.planner()?;
            let on_air = planner.stretch_holding(frame).map_err(|e| e.to_string())?.ok_or("no stretch on air")?;
            // (A stretch's answer is given piece by piece; its own end is its timeline's.)
            let next = planner.stretch_holding(on_air.timeline.to_frame).map_err(|e| e.to_string())?.ok_or("no next stretch")?;
            let takeover = next.timeline.to_frame;
            let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(takeover) * 1_000_000_000 / 48_000)
                .map_err(|e| e.to_string())?;
            let k = s1.plan.segment_at(t + time::Duration::seconds(1)).ok_or("takeover before the log")?;
            let changed = LogPlan { changed_from: Some(k), ..s1.plan.clone() };
            let date = s1.plan.anchor(k).date();
            let log = changed.logs().into_iter().find(|l| l.date == date).ok_or("no log for the date")?;
            let before = aired_log::read_published(&s1.dir.join("state")).map_err(|e| e.to_string())?.len();
            plan::drop_log(&s1.dir, &log)?;
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let list = aired_log::read_published(&s1.dir.join("state")).map_err(|e| e.to_string())?;
                if list.len() > before {
                    let p = list.last().cloned().ok_or("empty list")?;
                    facts.log_change = Some((date_text(p.date), p.version, p.from_block, takeover, k));
                    return Ok(json!({ "date": date_text(p.date), "version": p.version, "from_block": p.from_block, "changed_segment": k, "takeover_block": takeover / FRAMES_PER_BLOCK }));
                }
                if Instant::now() >= end {
                    return Err("the changed log was not published within 20 s".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        "log-invalid" => {
            let file = format!("{}.json", date_text(plan::plus_days(s1.plan.t0.date(), 5)));
            let before = aired_log::read_published(&s1.dir.join("state")).map_err(|e| e.to_string())?.len();
            let text = format!("{{\"station\": \"{S1}\", \"date\": \"{}\", \"items\": [{{\"id\": \"broken\"", &file[..10]);
            let tmp = s1.dir.join(".invalid.json");
            std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, s1.dir.join("logs").join(&file)).map_err(|e| e.to_string())?;
            facts.log_invalid = Some((file.clone(), wall_ns(), None, before, None));
            later(Duration::from_secs(15), "log-invalid-delete".into());
            Ok(json!({ "file": file }))
        }
        "log-invalid-delete" => {
            let (file, ..) = facts.log_invalid.clone().ok_or("no invalid log was dropped")?;
            let count = aired_log::read_published(&s1.dir.join("state")).map_err(|e| e.to_string())?.len();
            std::fs::remove_file(s1.dir.join("logs").join(&file)).map_err(|e| e.to_string())?;
            if let Some(l) = facts.log_invalid.as_mut() {
                l.2 = Some(wall_ns());
                l.4 = Some(count);
            }
            Ok(json!({ "file": file, "published_versions": count }))
        }
        "overwrite-source" => {
            let frame = frame_at(wall_ns());
            let mut planner = s1.planner()?;
            let st = planner.stretch_holding(frame).map_err(|e| e.to_string())?.ok_or("no stretch on air")?;
            let p = st
                .timeline
                .placed
                .iter()
                .find(|p| p.start_frame <= frame && frame < p.end_frame() && p.path.starts_with("music/song-"))
                .ok_or("no song on air")?;
            let secs = plan::songs().into_iter().find(|s| s.0 == p.path).map(|s| s.1).ok_or("not a pool song")?;
            plan::write_song(&s1.dir, &p.path, secs, 2_000.0)?;
            facts.overwrite = Some((p.path.clone(), p.store_file.clone(), wall_ns(), frame));
            Ok(json!({ "path": p.path, "item_id": p.item_id, "store_file_on_air": p.store_file }))
        }
        "clock-step-up" | "clock-step-down" => {
            let ns = if name == "clock-step-up" { STEP_UP_NS } else { STEP_DOWN_NS };
            write_clock(clock_file, ns)?;
            facts.clock_steps.push((wall_ns(), ns));
            Ok(json!({ "offset_ns": ns }))
        }
        other => Err(format!("unknown step {other}")),
    }
}

/// The whole analysis: every check, the figures, and the files to keep.
#[allow(clippy::too_many_arguments)]
fn analyse(
    stations: &[St],
    rig: &Rig,
    facts: &Facts,
    play_ns: u64,
    end_ns: u64,
    args: &StationRunArgs,
    checks: &mut Vec<Check>,
    figures: &mut serde_json::Map<String, Value>,
) -> Vec<(PathBuf, String)> {
    let mut keep = Vec::new();
    let s = 1_000_000_000u64;
    let f = |name: &str| facts.faults.get(name).copied();
    let events = rig.all_events();
    let zero = aired_ring::checksum(&[0.0f32; 960]);
    let mut taps_of: Vec<Vec<TapRecord>> = Vec::new();
    let mut refs: Vec<Reference> = Vec::new();
    for st in stations {
        let all = st.taps();
        let first = all.iter().position(|r| is_engine(r.source)).unwrap_or(all.len());
        let taps = all[first..].to_vec();
        let lo = taps.iter().map(|r| r.block_index).min().unwrap_or(0);
        let hi = taps.iter().map(|r| r.block_index + 1).max().unwrap_or(0);
        let t = Instant::now();
        let reference = render_reference(&st.dir, lo..hi, &|| false);
        let render_s = t.elapsed().as_secs_f64();
        keep.push((st.tap.clone(), format!("{}-tap.bin", st.id)));
        for (p, n) in aired_bakeoff::content::reference_files(&st.dir) {
            keep.push((p, format!("{}-{n}", st.id)));
        }
        let reference = match reference {
            Ok(r) => r,
            Err(e) => {
                checks.push(Check::judge(&format!("{}: reference render", st.id), false, e));
                Reference::from_le_bytes(0, &[])
            }
        };
        let rc = engine_blocks_vs_reference(&taps, &reference, 20);
        checks.push(Check::judge(
            &format!("{}: every engine block equals the reference render", st.id),
            rc.mismatched == 0 && rc.compared > 1000,
            format!("{} engine blocks compared, {} differ; first: {:?}", rc.compared, rc.mismatched, rc.first_mismatches),
        ));
        let tm = timing(&taps);
        figures.insert(
            st.id.to_owned(),
            json!({
                "tap_records": all.len(), "analysed_from_block": lo, "blocks": hi - lo,
                "reference_render_s": render_s, "engine_blocks_compared": rc.compared,
                "played_blocks_per_second": tm.played_blocks_per_second, "max_callback_gap_ms": tm.max_callback_gap_ms,
                "source_counts": {
                    "a": taps.iter().filter(|r| r.source == Source::EngineA).count(),
                    "b": taps.iter().filter(|r| r.source == Source::EngineB).count(),
                    "fallback": taps.iter().filter(|r| r.source == Source::Fallback).count(),
                    "silence": taps.iter().filter(|r| r.source == Source::Silence).count(),
                },
            }),
        );
        taps_of.push(taps);
        refs.push(reference);
    }
    let (t1, t2) = (&taps_of[0], &taps_of[1]);

    // --- fallback, silence and jumps ------------------------------------------------------------
    let win = |at: Option<u64>, from_s: f64, to_s: f64| at.map(|a| ((a as f64 + from_s * 1e9) as u64, (a as f64 + to_s * 1e9) as u64));
    let mut allow1: Vec<Allowance> = Vec::new();
    let push = |v: &mut Vec<Allowance>, cause: &str, w: Option<(u64, u64)>, max: u64| {
        if let Some((a, b)) = w {
            v.push(Allowance { cause: cause.into(), from_wall_ns: a, to_wall_ns: b, max_blocks: max });
        }
    };
    push(&mut allow1, "both engines killed", win(f("kill-both-engines"), 0.0, 3.0), 300);
    push(&mut allow1, "both engines frozen 3 s", win(f("freeze-both-engines"), 0.0, 4.0), 350);
    push(&mut allow1, "output killed (100 ms after it plays again)", win(f("kill-output"), 0.0, 5.0), 10);
    push(&mut allow1, "output frozen (100 ms after it plays again)", win(f("freeze-output"), 0.0, 3.0), 10);
    let down_step = facts.clock_steps.iter().find(|c| c.1 == STEP_DOWN_NS).map(|c| c.0);
    // The output's clock: the jump lands about 7.5 s before the moment it was asked for.
    push(&mut allow1, "clock stepped back 8 s (100 ms after the jump)", win(down_step, -8.5, 2.0), 10);
    let jump_events: Vec<(u64, u64, String)> = read_events(&stations[0].events)
        .iter()
        .filter(|e| e["kind"] == "clock_jump")
        .filter_map(|e| {
            let d: Value = serde_json::from_str(e["detail"].as_str()?).ok()?;
            Some((d["from_block"].as_u64()?, d["to_block"].as_u64()?, "clock jump (the output's clock_jump event)".to_owned()))
        })
        .collect();
    // A restarted output starts at "now": it skips the blocks it was down for (forward, at most
    // 1 s here), once, within 5 s of the kill.
    let mut jump_allow: Vec<Allowance> = Vec::new();
    push(&mut jump_allow, "output killed (the restart skips the time it was down)", win(f("kill-output"), 0.0, 5.0), 100);
    // Station two's own test: the silence, by block (its clock is the wall clock).
    let silence = silence_span(&refs[1], stations[1].plan.anchor(plan::QUIET_SEGMENT));
    let mut allow2: Vec<Allowance> = Vec::new();
    if let Some((from, back)) = silence {
        push(&mut allow2, "silence watch", Some(((from - 100) * BLOCK_NS, (back + 300) * BLOCK_NS)), back - from + SILENCE_RELEASE_BLOCKS);
    }
    for (i, (taps, allow)) in [(t1, &allow1), (t2, &allow2)].into_iter().enumerate() {
        let st = &stations[i];
        let judged = judge_runs(&non_engine_runs(taps, &refs[i]), allow);
        let bad: Vec<&Judged> = judged.iter().filter(|j| j.cause.is_none()).collect();
        let name = if i == 0 {
            "station-one: no fallback or silence outside both-engines-down time, 100 ms after an output fault or the clock jump".to_owned()
        } else {
            "station-two: untouched by station one's faults (no fallback or silence but its own silence test)".to_owned()
        };
        checks.push(Check::judge(
            &name,
            bad.is_empty(),
            format!(
                "{} runs of non-engine blocks, {} not allowed: {}",
                judged.len(),
                bad.len(),
                serde_json::to_string(&bad.iter().take(10).collect::<Vec<_>>()).unwrap_or_default()
            ),
        ));
        let js = jumps(taps, if i == 0 { &jump_allow } else { &[] }, if i == 0 { &jump_events } else { &[] });
        let bad_jumps: Vec<&Jump> = js.iter().filter(|j| j.cause.is_none()).collect();
        checks.push(Check::judge(
            &format!("{}: no block missing or out of order but at an output restart or the clock jump", st.id),
            bad_jumps.is_empty(),
            format!("{} jumps, unexplained: {:?}", js.len(), bad_jumps.iter().take(10).collect::<Vec<_>>()),
        ));
        if let Some(m) = figures.get_mut(st.id).and_then(Value::as_object_mut) {
            m.insert("non_engine_runs".into(), json!(judged));
            m.insert("jumps".into(), json!(js));
        }
    }
    // The supervisor kills: nothing on air changed (covered by the two checks above, which
    // allow no fallback or jump for them); here adoption and copies.
    for (n, k) in facts.sup_kills.iter().enumerate() {
        let label = format!("supervisor kill {} ({})", n + 1, k.why);
        let Some((sup, started_ns)) = k.next else {
            checks.push(Check::judge(&label, false, "no supervisor was started after it"));
            continue;
        };
        let evs = rig.sups[sup].events();
        let mut problems = Vec::new();
        for ((st, kind), pid) in &k.pids_before {
            let of = |ev: &str| evs.iter().filter(|e| e["event"] == ev && e["station"] == st.as_str() && e["kind"] == kind.as_str()).cloned().collect::<Vec<_>>();
            let adopted = of("adopted");
            let started = of("started");
            if k.down.contains(&(st.clone(), kind.clone())) {
                if started.is_empty() {
                    problems.push(format!("{st} {kind} (down at the kill) was not started"));
                }
            } else if adopted.first().and_then(|e| e["pid"].as_u64()) != Some(u64::from(*pid)) {
                problems.push(format!("{st} {kind} (pid {pid}) was not adopted: adopted {adopted:?}"));
            } else if !started.is_empty() && started[0]["wall_ms"].as_u64().unwrap_or(0) * 1_000_000 < started_ns + 5 * s {
                problems.push(format!("{st} {kind} was started again: {started:?}"));
            }
        }
        match &k.count {
            Some(count) => {
                for st in [S1, S2] {
                    for kind in KINDS {
                        let pids = count.get(&(st.to_owned(), kind.to_owned())).cloned().unwrap_or_default();
                        if pids.len() != 1 {
                            problems.push(format!("{st} {kind}: {} processes {pids:?}", pids.len()));
                        }
                    }
                }
                for ((st, kind), pids) in count {
                    if !KINDS.contains(&kind.as_str()) || ![S1, S2].contains(&st.as_str()) {
                        problems.push(format!("Aired processes no supervisor reported ({st} {kind}): {pids:?}"));
                    }
                }
            }
            None => {}
        }
        let adopted = evs.iter().filter(|e| e["event"] == "adopted").count();
        let name = format!("{label}: every running process adopted, no second copy");
        let detail = format!("down {:.1} s; {adopted} adopted; {}", (started_ns.saturating_sub(k.killed_ns)) as f64 / 1e9, problems.join("; "));
        if k.count.is_none() && problems.is_empty() {
            // Adoption is proven by the events; "no second copy" needs a count of the processes.
            checks.push(Check::not_judged(&name, format!("{NO_PROCESS_LIST}; {detail}")));
        } else {
            checks.push(Check::judge(&name, problems.is_empty(), detail));
        }
    }
    // The silence: forced fallback from about 5 s into it until within 0.3 s of the sound, kept
    // across the supervisor kill.
    match silence {
        Some((from, back)) => {
            let runs = non_engine_runs(t2, &refs[1]);
            let inside: Vec<&Run> = runs.iter().filter(|r| r.last_block >= from && r.from_block <= back + 300).collect();
            let kill = facts.silence_kill_ns.filter(|k| *k > 0);
            let ok = inside.len() == 1 && {
                let r = inside[0];
                (from + 500..=from + 700).contains(&r.from_block)
                    && r.last_block <= back + SILENCE_RELEASE_BLOCKS
                    && r.last_block + SILENCE_RELEASE_EARLY_BLOCKS >= back
                    && kill.is_some_and(|k| (r.start_wall_ns..r.end_wall_ns).contains(&k))
            };
            checks.push(Check::judge(
                "station-two: silent file goes to the fallback 5 to 7 s in, back within 0.3 s of the sound (at most 0.12 s before it), force kept across a supervisor kill",
                ok,
                format!(
                    "silence blocks {from}..{back}; runs inside: {:?}; supervisor killed at {:?}",
                    inside.iter().map(|r| (r.from_block.saturating_sub(from), r.last_block as i64 - back as i64, r.fallback)).collect::<Vec<_>>(),
                    kill.map(|k| (k / BLOCK_NS) as i64 - from as i64)
                ),
            ));
            figures.insert("silence".into(), json!({ "silent_from_block": from, "sound_back_block": back, "runs": inside }));
        }
        None => checks.push(Check::not_judged("station-two: silence test", "the silent file did not play within the run")),
    }

    // --- commands --------------------------------------------------------------------------------
    let mut cmd_fig = serde_json::Map::new();
    let s1dir = &stations[0].dir;
    // The limit comes from the look-ahead station one is configured with (the settings file
    // this run wrote, read as the supervisor reads it), not from a figure assumed here.
    let lookahead_blocks = s1dir
        .parent()
        .and_then(|root| aired_station::settings::load(&root.join("aired.json")).ok())
        .and_then(|s| s.stations.iter().find(|st| st.id == S1).map(|st| st.lookahead_blocks));
    let heard_limit_ms = lookahead_blocks.map(|b| b as f64 * 10.0 + HEARD_PAST_LOOKAHEAD_MS);
    // (No limit known: nothing passes.)
    let in_time = |h: &Heard| h.from_engine && heard_limit_ms.is_some_and(|limit| h.ms_after_request.is_some_and(|m| m <= limit));
    cmd_fig.insert("lookahead_blocks".into(), json!(lookahead_blocks));
    cmd_fig.insert("heard_limit_ms".into(), json!(heard_limit_ms));
    if let (Some(skip), Some(again)) = (&facts.skip, &facts.skip_again) {
        let from = skip.from_block().unwrap_or(0);
        let next = aired_render::Planner::open(s1dir, aired_render::Settings::default()).ok().and_then(|mut p| {
            let st = p.stretch_holding(from * FRAMES_PER_BLOCK).ok()??;
            st.timeline.placed.iter().find(|x| x.start_frame >= from * FRAMES_PER_BLOCK).map(|x| (x.item_id.clone(), x.start_frame / FRAMES_PER_BLOCK))
        });
        let h = next.as_ref().map(|n| heard(t1, n.1, skip.answer.sent_ns, skip.answer.answered_ns));
        let ok = next.as_ref().is_some_and(|n| n.1 <= from + 5) && h.as_ref().is_some_and(in_time);
        checks.push(Check::judge(SKIP_CHECK, ok, format!("limit {heard_limit_ms:?} ms; from_block {from}, next item {next:?}, {h:?}")));
        let skips = aired_render::read_skips(&s1dir.join("state")).unwrap_or_default();
        let at_from = skips.iter().filter(|x| x.from_block == from).count();
        let audit = read_events(s1dir.join("state").join("audit.jsonl"));
        let audit_skip: Vec<&str> = audit.iter().filter(|a| a["request_id"] == skip.request_id.as_str()).filter_map(|a| a["result"].as_str()).collect();
        let dup_ok = again.answer.body["duplicate"] == true && again.from_block() == Some(from) && at_from == 1 && audit_skip == ["done", "duplicate"];
        checks.push(Check::judge(
            "skip sent twice with one request_id is carried out once",
            dup_ok,
            format!("second answer {}; skips at from_block: {at_from}; audit results {audit_skip:?}", again.answer.body),
        ));
        cmd_fig.insert("skip".into(), json!({ "from_block": from, "next": next, "heard": h }));
    } else {
        checks.push(Check::judge(SKIP_CHECK, false, "the skip was not sent"));
    }
    if let Some((c, item)) = &facts.play_now {
        let from = c.from_block().unwrap_or(0);
        let placed = aired_render::Planner::open(s1dir, aired_render::Settings::default()).ok().and_then(|mut p| {
            let st = p.stretch_holding(from * FRAMES_PER_BLOCK).ok()??;
            st.timeline.placed.iter().find(|x| &x.item_id == item).map(|x| x.start_frame / FRAMES_PER_BLOCK)
        });
        let h = heard(t1, from, c.answer.sent_ns, c.answer.answered_ns);
        let ok = placed.is_some_and(|b| b.abs_diff(from) <= 1) && in_time(&h);
        checks.push(Check::judge(PLAY_NOW_CHECK, ok, format!("limit {heard_limit_ms:?} ms; {item} placed at {placed:?}, from_block {from}, {h:?}")));
        cmd_fig.insert("play_now".into(), json!({ "item": item, "from_block": from, "placed_block": placed, "heard": h }));
    } else {
        checks.push(Check::judge(PLAY_NOW_CHECK, false, "play now was not sent"));
    }
    match (&facts.stop, &facts.resume) {
        (Some(stop), Some(resume)) => {
            let (sf, rf) = (stop.from_block().unwrap_or(0), resume.from_block().unwrap_or(0));
            let hs = heard(t1, sf, stop.answer.sent_ns, stop.answer.answered_ns);
            let hr = heard(t1, rf, resume.answer.sent_ns, resume.answer.answered_ns);
            let (n, bad) = not_engine_silence(t1, sf, rf.saturating_sub(5), zero);
            let fade: Vec<&TapRecord> = t1.iter().filter(|r| (sf.saturating_sub(5)..sf).contains(&r.block_index)).collect();
            let fade_ok = fade.len() == 5 && fade.iter().all(|r| is_engine(r.source) && r.checksum != zero);
            let ok = bad.is_empty()
                && n + 5 >= rf.saturating_sub(5).saturating_sub(sf)
                && fade_ok
                && [&hs, &hr].iter().all(|h| in_time(h));
            checks.push(Check::judge(
                STOP_CHECK,
                ok,
                format!("limit {heard_limit_ms:?} ms; stop {sf}, resume {rf}: {n} blocks, not engine silence {:?}; fade blocks {} ok {fade_ok}; stop {hs:?}; resume {hr:?}", &bad[..bad.len().min(5)], fade.len()),
            ));
            cmd_fig.insert("stop".into(), json!({ "from_block": sf, "heard": hs, "silent_blocks": n }));
            cmd_fig.insert("resume".into(), json!({ "from_block": rf, "heard": hr }));
        }
        _ => checks.push(Check::judge("stop and resume", false, "stop or resume was not sent")),
    }
    // No skip but the commands' (an engine crash-skip here would mean a kill counted twice).
    let skips = aired_render::read_skips(&s1dir.join("state")).unwrap_or_default();
    let commanded: Vec<u64> = [facts.skip.as_ref(), facts.play_now.as_ref().map(|p| &p.0)].iter().flatten().filter_map(|c| c.from_block()).collect();
    let other: Vec<String> = skips.iter().filter(|x| !commanded.contains(&x.from_block)).map(|x| format!("{} at {}", x.item_id, x.from_block)).collect();
    checks.push(Check::judge("station-one: no skip but the commands'", other.is_empty(), format!("{} skips; others: {other:?}", skips.len())));
    let crashes = read_events(s1dir.join("state").join("crashes.jsonl"));
    cmd_fig.insert("crash_records".into(), json!(crashes));
    figures.insert("commands".into(), Value::Object(cmd_fig));

    // --- logs ------------------------------------------------------------------------------------
    match &facts.log_change {
        Some((date, version, from_block, takeover, k)) => {
            let mut p = aired_render::Planner::open(s1dir, aired_render::Settings::default()).ok();
            let ids_at = |p: &mut Option<aired_render::Planner>, frame: u64| -> Vec<String> {
                p.as_mut()
                    .and_then(|p| p.stretch_holding(frame).ok().flatten())
                    .map(|st| st.timeline.placed.iter().map(|x| x.item_id.clone()).collect())
                    .unwrap_or_default()
            };
            let before = ids_at(&mut p, takeover - 48_000);
            let after = ids_at(&mut p, takeover + 48_000);
            let tb = takeover / FRAMES_PER_BLOCK;
            let played_after = t1.iter().filter(|r| (tb..tb + 1000).contains(&r.block_index) && is_engine(r.source)).count();
            let structural = *version >= 2 && before.iter().all(|i| !i.starts_with('x')) && after.iter().any(|i| i.starts_with('x'));
            let name = "changed log published and played from the stretch after next (every block before is the old log's, after the new one's)";
            let detail = format!("{date} v{version} from block {from_block}, takeover at block {tb} (segment {k}); items before {:?}, after {:?}; engine blocks played after it {played_after}", &before[..before.len().min(3)], &after[..after.len().min(3)]);
            if played_after >= 900 {
                checks.push(Check::judge(name, structural, detail));
            } else if structural && args.minutes < 12.0 {
                checks.push(Check::not_judged(name, format!("the run ended before the new stretch played: {detail}")));
            } else {
                checks.push(Check::judge(name, false, detail));
            }
        }
        None => checks.push(Check::judge("changed log published", false, "no changed log was published")),
    }
    let invalid_name = facts.log_invalid.as_ref().map(|l| l.0.clone()).unwrap_or_default();
    if let Some((file, _, deleted, before, at_delete)) = &facts.log_invalid {
        checks.push(Check::judge(
            "an invalid log changes nothing",
            deleted.is_some() && Some(*before) == *at_delete,
            format!("{file}: published versions {before} before, {at_delete:?} when it was deleted"),
        ));
    }
    match &facts.overwrite {
        Some((path, old, _, frame)) => {
            let newest = aired_library::Index::open_ro(s1dir).ok().and_then(|ix| ix.lookup(path, u64::MAX).ok().flatten());
            let on_air = aired_render::Planner::open(s1dir, aired_render::Settings::default()).ok().and_then(|mut p| {
                let st = p.stretch_holding(*frame).ok()??;
                st.timeline.placed.iter().find(|x| x.start_frame <= *frame && *frame < x.end_frame()).map(|x| (x.store_file.clone(), x.start_frame, x.end_frame()))
            });
            let new_store = newest.as_ref().and_then(|r| r.store_file.clone());
            let ok = on_air.as_ref().is_some_and(|o| &o.0 == old) && new_store.as_ref().is_some_and(|n| n != old);
            checks.push(Check::judge(
                "overwriting a scheduled source file in place does not change what airs; the library converts the new version",
                ok,
                format!("{path}: on air from {old}, planner says {:?}; the library's newest version {:?} with store file {new_store:?}", on_air.as_ref().map(|o| &o.0), newest.as_ref().map(|r| r.version)),
            ));
        }
        None => checks.push(Check::judge("overwrite a scheduled source file", false, "not done")),
    }

    // --- what aired -----------------------------------------------------------------------------
    for (i, st) in stations.iter().enumerate() {
        let taps = &taps_of[i];
        let lines: Vec<Value> = std::fs::read_dir(st.dir.join("state").join("aired"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
            .flat_map(|e| read_events(e.path()))
            .collect();
        let holds = aired_render::read_holds(&st.dir.join("state")).unwrap_or_default();
        let stopped = |b: u64| aired_render::stopped_at(&holds, b);
        let lo = taps.first().map_or(0, |r| r.block_index) + 100;
        let hi = taps.last().map_or(0, |r| r.block_index).saturating_sub(4_000);
        let kill_blocks: Vec<u64> = if i == 0 {
            f("kill-output").and_then(|k| taps.iter().rev().find(|r| r.wall_ns <= k).map(|r| r.block_index)).into_iter().collect()
        } else {
            Vec::new()
        };
        let c = check_aired(&lines, taps, &refs[i], &stopped, lo..hi, &kill_blocks, zero);
        checks.push(Check::judge(
            &format!("{}: what-aired rows equal the tap; no hole (supervisor downtime included)", st.id),
            c.rows_bad.is_empty() && c.holes.is_empty() && c.gap_lines == 0 && c.rows_checked >= 10,
            format!(
                "{} rows checked of {}; wrong {:?}; holes {:?}; gap lines {}; under-credited after the output kill {:?}; of the wrong rows, credited past a killed output's tap that may have stopped short (never accepted: run again) {:?}",
                c.rows_checked,
                lines.len(),
                c.rows_bad.iter().take(5).collect::<Vec<_>>(),
                c.holes,
                c.gap_lines,
                c.under_credited.iter().map(|r| (r.item_id.clone(), r.tap_on_air_ms.saturating_sub(r.on_air_ms))).collect::<Vec<_>>(),
                c.tap_may_have_lagged.iter().map(|r| (r.item_id.clone(), r.on_air_ms.saturating_sub(r.tap_on_air_ms))).collect::<Vec<_>>()
            ),
        ));
        if let Some(m) = figures.get_mut(st.id).and_then(Value::as_object_mut) {
            m.insert("aired".into(), json!(c));
            m.insert("aired_rows".into(), json!(lines.len()));
            m.insert("not_aired_rows".into(), json!(lines.iter().filter(|l| l["aired"] == false).map(|l| json!({"item_id": l["item_id"], "on_air_ms": l["on_air_ms"], "faults": l["faults"], "ended": l["ended"]})).collect::<Vec<_>>()));
        }
    }

    // --- the clock ------------------------------------------------------------------------------
    let after_2_min = play_ns + 120 * s;
    // Station two always plays on the null backend, where --test-rate-ppm works.
    let (n, worst) = worst_offset(&facts.clock[1], after_2_min, end_ns);
    checks.push(Check::judge(
        "station-two (card 300 ppm fast): playhead within 20 ms of the clock after the first 2 minutes",
        n > 30 && worst.is_some_and(|w| w.unsigned_abs() <= ON_CLOCK_NS),
        format!("{n} samples, worst {:.2} ms", worst.unwrap_or(0) as f64 / 1e6),
    ));
    let up = facts.clock_steps.iter().find(|c| c.1 == STEP_UP_NS).map(|c| c.0);
    let first_step = up.unwrap_or(end_ns);
    let (n, worst) = worst_offset(&facts.clock[0], after_2_min, first_step);
    let name = "station-one: playhead within 20 ms of the clock after the first 2 minutes, before its clock steps";
    if first_step < after_2_min + 10 * s {
        checks.push(Check::not_judged(name, "the clock is stepped within the first 2 minutes in a run this short"));
    } else {
        checks.push(Check::judge(
            name,
            n > 10 && worst.is_some_and(|w| w.unsigned_abs() <= ON_CLOCK_NS),
            format!("{n} samples, worst {:.2} ms", worst.unwrap_or(0) as f64 / 1e6),
        ));
    }
    let slew_bound_s = STEP_UP_NS as f64 / 1e9 * 200.0 + 60.0;
    match (up, down_step) {
        (Some(u), Some(d)) if (d - u) as f64 / 1e9 >= slew_bound_s + 5.0 => {
            let r = slewed_step(&facts.clock[0], u, d, STEP_UP_NS, slew_bound_s, ON_CLOCK_NS);
            checks.push(Check::judge(
                "station-one: +0.5 s clock step felt (offset of at least 400 ms) and slewed back within 20 ms in the time the clamp allows (160 s)",
                r.ok,
                format!("largest offset {:.1} ms; within 20 ms for good {:?} s after the step (+2 s)", r.peak_ns.unwrap_or(0) as f64 / 1e6, r.settled_s),
            ));
            figures.insert("slew".into(), json!({ "settled_s": r.settled_s.map(|t| t + 2.0), "largest_offset_ms": r.peak_ns.map(|p| p as f64 / 1e6) }));
        }
        _ => checks.push(Check::not_judged("station-one: +0.5 s clock step slewed back", "the run is too short to see it settle (160 s)")),
    }
    match down_step {
        Some(d) => {
            let settled = settled_after(&facts.clock[0], d + 2 * s, end_ns, ON_CLOCK_NS);
            let jumped = jump_matches(&jump_events, STEP_DOWN_NS - STEP_UP_NS);
            checks.push(Check::judge(
                "station-one: -8 s clock step makes the output jump 8 s back (one clock_jump of 800 ± 50 blocks) and come back within 20 ms of the clock within 60 s",
                jumped && settled.is_some_and(|t| t + 2.0 <= 60.0) && (end_ns - d) > 20 * s,
                format!(
                    "clock_jump events {jump_events:?}; within 20 ms {settled:?} s after the step (+2 s), and so to the end ({:.0} s after it)",
                    (end_ns - d) as f64 / 1e9
                ),
            ));
        }
        None => checks.push(Check::judge("station-one: -8 s clock step", false, "not done")),
    }

    // --- alarms ---------------------------------------------------------------------------------
    let mut all_eps = BTreeMap::new();
    for (i, st) in stations.iter().enumerate() {
        let lines = read_events(st.dir.join("state").join("alarms.jsonl"));
        let eps = episodes(&lines);
        let mut expect = Vec::new();
        let mut explain = Vec::new();
        let ex = |key: &str, at: Option<u64>, to_s: u64, clear: bool, why: &str| {
            at.map(|a| ExpectAlarm { key: key.into(), from_ns: a, to_ns: a + to_s * s, must_clear: clear, why: why.into() })
        };
        let xp = |v: &mut Vec<Explain>, key: &str, at: Option<u64>, why: &str| {
            if let Some(a) = at {
                v.push(Explain { key: key.into(), from_ns: a.saturating_sub(s), to_ns: a + 15 * s, why: why.into() });
            }
        };
        if i == 0 {
            expect.extend(ex("engine-down:a", f("freeze-engine-a"), 8, true, "engine A frozen 3 s"));
            expect.extend(ex("engine-down:b", f("freeze-engine-b"), 8, true, "engine B frozen 3 s"));
            expect.extend(ex("on-fallback", f("freeze-both-engines"), 8, true, "both engines frozen 3 s"));
            expect.extend(ex(&format!("log-invalid:{invalid_name}"), facts.log_invalid.as_ref().map(|l| l.1), 15, true, "invalid log dropped, then deleted"));
            expect.extend(ex("clock-jump", down_step, 15, false, "clock stepped back 8 s (clears by itself an hour later)"));
            for k in ["kill-engine-a", "kill-engine-b", "freeze-engine-a", "freeze-engine-b", "kill-both-engines", "freeze-both-engines", "kill-supervisor-and-engine-a"] {
                xp(&mut explain, "engine-down:*", f(k), k);
            }
            for k in ["kill-both-engines", "freeze-both-engines", "kill-output", "freeze-output"] {
                xp(&mut explain, "on-fallback", f(k), k);
            }
            xp(&mut explain, "on-fallback", down_step, "clock jump");
            for k in ["kill-output", "freeze-output"] {
                xp(&mut explain, "output-down:*", f(k), k);
            }
        } else if let Some((from, back)) = silence {
            expect.push(ExpectAlarm { key: "silence".into(), from_ns: from * BLOCK_NS, to_ns: back * BLOCK_NS, must_clear: true, why: "silent file".into() });
            xp(&mut explain, "silence", facts.silence_kill_ns.filter(|k| *k > 0), "raised again by the restarted supervisor");
        }
        // Three deaths of one process within a minute (the run's kills) explain a crash loop.
        for kind in KINDS {
            let mut deaths: Vec<u64> = events
                .iter()
                .filter(|e| e["event"] == "died" && e["station"] == st.id && e["kind"] == kind)
                .filter_map(|e| e["wall_ms"].as_u64().map(|m| m * 1_000_000))
                .collect();
            deaths.sort_unstable();
            if let Some(at) = three_in_a_minute(&deaths) {
                explain.push(Explain { key: format!("crash-loop:{kind}"), from_ns: at.saturating_sub(s), to_ns: at + 15 * s, why: "three kills within a minute".into() });
            }
        }
        // A restarted supervisor clears what its predecessor left active and raises again what
        // is still wrong.
        for k in &facts.sup_kills {
            if let Some((_, started)) = k.next {
                // Only the alarms this restart cleared (within 15 s of its start).
                let cleared_by_it = |e: &&Episode| {
                    e.clear_reason.as_deref() == Some("supervisor restarted") && e.cleared_ns.is_some_and(|c| (started..started + 15 * s).contains(&c))
                };
                for e in eps.iter().filter(cleared_by_it) {
                    let from_ns = e.cleared_ns.unwrap_or(started);
                    explain.push(Explain { key: e.key.clone(), from_ns, to_ns: from_ns + 30 * s, why: "raised again after the supervisor restart that cleared it".into() });
                }
            }
        }
        let c = check_alarms(&eps, &expect, &explain);
        for (x, met) in &c.expected {
            checks.push(Check::judge(&format!("{}: alarm {} raised{} ({})", st.id, x.key, if x.must_clear { " and cleared" } else { "" }, x.why), *met, ""));
        }
        checks.push(Check::judge(
            &format!("{}: no critical alarm the timetable does not explain", st.id),
            c.unexplained_critical.is_empty(),
            format!("{:?}", c.unexplained_critical.iter().map(|e| (&e.key, &e.text)).collect::<Vec<_>>()),
        ));
        all_eps.insert(st.id, json!({ "episodes": eps, "unexplained_warnings": c.unexplained_warnings }));
    }
    figures.insert("alarms".into(), json!(all_eps));
    figures.insert(
        "clock_samples".into(),
        json!({ "station_one": facts.clock[0].iter().map(|(t, o)| [((*t - play_ns) / 1_000_000) as i64, *o / 1000]).collect::<Vec<_>>(),
                "station_two": facts.clock[1].iter().map(|(t, o)| [((*t - play_ns) / 1_000_000) as i64, *o / 1000]).collect::<Vec<_>>(),
                "units": "[ms after playing began, offset in microseconds]" }),
    );
    figures.insert("supervisor_events".into(), json!(events.iter().filter(|e| e["event"] != "watch_gap").count()));
    // The records the checks read, for a second look: each station's state files (what aired,
    // alarms, audit, skips, holds, published logs), its logs, and every supervisor's events.
    for st in stations {
        for (sub, tag) in [("state", "state"), ("state/aired", "aired"), ("logs", "logs")] {
            for e in std::fs::read_dir(st.dir.join(sub)).into_iter().flatten().flatten() {
                if e.file_type().is_ok_and(|t| t.is_file()) {
                    keep.push((e.path(), format!("{}-{tag}-{}", st.id, e.file_name().to_string_lossy())));
                }
            }
        }
    }
    for (n, sup) in rig.sups.iter().enumerate() {
        keep.push((sup.out.clone(), format!("supervisor-{n}-events.jsonl")));
    }
    keep
}

/// The longest run of all-zero blocks in station two's reference from the quiet item's time:
/// (first silent block, first block after).
fn silence_span(reference: &Reference, anchor: time::OffsetDateTime) -> Option<(u64, u64)> {
    let zero = aired_ring::checksum(&[0.0f32; 960]);
    let start = u64::try_from(anchor.unix_timestamp_nanos()).ok()? / BLOCK_NS;
    let blocks = reference.blocks();
    let mut b = start.max(blocks.start);
    while b < blocks.end && reference.checksum(b) != Some(zero) {
        b += 1;
        if b > start + 200 {
            return None;
        }
    }
    let from = b;
    while b < blocks.end && reference.checksum(b) == Some(zero) {
        b += 1;
    }
    (b > from + 500 && b < blocks.end).then_some((from, b))
}

/// The crash-item run: one station whose engines abort on `crash-item` (through a program
/// folder whose `aired-engine` adds `--test-abort-on-item`), under the supervisor. The item
/// must be skipped after two crash episodes and air must go on. Unix only.
#[cfg(unix)]
fn crash_run(root: &Path, checks: &mut Vec<Check>) -> Value {
    match crash_run_inner(root, checks) {
        Ok(v) => v,
        Err(e) => {
            checks.push(Check::judge(CRASH_CHECK, false, &e));
            json!({ "error": e })
        }
    }
}

#[cfg(not(unix))]
fn crash_run(_root: &Path, checks: &mut Vec<Check>) -> Value {
    checks.push(Check::not_judged(CRASH_CHECK, "needs a shell script as the engine (Unix only)"));
    Value::Null
}

#[cfg(unix)]
fn crash_run_inner(root: &Path, checks: &mut Vec<Check>) -> Result<Value, String> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = root.join(S3);
    plan::write_audio(&dir, 700.0, false)?;
    plan::scan(&dir, &stopping)?;
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    let real = rig::programs_dir();
    let exe = |d: &Path, n: &str| d.join(format!("{n}{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(exe(&real, "aired-station"), exe(&bin, "aired-station")).map_err(|e| e.to_string())?;
    for p in ["aired-output", "aired-fallback", "aired-library"] {
        symlink(exe(&real, p), exe(&bin, p)).map_err(|e| e.to_string())?;
    }
    let wrapper = exe(&bin, "aired-engine");
    let script = format!("#!/bin/sh\nexec '{}' \"$@\" --test-abort-on-item {}\n", exe(&real, "aired-engine").display(), plan::CRASH_ITEM);
    std::fs::write(&wrapper, script).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    let now_s = (wall_ns() / 1_000_000_000) as i64 - 2;
    let t0 = time::OffsetDateTime::from_unix_timestamp(now_s).map_err(|e| e.to_string())?;
    let lp = LogPlan { station: S3.into(), t0, segment_s: 60, segments: 3, quiet: false, crash_item: true, changed_from: None };
    plan::write_and_publish(&dir, &lp.logs())?;
    let crash_at = lp.items().into_iter().find(|i| i.id == plan::CRASH_ITEM).map(|i| i.time).ok_or("no crash item")?;
    let settings = json!({
        "runtime_dir": "run",
        "api": { "listen": "127.0.0.1", "port": 0 },
        "stations": [{ "id": S3, "dir": S3, "outputs": [{ "name": "main", "backend": "null", "device": "Null Output", "test_args": ["--tap"] }] }],
    });
    let settings_path = root.join("aired.json");
    std::fs::write(&settings_path, settings.to_string()).map_err(|e| e.to_string())?;
    let rt = root.join("run");
    let mut rig = Rig::new(root, settings_path, rt.clone(), bin)?;
    rig.start_supervisor()?;
    let tap = tap_path(&rt, S3, "main").map_err(|e| e.to_string())?;
    let taps = || read_taps(&std::fs::read(&tap).unwrap_or_default());
    // Until the item is 40 s past (it is about 30 s in).
    let until = u64::try_from(crash_at.unix_timestamp_nanos()).unwrap_or(0) + 40_000_000_000;
    while wall_ns() < until && !stopping() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let procs_at_end = rig.processes();
    let engines_listed = procs_at_end.as_ref().map(|p| {
        ["engine-a", "engine-b"].map(|k| p.iter().any(|x| x.2 == S3 && x.3 == k))
    });
    // Where the processes cannot be listed with their station and kind, the engines' own
    // status records say whether each runs: a heartbeat under two seconds old. Never passed
    // without one or the other.
    let wall_ms = wall_ns() / 1_000_000;
    let engines_beating = ["a", "b"].map(|role| aired_engine_status_fresh(&dir.join("state"), role, wall_ms));
    let (engines_running, engines_by) = match engines_listed {
        Some(listed) => (listed, "the process list"),
        None => (engines_beating, "their status heartbeats"),
    };
    let stopped = rig.stop_supervisor(rig.current(), Duration::from_secs(30));
    let left = wait_until_gone(&rig, Duration::from_secs(10));
    rig.kill_everything();
    let all = taps();
    let first = all.iter().position(|r| is_engine(r.source)).unwrap_or(all.len());
    let t = all[first..].to_vec();
    let lo = t.iter().map(|r| r.block_index).min().unwrap_or(0);
    let hi = t.iter().map(|r| r.block_index + 1).max().unwrap_or(0);
    let reference = render_reference(&dir, lo..hi, &|| false)?;
    let rc = engine_blocks_vs_reference(&t, &reference, 10);
    let skips = aired_render::read_skips(&dir.join("state")).unwrap_or_default();
    let crashes = read_events(dir.join("state").join("crashes.jsonl"));
    let skip_from = skips.first().map(|x| x.from_block);
    let after: Vec<&TapRecord> = skip_from.map(|f| t.iter().filter(|r| r.block_index >= f + 300).collect()).unwrap_or_default();
    let air_goes_on = after.len() > 1000 && after.iter().all(|r| is_engine(r.source));
    let eps = episodes(&read_events(dir.join("state").join("alarms.jsonl")));
    let skipped_alarm = eps.iter().any(|e| e.key == format!("item-skipped:{}", plan::CRASH_ITEM));
    let only_item = skips.len() == 1 && skips[0].item_id == plan::CRASH_ITEM;
    let crash_items_ok = !crashes.is_empty() && crashes.iter().all(|c| c["item_id"] == plan::CRASH_ITEM);
    let fallback = t.iter().filter(|r| !is_engine(r.source)).count();
    let ok = only_item && crash_items_ok && air_goes_on && rc.mismatched == 0 && engines_running == [true, true] && skipped_alarm;
    checks.push(Check::judge(
        CRASH_CHECK,
        ok,
        format!(
            "skips {:?}; {} crash records, all of the item: {crash_items_ok}; engine blocks {} compared, {} differ; after the skip {} blocks, all engine: {air_goes_on}; non-engine blocks {fallback}; engines running at the end {engines_running:?} (by {engines_by}); item-skipped alarm {skipped_alarm}",
            skips.iter().map(|x| (&x.item_id, x.from_block)).collect::<Vec<_>>(),
            crashes.len(),
            rc.compared,
            rc.mismatched,
            after.len()
        ),
    ));
    checks.push(polite_stop_check("crash run: the polite stop left nothing running", stopped, left.as_ref(), None));
    let deaths = rig.all_events().iter().filter(|e| e["event"] == "died").count();
    Ok(json!({
        "skips": skips.iter().map(|x| json!({"item_id": x.item_id, "from_block": x.from_block})).collect::<Vec<_>>(),
        "crash_records": crashes.len(),
        "engine_deaths": deaths,
        "non_engine_blocks": fallback,
        "alarms": eps,
    }))
}
