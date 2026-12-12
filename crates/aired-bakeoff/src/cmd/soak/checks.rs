//! The soak's twelve checks, judged for each station every hour, as pure functions of what
//! the hour left: the output's tap, a reference render of the hour, the record of what aired,
//! the alarm history, the supervisor's events, the faults carried out and the samples of the
//! processes. Each is fed a passing and a failing hand-made hour in the tests below.
//!
//! The faults explain what may go wrong, and only near them:
//!
//! - fallback or silence on air: both engines down (a planned kill: 3 s), the hour a planned
//!   missing log leaves out, a song whose file is planned missing or damaged, and 1 s after a
//!   planned output fault or clock step. **One engine killed or frozen explains nothing:
//!   zero blocks.**
//! - an alarm: the faults that would raise it (engine down, on fallback, output down, clock
//!   jump, the file and log alarms, disk low), in a window after them;
//! - a process that died or was restarted: a planned kill or freeze of that very process,
//!   or (an engine restarted for a late command) a planned command.

use super::super::station::checks::{
    Allowance, BLOCK_NS, Check, Episode, ExpectAlarm, Explain, check_aired, check_alarms, engine_blocks_vs_reference, heard, is_engine,
    judge_runs, non_engine_runs,
};
use aired_bakeoff::analyze::Expected;
use aired_output::{Source, TapRecord};
use serde::Serialize;
use serde_json::{Value, json};

const S: u64 = 1_000_000_000;

/// The checks' names, in the plan's order.
pub const NAMES: [&str; 12] = [
    "1 engine blocks match the reference",
    "2 no fallback or silence but where a planned fault allows it",
    "3 output faults: time off air recorded",
    "4 hard events start on their own 10 ms step",
    "5 no silence longer than the threshold that the fallback did not cover",
    "6 the record of what aired equals the tap",
    "7 commands heard within the look-ahead plus 200 ms",
    "8 planned faults raise and clear their alarms; no critical alarm unexplained",
    "9 no station affected by another station's fault",
    "10 assistant requests carried out, ignored or refused as they should be",
    "11 nothing grows without limit",
    "12 no process restarted that no planned fault explains",
];

/// How far past the look-ahead a command may be heard.
pub const HEARD_PAST_LOOKAHEAD_MS: f64 = 200.0;
/// After an output fault or a clock step, fallback or silence for at most this many blocks.
pub const OUTPUT_FAULT_BLOCKS: u64 = 100;
/// Both engines killed: at most this many blocks off the engines.
pub const BOTH_ENGINES_BLOCKS: u64 = 300;
/// A song whose file is missing or damaged: what may be off the engines (the longest song).
pub const BAD_FILE_BLOCKS: u64 = 6_100;
/// Silence longer than the station's threshold by more than this is not covered.
pub const SILENCE_COVER_SLACK_S: u64 = 2;
/// Memory and open files may grow by this fraction over the second hour's.
pub const GROWTH_LIMIT: f64 = 0.20;
/// The runtime and state folders may grow by this much a day (the record and the tap aside).
pub const FOLDER_GROWTH_PER_DAY: u64 = 50_000_000;
/// The hour whose samples the later ones are compared with (0-based: the second hour).
pub const BASELINE_HOUR: u32 = 1;

/// A fault as carried out (a planned step whose result was `done`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fault {
    pub name: String,
    /// The station it was aimed at (a whole-machine fault touches them all).
    pub station: String,
    pub whole_machine: bool,
    pub at_ns: u64,
    pub lasts_ns: u64,
    pub settings: Value,
    pub detail: Value,
}

impl Fault {
    /// The faults carried out, from the steps written to the results.
    pub fn from_steps(steps: &[Value]) -> Vec<Fault> {
        steps
            .iter()
            .filter(|s| s["planned"] == true && s["result"] == "done")
            .filter_map(|s| {
                Some(Fault {
                    name: s["step"].as_str()?.to_owned(),
                    station: s["station"].as_str()?.to_owned(),
                    whole_machine: s["whole_machine"] == true,
                    at_ns: s["wall_ns"].as_u64()?,
                    lasts_ns: s["lasts_ms"].as_u64().unwrap_or(0) * 1_000_000,
                    settings: s["settings"].clone(),
                    detail: s["detail"].clone(),
                })
            })
            .collect()
    }

    fn touches(&self, station: &str) -> bool {
        self.whole_machine || self.station == station
    }

    fn engine(&self) -> Option<&str> {
        self.settings["engine"].as_str()
    }

    fn end_ns(&self) -> u64 {
        self.at_ns + self.lasts_ns
    }

    /// `[at - before, end + after]`.
    fn window(&self, before_s: f64, after_s: f64) -> (u64, u64) {
        (self.at_ns.saturating_sub((before_s * 1e9) as u64), self.end_ns() + (after_s * 1e9) as u64)
    }
}

/// A command sent to a station (a planned skip, play-now, stop or a resume).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Command {
    pub name: String,
    pub sent_ns: u64,
    pub answered_ns: u64,
    /// The block the answer says it takes effect from (none: not timed).
    pub from_block: Option<u64>,
    /// The step failed: the command was not carried out.
    pub failed: Option<String>,
}

impl Command {
    /// The commands sent to `station`, from the steps.
    pub fn from_steps(steps: &[Value], station: &str) -> Vec<Command> {
        let names = ["skip", "stop-and-resume", "resume", "play-now", "reload-log"];
        steps
            .iter()
            .filter(|s| s["station"] == station && names.iter().any(|n| s["step"] == *n))
            .filter_map(|s| {
                let d = &s["detail"];
                let failed = (s["result"] == "failed").then(|| d.as_str().unwrap_or("failed").to_owned());
                if failed.is_none() && s["result"] != "done" {
                    return None;
                }
                let name = s["step"].as_str()?;
                Some(Command {
                    // A reload is not heard at a moment (most change nothing on air): not timed.
                    from_block: if name == "reload-log" { None } else { d["answer"]["from_block"].as_u64() },
                    name: if s["step"] == "stop-and-resume" { "stop".into() } else { s["step"].as_str()?.to_owned() },
                    sent_ns: d["sent_wall_ns"].as_u64().or_else(|| s["wall_ns"].as_u64())?,
                    answered_ns: d["answered_wall_ns"].as_u64().or_else(|| s["wall_ns"].as_u64())?,
                    failed,
                })
            })
            .collect()
    }
}

