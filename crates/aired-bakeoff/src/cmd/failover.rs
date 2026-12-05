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
//!   in blocks, less `TAIL_ALLOWANCE_BLOCKS` (30) for blocks the output played but had not yet
//!   written to its tap (it drains its tap queue every 50 ms, 5 blocks; 30 also covers a late
//!   drain and the polite stop). The allowance only ever forgives tail loss: an output that
//!   died within 300 ms of the stop is not counted. It is attributed like any other loss (with
//!   the stop as the revealing moment) and added to that fault's `lost_blocks`, or to
//!   `unattributed_blocks`.
//! - Start-up silence (before the engines have seen the output's first playhead) is not a
//!   fault's doing: the analysis starts at the first block played from engine A.
//! - Stalls (time the output fell behind real time, counted cumulatively: while frozen, while a
//!   restarted output opens its device, or a little at every step) are counted as
//!   `stalled_blocks` per fault, forgiving `stall_slack_ns(period_frames)`. `off_air_ms` is the
//!   time with nothing on air, each moment once (stalled time plus the air time lost blocks
//!   took, tail included); lost + stalled is not, as it counts a freeze and the catch-up burst
//!   after it twice. Each fault also gets `max_callback_gap_ms`, and the run `timing` (longest
//!   gap, blocks played per second).
//! - The "kill output" figure is made of: the harness noticing the exit (up to one 20 ms poll),
//!   its fixed 100 ms restart delay, the new process starting and opening the device, and up to
//!   50 ms of blocks the killed output had played but not yet written to its tap (they count as
//!   lost). Only the open part belongs to the backend.
//! - A run of `--minutes` M with `--interval-s` I injects ceil(M × 60 / I) − 1 faults (none at
//!   the very end), cycling through the 8 kinds; a 12-minute run at 30 s gives 23, so the last
//!   kind (kill fallback) runs twice, not three times. At 30 s, a run of 3 minutes or less never
//!   reaches the output faults, and one of 4 minutes or less never reaches kill fallback.
//! - Ctrl-C (and SIGTERM / SIGHUP on Unix) ends the run early: every child is thawed and
//!   killed, the partial results are written with `"interrupted": true`, and the exit code is 1.
//!   Loss after the last tap record up to that moment is charged to the latest fault within
//!   10 s (or left unattributed), so an interrupted run's tail may land on its last fault.
//!   A panic still thaws and kills every child (the guard's Drop). Only a hard kill of the
//!   harness itself (SIGKILL) can leave children behind.
//! - `--engines real` runs `aired-engine` A and B and `aired-fallback` over content generated
//!   into the run directory (`--content-minutes`, default 15; the log starts 30 s after the
//!   content is begun, and the run starts when engine A first plays). After the run the
//!   fault-free reference is rendered with `aired-render --checksums` (with the skip list the
//!   run left), and every engine block is judged against it: one that differs, or that the
//!   reference has no audio for, is mismatched; a fallback block where the reference has no
//!   audio either is `gap_fallback_blocks` (the right thing on air; not lost, not off air).
//!   `run_counts` are the whole run's figures, whatever the faults. A real run also records
//!   the engines' events, stand-ins, crash records and skips. After Ctrl-C the reference is not
//!   rendered (`reference_error` says so) and every engine block counts as mismatched.
//!   Every run records each child process's life (`processes`: when it was started, when the
//!   watchdog saw it exit).
//! - A real-engine run that does not back the proof's claim fails (exit 1, `error`, and the
//!   list `failures`; the rules are in `aired_bakeoff::proof`). The claim is for engine faults:
//!   every engine block equal to the reference (and at least one matched); no fallback block
//!   outside the planted hole except while both engines were down (`engines_down`: from when
//!   both had died until one was back on air with a block it wrote after its restart),
//!   judged over the whole run, not per fault (except fallback at the edge where an output
//!   resuming after an output fault catches up with what the writers had ready:
//!   `run_counts.fallback_at_output_resume`, that output fault's cost, reported and not judged;
//!   see `proof::output_resume_edge`); gap fallback no more than the hole; no block
//!   lost or out of order and no time off air except what an output fault owns
//!   (`engine_fault_loss`; killing or freezing the output is off air by design for the time
//!   it takes to restart or thaw, reported per fault as before); no skip. With
//!   `--test-crash-item`: exactly one skip, of the crash item, and both engines running and
//!   writing ahead of the playhead at the end (`engine_lead_blocks_at_end`); `crash_item`
//!   reports each engine's crash cycles on it and how long both were down. The run also
//!   records `run_counts.fallback_outside_engines_down`, the first 100 fallback records
//!   (`fallback_records`) and the first 100 outside the down time with the latest fault
//!   before each (`fallback_outside_engines_down_records`), and keeps the tap and the
//!   reference checksums in `<results-dir>/artefacts/<result name>/`. Each process's life in
//!   `processes` carries `last_alive_wall_ns`: the last watchdog pass that found it running,
//!   or the moment the harness killed it.
//! - The run ends with a polite stop: the output first, then the engines and the fallback
//!   player, each given 2 s to exit before it is killed (an engine stopped politely clears its
//!   in-flight record, so the teardown never reads as a crash). Fault kills stay hard kills.
//! - Dead children are restarted 100 ms after the watchdog notices, as always. Only a crash loop
//!   backs off: a child that exits within 5 s of its start waits 250 ms, doubling for each
//!   further such exit up to 2 s; 5 s up resets it. The back-off does not know why a child
//!   exited, so deliberate kills of one child less than 5 s apart (`--interval-s` under 5 with
//!   one kind, or a kind repeating within 5 s) back off too; at the default 30 s it never does. A child restarted 200 times is left dead
//!   and the run fails (`restart_cap_reached`). `restarts` counts each child's restarts.
//! - `--faults` picks which kinds to cycle through (default all eight, in the order below).
//!   The hidden `--test-crash-item` makes both real engines abort on the content's crasher item
//!   (`--test-abort-on-item`); the watchdog restarts them like any dead child.

