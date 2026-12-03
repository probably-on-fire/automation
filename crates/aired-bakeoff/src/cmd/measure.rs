//! The non-interactive measurements: `open-time`, `dropouts`, `shared-card` and `probe`.
//!
//! Choices made here:
//! - Each run (an open-time run, a dropouts period × load, a probe) gets its own runtime
//!   directory inside `<results-dir>/run-<timestamp>-<pid>`, which is removed at the end.
//! - Stations run with the output started first, then engines A, B and the fallback (probe: A
//!   and B only, as the brief says), like a real station. Loss is counted from the first block
//!   played from engine A to when the harness stopped the output, by `analyze`'s rules,
//!   including loss after the last tap record (`tail_lost_blocks`, already in `lost_blocks`).
//! - `xruns` counts xruns from when the station was playing to the end of the measurement;
//!   `xruns_at_start` those reported while it was starting.
//! - Load (dropouts) starts once the station is playing and stops before the next row.

use super::failover::positive;
use super::{Ctx, ResultsArg, Target, stopping};
use aired_bakeoff::load;
use aired_bakeoff::procs::wait_for;
use aired_bakeoff::station::{Procs, Station, WARMUP, latency_ms, played, sleep_unless};
use aired_output::Source;
use aired_ring::wall_ns;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

const ENGINES: [(&str, &str); 3] = [("a", "program"), ("b", "program"), ("fallback", "fallback")];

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

/// A station's figures once it has been stopped at `stop_ns`.
fn figures(st: &Station, stop_ns: u64, xruns_at_start: u64, running_at_end: bool) -> Map<String, Value> {
    let opened = st.opened();
    let p = played(&st.taps(), stop_ns);
    let mut m = Map::new();
    m.insert("opened".into(), json!(opened.is_some()));
    m.insert("latency_ms".into(), json!(opened.as_ref().and_then(latency_ms)));
    m.insert("device_opened".into(), opened.unwrap_or(Value::Null));
    m.insert("xruns".into(), json!(st.xruns().saturating_sub(xruns_at_start)));
    m.insert("xruns_at_start".into(), json!(xruns_at_start));
    if let Value::Object(p) = json!(p) {
        m.extend(p);
    }
    m.insert("output_running_at_end".into(), json!(running_at_end));
    m
}

/// Starts `st`, runs it for `seconds` while `during` holds whatever it returned (load), stops
/// it and returns its figures, with `error` set if it never played.
fn measure(
    st: &Station,
    spec: &aired_bakeoff::station::OutputSpec,
    engines: &[(&str, &str)],
    seconds: f64,
    during: &mut dyn FnMut() -> Result<Box<dyn std::any::Any>, String>,
) -> Map<String, Value> {
    let mut procs = Procs::new();
    let started = st.start(&mut procs, spec, engines, &stopping);
    let x0 = st.xruns();
    let mut error = started.err();
    if error.is_none() {
        match during() {
            Ok(guard) => {
                sleep_unless(Duration::from_secs_f64(seconds), &stopping);
                drop(guard);
            }
            Err(e) => error = Some(e),
        }
    }
    let running = procs.running(&format!("{}-output", st.name));
    let stop_ns = wall_ns();
    procs.stop_all();
    let mut m = figures(st, stop_ns, x0, running);
    if error.is_none() && m["program_played"] != true {
        error = Some(format!("engine A was never played; events: {:?}", st.event_kinds()));
    }
    m.insert("error".into(), json!(error));
    m
}