/// One process's sample: memory and open files.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Sample {
    pub wall_ns: u64,
    /// `<station> <kind>`, or `supervisor`.
    pub process: String,
    pub rss_bytes: u64,
    pub open_files: u64,
}

/// The medians of one process's samples in an hour: (memory, open files).
pub type Medians = std::collections::BTreeMap<String, (u64, u64)>;

pub fn medians(samples: &[Sample]) -> Medians {
    let mut by: std::collections::BTreeMap<String, (Vec<u64>, Vec<u64>)> = Default::default();
    for s in samples {
        let e = by.entry(s.process.clone()).or_default();
        e.0.push(s.rss_bytes);
        e.1.push(s.open_files);
    }
    by.into_iter().map(|(k, (mut m, mut f))| (k, (median(&mut m), median(&mut f)))).collect()
}

fn median(v: &mut [u64]) -> u64 {
    v.sort_unstable();
    v.get(v.len() / 2).copied().unwrap_or(0)
}

/// An assistant request tried (task H3 adds them; until then there are none).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AssistantTry {
    /// `allowed`, `unanswered` or `stop-with-key`.
    pub kind: String,
    /// allowed: carried out; unanswered: nothing changed; stop-with-key: refused.
    pub as_it_should: bool,
    pub detail: String,
}

impl AssistantTry {
    pub fn from_steps(steps: &[Value], station: &str) -> Vec<AssistantTry> {
        steps
            .iter()
            .filter(|s| s["station"] == station && s["result"] == "done")
            .filter_map(|s| {
                let kind = match s["step"].as_str()? {
                    "assistant-ask-allowed" => "allowed",
                    "assistant-ask-unanswered" => "unanswered",
                    "assistant-stop-with-key" => "stop-with-key",
                    _ => return None,
                };
                Some(AssistantTry { kind: kind.into(), as_it_should: s["detail"]["as_it_should"] == true, detail: s["detail"].to_string() })
            })
            .collect()
    }
}

/// Everything one station's hour left, for its checks.
#[derive(Default)]
pub struct Hour {
    pub station: String,
    /// 0-based hour of the run.
    pub hour: u32,
    /// The hour's wall time (the judged span: the run's first hour starts when it plays, the
    /// last ends when it stops).
    pub from_ns: u64,
    pub to_ns: u64,
    /// Tap records (play order) from a little before the hour to two minutes after it.
    pub taps: Vec<TapRecord>,
    /// The reference render of the same span (None: it could not be made, and says why).
    pub reference: Option<Box<dyn Expected>>,
    pub reference_error: Option<String>,
    /// The checksum of an all-zero block.
    pub zero: u64,
    /// Every fault carried out so far, on any station.
    pub faults: Vec<Fault>,
    /// Hard items of the station's logs: id, the block they are due on.
    pub hard: Vec<(String, u64)>,
    /// Every line of the record of what aired.
    pub aired: Vec<Value>,
    /// Blocks held by a stop: [from, to).
    pub stopped: Vec<(u64, u64)>,
    pub commands: Vec<Command>,
    pub lookahead_blocks: Option<u64>,
    pub silence_seconds: u32,
    /// The alarm history's raise/clear episodes.
    pub alarms: Vec<Episode>,
    /// The supervisors' events for this station.
    pub events: Vec<Value>,
    pub assistant: Vec<AssistantTry>,
    /// This hour's and the second hour's medians; None when not sampled.
    pub medians: Option<Medians>,
    pub baseline: Option<Medians>,
    /// The runtime and state folders' size (record and tap aside), now and at the end of the
    /// second hour.
    pub folder_bytes: Option<u64>,
    pub baseline_folder_bytes: Option<u64>,
    /// Hours from the end of the second hour to the end of this one.
    pub hours_since_baseline: f64,
}

impl Hour {
    fn own(&self) -> impl Iterator<Item = &Fault> {
        self.faults.iter().filter(|f| f.touches(&self.station))
    }

    fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Fault> + 'a {
        self.own().filter(move |f| f.name == name)
    }

    /// The hour's blocks, with a minute past its end (rows that start in it end there).
    fn blocks(&self) -> std::ops::Range<u64> {
        self.from_ns / BLOCK_NS..self.to_ns / BLOCK_NS + 6_000
    }

    fn in_hour(&self, ns: u64) -> bool {
        (self.from_ns..self.to_ns).contains(&ns)
    }

    fn taps_in_hour(&self) -> Vec<TapRecord> {
        self.taps.iter().filter(|r| self.in_hour(r.wall_ns)).cloned().collect()
    }

    fn stopped_at(&self, b: u64) -> bool {
        self.stopped.iter().any(|(f, t)| (*f..*t).contains(&b))
    }
}

