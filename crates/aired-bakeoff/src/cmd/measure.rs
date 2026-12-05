//! The non-interactive measurements: `open-time`, `dropouts`, `shared-card` and `probe`.
//!
//! Choices made here:
//! - Each run (an open-time run, a dropouts period × load, a probe) gets its own runtime
//!   directory inside `<results-dir>/run-<timestamp>-<pid>`, which is removed at the end.
//! - Stations run with the output started first, then engines A, B and the fallback (probe: A
//!   and B only, as the brief says), like a real station. Loss is counted from the first block
//!   played from engine A to when the harness stopped the output, by `analyze`'s rules,
//!   including loss after the last tap record (`tail_lost_blocks`, already in `lost_blocks`).
//!   Outputs are stopped politely so their last blocks reach the tap (see `station::Procs`).
//! - `xruns` counts xruns from when the station was playing to the end of the measurement;
//!   `xruns_at_start` those reported while it was starting.
//! - Every row records `measured_seconds` and `interrupted` (Ctrl-C cut it short).
//! - Load (dropouts) starts once the station is playing and stops at the end of its row. Each
//!   row records `load_cpu_threads_running`, `load_disk_passes`, `load_disk_mb_moved` and
//!   `load_error` (null, or why the load did not run as asked).
//! - A harness failure part-way (cannot create a directory, cannot start a binary) ends the
//!   run: the rows so far and the failing row with its `error` are still written.
//! - open-time, dropouts and probe exit 1 when nothing opened; the JSON is written anyway.
//! - dropouts with `--engines real` generates its content once, into the run directory's
//!   `station/` (default length: every row plus 30 s of start-up each, and a minute, rounded up
//!   to minutes), and each row renders its own reference for the blocks it played. Each row also
//!   carries the engines' events and the items stood in for (filtered to the row's wall-clock
//!   span) and the crash records and skips appended during the row (see
//!   `content::engine_report`). A real-engine row that does not back the proof's claim is an
//!   error (its reference could not be rendered, or a reason from `aired_bakeoff::proof`: an
//!   engine block that differs from the reference, none matched, any fallback block outside
//!   the planted hole (a row injects no fault and restarts nothing, so both engines are never
//!   down), more gap fallback than the planted hole, a skip), listed in `failures`, and the run
//!   exits 1. Lost blocks and off-air time are reported, not judged: they are what a dropouts
//!   row measures. Each row's tap and
//!   reference checksums are kept in `<results-dir>/artefacts/<result name>/`.

use super::failover::positive;
use super::{Ctx, EnginesOpts, ResultsArg, Target, stopping};
use aired_bakeoff::analyze::Reference;
use aired_bakeoff::content;
use aired_bakeoff::load::{self, CpuLoad, DiskLoad};
use aired_bakeoff::procs::wait_for;
use aired_bakeoff::proof;
use aired_bakeoff::station::{Engines, NOTES, StandInProgram, OutputSpec, Procs, Station, WARMUP, latency_ms, sleep_unless};
use aired_output::Source;
use aired_ring::wall_ns;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The engine roles a station runs.
const ROLES: [&str; 3] = ["a", "b", "fallback"];

// ---------------------------------------------------------------------------------------------
// Shared

/// Milliseconds from `from_ns` to `to_ns` (negative if `to_ns` is earlier).
fn ms_between(from_ns: u64, to_ns: u64) -> f64 {
    (i128::from(to_ns) - i128::from(from_ns)) as f64 / 1e6
}

/// Min, median and max (None for no values).
fn stats(values: &[f64]) -> Option<(f64, f64, f64)> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    let median = if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 };
    Some((v[0], median, v[n - 1]))
}

/// `NOTES` as JSON, for `settings.notes`.
pub fn notes() -> Value {
    json!(NOTES)
}

/// The load running during a dropouts row.
#[derive(Default)]
struct Loads {
    cpu: Option<CpuLoad>,
    disk: Option<DiskLoad>,
}