fn no_load() -> Result<Box<dyn std::any::Any>, String> {
    Ok(Box::new(()))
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

/// Per run: the output alone (no engines; silence is still a played block), timed from just
/// before it is spawned to the wall time of its first tap record.
pub fn open_time(args: &OpenTimeArgs) -> Result<bool, String> {
    let ctx = Ctx::new("open-time", args.results.results_dir.as_deref())?;
    let run = ctx.run_dir()?;
    let spec = args.target.spec(args.period_frames, 1);
    let mut runs: Vec<Value> = Vec::new();
    let mut times: Vec<f64> = Vec::new();
    let mut first_opened = Value::Null;
    for i in 1..=args.runs {
        if stopping() {
            break;
        }
        let rt = run.sub(&format!("r{i}"))?;
        let st = Station::new(&rt, "open-time")?;
        let mut procs = Procs::new();
        let spawn_ns = wall_ns();
        procs.start("open-time-output", "aired-output", &spec.args(&rt, &st.name))?;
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
        procs.stop_all();
        let opened = st.opened();
        if first_opened.is_null() {
            if let Some(o) = &opened {
                first_opened = o.clone();
            }
        }
        let ms = first.map(|f| ms_between(spawn_ns, f));
        let error = match (ms, exited) {
            (Some(_), _) => None,
            (None, true) => Some(format!("the output exited; events: {:?}", st.event_kinds())),
            (None, false) if stopping() => Some("interrupted".to_owned()),
            (None, false) => Some(format!("no block played within {} s; events: {:?}", WARMUP.as_secs(), st.event_kinds())),
        };
        match ms {
            Some(ms) => {
                times.push(ms);
                println!("aired-bakeoff open-time: run {i}: {ms:.1} ms");
            }
            None => println!("aired-bakeoff open-time: run {i}: {}", error.as_deref().unwrap_or("?")),
        }
        runs.push(json!({
            "run": i,
            "opened": opened.is_some(),
            "first_block_ms": ms,
            "latency_ms": opened.as_ref().and_then(latency_ms),
            "error": error,
        }));
    }
    let s = stats(&times);
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "runs": args.runs }));
    m.insert("device_opened".into(), first_opened);
    m.insert("runs_requested".into(), json!(args.runs));
    m.insert("runs_opened".into(), json!(times.len()));
    m.insert("min_ms".into(), json!(s.map(|x| x.0)));
    m.insert("median_ms".into(), json!(s.map(|x| x.1)));
    m.insert("max_ms".into(), json!(s.map(|x| x.2)));
    m.insert("runs".into(), json!(runs));
    drop(run);
    ctx.write_for(&args.target, m)?;
    if let Some((min, med, max)) = s {
        println!("aired-bakeoff open-time: min {min:.1} ms, median {med:.1} ms, max {max:.1} ms");
    }
    Ok(!stopping())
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
    /// Size of the disk load's file in MB. Default: AIRED_LOAD_DISK_MB, else 1024.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub load_disk_mb: Option<u64>,
    #[command(flatten)]
    pub results: ResultsArg,
}

pub fn dropouts(args: &DropoutsArgs) -> Result<bool, String> {
    let ctx = Ctx::new("dropouts", args.results.results_dir.as_deref())?;
    let run = ctx.run_dir()?;
    let cpu_threads = args.load_cpu_threads.map_or_else(load::cpu_threads_setting, |n| n as usize);
    let disk_mb = args.load_disk_mb.unwrap_or_else(load::disk_mb_setting);
    let mut rows: Vec<Value> = Vec::new();
    'outer: for &period in &args.periods {
        for &ld in &args.load {
            if stopping() {
                break 'outer;
            }
            println!("aired-bakeoff dropouts: period {period}, load {} for {} s", ld.name(), args.seconds);
            let rt = run.sub(&format!("p{period}-{}", ld.name()))?;
            let st = Station::new(&rt, "dropouts")?;
            let spec = args.target.spec(period, 1);
            let mut start_load = || -> Result<Box<dyn std::any::Any>, String> {
                let cpu = matches!(ld, Load::Cpu | Load::Both).then(|| load::cpu_with(cpu_threads));
                let disk = match ld {
                    Load::Disk | Load::Both => {
                        Some(load::disk_with(&rt, disk_mb).map_err(|e| format!("starting the disk load: {e}"))?)
                    }
                    _ => None,
                };
                Ok(Box::new((cpu, disk)))
            };
            let mut row = Map::new();
            row.insert("period_frames".into(), json!(period));
            row.insert("load".into(), json!(ld.name()));
            row.extend(measure(&st, &spec, &ENGINES, args.seconds, &mut start_load));
            println!(
                "aired-bakeoff dropouts: period {period}, load {}: xruns {}, lost {}, latency {} ms{}",
                ld.name(),
                row["xruns"],
                row["lost_blocks"],
                row["latency_ms"],
                row["error"].as_str().map(|e| format!(" ({e})")).unwrap_or_default()
            );
            rows.push(Value::Object(row));
        }
    }
    let mut m = ctx.header(
        &args.target,
        json!({
            "periods": args.periods,
            "seconds": args.seconds,
            "loads": args.load.iter().map(|l| l.name()).collect::<Vec<_>>(),
            "load_cpu_threads": cpu_threads,
            "load_disk_mb": disk_mb,
        }),
    );
    m.insert("device_opened".into(), rows.iter().find_map(|r| r.get("device_opened").filter(|v| v.is_object()).cloned()).unwrap_or(Value::Null));
    m.insert("rows".into(), json!(rows));
    drop(run);
    ctx.write_for(&args.target, m)?;
    Ok(!stopping())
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