/// The non-engine time each of the station's faults allows.
pub fn allowances(h: &Hour) -> Vec<Allowance> {
    let mut out = Vec::new();
    let mut push = |cause: &str, (from_ns, to_ns): (u64, u64), max_blocks: u64| {
        out.push(Allowance { cause: cause.into(), from_wall_ns: from_ns, to_wall_ns: to_ns, max_blocks });
    };
    for f in h.own() {
        match f.name.as_str() {
            "kill-both-engines" => push("both engines killed", f.window(0.0, 3.0), BOTH_ENGINES_BLOCKS),
            "kill-output" => push("output killed (1 s after it plays again)", f.window(0.0, 5.0), OUTPUT_FAULT_BLOCKS),
            "freeze-output" => push("output frozen (1 s after it plays again)", f.window(0.0, 3.0), OUTPUT_FAULT_BLOCKS),
            "clock-step" => {
                let back = f.settings["step_ms"].as_i64().unwrap_or(0).unsigned_abs() as f64 / 1e3 + 0.5;
                push("clock step (1 s after the jump)", f.window(back, 2.0), OUTPUT_FAULT_BLOCKS);
            }
            "missing-log" => {
                if let (Some(a), Some(b)) = (f.detail["missing_from_ns"].as_u64(), f.detail["missing_to_ns"].as_u64()) {
                    push("the hour a planned missing log leaves out", (a.saturating_sub(S), b + 60 * S), (b - a) / BLOCK_NS + 6_100);
                }
            }
            "missing-file-in-log" | "corrupt-file-in-log" => {
                if let Some(t) = f.detail["item_ns"].as_u64() {
                    push("a song whose file is planned missing or damaged", (t.saturating_sub(S), t + 61 * S), BAD_FILE_BLOCKS);
                }
            }
            _ => {}
        }
    }
    out
}

fn verdict(name_index: usize, ok: bool, detail: impl Into<String>) -> Check {
    Check::judge(NAMES[name_index], ok, detail)
}

fn not_judged(name_index: usize, why: impl Into<String>) -> Check {
    Check::not_judged(NAMES[name_index], why)
}

/// 1. Every engine block of the hour against the reference.
pub fn reference(h: &Hour) -> Check {
    let Some(r) = &h.reference else {
        return verdict(0, false, format!("no reference render: {}", h.reference_error.as_deref().unwrap_or("not made")));
    };
    let c = engine_blocks_vs_reference(&h.taps_in_hour(), r.as_ref(), 10);
    verdict(0, c.mismatched == 0 && c.compared > 0, format!("{} engine blocks compared, {} differ: {:?}", c.compared, c.mismatched, c.first_mismatches))
}

/// The hour's runs of fallback or silence, each judged against the allowances.
fn judged_runs(h: &Hour) -> Vec<super::super::station::checks::Judged> {
    struct Never;
    impl Expected for Never {
        fn checksum(&self, _: u64) -> Option<u64> {
            None
        }
    }
    let taps = h.taps_in_hour();
    let runs = match &h.reference {
        Some(r) => non_engine_runs(&taps, r.as_ref()),
        None => non_engine_runs(&taps, &Never),
    };
    judge_runs(&runs, &allowances(h))
}

/// 2. No fallback or silence block outside what a planned fault allows; none at all for one
/// engine killed or frozen.
pub fn off_engine(h: &Hour) -> Check {
    let judged = judged_runs(h);
    let bad: Vec<_> = judged.iter().filter(|j| j.cause.is_none()).collect();
    let one_engine: Vec<String> = h
        .own()
        .filter(|f| f.name == "kill-engine" || f.name == "freeze-engine")
        .filter(|f| {
            let (a, b) = f.window(0.0, 10.0);
            bad.iter().any(|j| (a..=b).contains(&j.run.start_wall_ns))
        })
        .map(|f| format!("{} {} at {}", f.name, f.engine().unwrap_or("?"), f.at_ns))
        .collect();
    let blocks: u64 = bad.iter().map(|j| j.run.blocks).sum();
    verdict(
        1,
        bad.is_empty(),
        format!(
            "{} runs off the engines, {} not allowed ({blocks} blocks); lost to one engine killed or frozen: {one_engine:?}; first: {}",
            judged.len(),
            bad.len(),
            serde_json::to_string(&bad.iter().take(5).collect::<Vec<_>>()).unwrap_or_default()
        ),
    )
}

/// One output fault's time off air.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OffAir {
    pub fault: String,
    pub at_ns: u64,
    /// The longest gap in the tap after the fault, less one block; None: it never played
    /// again within 10 s after the fault ended.
    pub off_air_ms: Option<f64>,
}

/// The longest gap between tap records in `[from, to]`, less one block, if a record follows
/// `to - 10 s`... precisely: None when no record lies after `back_by`.
pub fn off_air(taps: &[TapRecord], from: u64, back_by: u64) -> Option<f64> {
    let after: Vec<u64> = taps.iter().map(|r| r.wall_ns).filter(|w| *w + 100_000_000 >= from && *w <= back_by + 10 * S).collect();
    if !after.iter().any(|w| *w > from) {
        return None;
    }
    let gap = after.windows(2).map(|w| w[1].saturating_sub(w[0])).max().unwrap_or(0);
    Some(gap.saturating_sub(BLOCK_NS) as f64 / 1e6)
}

/// 3. Each output fault's time off air: measured, with the worst and the median.
pub fn output_faults(h: &Hour) -> (Check, Vec<OffAir>) {
    let list: Vec<OffAir> = h
        .own()
        .filter(|f| (f.name == "kill-output" || f.name == "freeze-output") && h.in_hour(f.at_ns))
        .map(|f| OffAir { fault: f.name.clone(), at_ns: f.at_ns, off_air_ms: off_air(&h.taps, f.at_ns, f.end_ns()) })
        .collect();
    if list.is_empty() {
        return (not_judged(2, "no output fault this hour"), list);
    }
    let mut ms: Vec<f64> = list.iter().filter_map(|o| o.off_air_ms).collect();
    ms.sort_by(f64::total_cmp);
    let worst = ms.last().copied();
    let med = ms.get(ms.len() / 2).copied();
    let ok = list.iter().all(|o| o.off_air_ms.is_some());
    (verdict(2, ok, format!("{} output faults; off air ms worst {worst:?}, median {med:?}: {:?}", list.len(), list)), list)
}