impl Loads {
    /// What the load actually did, and why it fell short, if it did.
    fn report(&self) -> Map<String, Value> {
        let mut problems: Vec<String> = Vec::new();
        if let Some(c) = &self.cpu {
            if c.threads() < c.requested() {
                problems.push(format!("only {} of {} CPU load threads started", c.threads(), c.requested()));
            }
        }
        if let Some(e) = self.disk.as_ref().and_then(DiskLoad::error) {
            problems.push(format!("disk load: {e}"));
        }
        let mut m = Map::new();
        m.insert("load_cpu_threads_running".into(), json!(self.cpu.as_ref().map_or(0, CpuLoad::threads)));
        m.insert("load_disk_passes".into(), json!(self.disk.as_ref().map_or(0, DiskLoad::passes)));
        m.insert("load_disk_mb_moved".into(), json!(self.disk.as_ref().map_or(0, DiskLoad::mb_moved)));
        m.insert("load_error".into(), if problems.is_empty() { Value::Null } else { json!(problems.join("; ")) });
        m
    }
}

/// Starts `st`; once it plays, starts the load and measures for `window()` (evaluated then);
/// stops it and returns its figures with `error` (if it never played or the load could not
/// start), `measured_seconds`, `interrupted` and the load report.
fn measure(
    st: &Station,
    spec: &OutputSpec,
    engines: &Engines,
    roles: &[&str],
    window: &dyn Fn() -> Duration,
    start_load: &mut dyn FnMut() -> Result<Loads, String>,
) -> Map<String, Value> {
    let mut procs = Procs::new();
    let row_from_ns = wall_ns();
    let mark = match engines {
        Engines::Real { station_dir, .. } => content::StateMark::now(station_dir),
        Engines::StandIn => content::StateMark::default(),
    };
    let started = st.start(&mut procs, spec, engines, roles, &stopping);
    let x0 = st.xruns();
    let mut error = started.err();
    let mut interrupted = stopping();
    let mut measured = 0.0;
    let mut load_report = Loads::default().report();
    if error.is_none() && !interrupted {
        match start_load() {
            Ok(loads) => {
                let t = Instant::now();
                interrupted = !sleep_unless(window(), &stopping);
                measured = t.elapsed().as_secs_f64();
                load_report = loads.report();
                drop(loads);
            }
            Err(e) => {
                load_report.insert("load_error".into(), json!(e.clone()));
                error = Some(e);
            }
        }
    }
    let running = procs.running(&format!("{}-output", st.name));
    let stop_ns = wall_ns();
    procs.stop_all();
    // Real engines: the reference is rendered now, for the blocks this row played. If it
    // cannot be, every engine block counts as mismatched and the row says why.
    let expected = engines.expected(&st.taps(), &stopping).unwrap_or_else(|e| {
        error.get_or_insert(format!("reference render: {e}"));
        Box::new(Reference::from_le_bytes(0, &[]))
    });
    let mut m = st.figures(stop_ns, x0, running, spec.period_frames, &*expected);
    if error.is_none() && m["program_played"] != true {
        error = Some(format!("engine A was never played; events: {}", st.event_summary()));
    }
    m.insert("engines".into(), json!(engines.name()));
    if let Engines::Real { station_dir, .. } = engines {
        // The row must back the proof's claim (see `aired_bakeoff::proof`); a reason it does
        // not is the row's error. Not judged when the row did not run to its end.
        let record = content::engine_report(station_dir, row_from_ns, wall_ns(), mark);
        let skips: Vec<String> = record["skips"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| s["item_id"].as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let count = |k: &str| m[k].as_u64().unwrap_or(0);
        let failures = if error.is_none() && !interrupted {
            proof::failures(&proof::Figures {
                mismatched_blocks: count("mismatched_blocks"),
                engine_blocks_matched: count("engine_blocks_matched"),
                gap_fallback_blocks: count("gap_fallback_blocks"),
                // No fault is injected and no engine is restarted in a dropouts row, so there
                // is no time both engines were down: every fallback block outside the hole
                // counts.
                fallback_outside_down: count("fallback_blocks"),
                engine_fault_loss: None,
                skips: &skips,
                crash_item: None,
            })
        } else {
            Vec::new()
        };
        if error.is_none() && !failures.is_empty() {
            error = Some(failures.join("; "));
        }
        m.insert("failures".into(), json!(failures));
        m.extend(record);
    }
    m.insert("measured_seconds".into(), json!(measured));
    m.insert("interrupted".into(), json!(interrupted));
    m.extend(load_report);
    m.insert("error".into(), json!(error));
    m
}

fn no_load() -> Result<Loads, String> {
    Ok(Loads::default())
}

/// Says why the exit code is 1 when nothing opened.
pub fn exit_ok(test: &str, any_opened: bool) -> bool {
    if !any_opened {
        eprintln!("aired-bakeoff {test}: the device never opened");
    }
    any_opened && !stopping()
}

// ---------------------------------------------------------------------------------------------
// open-time

#[derive(clap::Args)]
pub struct OpenTimeArgs {
    #[command(flatten)]
    pub target: Target,
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..))]
    pub runs: u32,
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..))]
    pub period_frames: u32,
    #[command(flatten)]
    pub results: ResultsArg,
}

