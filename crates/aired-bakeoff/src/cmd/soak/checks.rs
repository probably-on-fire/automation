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
    judge_runs, jumps, non_engine_runs,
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
/// Growth allowed over the 20 % whatever the size: memory, open files. A small process's
/// figures move by more than 20 % with no leak at all: an engine at 12 open files has a few
/// more while it reads the next audio files, and the allocator keeps a few MB of a busy
/// minute. A leak over 72 hours goes far beyond both.
pub const GROWTH_SLACK_BYTES: u64 = 16 << 20;
pub const GROWTH_SLACK_FILES: u64 = 8;
/// A process is compared from its first hour with at least this many samples (minutes).
pub const GROWTH_MIN_SAMPLES: u64 = 10;
/// How a check with nothing to judge says so (no fault of its kind this hour, say): allowed,
/// unlike a check that could not be judged, which leaves the run incomplete.
pub const NOTHING_TO_JUDGE: &str = "nothing to judge: ";

/// The outputs' clock over the run. An output stamps its tap with its own clock: real time
/// plus the test clock offset the soak steps (`--test-clock-file`), while the harness times its
/// faults, its commands and the hours in real time. Every time a check compares the two, the
/// harness's time is first turned into the outputs' with this. A run that steps the
/// computer's own clock (`--allow-clock-steps`) moves both together: no change.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct OutputClock {
    /// (real time from which, the offset from then on in ns), in time order.
    pub changes: Vec<(u64, i64)>,
}

impl OutputClock {
    /// The offset's history, from the `clock-step` and `put-clock-back` steps.
    pub fn from_steps(steps: &[Value]) -> OutputClock {
        let real = |s: &Value| s["detail"]["real_clock"] == true;
        if steps.iter().any(|s| s["step"] == "clock-step" && real(s)) {
            return OutputClock::default();
        }
        let mut changes: Vec<(u64, i64)> = steps
            .iter()
            .filter(|s| s["result"] == "done")
            .filter_map(|s| {
                let at = s["wall_ns"].as_u64()?;
                match s["step"].as_str()? {
                    "clock-step" => Some((at, s["detail"]["machine_offset_ms"].as_i64()? * 1_000_000)),
                    "put-clock-back" if !real(s) => Some((at, 0)),
                    _ => None,
                }
            })
            .collect();
        changes.sort_by_key(|c| c.0);
        OutputClock { changes }
    }

    /// The offset in force at real time `real_ns`.
    pub fn offset_at(&self, real_ns: u64) -> i64 {
        self.changes.iter().rev().find(|c| c.0 <= real_ns).map_or(0, |c| c.1)
    }

    fn shift(ns: u64, by: i64) -> u64 {
        u64::try_from((i128::from(ns) + i128::from(by)).max(0)).unwrap_or(u64::MAX)
    }

    /// Real time `real_ns` as the outputs' clock read it.
    pub fn to_tap(&self, real_ns: u64) -> u64 {
        Self::shift(real_ns, self.offset_at(real_ns))
    }

    /// The span of the outputs' clock that real `[from, to]` covers (both sides of every
    /// change inside it: a step back makes the outputs' clock go over the same time twice).
    pub fn to_tap_span(&self, from: u64, to: u64) -> (u64, u64) {
        let mut v = vec![self.to_tap(from), self.to_tap(to)];
        let mut before = self.offset_at(from);
        for &(at, off) in self.changes.iter().filter(|c| c.0 > from && c.0 <= to) {
            v.push(Self::shift(at, before));
            v.push(Self::shift(at, off));
            before = off;
        }
        (v.iter().copied().min().unwrap_or(from), v.iter().copied().max().unwrap_or(to))
    }

    /// A time of the outputs' clock in real time: where steps make the outputs' clock read
    /// the same time twice, the reading nearest `near` (a real time).
    pub fn to_real(&self, tap_ns: u64, near: u64) -> u64 {
        let mut bounds: Vec<(u64, u64, i64)> = Vec::new();
        let mut from = 0;
        let mut off = 0;
        for &(at, o) in &self.changes {
            bounds.push((from, at, off));
            from = at;
            off = o;
        }
        bounds.push((from, u64::MAX, off));
        bounds
            .iter()
            .map(|&(a, b, o)| (Self::shift(tap_ns, -o), a, b))
            .filter(|&(r, a, b)| (a..b).contains(&r))
            .min_by_key(|x| x.0.abs_diff(near))
            .map_or_else(|| Self::shift(tap_ns, -self.offset_at(tap_ns)), |x| x.0)
    }
}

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
    /// Its result is known to be done (a disk-full fault is still pending until the library
    /// has said so: it explains alarms, and expects none yet).
    pub confirmed: bool,
}