/// 4. Each hard item due in the hour starts on its block in the record, unless a planned
/// fault had the engines off then, or a stop held it.
pub fn hard_starts(h: &Hour) -> Check {
    let allow = allowances(h);
    let excused = |b: u64| h.stopped_at(b) || allow.iter().any(|a| (a.from_wall_ns..=a.to_wall_ns).contains(&(b * BLOCK_NS)));
    let due: Vec<&(String, u64)> = h.hard.iter().filter(|(_, b)| h.in_hour(b * BLOCK_NS)).collect();
    let mut bad = Vec::new();
    for (id, b) in &due {
        let row = h.aired.iter().find(|l| l["item_id"] == id.as_str() && l["gap"] != true);
        let start = row.and_then(|l| l["start_block"].as_u64());
        if start != Some(*b) && !excused(*b) {
            bad.push(format!("{id} due at block {b}, started {start:?}"));
        }
    }
    if due.is_empty() {
        return not_judged(3, "no hard item due this hour");
    }
    verdict(3, bad.is_empty(), format!("{} hard items due; wrong: {bad:?}", due.len()))
}

/// Runs of silence in `taps` (the silence source, or engine blocks of digital silence, outside
/// a stop): (first block, blocks, wall ns of the first).
pub fn silences(taps: &[TapRecord], zero: u64, stopped: &dyn Fn(u64) -> bool) -> Vec<(u64, u64, u64)> {
    let mut out: Vec<(u64, u64, u64)> = Vec::new();
    let mut open = false;
    for r in taps {
        let silent = (r.source == Source::Silence || (is_engine(r.source) && r.checksum == zero)) && !stopped(r.block_index);
        if !silent {
            open = false;
            continue;
        }
        if open {
            if let Some(last) = out.last_mut() {
                last.1 += 1;
            }
        } else {
            out.push((r.block_index, 1, r.wall_ns));
            open = true;
        }
    }
    out
}

/// 5. No silence longer than the station's threshold (and the watch's 2 s to act).
pub fn silence(h: &Hour) -> Check {
    if h.silence_seconds == 0 {
        return not_judged(4, "the station's silence watch is off");
    }
    let limit = (u64::from(h.silence_seconds) + SILENCE_COVER_SLACK_S) * 100;
    let runs = silences(&h.taps_in_hour(), h.zero, &|b| h.stopped_at(b));
    let long: Vec<&(u64, u64, u64)> = runs.iter().filter(|r| r.1 > limit).collect();
    verdict(4, long.is_empty(), format!("{} silences; longer than {limit} blocks: {long:?}", runs.len()))
}

/// 6. Every row of the record that starts in the hour equals the tap; no hole, no gap line.
pub fn record(h: &Hour) -> Check {
    let Some(r) = &h.reference else { return not_judged(5, "no reference render to find the holes with") };
    let kills: Vec<u64> = h
        .named("kill-output")
        .filter_map(|f| h.taps.iter().rev().find(|t| t.wall_ns <= f.at_ns).map(|t| t.block_index))
        .collect();
    let lines: Vec<Value> = h.aired.clone();
    let mut c = check_aired(&lines, &h.taps, r.as_ref(), &|b| h.stopped_at(b), h.blocks(), &kills, h.zero);
    // Rows that start in the hour are checked to their end (a minute past it); holes only in
    // the hour itself (the minute past it is the next hour's).
    let hour = h.from_ns / BLOCK_NS..h.to_ns / BLOCK_NS;
    c.holes.retain(|(a, _)| hour.contains(a));
    verdict(
        5,
        c.rows_bad.is_empty() && c.holes.is_empty() && c.gap_lines == 0 && c.rows_checked > 0,
        format!("{} rows checked; wrong {:?}; holes {:?}; gap lines {}", c.rows_checked, c.rows_bad.iter().take(5).collect::<Vec<_>>(), c.holes, c.gap_lines),
    )
}

/// 7. Every command sent in the hour heard from an engine within the look-ahead + 200 ms.
pub fn commands(h: &Hour) -> Check {
    let cmds: Vec<&Command> = h.commands.iter().filter(|c| h.in_hour(c.sent_ns)).collect();
    if cmds.is_empty() {
        return not_judged(6, "no command this hour");
    }
    let Some(limit) = h.lookahead_blocks.map(|b| b as f64 * 10.0 + HEARD_PAST_LOOKAHEAD_MS) else {
        return verdict(6, false, "the station's look-ahead is not known");
    };
    let mut bad = Vec::new();
    let mut timed = Vec::new();
    for c in cmds.iter() {
        if let Some(e) = &c.failed {
            bad.push(format!("{} not carried out: {e}", c.name));
            continue;
        }
        let Some(b) = c.from_block else { continue };
        let hd = heard(&h.taps, b, c.sent_ns, c.answered_ns);
        let ok = hd.from_engine && hd.ms_after_request.is_some_and(|m| m <= limit);
        if !ok {
            bad.push(format!("{} at block {b}: {hd:?}", c.name));
        }
        timed.push((c.name.clone(), hd.ms_after_request));
    }
    verdict(6, bad.is_empty(), format!("limit {limit} ms; {} commands, timed {timed:?}; late or not heard: {bad:?}", cmds.len()))
}