/// One open-time run in `rt`: the output alone (no engines; silence is still a played block),
/// timed from just before it is spawned to the wall time of its first tap record (stamped in the
/// audio callback when the block is fetched).
fn open_time_run(i: u32, rt: &Path, spec: &OutputSpec) -> Result<Value, String> {
    let st = Station::new(rt, "open-time")?;
    let mut procs = Procs::new();
    let t0 = Instant::now();
    let spawn_ns = wall_ns();
    procs.start("open-time-output", "aired-output", &spec.args(rt, &st.name))?;
    let mut first: Option<u64> = None;
    let mut exited = false;
    wait_for(
        || {
            first = st.taps().first().map(|r| r.wall_ns);
            exited = !procs.running("open-time-output");
            first.is_some() || exited || stopping()
        },
        WARMUP,
    );
    let interrupted = first.is_none() && stopping();
    procs.stop_all();
    let opened = st.opened();
    let ms = first.map(|f| ms_between(spawn_ns, f));
    let error = match (ms, exited) {
        (Some(_), _) => None,
        (None, true) => Some(format!("the output exited; events: {}", st.event_summary())),
        (None, false) if interrupted => Some("interrupted".to_owned()),
        (None, false) => Some(format!("no block played within {} s; events: {}", WARMUP.as_secs(), st.event_summary())),
    };
    match ms {
        Some(ms) => println!("aired-bakeoff open-time: run {i}: {ms:.1} ms"),
        None => println!("aired-bakeoff open-time: run {i}: {}", error.as_deref().unwrap_or("?")),
    }
    Ok(json!({
        "run": i,
        "opened": opened.is_some(),
        "first_block_ms": ms,
        "latency_ms": opened.as_ref().and_then(latency_ms),
        "device_opened": opened,
        "measured_seconds": t0.elapsed().as_secs_f64(),
        "interrupted": interrupted,
        "error": error,
    }))
}