use super::{EnginesArg, EnginesOpts, stopping};
use aired_bakeoff::analyze::{
    FaultEvent, FaultKind, LossReport, Reference, analyze, analyze_counts, count, engine_blocks_matched, gap_fallback_blocks, stall_slack_ns, tail_loss, timing,
};
use aired_bakeoff::content;
use aired_bakeoff::faults;
use aired_bakeoff::procs::{read_events, spawn, wait_for};
use aired_bakeoff::proof::{self, DownTime, Life};
use aired_bakeoff::results::{self, timestamp};
use aired_bakeoff::station::{
    self, Engines, NOTES, OutputSpec, RunDir, SAMPLE_RATE, TAIL_ALLOWANCE_BLOCKS, WARMUP, device_warning, xruns_total,
};
use aired_output::{Source, TAP_RECORD_BYTES, TapRecord, read_taps};
use aired_ring::{BlockSource, ControlBlock, Geometry, RingReader, Role, ctl_path, events_path, ring_path, tap_path, wall_ns};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Child;
use std::time::{Duration, Instant};

const STATION: &str = "failover";
const OUTPUT: &str = "main";
/// Watchdog poll period.
const POLL: Duration = Duration::from_millis(20);
/// How long after noticing an exit a child that had been up for at least `STABLE_LIFE` is
/// restarted (the ordinary case: one fault). Unchanged since the first results, so the "kill
/// output" figure stays comparable.
const RESTART_AFTER: Duration = Duration::from_millis(100);
/// A crash loop (exits within `STABLE_LIFE` of the start) backs off: 250 ms, doubling to 2 s.
const CRASH_LOOP_AFTER: Duration = Duration::from_millis(250);
const RESTART_AFTER_MAX: Duration = Duration::from_secs(2);
/// A process that exits sooner than this after its start is in a crash loop; one that stays up
/// this long resets the back-off.
const STABLE_LIFE: Duration = Duration::from_secs(5);
/// Restarts of one child per run; after that it is left dead and the run fails.
const RESTART_CAP: u64 = 200;
/// Fallback records (outside the hole) listed in a result, so a stray one can be found.
const FALLBACK_LISTED: usize = 100;

/// The wait before restarting a child whose last `fast_exits` exits in a row each came within
/// [`STABLE_LIFE`] of its start: none, [`RESTART_AFTER`]; else 250 ms doubling to 2 s.
fn restart_delay(fast_exits: u32) -> Duration {
    if fast_exits == 0 {
        return RESTART_AFTER;
    }
    let doublings = (fast_exits - 1).min(16);
    (CRASH_LOOP_AFTER * (1u32 << doublings)).min(RESTART_AFTER_MAX)
}

/// `fast_exits` after an exit `lived` after its start.
fn after_exit(fast_exits: u32, lived: Duration) -> u32 {
    if lived < STABLE_LIFE { fast_exits.saturating_add(1) } else { 0 }
}
const FREEZE_ENGINE: Duration = Duration::from_secs(3);
const FREEZE_OUTPUT: Duration = Duration::from_millis(300);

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