/// The alarms the hour's faults must raise (and clear), and the ones they explain.
pub fn alarm_rules(h: &Hour) -> (Vec<ExpectAlarm>, Vec<Explain>) {
    let (mut expect, mut explain) = (Vec::new(), Vec::new());
    let mut xp = |key: &str, (from_ns, to_ns): (u64, u64), why: &str| explain.push(Explain { key: key.into(), from_ns, to_ns, why: why.into() });
    for f in h.own() {
        let after = |s: f64| f.window(1.0, s);
        match f.name.as_str() {
            "kill-engine" | "freeze-engine" | "kill-both-engines" => xp("engine-down:*", after(15.0), &f.name),
            "kill-output" | "freeze-output" => xp("output-down:*", after(15.0), &f.name),
            "missing-file-in-log" | "corrupt-file-in-log" => {
                let end = f.detail["item_ns"].as_u64().unwrap_or(f.at_ns) + 120 * S;
                for k in ["file-missing:*", "file-failed:*", "file-rejected:*", "on-fallback", "silence"] {
                    xp(k, (f.at_ns.saturating_sub(S), end), &f.name);
                }
            }
            "missing-log" => {
                if let (Some(a), Some(b)) = (f.detail["missing_from_ns"].as_u64(), f.detail["missing_to_ns"].as_u64()) {
                    for k in ["no-log", "log-runs-out", "on-fallback", "silence"] {
                        xp(k, (f.at_ns.saturating_sub(S), b + 120 * S), &f.name);
                    }
                    let _ = a;
                }
            }
            "invalid-log-dropped" => xp("log-invalid:*", after(15.0), &f.name),
            "disk-full" => {
                for k in ["disk-low", "file-rejected:*"] {
                    xp(k, after(30.0), &f.name);
                }
            }
            "clock-step" => xp("clock-jump", after(15.0), &f.name),
            _ => {}
        }
        if matches!(f.name.as_str(), "kill-both-engines" | "kill-output" | "freeze-output" | "clock-step") {
            xp("on-fallback", after(15.0), &f.name);
        }
    }
    for f in h.own().filter(|f| h.in_hour(f.at_ns)) {
        let mut ex = |key: String, to_s: f64, clear: bool, why: &str| {
            let (from_ns, to_ns) = f.window(0.0, to_s);
            expect.push(ExpectAlarm { key, from_ns, to_ns, must_clear: clear, why: why.into() });
        };
        match f.name.as_str() {
            "freeze-engine" if f.settings["ms"].as_u64().unwrap_or(0) >= 3_000 => {
                ex(format!("engine-down:{}", f.engine().unwrap_or("?").trim_start_matches("engine-")), 8.0, true, "engine frozen 3 s or more");
            }
            "invalid-log-dropped" => {
                let name = f.detail["file"].as_str().and_then(|p| std::path::Path::new(p).file_name()).map(|n| n.to_string_lossy().into_owned());
                ex(format!("log-invalid:{}", name.unwrap_or_default()), 15.0, true, "invalid log dropped, then deleted");
            }
            "clock-step" if f.settings["step_ms"].as_i64().unwrap_or(0).unsigned_abs() >= 8_000 => {
                ex("clock-jump".into(), 15.0, false, "clock stepped 8 s (clears by itself an hour later)");
            }
            "disk-full" => ex("disk-low".into(), 30.0, true, "the library's disk full"),
            _ => {}
        }
    }
    // A restarted supervisor clears what its predecessor left active, and raises again what is
    // still wrong.
    for e in h.alarms.iter().filter(|e| e.clear_reason.as_deref() == Some("supervisor restarted")) {
        if let Some(c) = e.cleared_ns {
            xp(&e.key, (c, c + 30 * S), "raised again after a supervisor restart cleared it");
        }
    }
    (expect, explain)
}

/// 8. Every alarm a fault of the hour must raise was raised (and cleared); no critical alarm
/// raised in the hour that no fault explains.
pub fn alarms(h: &Hour) -> Check {
    let (expect, explain) = alarm_rules(h);
    let eps: Vec<Episode> = h.alarms.iter().filter(|e| h.in_hour(e.raised_ns) || expect.iter().any(|x| x.key == e.key)).cloned().collect();
    let c = check_alarms(&eps, &expect, &explain);
    let unmet: Vec<&ExpectAlarm> = c.expected.iter().filter(|(_, m)| !m).map(|(x, _)| x).collect();
    let critical: Vec<&Episode> = c.unexplained_critical.iter().filter(|e| h.in_hour(e.raised_ns)).collect();
    verdict(
        7,
        unmet.is_empty() && critical.is_empty(),
        format!(
            "{} expected, not met: {:?}; unexplained critical: {:?}",
            c.expected.len(),
            unmet.iter().map(|x| (&x.key, &x.why)).collect::<Vec<_>>(),
            critical.iter().map(|e| (&e.key, &e.text)).collect::<Vec<_>>()
        ),
    )
}

/// Process deaths and restarts in the hour no planned fault explains: (event, kind, wall ns).
pub fn unexplained_restarts(h: &Hour) -> Vec<(String, String, u64)> {
    let explains = |kind: &str, ev: &str, at: u64| {
        h.own().any(|f| {
            let (a, b) = f.window(1.0, 30.0);
            if !(a..=b).contains(&at) {
                return false;
            }
            match f.name.as_str() {
                "kill-engine" | "freeze-engine" => f.engine() == Some(kind),
                "kill-both-engines" => kind.starts_with("engine-"),
                "kill-output" | "freeze-output" => kind.starts_with("output-"),
                "kill-fallback" => kind == "fallback",
                "kill-library" => kind == "library",
                "skip" | "play-now" | "reload-log" | "stop-and-resume" => ev == "restarted" && kind.starts_with("engine-"),
                _ => false,
            }
        })
    };
    h.events
        .iter()
        .filter(|e| matches!(e["event"].as_str(), Some("died" | "hang_killed" | "restarted" | "crash_loop")))
        .filter_map(|e| {
            let at = e["wall_ms"].as_u64()? * 1_000_000;
            let kind = e["kind"].as_str().unwrap_or("").to_owned();
            let ev = e["event"].as_str()?.to_owned();
            (h.in_hour(at) && !explains(&kind, &ev, at)).then_some((ev, kind, at))
        })
        .collect()
}

