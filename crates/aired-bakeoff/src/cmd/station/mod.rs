//! `station-run`: the proof run of the whole station runtime. It starts the real supervisor
//! (`aired-station`) with two generated stations, injects a timetable of faults and commands
//! through the processes and the control API, and fails unless the evidence backs every claim.
//!
//! Station one (`station-one`, on `--backend`/`--device`, with `--test-clock-file`) takes the
//! faults and the commands; station two (`station-two`, always the null backend, its pretend
//! card 300 ppm fast) takes the silence test and must otherwise be untouched. The run's clock
//! starts when both play an engine block; the faults lie between 20 s and the run's end less
//! 40 s, at the fractions in [`timetable::TIMETABLE`] (12 minutes: the seconds in brackets):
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
//!
//! Files: this one holds the arguments, what the run records and the analysis; `run.rs` the
//! two runs; `timetable.rs` the timetable and the steps that carry it out; `checks.rs` the
//! checks' rules; `plan.rs` the content and logs; `rig.rs` the processes and the API.

pub(crate) mod checks;
pub(crate) mod plan;
pub(crate) mod rig;
mod run;
pub(crate) mod timetable;

pub use run::station_run;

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

pub(crate) fn frame_at(ns: u64) -> u64 {
    ns / 1_000_000 * FRAMES_PER_NS_NUM
}

pub(crate) fn date_text(d: time::Date) -> String {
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