#[derive(clap::Args)]
pub struct FailoverArgs {
    #[arg(long, value_parser = ["cpal", "portaudio", "null"])]
    pub backend: String,
    #[arg(long)]
    pub host_api: Option<String>,
    /// Device name: an exact case-insensitive match wins, else the first name containing it.
    #[arg(long)]
    pub device: String,
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..))]
    pub period_frames: u32,
    #[arg(long)]
    pub exclusive: bool,
    /// Length of the run; fractions allowed.
    #[arg(long, default_value_t = 12.0, value_parser = positive)]
    pub minutes: f64,
    /// Seconds between faults; fractions allowed.
    #[arg(long, default_value_t = 30.0, value_parser = positive)]
    pub interval_s: f64,
    /// Default: bakeoff-results/<hostname>.
    #[arg(long)]
    pub results_dir: Option<std::path::PathBuf>,
    /// Fault kinds to cycle through, e.g. kill-a,freeze-b. Default: all eight.
    #[arg(long, value_delimiter = ',', value_parser = parse_fault)]
    pub faults: Vec<FaultKind>,
    #[command(flatten)]
    pub engines: EnginesOpts,
    /// TEST ONLY (real engines): both engines abort when they start decoding the content's
    /// crasher item, until the crash records lead to a skip.
    #[arg(long, hide = true)]
    pub test_crash_item: bool,
}

/// Default `--content-minutes` for failover.
pub const CONTENT_MINUTES: u32 = 15;

/// A fault kind by name: kill-a, KillA and kill_a are all [`FaultKind::KillA`].
pub fn parse_fault(s: &str) -> Result<FaultKind, String> {
    let squash = |t: &str| t.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    let want = squash(s);
    FAULT_ORDER.iter().copied().find(|k| squash(&format!("{k:?}")) == want).ok_or_else(|| {
        let names: Vec<String> = FAULT_ORDER.iter().map(|k| kind_flag(*k)).collect();
        format!("{s:?} is not a fault; one of {}", names.join(", "))
    })
}