/// 9. What went wrong on this station in the hour and no fault of its own explains, near a
/// fault of another station: that station's fault reached this one.
pub fn neighbours(h: &Hour) -> Check {
    let others: Vec<&Fault> = h.faults.iter().filter(|f| !f.touches(&h.station)).collect();
    let near = |at: u64| others.iter().find(|f| (f.window(1.0, 15.0).0..=f.window(1.0, 15.0).1).contains(&at)).map(|f| format!("{} on {}", f.name, f.station));
    let mut hits = Vec::new();
    // (A run that started inside one of this station's own faults but lasted too long is that
    // fault's, judged by check 2.)
    for j in judged_runs(h).iter().filter(|j| j.cause.is_none() && j.too_long_for.is_none()) {
        if let Some(f) = near(j.run.start_wall_ns) {
            hits.push(format!("{} blocks off the engines during {f}", j.run.blocks));
        }
    }
    let (expect, explain) = alarm_rules(h);
    let c = check_alarms(&h.alarms, &expect, &explain);
    for e in c.unexplained_critical.iter().filter(|e| h.in_hour(e.raised_ns)) {
        if let Some(f) = near(e.raised_ns) {
            hits.push(format!("alarm {} during {f}", e.key));
        }
    }
    for (ev, kind, at) in unexplained_restarts(h) {
        if let Some(f) = near(at) {
            hits.push(format!("{kind} {ev} during {f}"));
        }
    }
    let n = others.iter().filter(|f| h.in_hour(f.at_ns)).count();
    verdict(8, hits.is_empty(), format!("{n} faults on other stations this hour; reached this one: {hits:?}"))
}

/// 10. The assistant's requests.
pub fn assistant(h: &Hour) -> Check {
    if h.assistant.is_empty() {
        return not_judged(9, "no assistant request this hour (they are tried from task H3 on)");
    }
    let bad: Vec<&AssistantTry> = h.assistant.iter().filter(|a| !a.as_it_should).collect();
    let stops = h.assistant.iter().filter(|a| a.kind == "stop-with-key").count();
    verdict(9, bad.is_empty() && stops >= 1, format!("{} tried, {stops} stops with the assistant's key; wrong: {bad:?}", h.assistant.len()))
}

/// 11. Memory and open files of each process within 20 % of the second hour's; the folders
/// grow by less than 50 MB a day.
pub fn growth(h: &Hour) -> Check {
    if h.hour <= BASELINE_HOUR {
        return not_judged(10, format!("the second hour (hour {}) is the baseline", BASELINE_HOUR + 1));
    }
    let mut bad = Vec::new();
    let mut said = Vec::new();
    match (&h.medians, &h.baseline) {
        (Some(now), Some(base)) => {
            for (p, (m, f)) in now {
                let Some((bm, bf)) = base.get(p) else { continue };
                let over = |v: u64, b: u64| v as f64 > b as f64 * (1.0 + GROWTH_LIMIT);
                if over(*m, *bm) {
                    bad.push(format!("{p} memory {bm} -> {m} bytes"));
                }
                if over(*f, *bf) {
                    bad.push(format!("{p} open files {bf} -> {f}"));
                }
            }
            said.push(format!("{} processes sampled", now.len()));
        }
        _ => said.push("processes not sampled on this system".into()),
    }
    let folders_known = matches!((h.folder_bytes, h.baseline_folder_bytes), (Some(_), Some(_)));
    if let (Some(now), Some(base)) = (h.folder_bytes, h.baseline_folder_bytes) {
        let days = (h.hours_since_baseline / 24.0).max(1.0);
        let allowed = (FOLDER_GROWTH_PER_DAY as f64 * days) as u64;
        let grew = now.saturating_sub(base);
        if grew > allowed {
            bad.push(format!("folders grew {grew} bytes (allowed {allowed})"));
        }
        said.push(format!("folders {base} -> {now} bytes"));
    }
    if h.medians.is_none() && !folders_known {
        return not_judged(10, said.join("; "));
    }
    verdict(10, bad.is_empty(), format!("{}; grown too much: {bad:?}", said.join("; ")))
}

/// 12. No death or restart of a process in the hour that no planned fault explains.
pub fn restarts(h: &Hour) -> Check {
    let bad = unexplained_restarts(h);
    let all = h.events.iter().filter(|e| matches!(e["event"].as_str(), Some("died" | "hang_killed" | "restarted" | "crash_loop"))).count();
    verdict(11, bad.is_empty(), format!("{all} deaths or restarts in the run so far; unexplained this hour: {bad:?}"))
}