pub fn open_time(args: &OpenTimeArgs) -> Result<bool, String> {
    let ctx = Ctx::new("open-time", args.results.results_dir.as_deref())?;
    let run = ctx.run_dir()?;
    let spec = args.target.spec(args.period_frames, 1);
    let t0 = Instant::now();
    let mut runs: Vec<Value> = Vec::new();
    let mut harness_error: Option<String> = None;
    for i in 1..=args.runs {
        if stopping() {
            break;
        }
        match run.sub(&format!("r{i}")).and_then(|rt| open_time_run(i, &rt, &spec)) {
            Ok(r) => runs.push(r),
            Err(e) => {
                runs.push(json!({ "run": i, "opened": false, "interrupted": false, "error": e }));
                harness_error = Some(e);
                break;
            }
        }
    }
    let times: Vec<f64> = runs.iter().filter_map(|r| r["first_block_ms"].as_f64()).collect();
    let s = stats(&times);
    let interrupted = (runs.len() < args.runs as usize && harness_error.is_none())
        || runs.iter().any(|r| r["interrupted"] == true);
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "runs": args.runs, "notes": notes() }));
    m.insert(
        "device_opened".into(),
        runs.iter().find_map(|r| r.get("device_opened").filter(|o| o.is_object()).cloned()).unwrap_or(Value::Null),
    );
    m.insert("runs_requested".into(), json!(args.runs));
    m.insert("runs_opened".into(), json!(times.len()));
    m.insert("min_ms".into(), json!(s.map(|x| x.0)));
    m.insert("median_ms".into(), json!(s.map(|x| x.1)));
    m.insert("max_ms".into(), json!(s.map(|x| x.2)));
    m.insert("measured_seconds".into(), json!(t0.elapsed().as_secs_f64()));
    m.insert("interrupted".into(), json!(interrupted));
    m.insert("error".into(), json!(harness_error));
    m.insert("runs".into(), json!(runs));
    drop(run);
    ctx.write_for(&args.target, m)?;
    if let Some((min, med, max)) = s {
        println!("aired-bakeoff open-time: min {min:.1} ms, median {med:.1} ms, max {max:.1} ms");
    }
    Ok(exit_ok("open-time", !times.is_empty()))
}

// ---------------------------------------------------------------------------------------------
// dropouts

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Load {
    None,
    Cpu,
    Disk,
    Both,
}

impl Load {
    fn name(self) -> &'static str {
        match self {
            Load::None => "none",
            Load::Cpu => "cpu",
            Load::Disk => "disk",
            Load::Both => "both",
        }
    }
}

#[derive(clap::Args)]
pub struct DropoutsArgs {
    #[command(flatten)]
    pub target: Target,
    /// Period sizes in frames.
    #[arg(long, value_delimiter = ',', default_value = "64,128,256,512,1024",
          value_parser = clap::value_parser!(u32).range(1..))]
    pub periods: Vec<u32>,
    /// Length of each period × load run; fractions allowed.
    #[arg(long, default_value_t = 120.0, value_parser = positive)]
    pub seconds: f64,
    #[arg(long, value_enum, value_delimiter = ',', default_value = "none,cpu,disk,both")]
    pub load: Vec<Load>,
    /// Busy threads for the CPU load. Default: AIRED_LOAD_CPU_THREADS, else one per logical CPU.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub load_cpu_threads: Option<u32>,
    /// CPU load threads lower their own priority (also AIRED_LOAD_LOW_PRIORITY=1). Default:
    /// normal priority, like a busy application.
    #[arg(long)]
    pub load_low_priority: bool,
    /// Size of the disk load's file in MB. Default: AIRED_LOAD_DISK_MB, else 1024.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub load_disk_mb: Option<u64>,
    #[command(flatten)]
    pub engines: EnginesOpts,
    #[command(flatten)]
    pub results: ResultsArg,
}

/// Default `--content-minutes` for dropouts: every row, plus 30 s of start-up each, and a
/// minute to spare, rounded up.
fn dropouts_content_minutes(rows: usize, seconds: f64) -> u32 {
    ((rows as f64 * (seconds + 30.0) + 60.0) / 60.0).ceil().clamp(1.0, f64::from(u32::MAX)) as u32
}

/// The load settings a dropouts run uses.
struct LoadSettings {
    cpu_threads: usize,
    low_priority: bool,
    disk_mb: u64,
}

/// One dropouts row in `rt`.
fn dropouts_row(
    args: &DropoutsArgs,
    engines: &Engines,
    period: u32,
    ld: Load,
    rt: &Path,
    ls: &LoadSettings,
) -> Result<Map<String, Value>, String> {
    let st = Station::new(rt, "dropouts")?;
    let spec = args.target.spec(period, 1);
    let mut start_load = || -> Result<Loads, String> {
        let cpu = matches!(ld, Load::Cpu | Load::Both).then(|| load::cpu_with(ls.cpu_threads, ls.low_priority));
        let disk = match ld {
            Load::Disk | Load::Both => {
                Some(load::disk_with(rt, ls.disk_mb).map_err(|e| format!("starting the disk load: {e}"))?)
            }
            _ => None,
        };
        Ok(Loads { cpu, disk })
    };
    let window = Duration::from_secs_f64(args.seconds);
    Ok(measure(&st, &spec, engines, &ROLES, &|| window, &mut start_load))
}