/// kill-a, freeze-output, ...
fn kind_flag(k: FaultKind) -> String {
    let mut out = String::new();
    for c in format!("{k:?}").chars() {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

pub fn positive(s: &str) -> Result<f64, String> {
    let v: f64 = s.parse().map_err(|e| format!("{e}"))?;
    if v.is_finite() && v > 0.0 && v <= 1e6 {
        Ok(v)
    } else {
        Err(format!("{s} is not a positive number"))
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
    /// Exits in a row that followed a short life (see [`restart_delay`]).
    fast_exits: u32,
    /// The restart cap was reached: the child is left dead.
    gave_up: bool,
    /// Each process started in this slot: when it was started, the last moment it was known
    /// to be running, and when the watchdog noticed it had exited (None if it ran until
    /// `stop_all`). Wall clock, ns.
    lives: Vec<Life>,
}

/// The four children. On drop every child is thawed and killed, the output first, so a
/// failure, a panic or an early stop never leaves a process behind.
struct Kids {
    slots: [Slot; 4],
}

impl Kids {
    fn new(rt: &Path, args: &FailoverArgs, engines: &Engines) -> Kids {
        let output = OutputSpec {
            backend: args.backend.clone(),
            host_api: args.host_api.clone(),
            device: args.device.clone(),
            period_frames: args.period_frames,
            first_channel: 1,
            exclusive: args.exclusive,
        }
        .args(rt, STATION);
        let slot = |name, (bin, args): (&'static str, Vec<String>)| Slot {
            name,
            bin,
            args,
            child: None,
            frozen: false,
            dead_since: None,
            restarts: 0,
            fast_exits: 0,
            gave_up: false,
            lives: Vec::new(),
        };
        Kids {
            slots: [
                slot("engine-a", engines.child(rt, STATION, "a")),
                slot("engine-b", engines.child(rt, STATION, "b")),
                slot("fallback", engines.child(rt, STATION, "fallback")),
                slot("output", ("aired-output", output)),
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
        s.lives.push(new_life());
        Ok(())
    }

    /// One watchdog pass: notices children that exited and restarts each one
    /// [`restart_delay`] after noticing, at most [`RESTART_CAP`] times.
    fn poll(&mut self) {
        let now = Instant::now();
        for s in &mut self.slots {
            if let Some(c) = &mut s.child {
                // try_wait does not report a stopped (frozen) child, only one that exited.
                let state = c.try_wait();
                if let (Ok(None), Some(life)) = (&state, s.lives.last_mut()) {
                    life.last_alive_ns = wall_ns();
                }
                if let Ok(Some(_)) = state {
                    s.child = None;
                    s.frozen = false;
                    s.dead_since = Some(now);
                    let exited = wall_ns();
                    if let Some(life) = s.lives.last_mut() {
                        life.exited_ns = Some(exited);
                        s.fast_exits =
                            after_exit(s.fast_exits, Duration::from_nanos(exited.saturating_sub(life.started_ns)));
                    }
                    if s.restarts >= RESTART_CAP && !s.gave_up {
                        s.gave_up = true;
                        s.dead_since = None;
                        eprintln!("aired-bakeoff: {} restarted {RESTART_CAP} times; leaving it dead", s.name);
                    }
                }
            }
            let delay = restart_delay(s.fast_exits);
            if s.child.is_none() && s.dead_since.is_some_and(|t| now.duration_since(t) >= delay) {
                match spawn(s.bin, &s.args) {
                    Ok(c) => {
                        s.child = Some(c);
                        s.dead_since = None;
                        s.restarts += 1;
                        s.lives.push(new_life());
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
        // It was running up to now: the moment of the kill is known exactly.
        if let Some(life) = s.lives.last_mut() {
            life.last_alive_ns = wall_ns();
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

    /// Thaws every frozen child, then stops the output politely (so it plays no engine-less
    /// tail and drains its tap), then the engines and the fallback player (so an engine clears
    /// its in-flight record and the teardown leaves no crash record): see
    /// [`station::stop_politely`]. Whatever does not exit within [`station::STOP_GRACE`] is
    /// killed.
    fn stop_all(&mut self) {
        for s in &mut self.slots {
            s.dead_since = None;
            if let (true, Some(c)) = (s.frozen, &s.child) {
                let _ = faults::thaw(c.id());
            }
            s.frozen = false;
        }
        for group in [&[Who::Output][..], &[Who::A, Who::B, Who::Fallback]] {
            let mut children: Vec<Child> = group.iter().filter_map(|&w| self.slot(w).child.take()).collect();
            station::stop_politely(&mut children.iter_mut().collect::<Vec<_>>(), station::STOP_GRACE);
        }
    }

    fn running(&mut self, w: Who) -> bool {
        self.slot(w).child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }
}

/// A life that starts now.
fn new_life() -> Life {
    let now = wall_ns();
    Life { started_ns: now, last_alive_ns: now, exited_ns: None }
}

impl Drop for Kids {
    fn drop(&mut self) {
        self.stop_all();
    }
}

// ---------------------------------------------------------------------------------------------
// The failover run

#[derive(Default, Clone, Copy)]
struct Totals {
    faults: u64,
    lost_blocks: u64,
    fallback_blocks: u64,
    gap_fallback_blocks: u64,
    mismatched_blocks: u64,
    out_of_order_blocks: u64,
    stalled_blocks: u64,
    off_air_ms: f64,
    max_callback_gap_ms: f64,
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
pub fn failover(args: &FailoverArgs) -> Result<bool, String> {
    let host = results::host();
    let results = results::results_dir(args.results_dir.as_deref());
    std::fs::create_dir_all(&results).map_err(|e| format!("cannot create {}: {e}", results.display()))?;
    let started_ns = wall_ns();
    let stamp = timestamp(started_ns);
    let run_dir = RunDir::create(&results, &stamp)?;
    let rt = run_dir.path().to_path_buf();
    let fault_order: Vec<FaultKind> = if args.faults.is_empty() { FAULT_ORDER.to_vec() } else { args.faults.clone() };
    if args.test_crash_item && args.engines.engines != EnginesArg::Real {
        return Err("--test-crash-item needs --engines real".to_owned());
    }
    let content_minutes = args.engines.minutes_or(CONTENT_MINUTES);
    let (engines, content) = args.engines.engines(&run_dir.sub("station")?, content_minutes, args.test_crash_item)?;
    if content.is_some() && f64::from(content_minutes) < args.minutes + content::LEAD.as_secs_f64() / 60.0 {
        println!(
            "aired-bakeoff failover: WARNING: {content_minutes} min of content for a {} min run; the log ends before the run does",
            args.minutes
        );
    }
    let mut kids = Kids::new(&rt, args, &engines);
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
        engines.warmup(),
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
            let kind = fault_order[(next as usize - 1) % fault_order.len()];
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
    // Real engines: how far ahead of the playhead each engine had written as the run ended (the
    // watchdog keeps running meanwhile, so what follows sees any exit in that second).
    let lead_at_end = match &engines {
        Engines::Real { .. } if !interrupted => Some(lead_at_end(&rt, &ctl, &mut kids)),
        _ => None,
    };
    let output_ran_to_end = kids.running(Who::Output);
    let restarts: BTreeMap<&str, u64> = kids.slots.iter().map(|s| (s.name, s.restarts)).collect();
    let gave_up: Vec<&str> = kids.slots.iter().filter(|s| s.gave_up).map(|s| s.name).collect();
    let lives: BTreeMap<&str, Vec<Value>> = kids
        .slots
        .iter()
        .map(|s| {
            let lives = s.lives.iter().map(|l| {
                json!({ "started_wall_ns": l.started_ns, "last_alive_wall_ns": l.last_alive_ns, "exited_wall_ns": l.exited_ns })
            });
            (s.name, lives.collect())
        })
        .collect();
    let engines_running_at_end = [kids.running(Who::A), kids.running(Who::B)];
    // Output first, so the tap ends with program, not with an engine-less tail.
    let stop_wall_ns = wall_ns();
    kids.stop_all();
    let ended_ns = wall_ns();

    // Analysis.
    let tap_bytes = std::fs::read(&tap).unwrap_or_default();
    let all = read_taps(&tap_bytes);
    let first = all.iter().position(|r| r.source == Source::EngineA).unwrap_or(all.len());
    let taps: &[TapRecord] = &all[first..];
    // Real engines: the reference is rendered now, after every process has stopped, so with
    // the skip list the run left. If it cannot be, every engine block counts as mismatched.
    let mut reference_error: Option<String> = None;
    let expected = engines.expected(&all, &stopping).unwrap_or_else(|e| {
        eprintln!("aired-bakeoff failover: the reference render failed: {e}");
        reference_error = Some(e);
        Box::new(Reference::from_le_bytes(0, &[]))
    });
    let slack = stall_slack_ns(args.period_frames, SAMPLE_RATE);
    let (mut reports, mut unattributed) = analyze(taps, &fault_events, &*expected, slack);
    // What engine faults cost: everything the output faults do not own (by the same 10 s
    // attribution), the tail included unless an output fault owns it.
    let output_faults: Vec<FaultEvent> = fault_events.iter().copied().filter(|f| proof::output_fault(f.kind)).collect();
    let (_, not_output) = analyze_counts(taps, &output_faults, &*expected, slack);
    let run = count(taps, &*expected, slack);
    let gap_fallback = gap_fallback_blocks(taps, &*expected);
    let matched = engine_blocks_matched(taps, &*expected);
    // Why the run failed, though it ran: each is in the result's `error` and the exit code is 1.
    let mut failures: Vec<String> = Vec::new();
    if let Some(e) = reference_error.as_ref().filter(|_| !interrupted) {
        failures.push(format!("the reference render failed: {e}"));
    }
    if !gave_up.is_empty() {
        failures.push(format!("restarted {RESTART_CAP} times and left dead: {}", gave_up.join(", ")));
    }
    let run_timing = timing(taps);
    let (tail_lost, tail_owner) = tail_loss(taps, &fault_events, stop_wall_ns, TAIL_ALLOWANCE_BLOCKS);
    let tail_by_output = tail_loss(taps, &output_faults, stop_wall_ns, TAIL_ALLOWANCE_BLOCKS).1.is_some();
    let engine_fault_loss = proof::EngineFaultLoss::from_counts(&not_output, if tail_by_output { 0 } else { tail_lost });
    match tail_owner {
        Some(i) => {
            reports[i].lost_blocks += tail_lost;
            reports[i].off_air_ms += tail_lost as f64 * 10.0;
        }
        None => unattributed += tail_lost,
    }
    let mut totals: BTreeMap<String, Totals> = FAULT_ORDER.iter().map(|&k| (kind_name(k), Totals::default())).collect();
    for r in &reports {
        let t = totals.entry(kind_name(r.kind)).or_default();
        t.faults += 1;
        t.lost_blocks += r.lost_blocks;
        t.fallback_blocks += r.fallback_blocks;
        t.gap_fallback_blocks += r.gap_fallback_blocks;
        t.mismatched_blocks += r.mismatched_blocks;
        t.out_of_order_blocks += r.out_of_order_blocks;
        t.stalled_blocks += r.stalled_blocks;
        t.off_air_ms += r.off_air_ms;
        t.max_callback_gap_ms = t.max_callback_gap_ms.max(r.max_callback_gap_ms);
    }
    // Real engines: what the engines recorded (events, stand-ins, crash records, skips), how
    // long both were down at once, and whether the run backs the proof's claim (see
    // `aired_bakeoff::proof`).
    let engine_record = match &engines {
        Engines::Real { station_dir, .. } => {
            Some(content::engine_report(station_dir, started_ns, ended_ns, content::StateMark::default()))
        }
        Engines::StandIn => None,
    };
    let lives_of = |w: Who| kids.slots[w as usize].lives.clone();
    let down = DownTime::measure(&lives_of(Who::A), &lives_of(Who::B), taps, stop_wall_ns, station::LOOKAHEAD_BLOCKS);
    let program = |b: u64| expected.checksum(b).is_some();
    // Fallback at the edge where an output resuming after an output fault catches up with what
    // the writers had ready is that output fault's cost (`proof::output_resume_edge`), reported
    // and not judged; any other fallback outside the down time fails the run.
    let edges: Vec<(u64, std::ops::Range<u64>)> = output_faults
        .iter()
        .map(|f| (f.wall_ns, proof::output_resume_edge(taps, f.wall_ns, station::LOOKAHEAD_BLOCKS)))
        .collect();
    let at_output_edge = |r: &TapRecord| edges.iter().any(|(at, e)| *at <= r.wall_ns && e.contains(&r.block_index));
    let (output_edge, outside): (Vec<&TapRecord>, Vec<&TapRecord>) =
        down.fallback_outside(taps, &program).into_iter().partition(|r| at_output_edge(r));
    let fallback_outside = outside.len() as u64;
    let owner_of = |wall: u64| {
        fault_events
            .iter()
            .filter(|f| f.wall_ns <= wall)
            .max_by_key(|f| f.wall_ns)
            .map(|f| json!({ "kind": f.kind, "seconds_after": (wall - f.wall_ns) as f64 / 1e9 }))
    };
    let fallback_seen: Vec<Value> = taps
        .iter()
        .filter(|r| r.source == Source::Fallback && program(r.block_index))
        .take(FALLBACK_LISTED)
        .map(|r| json!({ "block": r.block_index, "wall_ns": r.wall_ns, "both_engines_down": down.contains(r.wall_ns) }))
        .collect();
    let fallback_outside_seen: Vec<Value> = outside
        .iter()
        .take(FALLBACK_LISTED)
        .map(|r| json!({ "block": r.block_index, "wall_ns": r.wall_ns, "latest_fault": owner_of(r.wall_ns) }))
        .collect();
    let crash_item = content.as_ref().filter(|_| args.test_crash_item).map(|c| c.crasher_item.clone());
    let writing_ahead = lead_at_end.map(|l| l.map(|n| n >= proof::WRITING_AHEAD_BLOCKS)).unwrap_or([false; 2]);
    // `--test-crash-item`: how often each engine died on the item, and how long both were down.
    let crash_report = match (&engines, &crash_item) {
        (Engines::Real { station_dir, .. }, Some(item)) => {
            let records = read_events(station_dir.join("state").join("crashes.jsonl"));
            let cycles = |role: &str| {
                records.iter().filter(|c| c["role"] == role && c["item_id"].as_str() == Some(item.as_str())).count()
            };
            let exits = |w: Who| kids.slots[w as usize].lives.iter().filter(|l| l.exited_ns.is_some()).count();
            Some(json!({
                "item": item,
                "crash_cycles": { "a": cycles("a"), "b": cycles("b") },
                "engine_exits": { "a": exits(Who::A), "b": exits(Who::B) },
                "both_engines_down_blocks": down.blocks(),
                "both_engines_down_ms": down.spans.iter().map(|(a, b)| b - a).sum::<u64>() as f64 / 1e6,
            }))
        }
        _ => None,
    };
    if let (Some(record), false, None) = (&engine_record, interrupted, &reference_error) {
        let skips: Vec<String> = record["skips"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| s["item_id"].as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        failures.extend(proof::failures(&proof::Figures {
            mismatched_blocks: run.mismatched_blocks,
            engine_blocks_matched: matched,
            gap_fallback_blocks: gap_fallback,
            fallback_outside_down: fallback_outside,
            engine_fault_loss: Some(engine_fault_loss),
            skips: &skips,
            crash_item: crash_item.as_deref().map(|item| proof::CrashItem {
                item,
                running_at_end: engines_running_at_end,
                writing_ahead_at_end: writing_ahead,
            }),
        }));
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
    let warning = device_warning(&all_events);
    let run_counts = json!({
        "lost_blocks": run.lost_blocks + tail_lost,
        "fallback_blocks": run.fallback_blocks,
        "gap_fallback_blocks": gap_fallback,
        "engine_blocks_matched": matched,
        "fallback_outside_engines_down": fallback_outside,
        "fallback_at_output_resume": output_edge.len(),
        "mismatched_blocks": run.mismatched_blocks,
        "out_of_order_blocks": run.out_of_order_blocks,
        "stalled_blocks": run.stalled_blocks(),
        "off_air_ms": (run.off_air_ns + tail_lost * 10_000_000) as f64 / 1e6,
    });

    let mut result = json!({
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
            "crash_loop_after_ms": CRASH_LOOP_AFTER.as_millis() as u64,
            "restart_after_max_ms": RESTART_AFTER_MAX.as_millis() as u64,
            "stable_life_ms": STABLE_LIFE.as_millis() as u64,
            "restart_cap": RESTART_CAP,
            "stall_slack_ms": slack as f64 / 1e6,
            "faults": fault_order.iter().map(|k| kind_name(*k)).collect::<Vec<_>>(),
            "engines": engines.name(),
            "content": content.as_ref().map(content::Content::to_json),
            "test_crash_item": args.test_crash_item,
            "notes": NOTES,
        },
        "engines": engines.name(),
        "run_counts": run_counts,
        "error": if failures.is_empty() { Value::Null } else { json!(failures.join("; ")) },
        "failures": failures,
        "engines_down": {
            "blocks": down.blocks(),
            "spans_wall_ns": down.spans,
        },
        "fallback_records": fallback_seen,
        "restart_cap_reached": gave_up,
        "gap_fallback_blocks": gap_fallback,
        "reference_error": reference_error,
        "reports": reports,
        "totals": totals.iter().map(|(k, t)| (k.clone(), json!({
            "faults": t.faults,
            "lost_blocks": t.lost_blocks,
            "fallback_blocks": t.fallback_blocks,
            "gap_fallback_blocks": t.gap_fallback_blocks,
            "mismatched_blocks": t.mismatched_blocks,
            "out_of_order_blocks": t.out_of_order_blocks,
            "stalled_blocks": t.stalled_blocks,
            "off_air_ms": t.off_air_ms,
            "max_callback_gap_ms": t.max_callback_gap_ms,
        }))).collect::<serde_json::Map<_, _>>(),
        "unattributed_blocks": unattributed,
        "tail_lost_blocks": tail_lost,
        "tail_lost_owner": tail_owner.map(|i| json!({ "kind": fault_events[i].kind, "wall_ns": fault_events[i].wall_ns })),
        "tail_allowance_blocks": TAIL_ALLOWANCE_BLOCKS,
        "output_stopped_wall_ns": stop_wall_ns,
        "tap_records": all.len(),
        "tap_records_in_file": tap_bytes.len() / TAP_RECORD_BYTES,
        "tap_records_analysed": taps.len(),
        "max_callback_gap_ms": run_timing.max_callback_gap_ms,
        "played_blocks_per_second": run_timing.played_blocks_per_second,
        "xruns": xruns_total(&all_events),
        "device_warning": warning,
        "event_counts": event_counts,
        "restarts": restarts,
        "processes": lives,
        "engines_running_at_end": { "a": engines_running_at_end[0], "b": engines_running_at_end[1] },
        "injection_failures": injection_failures,
        "output_running_at_end": output_ran_to_end,
    });
    // (Added outside the `json!` above, which is at the macro's recursion limit.)
    let proof_figures = json!({
        "engine_fault_loss": {
            "lost_blocks": engine_fault_loss.lost_blocks,
            "out_of_order_blocks": engine_fault_loss.out_of_order_blocks,
            "off_air_ms": engine_fault_loss.off_air_ns as f64 / 1e6,
        },
        "fallback_outside_engines_down_records": fallback_outside_seen,
        "fallback_at_output_resume_records": output_edge
            .iter()
            .take(FALLBACK_LISTED)
            .map(|r| json!({ "block": r.block_index, "wall_ns": r.wall_ns, "latest_fault": owner_of(r.wall_ns) }))
            .collect::<Vec<_>>(),
        "engine_lead_blocks_at_end": lead_at_end.map(|l| json!({ "a": l[0], "b": l[1] })),
        "crash_item": crash_report,
    });
    if let (Value::Object(extra), Some(m)) = (proof_figures, result.as_object_mut()) {
        m.extend(extra);
    }
    if let (Some(record), Some(m)) = (engine_record, result.as_object_mut()) {
        m.extend(record);
    }
    let name = results::file_name("failover", &args.backend, args.host_api.as_deref(), &stamp);
    let out = results::write(&results, &name, &result)?;
    if let Engines::Real { station_dir, .. } = &engines {
        let mut keep = vec![(tap.clone(), "tap.bin".to_owned())];
        keep.extend(content::reference_files(station_dir));
        match results::keep_artefacts(&results, &out, &keep) {
            Ok(dir) => println!("aired-bakeoff failover: tap and reference kept in {}", dir.display()),
            Err(e) => eprintln!("aired-bakeoff failover: could not keep the tap and reference: {e}"),
        }
    }
    drop(kids);
    drop(run_dir);

    print_summary(&reports, &totals, unattributed, tail_lost);
    println!(
        "aired-bakeoff failover: whole run ({} engines): engine blocks matched {matched}, lost {}, fallback {}, gap fallback {}, mismatched {}, stalled {}, off air {:.1} ms",
        engines.name(),
        result["run_counts"]["lost_blocks"],
        result["run_counts"]["fallback_blocks"],
        gap_fallback,
        result["run_counts"]["mismatched_blocks"],
        result["run_counts"]["stalled_blocks"],
        result["run_counts"]["off_air_ms"].as_f64().unwrap_or(0.0),
    );
    if let Some(w) = &warning {
        println!("aired-bakeoff failover: WARNING: {w}");
    }
    if all.len() != tap_bytes.len() / TAP_RECORD_BYTES {
        println!(
            "WARNING: the tap holds {} records but only {} parsed (corrupt record)",
            tap_bytes.len() / TAP_RECORD_BYTES,
            all.len()
        );
    }
    if content.is_some() {
        println!(
            "aired-bakeoff failover: engine faults: lost {}, out of order {}, off air {:.1} ms; fallback outside the times both engines were down: {fallback_outside}; both engines down {} blocks; fallback where an output resumed after an output fault (reported, not judged): {}",
            engine_fault_loss.lost_blocks,
            engine_fault_loss.out_of_order_blocks,
            engine_fault_loss.off_air_ns as f64 / 1e6,
            result["engines_down"]["blocks"],
            result["run_counts"]["fallback_at_output_resume"],
        );
        if let Some(c) = result.get("crash_item").filter(|c| !c.is_null()) {
            println!(
                "aired-bakeoff failover: crash item {}: crash cycles {}, engine exits {}, both down {} ms, skips {}, lead at end {}",
                c["item"], c["crash_cycles"], c["engine_exits"], c["both_engines_down_ms"], result["skips"], result["engine_lead_blocks_at_end"]
            );
        }
    }
    println!("aired-bakeoff failover: results in {}", out.display());
    for f in &failures {
        eprintln!("aired-bakeoff failover: FAILED: {f}");
    }
    Ok(!interrupted && failures.is_empty())
}

/// How long [`lead_at_end`] looks.
const LEAD_LOOK: Duration = Duration::from_secs(1);

/// How many blocks in a row from the output's playhead on engine A's and engine B's rings
/// hold: the most seen in up to [`LEAD_LOOK`] of looks every [`POLL`] (it stops early once both
/// reach `proof::WRITING_AHEAD_BLOCKS`), with the watchdog running meanwhile. 0 for an engine
/// whose ring cannot be opened.
fn lead_at_end(rt: &Path, ctl: &Path, kids: &mut Kids) -> [u64; 2] {
    let g = Geometry::program(SAMPLE_RATE);
    let mut buf = vec![0f32; g.block_samples()];
    let mut best = [0u64; 2];
    let t0 = Instant::now();
    while t0.elapsed() < LEAD_LOOK && best.iter().any(|&n| n < proof::WRITING_AHEAD_BLOCKS) {
        let playhead = ControlBlock::open(ctl).ok().and_then(|c| c.snapshot()).map(|s| s.playhead_block);
        for (i, role) in [Role::EngineA, Role::EngineB].into_iter().enumerate() {
            let ring = ring_path(rt, STATION, role).ok().and_then(|p| RingReader::open(&p, g).ok());
            if let (Some(ring), Some(p)) = (ring, playhead) {
                let n = (0..station::LOOKAHEAD_BLOCKS).take_while(|k| ring.read_block(p + k, &mut buf)).count() as u64;
                best[i] = best[i].max(n);
            }
        }
        tick(kids);
    }
    best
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
        "{:<14} {:>6} {:>6} {:>8} {:>11} {:>9} {:>8} {:>11} {:>13} {:>11}",
        "fault", "count", "lost", "stalled", "off air ms", "fallback", "gap fb", "mismatched", "out-of-order", "max gap ms"
    );
    for k in FAULT_ORDER {
        let name = kind_name(k);
        let t = totals.get(&name).copied().unwrap_or_default();
        println!(
            "{:<14} {:>6} {:>6} {:>8} {:>11.1} {:>9} {:>8} {:>11} {:>13} {:>11.1}",
            name,
            t.faults,
            t.lost_blocks,
            t.stalled_blocks,
            t.off_air_ms,
            t.fallback_blocks,
            t.gap_fallback_blocks,
            t.mismatched_blocks,
            t.out_of_order_blocks,
            t.max_callback_gap_ms
        );
    }
    let worst = reports.iter().map(|r| r.off_air_ms).fold(0.0, f64::max);
    println!(
        "unattributed blocks: {unattributed}; lost after the last tap record: {tail}; \
         worst single fault: {worst:.1} ms off air"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faults_by_name() {
        assert_eq!(parse_fault("kill-a"), Ok(FaultKind::KillA));
        assert_eq!(parse_fault("KillBoth"), Ok(FaultKind::KillBoth));
        assert_eq!(parse_fault("freeze_output"), Ok(FaultKind::FreezeOutput));
        assert!(parse_fault("kill-c").unwrap_err().contains("kill-fallback"));
        assert_eq!(kind_flag(FaultKind::FreezeOutput), "freeze-output");
    }

    #[test]
    fn only_crash_loops_back_off() {
        let ms = |n| restart_delay(n).as_millis();
        // A first death after a stable life: the original 100 ms.
        let first = after_exit(0, Duration::from_secs(30));
        assert_eq!(ms(first), 100);
        // Rapid deaths (each within 5 s of its start): 250, 500, 1000, 2000, 2000.
        let mut n = 0;
        let mut waits = Vec::new();
        for _ in 0..5 {
            n = after_exit(n, Duration::from_millis(300));
            waits.push(ms(n));
        }
        assert_eq!(waits, [250, 500, 1000, 2000, 2000]);
        assert_eq!(ms(1000), 2000);
        // Up for 5 s resets it.
        assert_eq!(ms(after_exit(n, Duration::from_secs(5))), 100);
        assert_eq!(ms(after_exit(n, Duration::from_millis(4_999))), 2000);
    }
}
