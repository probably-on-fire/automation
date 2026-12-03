//! `aired-bakeoff`: the bake-off harness.
//!
//! `failover` acts as a watchdog over two stand-in engines (A and B), a fallback source and the
//! output process, injects one fault every `--interval-s`, and afterwards works out from the
//! output's tap file what each fault cost.
//!
//! Choices made here:
//! - The runtime directory is `<results-dir>/run-<timestamp>-<pid>` (ignored by git) and is
//!   removed when the run ends, also on error or panic.
//! - The result file is `failover-<backend>-<host-api>-<timestamp>.json`, with `default` as the
//!   host API when `--host-api` is not given, and the timestamp in UTC as `YYYYMMDDTHHMMSSZ`
//!   (no characters Windows forbids in file names). Characters other than ASCII letters,
//!   digits, `-` and `_` in the parts are replaced by `-`.
//! - A fault whose injection failed (child not running, freeze refused, ...) is not a fault:
//!   it gets no report and is listed under `injection_failures` instead.
//! - Loss after the last tap record (an output that died and never came back) is counted as
//!   `tail_lost_blocks`: the time from the last record to when the harness stopped the output,
//!   in blocks, less `TAIL_ALLOWANCE_BLOCKS` (10) for blocks the output played but had not yet
//!   written: it drains its tap queue every 50 ms (5 blocks), so 10 covers a drain plus a
//!   late tick. It is attributed like any other loss (with the stop as the revealing moment)
//!   and added to that fault's `lost_blocks`, or to `unattributed_blocks`.
//! - Start-up silence (before the engines have seen the output's first playhead) is not a
//!   fault's doing: the analysis starts at the first block played from engine A.
//! - Ctrl-C (and SIGTERM / SIGHUP on Unix) ends the run early: every child is thawed and
//!   killed, the partial results are written with `"interrupted": true`, and the exit code is 1.
//!   Loss after the last tap record up to that moment is charged to the latest fault within
//!   10 s (or left unattributed), so an interrupted run's tail may land on its last fault.
//!   A panic still thaws and kills every child (the guard's Drop). Only a hard kill of the
//!   harness itself (SIGKILL) can leave children behind.

use aired_bakeoff::analyze::{FaultEvent, FaultKind, LossReport, analyze, tail_loss};
use aired_bakeoff::faults;
use aired_bakeoff::procs::{read_events, spawn, wait_for};
use aired_output::{Source, TAP_RECORD_BYTES, TapRecord, checksum, read_taps};
use aired_ring::{ControlBlock, Geometry, ctl_path, events_path, tap_path, wall_ns};
use aired_testsource::{Signal, render_block};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const STATION: &str = "failover";
const OUTPUT: &str = "main";
/// The output and the engines run at their default rate.
const SAMPLE_RATE: u32 = 48_000;
/// Watchdog poll period.
const POLL: Duration = Duration::from_millis(20);
/// How long after noticing an exit a child is restarted.
const RESTART_AFTER: Duration = Duration::from_millis(100);
const FREEZE_ENGINE: Duration = Duration::from_secs(3);
const FREEZE_OUTPUT: Duration = Duration::from_millis(300);
/// Start-up limits: the output's first playhead, then the first block from engine A.
const WARMUP: Duration = Duration::from_secs(15);
/// Blocks the output may have played but not yet written to its tap when it is stopped.
const TAIL_ALLOWANCE_BLOCKS: u64 = 10;

const FAULT_ORDER: [FaultKind; 8] = [
    FaultKind::KillA,
    FaultKind::KillB,
    FaultKind::KillBoth,
    FaultKind::FreezeA,
    FaultKind::FreezeB,
    FaultKind::FreezeOutput,
    FaultKind::KillOutput,
    FaultKind::KillFallback,
];

/// Set by Ctrl-C / SIGTERM / SIGHUP.
static STOP: AtomicBool = AtomicBool::new(false);

fn stopping() -> bool {
    STOP.load(Ordering::SeqCst)
}

#[derive(Parser)]
#[command(about = "Aired bake-off harness")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Kill and freeze the engines, the fallback and the output on a schedule, and measure
    /// what each fault cost on air.
    Failover(FailoverArgs),
}