pub fn dropouts(args: &DropoutsArgs) -> Result<bool, String> {
    let ctx = Ctx::new("dropouts", args.results.results_dir.as_deref())?;
    let run = ctx.run_dir()?;
    let ls = LoadSettings {
        cpu_threads: args.load_cpu_threads.map_or_else(load::cpu_threads_setting, |n| n as usize),
        low_priority: args.load_low_priority || load::low_priority_setting(),
        disk_mb: args.load_disk_mb.unwrap_or_else(load::disk_mb_setting),
    };
    let default_minutes = dropouts_content_minutes(args.periods.len() * args.load.len(), args.seconds);
    let minutes = args.engines.minutes_or(default_minutes);
    let (engines, content) = args.engines.engines(&run.sub("station")?, minutes, false)?;
    let mut rows: Vec<Value> = Vec::new();
    // Each real-engine row's tap, kept with the reference checksums after the run.
    let mut taps: Vec<(PathBuf, String)> = Vec::new();
    'outer: for &period in &args.periods {
        for &ld in &args.load {
            if stopping() {
                break 'outer;
            }
            println!("aired-bakeoff dropouts: period {period}, load {} for {} s", ld.name(), args.seconds);
            let mut row = Map::new();
            row.insert("period_frames".into(), json!(period));
            row.insert("load".into(), json!(ld.name()));
            row.insert("engines".into(), json!(engines.name()));
            let row_name = format!("p{period}-{}", ld.name());
            let measured = run.sub(&row_name).and_then(|rt| {
                if let Ok(tap) = aired_ring::tap_path(&rt, "dropouts", aired_bakeoff::station::OUTPUT) {
                    taps.push((tap, format!("{row_name}-tap.bin")));
                }
                dropouts_row(args, &engines, period, ld, &rt, &ls)
            });
            let failed = measured.is_err();
            match measured {
                Ok(m) => row.extend(m),
                Err(e) => {
                    row.insert("opened".into(), json!(false));
                    row.insert("interrupted".into(), json!(false));
                    row.insert("measured_seconds".into(), json!(0.0));
                    row.insert("error".into(), json!(e));
                }
            }
            let null = Value::Null;
            println!(
                "aired-bakeoff dropouts: period {period}, load {}: xruns {}, lost {}, mismatched {}, gap fallback {}, latency {} ms{}{}",
                ld.name(),
                row.get("xruns").unwrap_or(&null),
                row.get("lost_blocks").unwrap_or(&null),
                row.get("mismatched_blocks").unwrap_or(&null),
                row.get("gap_fallback_blocks").unwrap_or(&null),
                row.get("latency_ms").unwrap_or(&Value::Null),
                row.get("error").and_then(Value::as_str).map(|e| format!(" ({e})")).unwrap_or_default(),
                row.get("load_error").and_then(Value::as_str).map(|e| format!(" (load: {e})")).unwrap_or_default(),
            );
            rows.push(Value::Object(row));
            if failed {
                break 'outer;
            }
        }
    }
    // Threads that actually ran in the rows with a CPU load (0 if none had one).
    let running = rows.iter().filter_map(|r| r["load_cpu_threads_running"].as_u64()).max().unwrap_or(0);
    // Load settings no row used are null, so an unloaded run does not look loaded.
    let cpu_used = args.load.iter().any(|l| matches!(l, Load::Cpu | Load::Both));
    let disk_used = args.load.iter().any(|l| matches!(l, Load::Disk | Load::Both));
    let if_used = |used: bool, v: Value| if used { v } else { Value::Null };
    let mut m = ctx.header(
        &args.target,
        json!({
            "periods": args.periods,
            "seconds": args.seconds,
            "loads": args.load.iter().map(|l| l.name()).collect::<Vec<_>>(),
            "load_cpu_threads": if_used(cpu_used, json!(running)),
            "load_cpu_threads_requested": if_used(cpu_used, json!(ls.cpu_threads)),
            "logical_cpus": std::thread::available_parallelism().map_or(1, |n| n.get()),
            "load_low_priority": if_used(cpu_used, json!(ls.low_priority)),
            "load_disk_mb": if_used(disk_used, json!(ls.disk_mb)),
            "engines": engines.name(),
            "content": content.as_ref().map(content::Content::to_json),
            "notes": notes(),
        }),
    );
    let any_opened = rows.iter().any(|r| r["opened"] == true);
    // A real-engine row that does not back the proof's claim (its reference could not be
    // rendered, or `proof::failures` found a reason) fails the run.
    let real_unproven: Vec<String> = rows
        .iter()
        .filter(|r| r["engines"] == "real" && !r["error"].is_null())
        .map(|r| format!("period {} load {}", r["period_frames"], r["load"].as_str().unwrap_or("?")))
        .collect();
    m.insert(
        "device_opened".into(),
        rows.iter().find_map(|r| r.get("device_opened").filter(|v| v.is_object()).cloned()).unwrap_or(Value::Null),
    );
    m.insert("interrupted".into(), json!(stopping() || rows.iter().any(|r| r["interrupted"] == true)));
    m.insert("rows".into(), json!(rows));
    let out = ctx.write_for(&args.target, m)?;
    if let Engines::Real { station_dir, .. } = &engines {
        let mut keep: Vec<(PathBuf, String)> = taps.into_iter().filter(|(p, _)| p.is_file()).collect();
        keep.extend(content::reference_files(station_dir));
        match aired_bakeoff::results::keep_artefacts(&ctx.results, &out, &keep) {
            Ok(dir) => println!("aired-bakeoff dropouts: taps and references kept in {}", dir.display()),
            Err(e) => eprintln!("aired-bakeoff dropouts: could not keep the taps and references: {e}"),
        }
    }
    drop(run);
    if !real_unproven.is_empty() {
        eprintln!("aired-bakeoff dropouts: FAILED (see each row's error): {}", real_unproven.join(", "));
    }
    Ok(exit_ok("dropouts", any_opened) && real_unproven.is_empty())
}