impl Fault {
    /// The faults carried out, from the steps written to the results.
    pub fn from_steps(steps: &[Value]) -> Vec<Fault> {
        steps
            .iter()
            .filter(|s| s["planned"] == true && (s["result"] == "done" || (s["result"] == "pending" && s["step"] == "disk-full")))
            .filter_map(|s| {
                Some(Fault {
                    name: s["step"].as_str()?.to_owned(),
                    station: s["station"].as_str()?.to_owned(),
                    whole_machine: s["whole_machine"] == true,
                    at_ns: s["wall_ns"].as_u64()?,
                    lasts_ns: s["lasts_ms"].as_u64().unwrap_or(0) * 1_000_000,
                    settings: s["settings"].clone(),
                    detail: s["detail"].clone(),
                    confirmed: s["result"] == "done",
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
    pub pid: u32,
    pub rss_bytes: u64,
    pub open_files: u64,
}

/// The medians of each process's samples in an hour, by `<process> pid <pid>` (a process
/// started again is another one): (memory, open files, samples).
pub type Medians = std::collections::BTreeMap<String, (u64, u64, u64)>;

pub fn medians(samples: &[Sample]) -> Medians {
    let mut by: std::collections::BTreeMap<String, (Vec<u64>, Vec<u64>)> = Default::default();
    for s in samples {
        let e = by.entry(format!("{} pid {}", s.process, s.pid)).or_default();
        e.0.push(s.rss_bytes);
        e.1.push(s.open_files);
    }
    by.into_iter().map(|(k, (mut m, mut f))| (k, (median(&mut m), median(&mut f), m.len() as u64))).collect()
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
    /// This hour's medians; None when not sampled.
    pub medians: Option<Medians>,
    /// The medians of each hour judged before this one, from the second on, in order.
    pub history: Vec<Medians>,
    /// The runtime and state folders' size (record and tap aside), now and at the end of the
    /// second hour.
    pub folder_bytes: Option<u64>,
    pub baseline_folder_bytes: Option<u64>,
    /// Hours from the end of the second hour to the end of this one.
    pub hours_since_baseline: f64,
    /// The run's last hour (check 11 is judged on it).
    pub last_hour: bool,
    /// The outputs' clock offset over the run.
    pub clock: OutputClock,
    /// What went wrong keeping the tap (a piece that could not be moved aside or read).
    pub tap_problems: Vec<String>,
    /// The output's `clock_jump` events: (from block, to block, why).
    pub jump_events: Vec<(u64, u64, String)>,
}

impl Hour {
    fn own(&self) -> impl Iterator<Item = &Fault> {
        self.faults.iter().filter(|f| f.touches(&self.station))
    }

    fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Fault> + 'a {
        self.own().filter(move |f| f.name == name)
    }

    /// A real time as the outputs' clock read it.
    fn tap(&self, real_ns: u64) -> u64 {
        self.clock.to_tap(real_ns)
    }

    /// A real `[from, to]` as the span of the outputs' clock it covers.
    fn tap_span(&self, (from, to): (u64, u64)) -> (u64, u64) {
        self.clock.to_tap_span(from, to)
    }

    /// The hour's blocks (the outputs' clock), with a minute past its end (rows that start in
    /// it end there).
    fn blocks(&self) -> std::ops::Range<u64> {
        self.tap(self.from_ns) / BLOCK_NS..self.tap(self.to_ns) / BLOCK_NS + 6_000
    }

    /// Real time `ns` is in the hour.
    fn in_hour(&self, ns: u64) -> bool {
        (self.from_ns..self.to_ns).contains(&ns)
    }

    /// The tap records the outputs stamped within the hour.
    fn taps_in_hour(&self) -> Vec<TapRecord> {
        let (a, b) = (self.tap(self.from_ns), self.tap(self.to_ns));
        self.taps.iter().filter(|r| (a..b).contains(&r.wall_ns)).cloned().collect()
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
    // A fault's window is real time, turned into the outputs' clock; a log item's time is the
    // outputs' clock already (they play it when their clock reads it).
    for f in h.own() {
        match f.name.as_str() {
            "kill-both-engines" => push("both engines killed", h.tap_span(f.window(0.0, 3.0)), BOTH_ENGINES_BLOCKS),
            "kill-output" => push("output killed (1 s after it plays again)", h.tap_span(f.window(0.0, 5.0)), OUTPUT_FAULT_BLOCKS),
            "freeze-output" => push("output frozen (1 s after it plays again)", h.tap_span(f.window(0.0, 3.0)), OUTPUT_FAULT_BLOCKS),
            "clock-step" => {
                // When the computer's own clock is stepped, the harness and the outputs move
                // together and the jump lands up to the step before the time the step was
                // asked for: the window reaches back that far.
                let back = f.settings["step_ms"].as_i64().unwrap_or(0).unsigned_abs() as f64 / 1e3 + 0.5;
                push("clock step (1 s after the jump)", h.tap_span(f.window(back, 2.0)), OUTPUT_FAULT_BLOCKS);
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

/// Could not be judged: the run is incomplete.
fn not_judged(name_index: usize, why: impl Into<String>) -> Check {
    Check::not_judged(NAMES[name_index], why)
}

/// Nothing of its kind happened this hour: allowed.
fn nothing_to_judge(name_index: usize, why: impl AsRef<str>) -> Check {
    Check::not_judged(NAMES[name_index], format!("{NOTHING_TO_JUDGE}{}", why.as_ref()))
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
            let (a, b) = h.tap_span(f.window(0.0, 10.0));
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
        .map(|f| OffAir { fault: f.name.clone(), at_ns: f.at_ns, off_air_ms: off_air(&h.taps, h.tap(f.at_ns), h.tap(f.end_ns())) })
        .collect();
    if list.is_empty() {
        return (nothing_to_judge(2, "no output fault this hour"), list);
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
        return nothing_to_judge(3, "no hard item due this hour");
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
        .filter_map(|f| h.taps.iter().rev().find(|t| t.wall_ns <= h.tap(f.at_ns)).map(|t| t.block_index))
        .collect();
    let lines: Vec<Value> = h.aired.clone();
    let mut c = check_aired(&lines, &h.taps, r.as_ref(), &|b| h.stopped_at(b), h.blocks(), &kills, h.zero);
    // Rows that start in the hour are checked to their end (a minute past it); holes only in
    // the hour itself (the minute past it is the next hour's).
    let hour = h.tap(h.from_ns) / BLOCK_NS..h.tap(h.to_ns) / BLOCK_NS;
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
        return nothing_to_judge(6, "no command this hour");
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
        let hd = heard(&h.taps, b, h.tap(c.sent_ns), h.tap(c.answered_ns));
        let ok = hd.from_engine && hd.ms_after_request.is_some_and(|m| m <= limit);
        if !ok {
            bad.push(format!("{} at block {b}: {hd:?}", c.name));
        }
        timed.push((c.name.clone(), hd.ms_after_request));
    }
    verdict(6, bad.is_empty(), format!("limit {limit} ms; {} commands, timed {timed:?}; late or not heard: {bad:?}", cmds.len()))
}

/// An alarm the product must raise, and the real time by which it can be told whether it did
/// (and cleared it): the hour holding that time judges it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Expectation {
    pub alarm: ExpectAlarm,
    pub due_ns: u64,
}

/// Fallback or silence on the main output for over this many blocks raises `on-fallback`
/// (over 1 s, and the supervisor reads the output about ten times a second).
pub const ON_FALLBACK_BLOCKS: u64 = 150;
/// A process down for over this long has a stale heartbeat (2 s) and its alarm is due.
pub const DOWN_ALARM_NS: u64 = 3 * S;

/// How long `kind` of this station was down after it died in `[from, to]` (real time): from
/// its `died` event to its next start; to the end of the hour if it never came back.
fn down_after(h: &Hour, kind: &str, (from, to): (u64, u64)) -> Option<(u64, u64)> {
    let ms = |e: &Value| e["wall_ms"].as_u64().map(|m| m * 1_000_000);
    let died = h.events.iter().filter(|e| e["event"] == "died" && e["kind"] == kind).filter_map(ms).find(|t| (from..=to).contains(t))?;
    let back = h
        .events
        .iter()
        .filter(|e| matches!(e["event"].as_str(), Some("started" | "restarted" | "adopted")) && e["kind"] == kind)
        .filter_map(ms)
        .filter(|t| *t >= died)
        .min()
        .unwrap_or(h.to_ns.max(died));
    Some((died, back - died))
}

/// What each kind of fault must make the product say, from the alarm table of
/// `docs/engine/station.md`, and the alarms the faults explain (raised in a window after
/// them). Kinds with no alarm to expect, and why:
///
/// - kill-engine, kill-output: back within 3 s, the heartbeat (2 s) never went stale: none;
///   down longer: `engine-down:<a|b>` / `output-down:main`, raised and cleared.
/// - freeze-engine, freeze-output: 3 s or more: as above; shorter: none.
/// - freeze-supervisor: over 5 s, `supervisor-stalled` (it clears 10 minutes later); shorter:
///   none.
/// - kill-supervisor, kill-fallback, kill-library: no alarm exists for them (see the report:
///   a product gap for the fallback and the library).
/// - a missing file: `file-missing:<item>`; a damaged one also `file-rejected:<path>`.
/// - a missing log: `no-log` while the hour it leaves out plays, cleared after it.
/// - an invalid log: `log-invalid:<file>`, cleared when it is deleted.
/// - disk full (once the library said so): `disk-low`, raised and cleared.
/// - a clock step over 5 s: `clock-jump` (it clears an hour later); 0.5 s: none.
/// - the main output on fallback or silence over a second (whatever the cause, but the
///   silence watch's own switch, which raises `silence`): `on-fallback`, raised and cleared.
/// - loads, skip, play now, stop and resume, reload: none.
pub fn alarm_rules(h: &Hour) -> (Vec<Expectation>, Vec<Explain>) {
    let (mut expect, mut explain) = (Vec::new(), Vec::new());
    let mut xp = |key: &str, (from_ns, to_ns): (u64, u64), why: &str| explain.push(Explain { key: key.into(), from_ns, to_ns, why: why.into() });
    for f in h.own() {
        let after = |s: f64| f.window(1.0, s);
        match f.name.as_str() {
            "kill-engine" | "freeze-engine" | "kill-both-engines" => xp("engine-down:*", after(15.0), &f.name),
            "kill-output" | "freeze-output" => xp("output-down:*", after(15.0), &f.name),
            "missing-file-in-log" | "corrupt-file-in-log" => {
                let end = f.detail["item_ns"].as_u64().unwrap_or(f.at_ns) + 120 * S;
                for k in ["file-missing:*", "file-failed:*", "file-rejected:*", "item-skipped:*", "render-error", "log-edit-waits", "on-fallback", "silence"] {
                    xp(k, (f.at_ns.saturating_sub(S), end), &f.name);
                }
            }
            "missing-log" => {
                if let Some(b) = f.detail["missing_to_ns"].as_u64() {
                    for k in ["no-log", "log-runs-out", "log-edit-waits", "on-fallback", "silence"] {
                        xp(k, (f.at_ns.saturating_sub(S), b + 120 * S), &f.name);
                    }
                }
            }
            "invalid-log-dropped" => xp("log-invalid:*", after(15.0), &f.name),
            "disk-full" => {
                for k in ["disk-low", "file-rejected:*"] {
                    xp(k, after(30.0), &f.name);
                }
            }
            "clock-step" => {
                for k in ["clock-jump", "clock-moved-back", "record-gap", "late-state", "late-command"] {
                    xp(k, after(120.0), &f.name);
                }
            }
            "freeze-supervisor" => {
                for k in ["supervisor-stalled", "watch-stalled"] {
                    xp(k, after(60.0), &f.name);
                }
            }
            "cpu-load" | "disk-load" => {
                for k in ["supervisor-stalled", "watch-stalled", "late-state", "late-command", "status-unreadable:*", "record-held"] {
                    xp(k, after(60.0), &f.name);
                }
            }
            _ => {}
        }
        if matches!(f.name.as_str(), "kill-both-engines" | "kill-output" | "freeze-output" | "clock-step") {
            xp("on-fallback", after(15.0), &f.name);
        }
    }
    for f in h.own() {
        let mut ex = |key: String, (from_ns, to_ns): (u64, u64), clear: bool, due_ns: u64, why: &str| {
            expect.push(Expectation { alarm: ExpectAlarm { key, from_ns, to_ns, must_clear: clear, why: why.into() }, due_ns });
        };
        let (at, end) = (f.at_ns, f.end_ns());
        let down = |kind: &str| down_after(h, kind, (at.saturating_sub(S), at + 30 * S)).filter(|d| d.1 > DOWN_ALARM_NS);
        match f.name.as_str() {
            "kill-engine" | "kill-both-engines" => {
                let kinds: Vec<&str> = if f.name == "kill-engine" { f.engine().into_iter().collect() } else { vec!["engine-a", "engine-b"] };
                for kind in kinds {
                    if let Some((died, d)) = down(kind) {
                        let key = format!("engine-down:{}", kind.trim_start_matches("engine-"));
                        ex(key, (died, died + d + 10 * S), true, died + d + 30 * S, "engine down over 3 s");
                    }
                }
            }
            "freeze-engine" if f.settings["ms"].as_u64().unwrap_or(0) >= 3_000 => {
                let key = format!("engine-down:{}", f.engine().unwrap_or("?").trim_start_matches("engine-"));
                ex(key, (at, end + 8 * S), true, end + 30 * S, "engine frozen 3 s or more");
            }
            "kill-output" => {
                if let Some((died, d)) = down("output-main") {
                    ex("output-down:main".into(), (died, died + d + 10 * S), true, died + d + 30 * S, "output down over 3 s");
                }
            }
            "freeze-output" if f.lasts_ns >= 3 * S => ex("output-down:main".into(), (at, end + 5 * S), true, end + 30 * S, "output frozen 3 s or more"),
            "freeze-supervisor" if f.lasts_ns > 5 * S => ex("supervisor-stalled".into(), (at, end + 10 * S), false, end + 15 * S, "supervisor held up over 5 s"),
            "missing-file-in-log" | "corrupt-file-in-log" => {
                let item = f.detail["item_ns"].as_u64().unwrap_or(at);
                if let Some(id) = f.detail["item_id"].as_str() {
                    ex(format!("file-missing:{id}"), (at, item + 30 * S), false, item + 30 * S, "an item's file is not in the library");
                }
                if f.name == "corrupt-file-in-log" {
                    ex("file-rejected:*".into(), (at, at + 120 * S), false, at + 120 * S, "the library cannot use the damaged file");
                }
            }
            "missing-log" => {
                if let (Some(a), Some(b)) = (f.detail["missing_from_ns"].as_u64(), f.detail["missing_to_ns"].as_u64()) {
                    ex("no-log".into(), (a.saturating_sub(60 * S), a + 120 * S), true, b + 120 * S, "no log for the hour it leaves out");
                }
            }
            "invalid-log-dropped" => {
                let name = f.detail["file"].as_str().and_then(|p| std::path::Path::new(p).file_name()).map(|n| n.to_string_lossy().into_owned());
                ex(format!("log-invalid:{}", name.unwrap_or_default()), (at, at + 15 * S), true, end + 30 * S, "invalid log dropped, then deleted");
            }
            "clock-step" if f.settings["step_ms"].as_i64().unwrap_or(0).unsigned_abs() > 5_000 => {
                ex("clock-jump".into(), (at, at + 15 * S), false, at + 20 * S, "clock stepped over 5 s (clears by itself an hour later)");
            }
            "disk-full" if f.confirmed => ex("disk-low".into(), (at, end + 30 * S), true, end + 60 * S, "the library's disk full"),
            _ => {}
        }
    }
    // Fallback or silence on the main output for over a second, outside a stop, and not the
    // silence watch's own switch (which raises `silence`).
    // A run the hour's start cuts began in the hour before (judged there); one its end cuts
    // need not have cleared yet. Judged in this hour.
    let supervisor_starts: Vec<(u64, u64)> = h.own().filter(|f| f.name == "kill-supervisor").map(|f| f.window(0.0, 60.0)).collect();
    let taps = h.taps_in_hour();
    let (first, last) = (taps.first().map(|r| r.wall_ns), taps.last().map(|r| r.wall_ns));
    for j in judged_runs(h).iter().filter(|j| j.run.blocks > ON_FALLBACK_BLOCKS && !h.stopped_at(j.run.from_block)) {
        if Some(j.run.start_wall_ns) == first {
            continue;
        }
        let start = h.clock.to_real(j.run.start_wall_ns, h.from_ns);
        let stop = h.clock.to_real(j.run.end_wall_ns, start);
        let watch = h.alarms.iter().any(|e| e.key == "silence" && (start.saturating_sub(5 * S)..=stop).contains(&e.raised_ns));
        let starting = supervisor_starts.iter().any(|(a, b)| (*a..=*b).contains(&start));
        if !watch && !starting {
            expect.push(Expectation {
                alarm: ExpectAlarm {
                    key: "on-fallback".into(),
                    from_ns: start.saturating_sub(S),
                    to_ns: start + 10 * S,
                    must_clear: Some(j.run.end_wall_ns) != last,
                    why: format!("{} blocks of fallback or silence on air", j.run.blocks),
                },
                due_ns: h.from_ns,
            });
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

/// 8. Every alarm the faults must raise by this hour was raised (and cleared); no alarm of
/// any severity raised in the hour that no fault explains.
pub fn alarms(h: &Hour) -> Check {
    let (all, explain) = alarm_rules(h);
    let expect: Vec<ExpectAlarm> = all.iter().filter(|x| h.in_hour(x.due_ns)).map(|x| x.alarm.clone()).collect();
    // Expectations due in another hour still explain their alarms here.
    let explain: Vec<Explain> = explain
        .into_iter()
        .chain(all.iter().map(|x| Explain { key: x.alarm.key.clone(), from_ns: x.alarm.from_ns, to_ns: x.alarm.to_ns, why: x.alarm.why.clone() }))
        .collect();
    let c = check_alarms(&h.alarms, &expect, &explain);
    let unmet: Vec<&ExpectAlarm> = c.expected.iter().filter(|(_, m)| !m).map(|(x, _)| x).collect();
    let unexplained: Vec<&Episode> = c.unexplained_critical.iter().chain(c.unexplained_warnings.iter()).filter(|e| h.in_hour(e.raised_ns)).collect();
    verdict(
        7,
        unmet.is_empty() && unexplained.is_empty(),
        format!(
            "{} expected, not met: {:?}; unexplained: {:?}",
            c.expected.len(),
            unmet.iter().map(|x| (&x.key, &x.why)).collect::<Vec<_>>(),
            unexplained.iter().map(|e| (&e.key, &e.severity, &e.text)).collect::<Vec<_>>()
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
    // Alarms and the supervisor's events are real time; the tap is the outputs' clock.
    let near_in = |at: u64, frame: &dyn Fn((u64, u64)) -> (u64, u64)| {
        others
            .iter()
            .find(|f| {
                let (a, b) = frame(f.window(1.0, 15.0));
                (a..=b).contains(&at)
            })
            .map(|f| format!("{} on {}", f.name, f.station))
    };
    let near = |at: u64| near_in(at, &|w| w);
    let near_tap = |at: u64| near_in(at, &|w| h.tap_span(w));
    let mut hits = Vec::new();
    // (A run that started inside one of this station's own faults but lasted too long is that
    // fault's, judged by check 2.)
    for j in judged_runs(h).iter().filter(|j| j.cause.is_none() && j.too_long_for.is_none()) {
        if let Some(f) = near_tap(j.run.start_wall_ns) {
            hits.push(format!("{} blocks off the engines during {f}", j.run.blocks));
        }
    }
    let (expect, explain) = alarm_rules(h);
    let expect: Vec<ExpectAlarm> = expect.into_iter().map(|x| x.alarm).collect();
    let c = check_alarms(&h.alarms, &expect, &explain);
    for e in c.unexplained_critical.iter().chain(c.unexplained_warnings.iter()).filter(|e| h.in_hour(e.raised_ns)) {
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
        return nothing_to_judge(9, "no assistant request this hour (they are tried from task H3 on)");
    }
    let bad: Vec<&AssistantTry> = h.assistant.iter().filter(|a| !a.as_it_should).collect();
    let stops = h.assistant.iter().filter(|a| a.kind == "stop-with-key").count();
    verdict(9, bad.is_empty() && stops >= 1, format!("{} tried, {stops} stops with the assistant's key; wrong: {bad:?}", h.assistant.len()))
}

/// 11. Judged on the run's last hour: each process's memory and open files within 20 % (and
/// [`GROWTH_SLACK_BYTES`], [`GROWTH_SLACK_FILES`]) of the second hour's (a process started
/// since, from its own first hour with [`GROWTH_MIN_SAMPLES`] samples); the folders grown by
/// less than 50 MB a day. Before the last hour the figures are written for a person to read.
pub fn growth(h: &Hour) -> Check {
    if h.hour <= BASELINE_HOUR {
        let why = format!("the second hour (hour {}) is the baseline", BASELINE_HOUR + 1);
        return if h.last_hour { not_judged(10, format!("the run is too short: {why}")) } else { nothing_to_judge(10, why) };
    }
    let mut bad = Vec::new();
    let mut said = Vec::new();
    let pct = |v: u64, b: u64| if b == 0 { 0.0 } else { (v as f64 / b as f64 - 1.0) * 100.0 };
    match &h.medians {
        Some(now) => {
            let mut young = Vec::new();
            for (p, (m, f, _)) in now {
                let Some((bm, bf, _)) = h.history.iter().find_map(|hm| hm.get(p).filter(|b| b.2 >= GROWTH_MIN_SAMPLES)) else {
                    young.push(p.as_str());
                    continue;
                };
                let over = |v: u64, b: u64, slack: u64| v as f64 > b as f64 * (1.0 + GROWTH_LIMIT) + slack as f64;
                said.push(format!("{p}: memory {:+.0} %, open files {bf} -> {f}", pct(*m, *bm)));
                if over(*m, *bm, GROWTH_SLACK_BYTES) {
                    bad.push(format!("{p} memory {bm} -> {m} bytes"));
                }
                if over(*f, *bf, GROWTH_SLACK_FILES) {
                    bad.push(format!("{p} open files {bf} -> {f}"));
                }
            }
            if !young.is_empty() {
                said.push(format!("started too recently to compare: {young:?}"));
            }
        }
        None => said.push("processes not sampled on this system".into()),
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
    if !h.last_hour {
        return nothing_to_judge(10, format!("judged on the run's last hour; so far: {}; over the limits now: {bad:?}", said.join("; ")));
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

/// A stretch of the hour with no tap record over this is a hole in the tap.
pub const TAP_GAP_NS: u64 = S;
/// The hour's first and last records within this of its edges.
pub const TAP_EDGE_NS: u64 = 2 * S;

/// Where an output may stop stamping its tap, or jump in its block numbers: its own restart
/// or freeze, and a clock step (the outputs' clock).
fn tap_allowances(h: &Hour) -> Vec<Allowance> {
    let mut out = Vec::new();
    for f in h.own() {
        let (cause, window, max_ns) = match f.name.as_str() {
            "kill-output" => ("output restarted (it skips the time it was down)", f.window(0.0, 10.0), 10 * S),
            "freeze-output" => ("output frozen", f.window(0.0, 3.0), f.lasts_ns + 3 * S),
            "clock-step" => {
                let step = f.settings["step_ms"].as_i64().unwrap_or(0).unsigned_abs() * 1_000_000;
                ("clock step", f.window(step as f64 / 1e9 + 0.5, 3.0), step + S)
            }
            _ => continue,
        };
        let (from_wall_ns, to_wall_ns) = h.tap_span(window);
        out.push(Allowance { cause: cause.into(), from_wall_ns, to_wall_ns, max_blocks: max_ns / BLOCK_NS });
    }
    out
}

/// Where the hour's tap is not whole: a piece that could not be kept or read, no record near
/// the hour's start or end, a stretch with no record, or a jump in the block numbers that no
/// restart, freeze or clock jump of the output explains.
pub fn tap_gaps(h: &Hour) -> Vec<String> {
    let mut out = h.tap_problems.clone();
    let (a, b) = (h.tap(h.from_ns), h.tap(h.to_ns));
    let taps = h.taps_in_hour();
    let allow = tap_allowances(h);
    let explained = |w: u64| allow.iter().any(|al| (al.from_wall_ns..=al.to_wall_ns).contains(&w));
    match (taps.first(), taps.last()) {
        (Some(f), Some(l)) => {
            if f.wall_ns > a + TAP_EDGE_NS {
                out.push(format!("no tap for the first {:.1} s of the hour", (f.wall_ns - a) as f64 / 1e9));
            }
            if l.wall_ns + TAP_EDGE_NS < b {
                out.push(format!("no tap for the last {:.1} s of the hour", (b - l.wall_ns) as f64 / 1e9));
            }
        }
        _ => out.push("no tap at all for the hour".into()),
    }
    let holes: Vec<String> = taps
        .windows(2)
        .filter(|w| w[1].wall_ns.saturating_sub(w[0].wall_ns) > TAP_GAP_NS && !explained(w[1].wall_ns))
        .map(|w| format!("nothing in the tap for {:.1} s after block {}", (w[1].wall_ns - w[0].wall_ns) as f64 / 1e9, w[0].block_index))
        .collect();
    let jumps: Vec<String> = jumps(&taps, &allow, &h.jump_events)
        .iter()
        .filter(|j| j.cause.is_none())
        .map(|j| format!("block {} followed by block {}", j.after_block, j.next_block))
        .collect();
    for (what, v) in [("holes", holes), ("jumps", jumps)] {
        if !v.is_empty() {
            out.push(format!("{} {what}: {:?}", v.len(), v.iter().take(5).collect::<Vec<_>>()));
        }
    }
    out
}

/// The hour's twelve checks, and its figures (the output faults' time off air). A tap that is
/// not whole fails the checks that read it (1, 2, 5 and 6): what is missing proves nothing.
pub fn judge(h: &Hour) -> (Vec<Check>, Value) {
    let (c3, off) = output_faults(h);
    let mut checks = vec![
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
    let gaps = tap_gaps(h);
    if !gaps.is_empty() {
        for i in [0, 1, 4, 5] {
            let c = &checks[i];
            checks[i] = Check::judge(&c.name, false, format!("the tap is not whole: {gaps:?}; {}", c.detail));
        }
    }
    (checks, json!({ "output_off_air": off, "tap_gaps": gaps }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            confirmed: true,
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

    fn m(rows: &[(&str, u64, u64, u64)]) -> Medians {
        rows.iter().map(|(k, rss, files, n)| ((*k).to_owned(), (*rss, *files, *n))).collect()
    }

    #[test]
    fn check_11_growth() {
        let mut h = clean();
        h.last_hour = true;
        h.history = vec![m(&[("soak-1 engine-a pid 10", 100_000_000, 20, 60)])];
        h.medians = Some(m(&[("soak-1 engine-a pid 10", 115_000_000, 22, 60)]));
        h.baseline_folder_bytes = Some(10_000_000);
        h.folder_bytes = Some(40_000_000);
        h.hours_since_baseline = 3.0;
        assert_eq!(result(&growth(&h)), "pass", "{}", growth(&h).detail);
        h.medians = Some(m(&[("soak-1 engine-a pid 10", 140_000_000, 22, 60)]));
        assert_eq!(result(&growth(&h)), "fail", "memory up 40 %");
        h.medians = Some(m(&[("soak-1 engine-a pid 10", 100_000_000, 40, 60)]));
        assert_eq!(result(&growth(&h)), "fail", "open files doubled");
        h.medians = Some(m(&[("soak-1 engine-a pid 10", 100_000_000, 20, 60)]));
        h.folder_bytes = Some(70_000_000);
        assert_eq!(result(&growth(&h)), "fail", "60 MB in under a day");
        h.hour = BASELINE_HOUR;
        assert_eq!(result(&growth(&h)), "not_judged");
    }

    #[test]
    fn check_11_is_judged_on_the_last_hour_only() {
        let mut h = clean();
        h.history = vec![m(&[("soak-1 engine-a pid 10", 100_000_000, 20, 60)])];
        h.medians = Some(m(&[("soak-1 engine-a pid 10", 140_000_000, 20, 60)]));
        let c = growth(&h);
        assert_eq!(outcome(&c), "nothing to judge", "an hour before the last only reports: {}", c.detail);
        assert!(c.detail.contains("40"), "the figures are written for a person: {}", c.detail);
        h.last_hour = true;
        assert_eq!(result(&growth(&h)), "fail");
    }

    #[test]
    fn check_11_has_an_absolute_slack() {
        let mut h = clean();
        h.last_hour = true;
        // 12 open files at the second hour, 17 at the last (+42 %): a few audio files open.
        h.history = vec![m(&[("soak-1 engine-a pid 10", 30_000_000, 12, 60)])];
        h.medians = Some(m(&[("soak-1 engine-a pid 10", 30_000_000 + 12_000_000, 17, 60)]));
        assert_eq!(result(&growth(&h)), "pass", "{}", growth(&h).detail);
        h.medians = Some(m(&[("soak-1 engine-a pid 10", 30_000_000, 12 + 3 + GROWTH_SLACK_FILES, 60)]));
        assert_eq!(result(&growth(&h)), "fail", "over 20 % and the slack");
    }

    #[test]
    fn check_11_a_restarted_process_is_compared_from_its_own_start() {
        let mut h = clean();
        h.last_hour = true;
        h.history = vec![
            m(&[("soak-1 engine-a pid 10", 100_000_000, 20, 60)]),
            m(&[("soak-1 engine-a pid 10", 100_000_000, 20, 20), ("soak-1 engine-a pid 20", 300_000_000, 20, 40)]),
        ];
        h.medians = Some(m(&[("soak-1 engine-a pid 20", 310_000_000, 20, 60)]));
        assert_eq!(result(&growth(&h)), "pass", "{}", growth(&h).detail);
        h.medians = Some(m(&[("soak-1 engine-a pid 20", 400_000_000, 20, 60)]));
        assert_eq!(result(&growth(&h)), "fail", "{}", growth(&h).detail);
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

    /// pass, fail, "nothing to judge" (allowed) or not_judged (the run is incomplete).
    fn outcome(c: &Check) -> &'static str {
        if c.result == "not_judged" && c.detail.starts_with(NOTHING_TO_JUDGE) { "nothing to judge" } else { c.result }
    }

    #[test]
    fn a_clean_hour_passes_every_judged_check() {
        let (checks, _) = judge(&clean());
        let got: Vec<&str> = checks.iter().map(outcome).collect();
        let n = "nothing to judge";
        assert_eq!(got, ["pass", "pass", n, "pass", "pass", "pass", n, "pass", "pass", n, n, "pass"], "{checks:#?}");
    }

    #[test]
    fn a_check_that_cannot_be_judged_is_not_a_pass() {
        let mut h = clean();
        h.silence_seconds = 0;
        assert_eq!(outcome(&silence(&h)), "not_judged");
        h.reference = None;
        assert_eq!(outcome(&record(&h)), "not_judged");
    }

    // --- C1: the outputs' clock ----------------------------------------------------------

    /// The hour's taps as the outputs stamp them under `clock` (their blocks unchanged).
    fn under(mut h: Hour, clock: OutputClock) -> Hour {
        for r in &mut h.taps {
            r.wall_ns = clock.to_tap(r.wall_ns);
        }
        h.clock = clock;
        h
    }

    /// +7.5 s, -7.5 s, and 0 changing to +8 s at 50 s into the hour.
    fn clocks() -> Vec<(&'static str, OutputClock)> {
        vec![
            ("+7.5 s", OutputClock { changes: vec![(0, 7_500_000_000)] }),
            ("-7.5 s", OutputClock { changes: vec![(0, -7_500_000_000)] }),
            ("0 then +8 s", OutputClock { changes: vec![(H0 + 50 * S, 8_000_000_000)] }),
        ]
    }

    #[test]
    fn the_clock_converts_both_ways() {
        let c = OutputClock::from_steps(&[
            json!({ "step": "clock-step", "result": "done", "wall_ns": 100, "detail": { "machine_offset_ms": 8_000, "real_clock": false } }),
            json!({ "step": "clock-step", "result": "failed", "wall_ns": 150, "detail": "no" }),
            json!({ "step": "put-clock-back", "result": "done", "wall_ns": 200, "detail": { "was_ms": 8_000 } }),
        ]);
        assert_eq!(c.changes, [(100, 8_000_000_000), (200, 0)]);
        assert_eq!(c.to_tap(50), 50);
        assert_eq!(c.to_tap(120), 8_000_000_120);
        assert_eq!(c.to_real(8_000_000_120, 100), 120);
        assert_eq!(c.to_real(8_000_000_120, 8_000_000_000), 8_000_000_120, "after the step back, the same reading again");
        assert_eq!(c.to_tap_span(50, 250), (50, 8_000_000_200));
        let real = [json!({ "step": "clock-step", "result": "done", "wall_ns": 100, "detail": { "machine_offset_ms": 500, "real_clock": true } })];
        assert!(OutputClock::from_steps(&real).changes.is_empty(), "the computer's own clock moves the harness too");
    }

    #[test]
    fn check_2_under_a_stepped_clock() {
        for (name, clock) in clocks() {
            let mut h = clean();
            h.faults.push(fault("kill-output", "soak-1", 300, 0, json!({}), json!({})));
            off_engines(&mut h, 300, 50, Source::Silence);
            let h = under(h, clock.clone());
            assert_eq!(result(&off_engine(&h)), "pass", "{name}: {}", off_engine(&h).detail);
            let mut h = clean();
            h.faults.push(fault("kill-output", "soak-1", 300, 0, json!({}), json!({})));
            off_engines(&mut h, 300, OUTPUT_FAULT_BLOCKS + 1, Source::Silence);
            assert_eq!(result(&off_engine(&under(h, clock))), "fail", "{name}: too long all the same");
        }
    }

    #[test]
    fn check_3_under_a_stepped_clock() {
        for (name, clock) in clocks() {
            let mut h = clean();
            h.faults.push(fault("freeze-output", "soak-1", 300, 0, json!({ "ms": 300 }), json!({})));
            let at = H0 + 300 * S;
            h.taps.retain(|r| !(at..at + 300_000_000).contains(&r.wall_ns));
            let h = under(h, clock);
            let (c, off) = output_faults(&h);
            assert_eq!(result(&c), "pass", "{name}: {}", c.detail);
            let ms = off[0].off_air_ms.unwrap();
            assert!((ms - 300.0).abs() < 11.0, "{name}: {ms}");
        }
    }

    #[test]
    fn check_7_under_a_stepped_clock() {
        for (name, clock) in [
            ("+0.5 s", OutputClock { changes: vec![(0, 500_000_000)] }),
            ("-0.5 s", OutputClock { changes: vec![(0, -500_000_000)] }),
            ("0 then +0.5 s", OutputClock { changes: vec![(H0 + 100 * S, 500_000_000)] }),
        ] {
            let at = H0 + 200 * S;
            // The block the command takes effect from, in the outputs' frame: heard 150 ms
            // after it was sent.
            let block = clock.to_tap(at + 150_000_000) / BLOCK_NS;
            let mut h = under(clean(), clock.clone());
            // Blocks follow the outputs' clock here: re-number them so each block is played
            // at its own time.
            for r in &mut h.taps {
                r.block_index = r.wall_ns / BLOCK_NS;
            }
            h.commands.push(Command { name: "skip".into(), sent_ns: at, answered_ns: at + 5_000_000, from_block: Some(block), failed: None });
            assert_eq!(result(&commands(&h)), "pass", "{name}: {}", commands(&h).detail);
            h.commands[0].from_block = Some(clock.to_tap(at + 600_000_000) / BLOCK_NS);
            assert_eq!(result(&commands(&h)), "fail", "{name}: 600 ms is late all the same");
        }
    }

    #[test]
    fn check_9_under_a_stepped_clock() {
        for (name, clock) in clocks() {
            // Its own output fault at 300 s; other stations' faults around it.
            let mut h = clean();
            h.faults.push(fault("kill-output", "soak-1", 300, 0, json!({}), json!({})));
            h.faults.push(fault("kill-both-engines", "soak-2", 285, 0, json!({}), json!({})));
            h.faults.push(fault("kill-both-engines", "soak-2", 300, 0, json!({}), json!({})));
            off_engines(&mut h, 300, 50, Source::Silence);
            let h = under(h, clock.clone());
            assert_eq!(result(&neighbours(&h)), "pass", "{name}: {}", neighbours(&h).detail);
            // Off the engines while the other station's fault is under way: it reached this
            // one.
            let mut h = clean();
            h.faults.push(fault("kill-both-engines", "soak-2", 100, 0, json!({}), json!({})));
            off_engines(&mut h, 101, 50, Source::Fallback);
            assert_eq!(result(&neighbours(&under(h, clock))), "fail", "{name}");
        }
    }

    // --- I1: the tap must be whole -------------------------------------------------------

    fn audio(checks: &[Check]) -> Vec<&'static str> {
        [0, 1, 4, 5].iter().map(|i| checks[*i].result).collect()
    }

    #[test]
    fn a_tap_that_stops_fails_the_audio_checks() {
        let mut h = clean();
        h.taps.retain(|r| !(H0 + 200 * S..H0 + 260 * S).contains(&r.wall_ns));
        let (c, _) = judge(&h);
        assert_eq!(audio(&c), ["fail"; 4], "{c:#?}");
        let mut h = clean();
        h.taps.clear();
        assert_eq!(audio(&judge(&h).0), ["fail"; 4]);
        let mut h = clean();
        h.taps.retain(|r| r.wall_ns < H0 + LEN - 30 * S);
        assert_eq!(audio(&judge(&h).0), ["fail"; 4], "short at the end");
    }

    #[test]
    fn a_tap_that_could_not_be_kept_fails_the_audio_checks() {
        let mut h = clean();
        h.tap_problems.push("taps/soak-1/h00003.tap: permission denied".into());
        let (c, _) = judge(&h);
        assert_eq!(audio(&c), ["fail"; 4]);
        assert!(c[0].detail.contains("permission denied"), "{}", c[0].detail);
    }

    #[test]
    fn an_output_restart_skips_blocks_and_that_is_allowed() {
        let mut h = clean();
        h.faults.push(fault("kill-output", "soak-1", 100, 0, json!({}), json!({})));
        let at = H0 + 100 * S;
        h.taps.retain(|r| !(at..at + 2 * S).contains(&r.wall_ns));
        let (c, _) = judge(&h);
        assert_eq!(c[0].result, "pass", "{}", c[0].detail);
        assert_eq!(c[1].result, "pass", "{}", c[1].detail);
    }

    #[test]
    fn a_clock_jump_the_output_reported_is_allowed() {
        let mut h = clean();
        let clock = OutputClock { changes: vec![(H0 + 200 * S, -8_000_000_000)] };
        h.faults.push(fault("clock-step", "soak-1", 200, 0, json!({ "step_ms": -8_000 }), json!({ "machine_offset_ms": -8_000 })));
        let mut h = under(h, clock);
        // The playhead follows the clock back 8 s (and plays those blocks again).
        for r in &mut h.taps {
            r.block_index = r.wall_ns / BLOCK_NS;
            r.checksum = r.block_index * 7;
        }
        let jump_at = (H0 + 200 * S) / BLOCK_NS;
        h.jump_events.push((jump_at - 1, jump_at - 800, "clock jump".into()));
        let (c, _) = judge(&h);
        assert_eq!(c[0].result, "pass", "{}", c[0].detail);
        assert!(!c[1].detail.contains("not whole"), "{}", c[1].detail);
    }

    // --- I5: what each fault must raise ----------------------------------------------------

    fn died(h: &mut Hour, kind: &str, at_s: u64, back_ms: u64) {
        let ms = (H0 + at_s * S) / 1_000_000;
        h.events.push(json!({ "event": "died", "station": "soak-1", "kind": kind, "wall_ms": ms }));
        h.events.push(json!({ "event": "started", "station": "soak-1", "kind": kind, "wall_ms": ms + back_ms }));
    }

    #[test]
    fn check_8_each_fault_raises_what_the_product_must() {
        // (fault, settings, detail, the alarm, raised at, cleared at)
        type Case = (&'static str, Value, Value, &'static str, u64, Option<u64>);
        let item_ns = H0 + 220 * S;
        let cases: Vec<Case> = vec![
            ("freeze-engine", json!({ "engine": "engine-a", "ms": 4_000 }), json!({}), "engine-down:a", 103, Some(106)),
            ("freeze-output", json!({ "ms": 3_500 }), json!({}), "output-down:main", 103, Some(105)),
            ("freeze-supervisor", json!({ "ms": 8_000 }), json!({}), "supervisor-stalled", 109, None),
            ("missing-file-in-log", json!({}), json!({ "item_id": "i7", "item_ns": item_ns }), "file-missing:i7", 110, None),
            ("missing-log", json!({}), json!({ "missing_from_ns": H0 + 160 * S, "missing_to_ns": H0 + 400 * S }), "no-log", 161, Some(401)),
            ("clock-step", json!({ "step_ms": 8_000 }), json!({ "machine_offset_ms": 8_000 }), "clock-jump", 101, None),
            ("invalid-log-dropped", json!({}), json!({ "file": "/x/logs/2027-01-01.json" }), "log-invalid:2027-01-01.json", 102, Some(130)),
        ];
        for (name, settings, detail, key, raised, cleared) in cases {
            let lasts = settings["ms"].as_u64().unwrap_or(0) / 1_000;
            let mut h = clean();
            h.faults.push(fault(name, "soak-1", 100, lasts, settings.clone(), detail.clone()));
            let c = alarms(&h);
            assert_eq!(result(&c), "fail", "{name} must raise {key}: {}", c.detail);
            h.alarms.push(ep(key, "warning", raised, cleared));
            assert_eq!(result(&alarms(&h)), "pass", "{name}: {}", alarms(&h).detail);
        }
        // A corrupt file: the item also has no file to play.
        let mut h = clean();
        h.faults.push(fault("corrupt-file-in-log", "soak-1", 100, 0, json!({}), json!({ "item_id": "i7", "item_ns": item_ns, "now": "damaged/damaged-3.wav" })));
        assert_eq!(result(&alarms(&h)), "fail");
        h.alarms.push(ep("file-rejected:damaged/damaged-3.wav", "warning", 120, None));
        assert_eq!(result(&alarms(&h)), "fail", "file-missing:i7 too");
        h.alarms.push(ep("file-missing:i7", "warning", 215, None));
        assert_eq!(result(&alarms(&h)), "pass", "{}", alarms(&h).detail);
    }

    #[test]
    fn check_8_a_process_down_long_enough_raises_its_alarm() {
        for (name, settings, kind, key) in [
            ("kill-output", json!({}), "output-main", "output-down:main"),
            ("kill-engine", json!({ "engine": "engine-b" }), "engine-b", "engine-down:b"),
        ] {
            // Back within half a second: no alarm needed.
            let mut h = clean();
            h.faults.push(fault(name, "soak-1", 100, 0, settings.clone(), json!({})));
            died(&mut h, kind, 100, 500);
            assert_eq!(result(&alarms(&h)), "pass", "{name}: {}", alarms(&h).detail);
            // Down 4 s: over the 2 s heartbeat.
            let mut h = clean();
            h.faults.push(fault(name, "soak-1", 100, 0, settings, json!({})));
            died(&mut h, kind, 100, 4_000);
            assert_eq!(result(&alarms(&h)), "fail", "{name}: {}", alarms(&h).detail);
            h.alarms.push(ep(key, "critical", 103, Some(105)));
            assert_eq!(result(&alarms(&h)), "pass", "{name}: {}", alarms(&h).detail);
        }
    }

    #[test]
    fn check_8_fallback_on_air_over_a_second_raises_on_fallback() {
        let mut h = clean();
        h.faults.push(fault("kill-both-engines", "soak-1", 100, 0, json!({}), json!({})));
        off_engines(&mut h, 100, 250, Source::Fallback);
        assert_eq!(result(&alarms(&h)), "fail", "{}", alarms(&h).detail);
        h.alarms.push(ep("on-fallback", "critical", 101, Some(104)));
        assert_eq!(result(&alarms(&h)), "pass", "{}", alarms(&h).detail);
        // Under a second: none.
        let mut h = clean();
        h.faults.push(fault("kill-both-engines", "soak-1", 100, 0, json!({}), json!({})));
        off_engines(&mut h, 100, 50, Source::Fallback);
        assert_eq!(result(&alarms(&h)), "pass", "{}", alarms(&h).detail);
    }

    #[test]
    fn check_8_a_fallback_run_cut_by_the_hour_is_judged_once() {
        // Going on when the hour began: the hour before judged it.
        let mut h = clean();
        h.faults.push(fault("kill-both-engines", "soak-1", 0, 0, json!({}), json!({})));
        off_engines(&mut h, 0, 250, Source::Fallback);
        assert_eq!(result(&alarms(&h)), "pass", "{}", alarms(&h).detail);
        // Still going when it ended: raised, not cleared yet.
        let mut h = clean();
        h.faults.push(fault("kill-both-engines", "soak-1", LEN / S - 2, 0, json!({}), json!({})));
        off_engines(&mut h, LEN / S - 2, 400, Source::Fallback);
        h.alarms.push(ep("on-fallback", "critical", LEN / S - 1, None));
        assert_eq!(result(&alarms(&h)), "pass", "{}", alarms(&h).detail);
    }

    #[test]
    fn check_8_an_alarm_no_fault_explains_fails_whatever_its_severity() {
        let mut h = clean();
        h.alarms.push(ep("late-state", "warning", 300, Some(301)));
        assert_eq!(result(&alarms(&h)), "fail", "{}", alarms(&h).detail);
        h.faults.push(fault("cpu-load", "soak-1", 250, 120, json!({}), json!({})));
        assert_eq!(result(&alarms(&h)), "pass", "the load explains it: {}", alarms(&h).detail);
    }

    #[test]
    fn a_disk_full_fault_still_pending_explains_its_alarm() {
        let steps = [json!({ "planned": true, "result": "pending", "step": "disk-full", "station": "soak-1", "whole_machine": true,
                             "wall_ns": H0 + 100 * S, "lasts_ms": 90_000, "settings": {}, "detail": { "by": "library test flag" } })];
        let mut h = clean();
        h.faults = Fault::from_steps(&steps);
        assert_eq!(h.faults.len(), 1, "a pending disk-full fault is a fault");
        h.alarms.push(ep("disk-low", "critical", 110, Some(200)));
        assert_eq!(result(&alarms(&h)), "pass", "{}", alarms(&h).detail);
        h.alarms.clear();
        assert_eq!(result(&alarms(&h)), "pass", "not yet confirmed: no alarm required");
    }
}