pub fn shared_card(args: &SharedCardArgs) -> Result<bool, String> {
    let ctx = Ctx::new("shared-card", args.results.results_dir.as_deref())?;
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "seconds": args.seconds }));
    let info = match args.target.device_info() {
        Ok(i) => i,
        Err(e) => {
            m.insert("error".into(), json!(e));
            ctx.write_for(&args.target, m)?;
            return Err(e);
        }
    };
    let channels = info.max_output_channels;
    let run = ctx.run_dir()?;
    let stations = [(Station::new(run.path(), "s1")?, 1u16), (Station::new(run.path(), "s2")?, second_first_channel(channels))];
    let mut procs = Procs::new();
    let mut errors: Vec<Option<String>> = Vec::new();
    let mut x0 = Vec::new();
    for (st, first) in &stations {
        println!("aired-bakeoff shared-card: starting {} on outputs {}–{}", st.name, first, first + 1);
        let r = st.start(&mut procs, &args.target.spec(args.period_frames, *first), &ENGINES, &stopping);
        if let Err(e) = &r {
            eprintln!("aired-bakeoff shared-card: {}: {e}", st.name);
        }
        errors.push(r.err());
        x0.push(st.xruns());
    }
    // Both up (or the second failed): run, unless the first never played.
    if errors[0].is_none() {
        sleep_unless(Duration::from_secs_f64(args.seconds), &stopping);
    }
    let running: Vec<bool> = stations.iter().map(|(st, _)| procs.running(&format!("{}-output", st.name))).collect();
    let stop_ns = wall_ns();
    procs.stop_all();
    let mut out: Vec<Value> = Vec::new();
    for (i, (st, first)) in stations.iter().enumerate() {
        let mut s = Map::new();
        s.insert("station".into(), json!(st.name));
        s.insert("first_channel".into(), json!(first));
        s.insert("outputs".into(), json!(format!("{}–{}", first, first + 1)));
        s.extend(figures(st, stop_ns, x0[i], running[i]));
        s.insert("error".into(), json!(errors[i]));
        out.push(Value::Object(s));
    }
    let second_opened = out[1]["opened"] == true;
    println!(
        "aired-bakeoff shared-card: second opened: {second_opened}; s1 xruns {} lost {}; s2 xruns {} lost {}",
        out[0]["xruns"], out[0]["lost_blocks"], out[1]["xruns"], out[1]["lost_blocks"]
    );
    m.insert("channels".into(), json!(channels));
    m.insert("device_opened".into(), out[0]["device_opened"].clone());
    m.insert("second_opened".into(), json!(second_opened));
    m.insert("stations".into(), json!(out));
    drop(procs);
    drop(run);
    ctx.write_for(&args.target, m)?;
    Ok(!stopping())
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
    let t0 = std::time::Instant::now();
    let mut row = measure(&st, &spec, &ENGINES[..2], 0.0, &mut || {
        sleep_unless(total.saturating_sub(t0.elapsed()), &stopping);
        no_load()
    });
    let taps = st.taps();
    let first_audio = taps.iter().find(|r| matches!(r.source, Source::EngineA | Source::EngineB));
    row.insert("first_audio_ms".into(), json!(first_audio.map(|r| ms_between(spawn_ns, r.wall_ns))));
    row.insert("first_block_ms".into(), json!(taps.first().map(|r| ms_between(spawn_ns, r.wall_ns))));
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "seconds": args.seconds }));
    m.extend(row);
    m.insert("pid".into(), json!(std::process::id()));
    m.insert("ended_wall_ns".into(), json!(wall_ns()));
    m.insert("interrupted".into(), json!(stopping()));
    drop(run);
    let text = serde_json::to_string_pretty(&Value::Object(m)).map_err(|e| e.to_string())? + "\n";
    std::fs::write(&args.out, text).map_err(|e| format!("cannot write {}: {e}", args.out.display()))?;
    println!("aired-bakeoff probe: results in {}", args.out.display());
    Ok(!stopping())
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
    fn ms_between_is_signed() {
        assert_eq!(ms_between(1_000_000, 3_500_000), 2.5);
        assert_eq!(ms_between(3_000_000, 1_000_000), -2.0);
    }
}