/// The hour's twelve checks, and its figures (the output faults' time off air).
pub fn judge(h: &Hour) -> (Vec<Check>, Value) {
    let (c3, off) = output_faults(h);
    let checks = vec![
        reference(h),
        off_engine(h),
        c3,
        hard_starts(h),
        silence(h),
        record(h),
        commands(h),
        alarms(h),
        neighbours(h),
        assistant(h),
        growth(h),
        restarts(h),
    ];
    (checks, json!({ "output_off_air": off }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const H0: u64 = 1_000 * S; // the hour starts at block 100 000
    const LEN: u64 = 600 * S; // a ten-minute "hour"

    fn rec(block: u64, source: Source, wall_ns: u64) -> TapRecord {
        TapRecord { block_index: block, source, checksum: block * 7, wall_ns }
    }

    /// A clean hour: engine A plays every block on time; the reference agrees; one hard item
    /// due and aired on its block, the record has one row per minute.
    fn clean() -> Hour {
        let first = H0 / BLOCK_NS;
        let n = (LEN + 120 * S) / BLOCK_NS;
        let taps: Vec<TapRecord> = (first..first + n).map(|b| rec(b, Source::EngineA, b * BLOCK_NS)).collect();
        let aired: Vec<Value> = (0..(n / 6_000))
            .map(|m| {
                let sb = first + m * 6_000;
                json!({ "item_id": format!("i{m}"), "start_block": sb, "end_block": sb + 6_000, "on_air_ms": 60_000, "aired": true })
            })
            .collect();
        Hour {
            station: "soak-1".into(),
            hour: 3,
            from_ns: H0,
            to_ns: H0 + LEN,
            taps,
            reference: Some(Box::new(|b: u64| b * 7)),
            zero: 0,
            hard: vec![("i2".into(), first + 2 * 6_000)],
            aired,
            lookahead_blocks: Some(20),
            silence_seconds: 5,
            ..Hour::default()
        }
    }

    fn fault(name: &str, station: &str, at_s: u64, lasts_s: u64, settings: Value, detail: Value) -> Fault {
        Fault {
            name: name.into(),
            station: station.into(),
            whole_machine: name == "clock-step" || name == "cpu-load",
            at_ns: H0 + at_s * S,
            lasts_ns: lasts_s * S,
            settings,
            detail,
        }
    }

    /// Blocks played from `source` for `secs` from `at_s` into the hour.
    fn off_engines(h: &mut Hour, at_s: u64, blocks: u64, source: Source) {
        let from = (H0 + at_s * S) / BLOCK_NS;
        for r in h.taps.iter_mut().filter(|r| (from..from + blocks).contains(&r.block_index)) {
            r.source = source;
            r.checksum = if source == Source::Silence { 0 } else { 99 };
        }
    }

    fn result(c: &Check) -> &'static str {
        c.result
    }

    #[test]
    fn check_1_reference() {
        let h = clean();
        assert_eq!(result(&reference(&h)), "pass");
        let mut h = clean();
        h.taps[500].checksum = 1;
        assert_eq!(result(&reference(&h)), "fail");
        h.reference = None;
        assert_eq!(result(&reference(&h)), "fail", "no reference: nothing proven");
    }

    #[test]
    fn check_2_off_engines_only_where_allowed() {
        let mut h = clean();
        h.faults.push(fault("kill-both-engines", "soak-1", 100, 0, json!({}), json!({})));
        off_engines(&mut h, 100, 250, Source::Fallback);
        assert_eq!(result(&off_engine(&h)), "pass", "{}", off_engine(&h).detail);
        // One engine killed: not one block.
        let mut h = clean();
        h.faults.push(fault("kill-engine", "soak-1", 100, 0, json!({ "engine": "engine-a" }), json!({})));
        off_engines(&mut h, 100, 1, Source::Fallback);
        let c = off_engine(&h);
        assert_eq!(result(&c), "fail");
        assert!(c.detail.contains("kill-engine engine-a"), "{}", c.detail);
        // Too long for its cause.
        let mut h = clean();
        h.faults.push(fault("kill-output", "soak-1", 100, 0, json!({}), json!({})));
        off_engines(&mut h, 100, OUTPUT_FAULT_BLOCKS + 1, Source::Silence);
        assert_eq!(result(&off_engine(&h)), "fail");
    }

    #[test]
    fn check_3_output_off_air_is_measured() {
        let mut h = clean();
        h.faults.push(fault("freeze-output", "soak-1", 100, 0, json!({ "ms": 300 }), json!({})));
        // 300 ms with nothing in the tap.
        let at = H0 + 100 * S;
        h.taps.retain(|r| !(at..at + 300_000_000).contains(&r.wall_ns));
        let (c, off) = output_faults(&h);
        assert_eq!(result(&c), "pass", "{}", c.detail);
        let ms = off[0].off_air_ms.unwrap();
        assert!((ms - 300.0).abs() < 11.0, "{ms}");
        // It never came back.
        let mut h = clean();
        h.faults.push(fault("kill-output", "soak-1", 100, 0, json!({}), json!({})));
        h.taps.retain(|r| r.wall_ns < H0 + 100 * S);
        assert_eq!(result(&output_faults(&h).0), "fail");
        assert_eq!(result(&output_faults(&clean()).0), "not_judged");
    }

    #[test]
    fn check_4_hard_items_on_their_step() {
        assert_eq!(result(&hard_starts(&clean())), "pass");
        let mut h = clean();
        let b = h.hard[0].1;
        let row = h.aired.iter_mut().find(|l| l["item_id"] == "i2").unwrap();
        row["start_block"] = json!(b + 1);
        assert_eq!(result(&hard_starts(&h)), "fail");
        // A planned fault that had the engines off excuses it.
        h.faults.push(fault("kill-both-engines", "soak-1", 2 * 60 - 1, 0, json!({}), json!({})));
        assert_eq!(result(&hard_starts(&h)), "pass");
    }

    #[test]
    fn check_5_silence_longer_than_the_threshold() {
        let mut h = clean();
        off_engines(&mut h, 50, 600, Source::Silence);
        assert_eq!(result(&silence(&h)), "pass", "6 s: within the 5 s threshold and the watch's 2 s");
        let mut h = clean();
        off_engines(&mut h, 50, 800, Source::Silence);
        assert_eq!(result(&silence(&h)), "fail");
        // A stop is silence on purpose.
        let first = (H0 + 50 * S) / BLOCK_NS;
        h.stopped.push((first, first + 800));
        assert_eq!(result(&silence(&h)), "pass");
    }

    #[test]
    fn check_6_record_equals_the_tap() {
        assert_eq!(result(&record(&clean())), "pass", "{}", record(&clean()).detail);
        let mut h = clean();
        h.aired[3]["on_air_ms"] = json!(59_000);
        assert_eq!(result(&record(&h)), "fail");
        let mut h = clean();
        h.aired.remove(4);
        assert_eq!(result(&record(&h)), "fail", "a hole");
        // A hole in the minute past the hour is the next hour's.
        let mut h = clean();
        let past = h.aired.len() - 2; // the row in the minute after the hour
        h.aired.remove(past);
        assert_eq!(result(&record(&h)), "pass", "{}", record(&h).detail);
    }

    #[test]
    fn check_7_commands_heard_in_time() {
        let mut h = clean();
        let at = H0 + 200 * S;
        // Heard 150 ms after it was sent; the limit is 20 blocks + 200 ms = 400 ms.
        h.commands.push(Command { name: "skip".into(), sent_ns: at, answered_ns: at + 5_000_000, from_block: Some((at + 150_000_000) / BLOCK_NS), failed: None });
        assert_eq!(result(&commands(&h)), "pass", "{}", commands(&h).detail);
        h.commands[0].from_block = Some((at + 600_000_000) / BLOCK_NS);
        assert_eq!(result(&commands(&h)), "fail");
        h.commands[0].from_block = None;
        h.commands[0].failed = Some("answered 500".into());
        assert_eq!(result(&commands(&h)), "fail");
    }

    fn ep(key: &str, severity: &str, raised_s: u64, cleared_s: Option<u64>) -> Episode {
        Episode {
            key: key.into(),
            severity: severity.into(),
            raised_ns: H0 + raised_s * S,
            cleared_ns: cleared_s.map(|c| H0 + c * S),
            clear_reason: None,
            text: String::new(),
        }
    }

    #[test]
    fn check_8_alarms() {
        let mut h = clean();
        h.faults.push(fault("freeze-engine", "soak-1", 100, 4, json!({ "engine": "engine-a", "ms": 4_000 }), json!({})));
        h.alarms.push(ep("engine-down:a", "critical", 103, Some(106)));
        assert_eq!(result(&alarms(&h)), "pass", "{}", alarms(&h).detail);
        // Not cleared.
        h.alarms[0].cleared_ns = None;
        assert_eq!(result(&alarms(&h)), "fail");
        // A critical alarm nothing explains.
        let mut h = clean();
        h.alarms.push(ep("on-fallback", "critical", 300, Some(301)));
        assert_eq!(result(&alarms(&h)), "fail");
        h.faults.push(fault("kill-output", "soak-1", 299, 0, json!({}), json!({})));
        assert_eq!(result(&alarms(&h)), "pass");
    }

    #[test]
    fn check_9_neighbours_untouched() {
        let mut h = clean();
        h.faults.push(fault("kill-both-engines", "soak-2", 100, 0, json!({}), json!({})));
        assert_eq!(result(&neighbours(&h)), "pass");
        off_engines(&mut h, 101, 50, Source::Fallback);
        let c = neighbours(&h);
        assert_eq!(result(&c), "fail");
        assert!(c.detail.contains("soak-2"), "{}", c.detail);
        // Its own fault that lasted too long is check 2's, not a neighbour's.
        h.faults.push(fault("kill-output", "soak-1", 101, 0, json!({}), json!({})));
        assert_eq!(result(&neighbours(&h)), "pass", "{}", neighbours(&h).detail);
    }

    #[test]
    fn check_10_assistant() {
        let mut h = clean();
        assert_eq!(result(&assistant(&h)), "not_judged");
        h.assistant.push(AssistantTry { kind: "allowed".into(), as_it_should: true, detail: String::new() });
        h.assistant.push(AssistantTry { kind: "stop-with-key".into(), as_it_should: true, detail: String::new() });
        assert_eq!(result(&assistant(&h)), "pass");
        h.assistant[1].as_it_should = false;
        assert_eq!(result(&assistant(&h)), "fail", "a stop with the assistant's key was carried out");
    }

    #[test]
    fn check_11_growth() {
        let mut h = clean();
        let m = |rss: u64, files: u64| -> Medians { BTreeMap::from([("soak-1 engine-a".to_owned(), (rss, files))]) };
        h.baseline = Some(m(100_000_000, 20));
        h.medians = Some(m(115_000_000, 22));
        h.baseline_folder_bytes = Some(10_000_000);
        h.folder_bytes = Some(40_000_000);
        h.hours_since_baseline = 3.0;
        assert_eq!(result(&growth(&h)), "pass", "{}", growth(&h).detail);
        h.medians = Some(m(125_000_000, 22));
        assert_eq!(result(&growth(&h)), "fail", "memory up 25 %");
        h.medians = Some(m(100_000_000, 25));
        assert_eq!(result(&growth(&h)), "fail", "open files up 25 %");
        h.medians = Some(m(100_000_000, 20));
        h.folder_bytes = Some(70_000_000);
        assert_eq!(result(&growth(&h)), "fail", "60 MB in under a day");
        h.hour = BASELINE_HOUR;
        assert_eq!(result(&growth(&h)), "not_judged");
    }

    #[test]
    fn check_12_restarts() {
        let mut h = clean();
        let ev = |at_s: u64, kind: &str| json!({ "event": "died", "station": "soak-1", "kind": kind, "wall_ms": (H0 + at_s * S) / 1_000_000 });
        h.events.push(ev(100, "engine-b"));
        h.faults.push(fault("kill-engine", "soak-1", 100, 0, json!({ "engine": "engine-b" }), json!({})));
        assert_eq!(result(&restarts(&h)), "pass");
        h.events.push(ev(200, "engine-a"));
        assert_eq!(result(&restarts(&h)), "fail");
    }

    #[test]
    fn faults_and_commands_come_from_the_steps() {
        let steps = vec![
            json!({ "planned": true, "result": "done", "step": "kill-output", "station": "soak-1", "whole_machine": false, "wall_ns": 5, "lasts_ms": 0, "settings": {}, "detail": {} }),
            json!({ "planned": true, "result": "skipped", "step": "disk-full", "station": "soak-1", "wall_ns": 6 }),
            json!({ "planned": true, "result": "done", "step": "skip", "station": "soak-1", "wall_ns": 7,
                    "detail": { "sent_wall_ns": 7, "answered_wall_ns": 8, "answer": { "from_block": 40 } } }),
            json!({ "result": "failed", "step": "resume", "station": "soak-1", "wall_ns": 9, "detail": "answered 500" }),
        ];
        let f = Fault::from_steps(&steps);
        assert_eq!(f.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["kill-output", "skip"]);
        let c = Command::from_steps(&steps, "soak-1");
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].from_block, Some(40));
        let reload = [json!({ "planned": true, "result": "done", "step": "reload-log", "station": "soak-1", "wall_ns": 7,
                               "detail": { "sent_wall_ns": 7, "answered_wall_ns": 8, "answer": { "from_block": 0 } } })];
        assert_eq!(Command::from_steps(&reload, "soak-1")[0].from_block, None, "a reload is not timed");
        assert!(c[1].failed.is_some());
    }

    #[test]
    fn a_clean_hour_passes_every_judged_check() {
        let (checks, _) = judge(&clean());
        assert_eq!(checks.len(), 12);
        for c in &checks {
            assert_ne!(c.result, "fail", "{}: {}", c.name, c.detail);
        }
    }
}