#[derive(clap::Args)]
struct FailoverArgs {
    #[arg(long, value_parser = ["cpal", "portaudio", "null"])]
    backend: String,
    #[arg(long)]
    host_api: Option<String>,
    /// Case-insensitive substring of the device name.
    #[arg(long)]
    device: String,
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..))]
    period_frames: u32,
    #[arg(long)]
    exclusive: bool,
    /// Length of the run; fractions allowed.
    #[arg(long, default_value_t = 12.0, value_parser = positive)]
    minutes: f64,
    /// Seconds between faults; fractions allowed.
    #[arg(long, default_value_t = 30.0, value_parser = positive)]
    interval_s: f64,
    /// Default: bakeoff-results/<hostname>.
    #[arg(long)]
    results_dir: Option<PathBuf>,
}

fn positive(s: &str) -> Result<f64, String> {
    let v: f64 = s.parse().map_err(|e| format!("{e}"))?;
    if v.is_finite() && v > 0.0 && v <= 1e6 {
        Ok(v)
    } else {
        Err(format!("{s} is not a positive number"))
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    install_stop_handlers();
    match cli.cmd {
        Cmd::Failover(args) => match failover(&args) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(e) => {
                eprintln!("aired-bakeoff failover: {e}");
                ExitCode::FAILURE
            }
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Children

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Who {
    A = 0,
    B = 1,
    Fallback = 2,
    Output = 3,
}

struct Slot {
    name: &'static str,
    bin: &'static str,
    args: Vec<String>,
    child: Option<Child>,
    frozen: bool,
    /// When the watchdog noticed the child was gone (None while it runs).
    dead_since: Option<Instant>,
    restarts: u64,
}

/// The four children. On drop every child is thawed and killed, the output first, so a
/// failure, a panic or an early stop never leaves a process behind.
struct Kids {
    slots: [Slot; 4],
}

impl Kids {
    fn new(rt: &Path, args: &FailoverArgs) -> Kids {
        let s = |v: &str| v.to_owned();
        let rt = rt.display().to_string();
        let source = |role: &str, signal: &str| {
            vec![
                s("--runtime-dir"),
                rt.clone(),
                s("--station"),
                s(STATION),
                s("--role"),
                s(role),
                s("--signal"),
                s(signal),
            ]
        };
        let mut output = vec![
            s("--runtime-dir"),
            rt.clone(),
            s("--station"),
            s(STATION),
            s("--name"),
            s(OUTPUT),
            s("--backend"),
            args.backend.clone(),
            s("--device"),
            args.device.clone(),
            s("--period-frames"),
            args.period_frames.to_string(),
        ];
        if let Some(h) = &args.host_api {
            output.extend([s("--host-api"), h.clone()]);
        }
        if args.exclusive {
            output.push(s("--exclusive"));
        }
        let slot = |name, bin, args| Slot {
            name,
            bin,
            args,
            child: None,
            frozen: false,
            dead_since: None,
            restarts: 0,
        };
        Kids {
            slots: [
                slot("engine-a", "aired-testsource", source("a", "program")),
                slot("engine-b", "aired-testsource", source("b", "program")),
                slot("fallback", "aired-testsource", source("fallback", "fallback")),
                slot("output", "aired-output", output),
            ],
        }
    }

    fn slot(&mut self, w: Who) -> &mut Slot {
        &mut self.slots[w as usize]
    }

    fn start(&mut self, w: Who) -> std::io::Result<()> {
        let s = self.slot(w);
        let child = spawn(s.bin, &s.args)
            .map_err(|e| std::io::Error::new(e.kind(), format!("starting {}: {e}", s.bin)))?;
        s.child = Some(child);
        s.frozen = false;
        s.dead_since = None;
        Ok(())
    }

    /// One watchdog pass: notices children that exited and restarts each one
    /// `RESTART_AFTER` after noticing.
    fn poll(&mut self) {
        let now = Instant::now();
        for s in &mut self.slots {
            if let Some(c) = &mut s.child {
                // try_wait does not report a stopped (frozen) child, only one that exited.
                if let Ok(Some(_)) = c.try_wait() {
                    s.child = None;
                    s.frozen = false;
                    s.dead_since = Some(now);
                }
            }
            if s.child.is_none() && s.dead_since.is_some_and(|t| now.duration_since(t) >= RESTART_AFTER) {
                match spawn(s.bin, &s.args) {
                    Ok(c) => {
                        s.child = Some(c);
                        s.dead_since = None;
                        s.restarts += 1;
                    }
                    Err(e) => {
                        eprintln!("aired-bakeoff: cannot restart {}: {e}; retrying", s.name);
                        s.dead_since = Some(now);
                    }
                }
            }
        }
    }

    /// Kills (thawing first if frozen) and reaps; the watchdog restarts it.
    fn kill(&mut self, w: Who) -> Result<(), String> {
        let s = self.slot(w);
        let Some(c) = &mut s.child else { return Err(format!("{} is not running", s.name)) };
        if s.frozen {
            let _ = faults::thaw(c.id());
            s.frozen = false;
        }
        faults::kill(c);
        Ok(())
    }

    fn freeze(&mut self, w: Who) -> Result<(), String> {
        let s = self.slot(w);
        let Some(c) = &mut s.child else { return Err(format!("{} is not running", s.name)) };
        if s.frozen {
            return Err(format!("{} is already frozen", s.name));
        }
        if !matches!(c.try_wait(), Ok(None)) {
            return Err(format!("{} has exited", s.name));
        }
        faults::freeze(c.id()).map_err(|e| format!("freezing {}: {e}", s.name))?;
        s.frozen = true;
        Ok(())
    }

    /// Thaws `w` if it is still the frozen child (one that died meanwhile is left alone: its
    /// pid is not ours to signal any more).
    fn thaw(&mut self, w: Who) {
        let s = self.slot(w);
        if !s.frozen {
            return;
        }
        s.frozen = false;
        if let Some(c) = &mut s.child {
            if matches!(c.try_wait(), Ok(None)) {
                if let Err(e) = faults::thaw(c.id()) {
                    eprintln!("aired-bakeoff: thawing {}: {e}", s.name);
                }
            }
        }
    }

    /// Thaws and kills every child, the output first (so it plays no engine-less tail).
    fn stop_all(&mut self) {
        for w in [Who::Output, Who::A, Who::B, Who::Fallback] {
            let s = self.slot(w);
            s.dead_since = None;
            if let Some(mut c) = s.child.take() {
                if s.frozen {
                    let _ = faults::thaw(c.id());
                    s.frozen = false;
                }
                faults::kill(&mut c);
            }
        }
    }

    fn running(&mut self, w: Who) -> bool {
        self.slot(w).child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }
}

impl Drop for Kids {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// Removes the runtime directory on drop. Declared before `Kids` so the children are gone
/// (and their files closed) before the directory goes.
struct RunDir(PathBuf);

impl Drop for RunDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("aired-bakeoff: cannot remove {}: {e}", self.0.display());
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The failover run

#[derive(Default, Clone, Copy)]
struct Totals {
    faults: u64,
    lost_blocks: u64,
    fallback_blocks: u64,
    mismatched_blocks: u64,
    out_of_order_blocks: u64,
}

fn kind_name(k: FaultKind) -> String {
    serde_json::to_value(k).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| format!("{k:?}"))
}

/// Sleeps one poll period, then runs the watchdog.
fn tick(kids: &mut Kids) {
    std::thread::sleep(POLL);
    kids.poll();
}

/// Runs the whole failover test. Ok(true): completed; Ok(false): interrupted (results still
/// written); Err: could not run.
fn failover(args: &FailoverArgs) -> Result<bool, String> {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let results = args.results_dir.clone().unwrap_or_else(|| Path::new("bakeoff-results").join(file_part(&host)));
    std::fs::create_dir_all(&results).map_err(|e| format!("cannot create {}: {e}", results.display()))?;
    let started_ns = wall_ns();
    let stamp = timestamp(started_ns);
    let rt = results.join(format!("run-{stamp}-{}", std::process::id()));
    std::fs::create_dir_all(&rt).map_err(|e| format!("cannot create {}: {e}", rt.display()))?;
    let run_dir = RunDir(rt.clone());
    let mut kids = Kids::new(&rt, args);
    let to_err = |e: aired_ring::RingError| e.to_string();
    let ctl = ctl_path(&rt, STATION, OUTPUT).map_err(to_err)?;
    let tap = tap_path(&rt, STATION, OUTPUT).map_err(to_err)?;
    let events = events_path(&rt, STATION, OUTPUT).map_err(to_err)?;
    let taps_now = || read_taps(&std::fs::read(&tap).unwrap_or_default());
    let event_kinds = || {
        read_events(&events).iter().map(|e| e["kind"].as_str().unwrap_or("?").to_owned()).collect::<Vec<_>>()
    };

    // Start-up: the output first, so the engines find its playhead on their first look.
    kids.start(Who::Output).map_err(|e| e.to_string())?;
    let published = wait_for(
        || {
            kids.poll();
            stopping() || ControlBlock::open(&ctl).ok().and_then(|c| c.snapshot()).is_some()
        },
        WARMUP,
    );
    if !published {
        return Err(format!("the output never started playing; its events: {:?}", event_kinds()));
    }
    for w in [Who::A, Who::B, Who::Fallback] {
        kids.start(w).map_err(|e| e.to_string())?;
    }
    let playing = wait_for(
        || {
            kids.poll();
            stopping() || taps_now().iter().any(|r| r.source == Source::EngineA)
        },
        WARMUP,
    );
    if !playing {
        return Err(format!("the output never played engine A; its events: {:?}", event_kinds()));
    }
    println!("aired-bakeoff failover: playing; {} min, a fault every {} s", args.minutes, args.interval_s);

    // The run: watchdog every 20 ms, a fault every interval, thaws when due.
    let t0 = Instant::now();
    let duration = Duration::from_secs_f64(args.minutes * 60.0);
    let interval = Duration::from_secs_f64(args.interval_s);
    let mut fault_events: Vec<FaultEvent> = Vec::new();
    let mut injection_failures: Vec<Value> = Vec::new();
    let mut thaws: Vec<(Who, Instant)> = Vec::new();
    let mut next: u32 = 1;
    while !stopping() && t0.elapsed() < duration {
        let now = Instant::now();
        thaws.retain(|&(w, at)| {
            if now >= at {
                kids.thaw(w);
                false
            } else {
                true
            }
        });
        let due = interval.checked_mul(next).unwrap_or(Duration::MAX);
        if due < duration && t0.elapsed() >= due {
            let kind = FAULT_ORDER[(next as usize - 1) % FAULT_ORDER.len()];
            next = next.saturating_add(1);
            let wall = wall_ns();
            let res = inject(&mut kids, kind, &mut thaws);
            println!("aired-bakeoff failover: {} at +{:.1} s", kind_name(kind), t0.elapsed().as_secs_f64());
            match res {
                Ok(()) => fault_events.push(FaultEvent { kind, wall_ns: wall }),
                Err(e) => {
                    eprintln!("aired-bakeoff: {} not injected: {e}", kind_name(kind));
                    injection_failures.push(json!({ "kind": kind, "wall_ns": wall, "error": e }));
                }
            }
        }
        tick(&mut kids);
    }
    let interrupted = stopping();
    let output_ran_to_end = kids.running(Who::Output);
    let restarts: BTreeMap<&str, u64> = kids.slots.iter().map(|s| (s.name, s.restarts)).collect();
    // Output first, so the tap ends with program, not with an engine-less tail.
    let stop_wall_ns = wall_ns();
    kids.stop_all();
    let ended_ns = wall_ns();

    // Analysis.
    let tap_bytes = std::fs::read(&tap).unwrap_or_default();
    let all = read_taps(&tap_bytes);
    let first = all.iter().position(|r| r.source == Source::EngineA).unwrap_or(all.len());
    let taps: &[TapRecord] = &all[first..];
    let g = Geometry::program(SAMPLE_RATE);
    let buf = RefCell::new(vec![0.0f32; g.block_samples()]);
    let expected = |index: u64| {
        let mut b = buf.borrow_mut();
        render_block(Signal::Program, index, g, &mut b);
        checksum(&b)
    };
    let (mut reports, mut unattributed) = analyze(taps, &fault_events, &expected);
    let (tail_lost, tail_owner) = tail_loss(taps, &fault_events, stop_wall_ns, TAIL_ALLOWANCE_BLOCKS);
    match tail_owner {
        Some(i) => reports[i].lost_blocks += tail_lost,
        None => unattributed += tail_lost,
    }
    let mut totals: BTreeMap<String, Totals> = FAULT_ORDER.iter().map(|&k| (kind_name(k), Totals::default())).collect();
    for r in &reports {
        let t = totals.entry(kind_name(r.kind)).or_default();
        t.faults += 1;
        t.lost_blocks += r.lost_blocks;
        t.fallback_blocks += r.fallback_blocks;
        t.mismatched_blocks += r.mismatched_blocks;
        t.out_of_order_blocks += r.out_of_order_blocks;
    }
    let all_events = read_events(&events);
    let mut event_counts: BTreeMap<String, u64> = BTreeMap::new();
    for e in &all_events {
        *event_counts.entry(e["kind"].as_str().unwrap_or("?").to_owned()).or_default() += 1;
    }
    let opened = all_events
        .iter()
        .find(|e| e["kind"] == "opened")
        .and_then(|e| e["detail"].as_str())
        .and_then(|d| serde_json::from_str::<Value>(d).ok());

    let result = json!({
        "test": "failover",
        "host": host,
        "started_wall_ns": started_ns,
        "ended_wall_ns": ended_ns,
        "interrupted": interrupted,
        "device": args.device,
        "device_opened": opened,
        "settings": {
            "backend": args.backend,
            "host_api": args.host_api,
            "period_frames": args.period_frames,
            "exclusive": args.exclusive,
            "sample_rate": SAMPLE_RATE,
            "minutes": args.minutes,
            "interval_s": args.interval_s,
            "freeze_engine_ms": FREEZE_ENGINE.as_millis() as u64,
            "freeze_output_ms": FREEZE_OUTPUT.as_millis() as u64,
            "restart_after_ms": RESTART_AFTER.as_millis() as u64,
        },
        "reports": reports,
        "totals": totals.iter().map(|(k, t)| (k.clone(), json!({
            "faults": t.faults,
            "lost_blocks": t.lost_blocks,
            "fallback_blocks": t.fallback_blocks,
            "mismatched_blocks": t.mismatched_blocks,
            "out_of_order_blocks": t.out_of_order_blocks,
        }))).collect::<serde_json::Map<_, _>>(),
        "unattributed_blocks": unattributed,
        "tail_lost_blocks": tail_lost,
        "tail_lost_owner": tail_owner.map(|i| json!({ "kind": fault_events[i].kind, "wall_ns": fault_events[i].wall_ns })),
        "tail_allowance_blocks": TAIL_ALLOWANCE_BLOCKS,
        "output_stopped_wall_ns": stop_wall_ns,
        "tap_records": all.len(),
        "tap_records_in_file": tap_bytes.len() / TAP_RECORD_BYTES,
        "tap_records_analysed": taps.len(),
        "event_counts": event_counts,
        "restarts": restarts,
        "injection_failures": injection_failures,
        "output_running_at_end": output_ran_to_end,
    });
    let host_api = args.host_api.as_deref().map_or_else(|| "default".to_owned(), file_part);
    let out = results.join(format!("failover-{}-{host_api}-{stamp}.json", file_part(&args.backend)));
    let text = serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?;
    std::fs::write(&out, text + "\n").map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    drop(kids);
    drop(run_dir);

    print_summary(&reports, &totals, unattributed, tail_lost);
    if all.len() != tap_bytes.len() / TAP_RECORD_BYTES {
        println!(
            "WARNING: the tap holds {} records but only {} parsed (corrupt record)",
            tap_bytes.len() / TAP_RECORD_BYTES,
            all.len()
        );
    }
    println!("aired-bakeoff failover: results in {}", out.display());
    Ok(!interrupted)
}

fn inject(kids: &mut Kids, kind: FaultKind, thaws: &mut Vec<(Who, Instant)>) -> Result<(), String> {
    let now = Instant::now();
    match kind {
        FaultKind::KillA => kids.kill(Who::A),
        FaultKind::KillB => kids.kill(Who::B),
        FaultKind::KillBoth => {
            let a = kids.kill(Who::A);
            let b = kids.kill(Who::B);
            a.and(b)
        }
        FaultKind::KillOutput => kids.kill(Who::Output),
        FaultKind::KillFallback => kids.kill(Who::Fallback),
        FaultKind::FreezeA | FaultKind::FreezeB | FaultKind::FreezeOutput => {
            let (w, d) = match kind {
                FaultKind::FreezeA => (Who::A, FREEZE_ENGINE),
                FaultKind::FreezeB => (Who::B, FREEZE_ENGINE),
                _ => (Who::Output, FREEZE_OUTPUT),
            };
            kids.freeze(w)?;
            thaws.push((w, now + d));
            Ok(())
        }
    }
}

fn print_summary(reports: &[LossReport], totals: &BTreeMap<String, Totals>, unattributed: u64, tail: u64) {
    println!(
        "{:<14} {:>6} {:>6} {:>9} {:>11} {:>13}",
        "fault", "count", "lost", "fallback", "mismatched", "out-of-order"
    );
    for k in FAULT_ORDER {
        let name = kind_name(k);
        let t = totals.get(&name).copied().unwrap_or_default();
        println!(
            "{:<14} {:>6} {:>6} {:>9} {:>11} {:>13}",
            name, t.faults, t.lost_blocks, t.fallback_blocks, t.mismatched_blocks, t.out_of_order_blocks
        );
    }
    let worst = reports.iter().map(|r| r.lost_blocks).max().unwrap_or(0);
    println!(
        "unattributed blocks: {unattributed}; lost after the last tap record: {tail}; worst single fault: {worst} blocks lost"
    );
}

/// Keeps ASCII letters, digits, `-` and `_`; anything else becomes `-`.
fn file_part(s: &str) -> String {
    let p: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    if p.is_empty() { "unknown".to_owned() } else { p }
}

/// UTC `YYYYMMDDTHHMMSSZ` for nanoseconds since the Unix epoch.
fn timestamp(ns: u64) -> String {
    let secs = ns / 1_000_000_000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", rem / 3_600, rem / 60 % 60, rem % 60)
}

#[cfg(unix)]
fn install_stop_handlers() {
    extern "C" fn on_signal(_sig: libc::c_int) {
        // Async-signal-safe: a single atomic store.
        STOP.store(true, Ordering::SeqCst);
    }
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: an all-zero sigaction is a valid value (no flags, default mask) that we then
        // fill in; sigemptyset initialises the mask it is given; the handler only stores to a
        // static atomic and lives for the whole program.
        let rc = unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESTART;
            libc::sigaction(sig, &sa, std::ptr::null_mut())
        };
        if rc != 0 {
            eprintln!("aired-bakeoff: cannot install handler for signal {sig}");
        }
    }
}

#[cfg(windows)]
fn install_stop_handlers() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::core::BOOL;
    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> BOOL {
        STOP.store(true, Ordering::SeqCst);
        BOOL(1)
    }
    // SAFETY: registers a handler that only stores to a static atomic and lives for the whole
    // program.
    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) } {
        eprintln!("aired-bakeoff: cannot install the Ctrl-C handler: {e}");
    }
}

#[cfg(not(any(unix, windows)))]
fn install_stop_handlers() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_is_utc_and_file_name_safe() {
        assert_eq!(timestamp(0), "19700101T000000Z");
        // 2026-12-03 14:25:01 UTC.
        assert_eq!(timestamp(1_796_307_901_000_000_000), "20261203T142501Z");
        assert_eq!(timestamp(951_782_400_000_000_000), "20000229T000000Z");
    }

    #[test]
    fn file_part_replaces_odd_characters() {
        assert_eq!(file_part("ASIO"), "ASIO");
        assert_eq!(file_part("Windows WASAPI"), "Windows-WASAPI");
        assert_eq!(file_part("a/b:c*"), "a-b-c-");
        assert_eq!(file_part(""), "unknown");
    }
}