// ---------------------------------------------------------------------------------------------
// shared-card

#[derive(clap::Args)]
pub struct SharedCardArgs {
    #[command(flatten)]
    pub target: Target,
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..))]
    pub period_frames: u32,
    /// Length of the run once both stations are up.
    #[arg(long, default_value_t = 60.0, value_parser = positive, hide = true)]
    pub seconds: f64,
    #[command(flatten)]
    pub results: ResultsArg,
}

/// The second station's first channel: 3 if the card has at least 4 channels, else 1.
fn second_first_channel(channels: u16) -> u16 {
    if channels >= 4 { 3 } else { 1 }
}

/// `second_opened`: "not_attempted" when the first station did not start (the second is then
/// never started), else "yes" or "no".
fn second_opened(first_started: bool, second_opened: bool) -> &'static str {
    match (first_started, second_opened) {
        (false, _) => "not_attempted",
        (true, true) => "yes",
        (true, false) => "no",
    }
}

pub fn shared_card(args: &SharedCardArgs) -> Result<bool, String> {
    let ctx = Ctx::new("shared-card", args.results.results_dir.as_deref())?;
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "seconds": args.seconds, "notes": notes() }));
    let info = match args.target.device_info() {
        Ok(i) => i,
        Err(e) => {
            m.insert("error".into(), json!(e));
            m.insert("measured_seconds".into(), json!(0.0));
            ctx.write_for(&args.target, m)?;
            return Err(e);
        }
    };
    let channels = info.max_output_channels;
    let run = ctx.run_dir()?;
    let s1 = Station::new(run.path(), "s1")?;
    let s2 = Station::new(run.path(), "s2")?;
    let firsts = [1u16, second_first_channel(channels)];
    let mut procs = Procs::new();
    println!("aired-bakeoff shared-card: starting s1 on outputs 1–2");
    let r1 = s1.start(&mut procs, &args.target.spec(args.period_frames, firsts[0]), &Engines::StandIn, &ROLES, &stopping);
    let x1 = s1.xruns();
    let (r2, x2) = if r1.is_ok() {
        println!("aired-bakeoff shared-card: starting s2 on outputs {}–{}", firsts[1], firsts[1] + 1);
        let r = s2.start(&mut procs, &args.target.spec(args.period_frames, firsts[1]), &Engines::StandIn, &ROLES, &stopping);
        (Some(r), s2.xruns())
    } else {
        (None, 0)
    };
    let mut measured = 0.0;
    let mut interrupted = stopping();
    if r1.is_ok() && !interrupted {
        let t = Instant::now();
        interrupted = !sleep_unless(Duration::from_secs_f64(args.seconds), &stopping);
        measured = t.elapsed().as_secs_f64();
    }
    let running = [procs.running("s1-output"), procs.running("s2-output")];
    let stop_ns = wall_ns();
    procs.stop_all();
    let first_ok = r1.is_ok();
    let mut out: Vec<Value> = Vec::new();
    for (i, (st, x0, res)) in [(&s1, x1, Some(r1)), (&s2, x2, r2)].into_iter().enumerate() {
        let mut s = Map::new();
        s.insert("station".into(), json!(st.name));
        s.insert("first_channel".into(), json!(firsts[i]));
        s.insert("outputs".into(), json!(format!("{}–{}", firsts[i], firsts[i] + 1)));
        match res {
            Some(res) => {
                s.insert("attempted".into(), json!(true));
                s.extend(st.figures(stop_ns, x0, running[i], args.period_frames, &StandInProgram::new()));
                s.insert("measured_seconds".into(), json!(measured));
                s.insert("interrupted".into(), json!(interrupted));
                s.insert("error".into(), json!(res.err()));
            }
            None => {
                s.insert("attempted".into(), json!(false));
                s.insert("opened".into(), json!(false));
                s.insert("error".into(), json!("not attempted: s1 did not start"));
            }
        }
        out.push(Value::Object(s));
    }
    let second = second_opened(first_ok, out[1]["opened"] == true);
    println!(
        "aired-bakeoff shared-card: second opened: {second}; s1 xruns {} lost {}; s2 xruns {} lost {}",
        out[0]["xruns"], out[0]["lost_blocks"], out[1]["xruns"], out[1]["lost_blocks"]
    );
    m.insert("channels".into(), json!(channels));
    m.insert("device_opened".into(), out[0]["device_opened"].clone());
    m.insert("second_opened".into(), json!(second));
    m.insert("measured_seconds".into(), json!(measured));
    m.insert("interrupted".into(), json!(interrupted));
    m.insert("stations".into(), json!(out));
    let any_opened = out.iter().any(|s| s["opened"] == true);
    drop(procs);
    drop(run);
    ctx.write_for(&args.target, m)?;
    Ok(exit_ok("shared-card", any_opened))
}

