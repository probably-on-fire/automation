//! The two runs of `station-run`: the proof run with its timetable, then the crash-item run.

use super::*;
use timetable::{TIMETABLE, step};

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

/// Whether engine `role`'s status record in `state_dir` has a heartbeat under 2 s old at
/// `wall_ms`.
#[cfg(unix)]
fn aired_engine_status_fresh(state_dir: &Path, role: &str, wall_ms: u64) -> bool {
    aired_station::status::engine_heartbeat_ms(state_dir, role).is_some_and(|hb| wall_ms.abs_diff(hb) <= 2_000)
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