// ---------------------------------------------------------------------------------------------
// probe

#[derive(clap::Args)]
pub struct ProbeArgs {
    #[command(flatten)]
    pub target: Target,
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..))]
    pub period_frames: u32,
    /// Where to write the result (exactly this file).
    #[arg(long)]
    pub out: PathBuf,
    /// Length of the whole run, from starting the output.
    #[arg(long, default_value_t = 20.0, value_parser = positive, hide = true)]
    pub seconds: f64,
    /// Where the runtime directory goes. Default: the directory of --out.
    #[arg(long)]
    pub results_dir: Option<PathBuf>,
}

/// Engines A and B and the output for `--seconds` from spawning the output. Writes whether it
/// opened, ms to the first block from an engine, xruns and lost blocks to `--out`.
pub fn probe(args: &ProbeArgs) -> Result<bool, String> {
    let out_dir = args.out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(out_dir).map_err(|e| format!("cannot create {}: {e}", out_dir.display()))?;
    let ctx = Ctx::new("probe", Some(args.results_dir.as_deref().unwrap_or(out_dir)))?;
    let run = ctx.run_dir()?;
    let st = Station::new(run.path(), "probe")?;
    let spec = args.target.spec(args.period_frames, 1);
    let total = Duration::from_secs_f64(args.seconds);
    let spawn_ns = wall_ns();
    let t0 = Instant::now();
    let mut row = measure(&st, &spec, &Engines::StandIn, &ROLES[..2], &|| total.saturating_sub(t0.elapsed()), &mut no_load);
    let taps = st.taps();
    let first_audio = taps.iter().find(|r| matches!(r.source, Source::EngineA | Source::EngineB));
    row.insert("first_audio_ms".into(), json!(first_audio.map(|r| ms_between(spawn_ns, r.wall_ns))));
    row.insert("first_block_ms".into(), json!(taps.first().map(|r| ms_between(spawn_ns, r.wall_ns))));
    row.insert("measured_seconds".into(), json!(t0.elapsed().as_secs_f64()));
    let opened = row["opened"] == true;
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "seconds": args.seconds, "notes": notes() }));
    m.extend(row);
    m.insert("pid".into(), json!(std::process::id()));
    m.insert("ended_wall_ns".into(), json!(wall_ns()));
    drop(run);
    let text = serde_json::to_string_pretty(&Value::Object(m)).map_err(|e| e.to_string())? + "\n";
    std::fs::write(&args.out, text).map_err(|e| format!("cannot write {}: {e}", args.out.display()))?;
    println!("aired-bakeoff probe: results in {}", args.out.display());
    Ok(exit_ok("probe", opened))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_min_median_max() {
        assert_eq!(stats(&[]), None);
        assert_eq!(stats(&[5.0]), Some((5.0, 5.0, 5.0)));
        assert_eq!(stats(&[30.0, 10.0, 20.0]), Some((10.0, 20.0, 30.0)));
        assert_eq!(stats(&[4.0, 1.0, 3.0, 2.0]), Some((1.0, 2.5, 4.0)));
        assert_eq!(stats(&[f64::NAN, 2.0]), Some((2.0, 2.0, 2.0)));
    }

    #[test]
    fn second_station_goes_to_three_four_when_it_can() {
        assert_eq!(second_first_channel(2), 1);
        assert_eq!(second_first_channel(3), 1);
        assert_eq!(second_first_channel(4), 3);
        assert_eq!(second_first_channel(8), 3);
    }

    #[test]
    fn second_opened_is_tri_state() {
        assert_eq!(second_opened(false, false), "not_attempted");
        assert_eq!(second_opened(false, true), "not_attempted");
        assert_eq!(second_opened(true, true), "yes");
        assert_eq!(second_opened(true, false), "no");
    }

    #[test]
    fn dropouts_content_covers_every_row() {
        // 20 rows of 120 s: 20 × 150 s + 60 s = 51 minutes.
        assert_eq!(dropouts_content_minutes(20, 120.0), 51);
        assert_eq!(dropouts_content_minutes(1, 15.0), 2);
    }

    #[test]
    fn ms_between_is_signed() {
        assert_eq!(ms_between(1_000_000, 3_500_000), 2.5);
        assert_eq!(ms_between(3_000_000, 1_000_000), -2.0);
    }

    #[test]
    fn load_report_flags_shortfalls() {
        let none = Loads::default().report();
        assert_eq!(none["load_error"], Value::Null);
        assert_eq!(none["load_cpu_threads_running"], 0);
        assert_eq!(none["load_disk_passes"], 0);
        let cpu = Loads { cpu: Some(load::cpu_with(1, false)), disk: None };
        let r = cpu.report();
        assert_eq!(r["load_cpu_threads_running"], 1);
        assert_eq!(r["load_error"], Value::Null);
    }
}
