//! The station run's checks, as pure functions of what the run recorded: the output's tap,
//! the reference render, the record of what aired, the alarm history and the clock samples.
//! Each is fed hand-made inputs in the tests below, passing and failing.

use aired_bakeoff::analyze::Expected;
use aired_output::{Source, TapRecord};
use serde::Serialize;
use serde_json::Value;

/// Length of one block.
pub const BLOCK_NS: u64 = 10_000_000;

pub fn is_engine(s: Source) -> bool {
    matches!(s, Source::EngineA | Source::EngineB)
}

// --- the reference --------------------------------------------------------------------------

/// Engine blocks compared with the reference, and the ones that differ (or that the reference
/// has no audio for): (block, source byte, wall ns), the first `keep` of them.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct ReferenceCheck {
    pub compared: u64,
    pub mismatched: u64,
    pub first_mismatches: Vec<(u64, u8, u64)>,
}

/// Every engine-sourced record of `taps` against `expected`, in play order (a block played
/// twice is judged twice).
pub fn engine_blocks_vs_reference<E: Expected + ?Sized>(taps: &[TapRecord], expected: &E, keep: usize) -> ReferenceCheck {
    let mut c = ReferenceCheck::default();
    for r in taps.iter().filter(|r| is_engine(r.source)) {
        c.compared += 1;
        if expected.checksum(r.block_index) != Some(r.checksum) {
            c.mismatched += 1;
            if c.first_mismatches.len() < keep {
                c.first_mismatches.push((r.block_index, r.source as u8, r.wall_ns));
            }
        }
    }
    c
}

// --- blocks not from an engine -------------------------------------------------------------

/// A run of consecutive tap records (in play order) that did not come from an engine.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Run {
    pub from_block: u64,
    pub last_block: u64,
    pub start_wall_ns: u64,
    pub end_wall_ns: u64,
    pub blocks: u64,
    pub fallback: u64,
    pub silence: u64,
    /// Blocks of the run the reference has no audio for (the right thing to cover).
    pub unwritten_in_reference: u64,
}

/// Every run of non-engine records in `taps`, in play order.
pub fn non_engine_runs<E: Expected + ?Sized>(taps: &[TapRecord], expected: &E) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut open = false;
    for r in taps {
        if is_engine(r.source) {
            open = false;
            continue;
        }
        if !open {
            out.push(Run {
                from_block: r.block_index,
                last_block: r.block_index,
                start_wall_ns: r.wall_ns,
                end_wall_ns: r.wall_ns,
                blocks: 0,
                fallback: 0,
                silence: 0,
                unwritten_in_reference: 0,
            });
            open = true;
        }
        let run = out.last_mut().expect("just pushed");
        run.last_block = r.block_index;
        run.end_wall_ns = r.wall_ns;
        run.blocks += 1;
        if r.source == Source::Fallback {
            run.fallback += 1;
        } else {
            run.silence += 1;
        }
        if expected.checksum(r.block_index).is_none() {
            run.unwritten_in_reference += 1;
        }
    }
    out
}

/// Why non-engine blocks (or a jump in the block numbers) may be on air: a cause, the window
/// of output wall time in which the run (or the jump) must start, and the most blocks one run
/// may hold.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Allowance {
    pub cause: String,
    pub from_wall_ns: u64,
    pub to_wall_ns: u64,
    pub max_blocks: u64,
}

/// A run judged: the cause it falls under, or None (not allowed).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Judged {
    pub run: Run,
    pub cause: Option<String>,
    /// The run started inside an allowance's window but held more blocks than it allows.
    pub too_long_for: Option<String>,
}

/// Judges each run: the first allowance whose window holds the run's start and whose limit it
/// keeps. There is no exemption for a run the reference has no audio for: the run's logs cover
/// every moment, so such a run would be a fault too.
pub fn judge_runs(runs: &[Run], allowances: &[Allowance]) -> Vec<Judged> {
    runs.iter()
        .map(|run| {
            let inside: Vec<&Allowance> =
                allowances.iter().filter(|a| (a.from_wall_ns..=a.to_wall_ns).contains(&run.start_wall_ns)).collect();
            let fits = inside.iter().find(|a| run.blocks <= a.max_blocks);
            Judged {
                run: run.clone(),
                cause: fits.map(|a| a.cause.clone()),
                too_long_for: if fits.is_none() { inside.first().map(|a| a.cause.clone()) } else { None },
            }
        })
        .collect()
}

/// A place where the next record is not the block after the last one, in play order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Jump {
    pub after_block: u64,
    pub next_block: u64,
    pub wall_ns: u64,
    pub cause: Option<String>,
}

/// Every jump in `taps`' block numbers, each judged: a jump is allowed when it is exactly an
/// expected jump `(from_block, to_block)` (an output's `clock_jump` event), or when it goes
/// forward by at most an allowance's `max_blocks` and its later record's wall time is inside
/// that allowance's window (an output restart skips the blocks it was down for, never more).
pub fn jumps(taps: &[TapRecord], allowances: &[Allowance], expected_jumps: &[(u64, u64, String)]) -> Vec<Jump> {
    taps.windows(2)
        .filter(|w| w[1].block_index != w[0].block_index + 1)
        .map(|w| {
            let (a, b) = (w[0].block_index, w[1].block_index);
            let exact = expected_jumps.iter().find(|(from, to, _)| near(a, *from) && near(b, *to)).map(|j| j.2.clone());
            let window = allowances
                .iter()
                .find(|al| (al.from_wall_ns..=al.to_wall_ns).contains(&w[1].wall_ns) && b > a && b - a <= al.max_blocks)
                .map(|al| al.cause.clone());
            Jump { after_block: a, next_block: b, wall_ns: w[1].wall_ns, cause: exact.or(window) }
        })
        .collect()
}

/// Within 5 blocks (a clock jump is logged by the output's main thread, a little after the
/// callback made it).
fn near(a: u64, b: u64) -> bool {
    a.abs_diff(b) <= 5
}

// --- commands -------------------------------------------------------------------------------

/// The first record of `block` in play order at or after wall time `not_before_ns`: (its wall
/// time, its source).
pub fn first_play(taps: &[TapRecord], block: u64, not_before_ns: u64) -> Option<(u64, Source)> {
    taps.iter().find(|r| r.block_index == block && r.wall_ns + 2 * BLOCK_NS >= not_before_ns).map(|r| (r.wall_ns, r.source))
}

/// How a command was heard: when its first block played after the answer, how long after the
/// answer that was, and whether it came from an engine.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Heard {
    pub block: u64,
    pub played_wall_ns: Option<u64>,
    pub ms_after_answer: Option<f64>,
    pub ms_after_request: Option<f64>,
    pub from_engine: bool,
}

pub fn heard(taps: &[TapRecord], block: u64, request_ns: u64, answer_ns: u64) -> Heard {
    let p = first_play(taps, block, request_ns);
    Heard {
        block,
        played_wall_ns: p.map(|p| p.0),
        ms_after_answer: p.map(|p| (p.0 as f64 - answer_ns as f64) / 1e6),
        ms_after_request: p.map(|p| (p.0 as f64 - request_ns as f64) / 1e6),
        from_engine: p.is_some_and(|p| is_engine(p.1)),
    }
}

/// Records of blocks `[from, to)` that are not engine-written silence (an engine source and
/// the checksum of an all-zero block), and how many records of the range there were.
pub fn not_engine_silence(taps: &[TapRecord], from: u64, to: u64, zero_checksum: u64) -> (u64, Vec<(u64, u8, u64)>) {
    let recs: Vec<&TapRecord> = taps.iter().filter(|r| (from..to).contains(&r.block_index)).collect();
    let bad = recs
        .iter()
        .filter(|r| !is_engine(r.source) || r.checksum != zero_checksum)
        .map(|r| (r.block_index, r.source as u8, r.checksum))
        .collect();
    (recs.len() as u64, bad)
}

// --- what aired -----------------------------------------------------------------------------

/// One row of the record, as checked.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RowCheck {
    pub item_id: String,
    pub start_block: u64,
    pub end_block: u64,
    pub on_air_ms: u64,
    pub tap_on_air_ms: u64,
    pub aired: bool,
    /// Allowed under-credit (the output was killed hard inside the row).
    pub kill_allowance: bool,
    pub ok: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct AiredCheck {
    pub rows_checked: u64,
    pub rows_bad: Vec<RowCheck>,
    /// Rows the kill allowance was used for, with the under-credit.
    pub under_credited: Vec<RowCheck>,
    /// Rows the kill hit that are credited with blocks the tap has no record of at all (it
    /// had not been written that far when the output was killed): not over-credit.
    #[serde(default)]
    pub beyond_tap: Vec<RowCheck>,
    /// `gap` lines in the record.
    pub gap_lines: u64,
    /// Blocks the reference has audio for that no row covers: (first, last) of each hole.
    pub holes: Vec<(u64, u64)>,
}

/// After a hard kill of the output, the output that starts next writes the killed one's record
/// up to 11 blocks before its last playhead (what it fetched in its last tenth of a second
/// may not have left the device), so a row that ended up to 0.11 s (plus rounding) before the
/// kill may be under-credited, by at most [`KILL_UNDER_CREDIT_MS`].
pub const KILL_UNDER_CREDIT_BLOCKS: u64 = 20;
/// The most a row the kill hit may be under-credited.
pub const KILL_UNDER_CREDIT_MS: u64 = 150;
/// The tap is written by the output's main thread, a tick (50 ms) or more behind the audio
/// callback; killed hard, the output leaves a tap that ends up to this many blocks before the
/// last block it played (a main thread half a second late, on a loaded machine). The record
/// is written from the playhead, so it may credit those blocks: the tap cannot say.
pub const KILL_TAP_LAG_BLOCKS: u64 = 50;

/// The rule the record uses: some of it on air, and at most 500 ms (or a tenth) missing.
pub fn aired_rule(on_air_ms: u64, length_ms: u64) -> bool {
    on_air_ms > 0 && on_air_ms + 500u64.min(length_ms / 10) >= length_ms
}

/// Checks the record's `lines` (every line of every day file) against the tap, for rows whose
/// range lies inside `window`: each row's `on_air_ms` must be the count of distinct blocks of
/// its range the tap shows played from an engine while not `stopped`, × 10; its `aired` must
/// follow [`aired_rule`]. A row overlapping one of `kill_blocks` (an output killed hard: the
/// last block its tap has) may show up to 0.15 s less, and may show more only by blocks of
/// its own in the [`KILL_TAP_LAG_BLOCKS`] after the kill block that the tap has **no record
/// of at all**, from any source (never by a block the tap shows was not an engine's). There
/// must be no gap line, and every block of `window` the
/// reference has audio for must be inside some row: a block whose reference checksum is
/// `silent` (digital silence: the engine's own between a chain that ended early and the next
/// hard item, where nothing is scheduled) need not be.
pub fn check_aired<E: Expected + ?Sized>(
    lines: &[Value],
    taps: &[TapRecord],
    expected: &E,
    stopped: &dyn Fn(u64) -> bool,
    window: std::ops::Range<u64>,
    kill_blocks: &[u64],
    silent: u64,
) -> AiredCheck {
    use std::collections::HashSet;
    let engine_blocks: HashSet<u64> = taps.iter().filter(|r| is_engine(r.source)).map(|r| r.block_index).collect();
    let tapped: HashSet<u64> = taps.iter().map(|r| r.block_index).collect();
    let mut c = AiredCheck::default();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for l in lines {
        if l["gap"] == true {
            c.gap_lines += 1;
            continue;
        }
        let (Some(sb), Some(eb)) = (l["start_block"].as_u64(), l["end_block"].as_u64()) else { continue };
        if eb > sb {
            ranges.push((sb, eb));
        }
        if sb < window.start || eb > window.end || eb <= sb {
            continue;
        }
        let on_air_ms = l["on_air_ms"].as_u64().unwrap_or(u64::MAX);
        let tap = (sb..eb).filter(|b| engine_blocks.contains(b) && !stopped(*b)).count() as u64 * 10;
        let aired = l["aired"].as_bool().unwrap_or(false);
        let kill = kill_blocks.iter().any(|k| (sb..eb + KILL_UNDER_CREDIT_BLOCKS).contains(k));
        // Blocks of the row just after a kill block that the tap never got to.
        let untapped = (sb..eb)
            .filter(|b| !tapped.contains(b) && !stopped(*b) && kill_blocks.iter().any(|k| *b > *k && *b - *k <= KILL_TAP_LAG_BLOCKS))
            .count() as u64
            * 10;
        let beyond_tap = kill && on_air_ms > tap && on_air_ms - tap <= untapped;
        let credit_ok = on_air_ms == tap || (kill && on_air_ms <= tap && tap - on_air_ms <= KILL_UNDER_CREDIT_MS) || beyond_tap;
        let rule_ok = aired == aired_rule(on_air_ms, (eb - sb) * 10);
        let row = RowCheck {
            item_id: l["item_id"].as_str().unwrap_or("?").to_owned(),
            start_block: sb,
            end_block: eb,
            on_air_ms,
            tap_on_air_ms: tap,
            aired,
            kill_allowance: kill && on_air_ms != tap,
            ok: credit_ok && rule_ok,
        };
        c.rows_checked += 1;
        if !row.ok {
            c.rows_bad.push(row);
        } else if beyond_tap {
            c.beyond_tap.push(row);
        } else if row.kill_allowance {
            c.under_credited.push(row);
        }
    }
    ranges.sort_unstable();
    let covered = |b: u64| {
        // The last range starting at or before b.
        let i = ranges.partition_point(|r| r.0 <= b);
        ranges[..i].iter().rev().take(64).any(|r| b < r.1)
    };
    let mut hole: Option<(u64, u64)> = None;
    for b in window {
        if expected.checksum(b).is_some_and(|c| c != silent) && !covered(b) {
            hole = Some(match hole {
                Some((s, e)) if e + 1 == b => (s, b),
                Some(h) => {
                    c.holes.push(h);
                    (b, b)
                }
                None => (b, b),
            });
        } else if let Some(h) = hole.take() {
            c.holes.push(h);
        }
    }
    c.holes.extend(hole);
    c
}

// --- the clock ------------------------------------------------------------------------------

/// The largest |offset| (ns) among `samples` (wall ns, offset ns) in `[from, to)`, and how
/// many there were.
pub fn worst_offset(samples: &[(u64, i64)], from: u64, to: u64) -> (u64, Option<i64>) {
    let inside = samples.iter().filter(|s| (from..to).contains(&s.0));
    let n = inside.clone().count() as u64;
    (n, inside.map(|s| s.1).max_by_key(|o| o.unsigned_abs()))
}

/// Seconds from `from` until the offset came within `limit_ns` and stayed there until `to`;
/// None if it never did (or no sample after `from` was within it at the end).
pub fn settled_after(samples: &[(u64, i64)], from: u64, to: u64, limit_ns: u64) -> Option<f64> {
    let inside: Vec<&(u64, i64)> = samples.iter().filter(|s| (from..to).contains(&s.0)).collect();
    let last_bad = inside.iter().rposition(|s| s.1.unsigned_abs() > limit_ns);
    let settle = match last_bad {
        None => inside.first()?,
        Some(i) => inside.get(i + 1)?,
    };
    Some((settle.0 - from) as f64 / 1e9)
}

/// A clock step the output should slew: how far off the clock it went at most, when it was
/// back within the limit for good, and whether both happened as they must.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Slew {
    /// Largest |offset| seen between the step and `until`, ns (with its sign).
    pub peak_ns: Option<i64>,
    /// Seconds after `step_at + 2 s` when it came within the limit and stayed there.
    pub settled_s: Option<f64>,
    pub ok: bool,
}

/// Judges a slewed clock step of `step_ns` made at `step_at`: the offset must have reached at
/// least four fifths of the step (else the step had no effect and "settled" proves nothing),
/// and come back within `limit_ns` for good within `bound_s` of the step.
pub fn slewed_step(samples: &[(u64, i64)], step_at: u64, until: u64, step_ns: i64, bound_s: f64, limit_ns: u64) -> Slew {
    let (_, peak) = worst_offset(samples, step_at, until);
    let settled = settled_after(samples, step_at + 2_000_000_000, until, limit_ns);
    let felt = peak.is_some_and(|p| p.unsigned_abs() * 5 >= step_ns.unsigned_abs() * 4);
    Slew { peak_ns: peak, settled_s: settled, ok: felt && settled.is_some_and(|t| t + 2.0 <= bound_s) }
}

/// Whether the output's `clock_jump` events `(from_block, to_block, _)` hold exactly one jump
/// of the size and direction of a step of `step_ns` (within half a second).
pub fn jump_matches(events: &[(u64, u64, String)], step_ns: i64) -> bool {
    let want = step_ns / BLOCK_NS as i64;
    events.len() == 1 && (events[0].1 as i64 - events[0].0 as i64 - want).abs() <= 50
}

// --- alarms ---------------------------------------------------------------------------------

/// One raise of an alarm and the clear that ended it (None: still active at the end).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Episode {
    pub key: String,
    pub severity: String,
    pub raised_ns: u64,
    pub cleared_ns: Option<u64>,
    pub clear_reason: Option<String>,
    pub text: String,
}

fn line_ns(l: &Value) -> u64 {
    use time::format_description::well_known::Rfc3339;
    l["time"]
        .as_str()
        .and_then(|t| time::OffsetDateTime::parse(t, &Rfc3339).ok())
        .and_then(|t| u64::try_from(t.unix_timestamp_nanos()).ok())
        .unwrap_or(0)
}

/// The history's raise/clear lines paired up per key, in the order raised.
pub fn episodes(lines: &[Value]) -> Vec<Episode> {
    let mut out: Vec<Episode> = Vec::new();
    for l in lines {
        let Some(key) = l["key"].as_str() else { continue };
        match l["event"].as_str() {
            Some("raised") => out.push(Episode {
                key: key.to_owned(),
                severity: l["severity"].as_str().unwrap_or("?").to_owned(),
                raised_ns: line_ns(l),
                cleared_ns: None,
                clear_reason: None,
                text: l["text"].as_str().unwrap_or("").to_owned(),
            }),
            Some("cleared") => {
                if let Some(e) = out.iter_mut().rev().find(|e| e.key == key && e.cleared_ns.is_none()) {
                    e.cleared_ns = Some(line_ns(l));
                    e.clear_reason = l["reason"].as_str().map(str::to_owned);
                }
            }
            _ => {}
        }
    }
    out
}

/// An alarm the run must see: raised in `[from, to]` and (if `must_clear`) cleared afterwards.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExpectAlarm {
    pub key: String,
    pub from_ns: u64,
    pub to_ns: u64,
    pub must_clear: bool,
    pub why: String,
}

/// A raise the timetable explains: `key` (or, ending in `*`, a key prefix) raised in
/// `[from, to]`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Explain {
    pub key: String,
    pub from_ns: u64,
    pub to_ns: u64,
    pub why: String,
}

impl Explain {
    fn covers(&self, e: &Episode) -> bool {
        let key = match self.key.strip_suffix('*') {
            Some(prefix) => e.key.starts_with(prefix),
            None => e.key == self.key,
        };
        key && (self.from_ns..=self.to_ns).contains(&e.raised_ns)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlarmCheck {
    /// Each expectation, with whether it was met.
    pub expected: Vec<(ExpectAlarm, bool)>,
    /// Critical raises nothing explains.
    pub unexplained_critical: Vec<Episode>,
    /// Warnings nothing explains (listed, not judged).
    pub unexplained_warnings: Vec<Episode>,
}

pub fn check_alarms(eps: &[Episode], expect: &[ExpectAlarm], explain: &[Explain]) -> AlarmCheck {
    let expected = expect
        .iter()
        .map(|x| {
            let met = eps.iter().any(|e| {
                e.key == x.key && (x.from_ns..=x.to_ns).contains(&e.raised_ns) && (!x.must_clear || e.cleared_ns.is_some())
            });
            (x.clone(), met)
        })
        .collect();
    let explained = |e: &Episode| {
        explain.iter().any(|x| x.covers(e))
            || expect.iter().any(|x| x.key == e.key && (x.from_ns..=x.to_ns).contains(&e.raised_ns))
    };
    let (mut critical, mut warnings) = (Vec::new(), Vec::new());
    for e in eps.iter().filter(|e| !explained(e)) {
        if e.severity == "critical" {
            critical.push(e.clone());
        } else {
            warnings.push(e.clone());
        }
    }
    AlarmCheck { expected, unexplained_critical: critical, unexplained_warnings: warnings }
}

/// Whether `deaths` (wall ns, sorted) hold three within any minute: the crash-loop rule.
pub fn three_in_a_minute(deaths: &[u64]) -> Option<u64> {
    deaths.windows(3).find(|w| w[2] - w[0] <= 60_000_000_000).map(|w| w[2])
}

// --- the run's verdict ----------------------------------------------------------------------

/// One claim of the run and what the evidence said.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Check {
    pub name: String,
    /// `pass`, `fail`, `known_failure` or `not_judged`.
    pub result: &'static str,
    pub detail: String,
}

/// Checks the product is known to fail (a defect reported, not fixed here): their failure is
/// reported as `known_failure` and does not fail the run.
pub const KNOWN_FAILURES: &[(&str, &str)] = &[];

impl Check {
    pub fn judge(name: &str, ok: bool, detail: impl Into<String>) -> Check {
        let known = KNOWN_FAILURES.iter().any(|k| k.0 == name);
        let result = match (ok, known) {
            (true, _) => "pass",
            (false, true) => "known_failure",
            (false, false) => "fail",
        };
        Check { name: name.to_owned(), result, detail: detail.into() }
    }

    pub fn not_judged(name: &str, why: impl Into<String>) -> Check {
        Check { name: name.to_owned(), result: "not_judged", detail: why.into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const S: u64 = 1_000_000_000;

    fn rec(block: u64, source: Source, wall_ms: u64) -> TapRecord {
        TapRecord { block_index: block, source, checksum: block * 7, wall_ns: wall_ms * 1_000_000 }
    }

    /// Blocks 0..n played on time from engine A.
    fn engine_taps(n: u64) -> Vec<TapRecord> {
        (0..n).map(|b| rec(b, Source::EngineA, b * 10)).collect()
    }

    fn every_block(b: u64) -> u64 {
        b * 7
    }

    #[test]
    fn reference_mismatch_is_found() {
        let mut taps = engine_taps(10);
        assert_eq!(engine_blocks_vs_reference(&taps, &every_block, 5).mismatched, 0);
        taps[3].checksum = 1;
        taps[4].source = Source::Fallback;
        taps[4].checksum = 1;
        let c = engine_blocks_vs_reference(&taps, &every_block, 5);
        assert_eq!((c.compared, c.mismatched), (9, 1));
        assert_eq!(c.first_mismatches, [(3, 1, 30_000_000)]);
        // A block the reference has no audio for is a mismatch when an engine played it.
        let none = |_b: u64| -> Option<u64> { None };
        struct R<F: Fn(u64) -> Option<u64>>(F);
        impl<F: Fn(u64) -> Option<u64>> Expected for R<F> {
            fn checksum(&self, b: u64) -> Option<u64> {
                (self.0)(b)
            }
        }
        assert_eq!(engine_blocks_vs_reference(&taps, &R(none), 0).mismatched, 9);
    }

    #[test]
    fn runs_are_judged_by_window_and_length() {
        let mut taps = engine_taps(100);
        for t in &mut taps[20..25] {
            t.source = Source::Fallback;
        }
        for t in &mut taps[60..90] {
            t.source = Source::Silence;
        }
        let runs = non_engine_runs(&taps, &every_block);
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].from_block, runs[0].blocks, runs[0].fallback), (20, 5, 5));
        assert_eq!((runs[1].from_block, runs[1].last_block, runs[1].silence), (60, 89, 30));
        let allow = [
            Allowance { cause: "output killed".into(), from_wall_ns: 150_000_000, to_wall_ns: 250_000_000, max_blocks: 10 },
            Allowance { cause: "both engines down".into(), from_wall_ns: 550_000_000, to_wall_ns: 650_000_000, max_blocks: 20 },
        ];
        let j = judge_runs(&runs, &allow);
        assert_eq!(j[0].cause.as_deref(), Some("output killed"));
        // Inside the second window, but 30 blocks is over its 20.
        assert_eq!((j[1].cause.as_deref(), j[1].too_long_for.as_deref()), (None, Some("both engines down")));
        // A run the reference has no audio for is not excused either.
        struct Hole;
        impl Expected for Hole {
            fn checksum(&self, b: u64) -> Option<u64> {
                (!(60..90).contains(&b)).then_some(b * 7)
            }
        }
        let j = judge_runs(&non_engine_runs(&taps, &Hole), &[]);
        assert_eq!((j[0].cause.as_deref(), j[1].cause.as_deref()), (None, None));
    }

    #[test]
    fn jumps_need_a_cause() {
        let mut taps = engine_taps(50);
        // The output restarted: blocks 20..30 never played.
        taps.drain(20..30);
        // A clock jump back from 45 to 30 (blocks replayed).
        taps.extend((30..40).map(|b| rec(b, Source::EngineB, 500 + b)));
        let found = jumps(&taps, &[], &[]);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|j| j.cause.is_none()));
        let allow = [Allowance { cause: "output killed".into(), from_wall_ns: 290_000_000, to_wall_ns: 310_000_000, max_blocks: 11 }];
        let found = jumps(&taps, &allow, &[(50, 31, "clock stepped back".into())]);
        assert_eq!((found[0].after_block, found[0].next_block, found[0].cause.as_deref()), (19, 30, Some("output killed")));
        assert_eq!((found[1].after_block, found[1].next_block, found[1].cause.as_deref()), (49, 30, Some("clock stepped back")));
        // A forward jump longer than the allowance's limit is not excused, nor a backward one.
        let short = [Allowance { max_blocks: 10, ..allow[0].clone() }];
        assert_eq!(jumps(&taps, &short, &[])[0].cause, None);
        let wide = [Allowance { from_wall_ns: 0, to_wall_ns: u64::MAX, ..allow[0].clone() }];
        assert_eq!(jumps(&taps, &wide, &[])[1].cause, None);
        // An expected jump elsewhere does not excuse this one.
        assert!(jumps(&taps, &[], &[(10, 2, "x".into())]).iter().all(|j| j.cause.is_none()));
    }

    #[test]
    fn heard_is_timed_from_the_request_and_from_the_answer() {
        let taps = engine_taps(100);
        // Answered at 300 ms; block 70 played at 700 ms.
        let h = heard(&taps, 70, 250_000_000, 300_000_000);
        assert_eq!((h.ms_after_answer, h.ms_after_request, h.from_engine), (Some(400.0), Some(450.0), true));
        // A block played before the request does not count.
        assert_eq!(heard(&taps, 10, 250_000_000, 300_000_000).played_wall_ns, None);
        let mut f = taps.clone();
        f[70].source = Source::Fallback;
        assert!(!heard(&f, 70, 250_000_000, 300_000_000).from_engine);
    }

    #[test]
    fn stop_must_be_engine_silence() {
        let zero = 99;
        let mut taps = engine_taps(30);
        for t in &mut taps[10..20] {
            t.checksum = zero;
        }
        assert_eq!(not_engine_silence(&taps, 10, 20, zero), (10, vec![]));
        taps[12].source = Source::Fallback;
        taps[15].checksum = 5;
        let (n, bad) = not_engine_silence(&taps, 10, 20, zero);
        assert_eq!((n, bad.len()), (10, 2));
        assert_eq!(bad[0], (12, 3, zero));
    }

    #[test]
    fn aired_rows_match_the_tap() {
        let mut taps = engine_taps(300);
        for t in &mut taps[150..160] {
            t.source = Source::Fallback;
        }
        let row = |id: &str, sb: u64, eb: u64, ms: u64, aired: bool| {
            json!({ "item_id": id, "start_block": sb, "end_block": eb, "on_air_ms": ms, "aired": aired })
        };
        let not_stopped = |_b: u64| false;
        // Item a: 0..100 all on air; b: 100..200 with 10 fallback blocks (900 ms of 1000: 100 ms
        // missing, within the grace); c: 200..300.
        let lines = vec![row("a", 0, 100, 1000, true), row("b", 100, 200, 900, true), row("c", 200, 300, 1000, true)];
        let c = check_aired(&lines, &taps, &every_block, &not_stopped, 0..300, &[], 1);
        assert_eq!((c.rows_checked, c.rows_bad.len(), c.holes.len(), c.gap_lines), (3, 0, 0, 0));
        // Over-credit is caught; so is a wrong `aired`.
        let lines = vec![row("a", 0, 100, 1000, true), row("b", 100, 200, 1000, true), row("c", 200, 300, 1000, false)];
        let c = check_aired(&lines, &taps, &every_block, &not_stopped, 0..300, &[], 1);
        assert_eq!(c.rows_bad.iter().map(|r| r.item_id.as_str()).collect::<Vec<_>>(), ["b", "c"]);
        // A hole between rows, and a gap line.
        let lines = vec![row("a", 0, 100, 1000, true), row("c", 200, 300, 1000, true), json!({"gap": true})];
        let c = check_aired(&lines, &taps, &every_block, &not_stopped, 0..300, &[], 1);
        assert_eq!((c.holes.clone(), c.gap_lines), (vec![(100, 199)], 1));
        // Digital silence where nothing is scheduled is no hole.
        let lines = vec![row("a", 0, 100, 1000, true), row("c", 101, 300, 1890, true)];
        assert_eq!(check_aired(&lines, &taps, &every_block, &not_stopped, 0..300, &[], 1).holes, vec![(100, 100)]);
        assert!(check_aired(&lines, &taps, &every_block, &not_stopped, 0..300, &[], 700).holes.is_empty());
        // Stopped blocks are not on air.
        let stopped = |b: u64| (0..50).contains(&b);
        let lines = vec![row("a", 0, 100, 500, false)];
        assert!(check_aired(&lines, &taps, &every_block, &stopped, 0..100, &[], 1).rows_bad.is_empty());
        // A row the output kill hit may under-credit up to 0.15 s, never more, never over-credit.
        let lines = vec![row("b", 100, 200, 800, false)];
        let c = check_aired(&lines, &taps, &every_block, &not_stopped, 0..300, &[150], 1);
        assert_eq!((c.rows_bad.len(), c.under_credited.len()), (0, 1));
        let lines = vec![row("b", 100, 200, 600, false)];
        assert_eq!(check_aired(&lines, &taps, &every_block, &not_stopped, 0..300, &[150], 1).rows_bad.len(), 1);
        let lines = vec![row("b", 100, 200, 1000, true)];
        assert_eq!(check_aired(&lines, &taps, &every_block, &not_stopped, 0..300, &[150], 1).rows_bad.len(), 1);
        // Killed with the tap 30 blocks behind the audio (it ends at block 149; the output
        // started again writes it from 200): the row may be credited with up to those 30
        // blocks the tap never got to, since the record goes by the playhead...
        let cut: Vec<TapRecord> = engine_taps(300).into_iter().filter(|t| !(150..200).contains(&t.block_index)).collect();
        let lines = vec![row("b", 100, 180, 500, false)];
        assert!(check_aired(&lines, &cut, &every_block, &not_stopped, 0..300, &[149], 1).rows_bad.is_empty());
        let lines = vec![row("b", 100, 180, 800, true)];
        let c = check_aired(&lines, &cut, &every_block, &not_stopped, 0..300, &[149], 1);
        assert_eq!((c.rows_bad.len(), c.beyond_tap.len(), c.under_credited.len()), (0, 1, 0));
        // ...never with more than the row has there, nor further than half a second on...
        let lines = vec![row("b", 100, 180, 810, true)];
        assert_eq!(check_aired(&lines, &cut, &every_block, &not_stopped, 0..300, &[149], 1).rows_bad.len(), 1);
        let far: Vec<TapRecord> = engine_taps(400).into_iter().filter(|t| !(150..300).contains(&t.block_index)).collect();
        let lines = vec![row("b", 100, 260, 1_010, false)];
        assert_eq!(check_aired(&lines, &far, &every_block, &not_stopped, 0..400, &[149], 1).rows_bad.len(), 1);
        // ...nor with a block the tap shows was the fallback's, nor without a kill.
        let mut fell = engine_taps(300);
        for t in &mut fell[150..180] {
            t.source = Source::Fallback;
        }
        let lines = vec![row("b", 100, 180, 800, true)];
        assert_eq!(check_aired(&lines, &fell, &every_block, &not_stopped, 0..300, &[149], 1).rows_bad.len(), 1);
        assert_eq!(check_aired(&lines, &cut, &every_block, &not_stopped, 0..300, &[], 1).rows_bad.len(), 1);
        // A block played twice counts once.
        let mut twice = engine_taps(100);
        twice.extend((50..100).map(|b| rec(b, Source::EngineB, 2000 + b)));
        let lines = vec![row("a", 0, 100, 1000, true)];
        assert!(check_aired(&lines, &twice, &every_block, &not_stopped, 0..100, &[], 1).rows_bad.is_empty());
    }

    #[test]
    fn the_aired_rule() {
        assert!(aired_rule(29_500, 30_000));
        assert!(!aired_rule(29_490, 30_000));
        // A 2 s item may miss 200 ms, not 500.
        assert!(aired_rule(1_800, 2_000) && !aired_rule(1_790, 2_000));
        assert!(!aired_rule(0, 0));
    }

    #[test]
    fn a_slew_must_be_felt_and_settle() {
        // Stepped +0.5 s at 10 s: the offset is -500 ms, coming back by 10 ms a second.
        let slewing: Vec<(u64, i64)> =
            (0..120).map(|s| (s * S, if s < 10 { 0 } else { (-500_000_000 + (s as i64 - 10) * 10_000_000).min(1_000_000) })).collect();
        let r = slewed_step(&slewing, 10 * S, 120 * S, 500_000_000, 160.0, 20_000_000);
        assert!(r.ok, "{r:?}");
        assert_eq!(r.peak_ns, Some(-500_000_000));
        // Too slow for the bound.
        assert!(!slewed_step(&slewing, 10 * S, 120 * S, 500_000_000, 40.0, 20_000_000).ok);
        // The step had no effect: on the clock throughout, which must not pass.
        let flat: Vec<(u64, i64)> = (0..120).map(|s| (s * S, 1_000_000)).collect();
        let r = slewed_step(&flat, 10 * S, 120 * S, 500_000_000, 160.0, 20_000_000);
        assert!(!r.ok && r.settled_s.is_some(), "{r:?}");
        // Only part of it felt (200 ms of 500): not enough.
        let part: Vec<(u64, i64)> = (0..120).map(|s| (s * S, if (10..20).contains(&s) { -200_000_000 } else { 0 })).collect();
        assert!(!slewed_step(&part, 10 * S, 120 * S, 500_000_000, 160.0, 20_000_000).ok);
    }

    #[test]
    fn a_clock_jump_must_match_the_step() {
        let j = |from: u64, to: u64| (from, to, String::new());
        assert!(jump_matches(&[j(95_509, 94_709)], -8_000_000_000));
        // None, the wrong size, the wrong way, or two.
        assert!(!jump_matches(&[], -8_000_000_000));
        assert!(!jump_matches(&[j(95_509, 95_309)], -8_000_000_000));
        assert!(!jump_matches(&[j(94_709, 95_509)], -8_000_000_000));
        assert!(!jump_matches(&[j(95_509, 94_709), j(96_000, 95_200)], -8_000_000_000));
    }

    #[test]
    fn clock_settles() {
        let samples: Vec<(u64, i64)> = (0..100).map(|s| (s * S, if s < 40 { -500_000_000 + s as i64 * 12_000_000 } else { 3_000_000 })).collect();
        assert_eq!(settled_after(&samples, 10 * S, 100 * S, 20_000_000), Some(30.0));
        // Never within 1 ms.
        assert_eq!(settled_after(&samples, 10 * S, 100 * S, 1_000_000), None);
        assert_eq!(worst_offset(&samples, 50 * S, 100 * S), (50, Some(3_000_000)));
        assert_eq!(worst_offset(&samples, 0, 10 * S), (10, Some(-500_000_000)));
        // Out again at the end: not settled.
        let mut late = samples.clone();
        late.push((100 * S, 50_000_000));
        assert_eq!(settled_after(&late, 10 * S, 101 * S, 20_000_000), None);
    }

    #[test]
    fn alarms_expected_and_explained() {
        let at = |s: u64| {
            time::OffsetDateTime::from_unix_timestamp(s as i64)
                .unwrap()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap()
        };
        let lines = vec![
            json!({"time": at(100), "event": "raised", "key": "engine-down:a", "severity": "warning", "text": "x"}),
            json!({"time": at(104), "event": "cleared", "key": "engine-down:a"}),
            json!({"time": at(200), "event": "raised", "key": "on-fallback", "severity": "critical", "text": "y"}),
            json!({"time": at(300), "event": "raised", "key": "crash-loop:engine-a", "severity": "critical", "text": "z"}),
            json!({"time": at(400), "event": "raised", "key": "clock-jump", "severity": "warning", "text": "w"}),
        ];
        let eps = episodes(&lines);
        assert_eq!(eps.len(), 4);
        assert_eq!(eps[0].cleared_ns, Some(104 * S));
        assert_eq!(eps[1].cleared_ns, None);
        let expect = vec![
            ExpectAlarm { key: "engine-down:a".into(), from_ns: 99 * S, to_ns: 110 * S, must_clear: true, why: "freeze a".into() },
            ExpectAlarm { key: "on-fallback".into(), from_ns: 199 * S, to_ns: 210 * S, must_clear: true, why: "freeze both".into() },
            ExpectAlarm { key: "clock-jump".into(), from_ns: 399 * S, to_ns: 410 * S, must_clear: false, why: "-8 s".into() },
        ];
        let c = check_alarms(&eps, &expect, &[]);
        assert_eq!(c.expected.iter().map(|e| e.1).collect::<Vec<_>>(), [true, false, true], "on-fallback never cleared");
        assert_eq!(c.unexplained_critical.len(), 1);
        assert_eq!(c.unexplained_critical[0].key, "crash-loop:engine-a");
        let explain = [Explain { key: "crash-loop:*".into(), from_ns: 290 * S, to_ns: 310 * S, why: "three kills".into() }];
        assert!(check_alarms(&eps, &expect, &explain).unexplained_critical.is_empty());
        // The explanation's window matters.
        let explain = [Explain { key: "crash-loop:*".into(), from_ns: 0, to_ns: 10 * S, why: "too early".into() }];
        assert_eq!(check_alarms(&eps, &expect, &explain).unexplained_critical.len(), 1);
    }

    #[test]
    fn crash_loop_needs_three_deaths_in_a_minute() {
        assert_eq!(three_in_a_minute(&[0, 30 * S, 61 * S]), None);
        assert_eq!(three_in_a_minute(&[0, 30 * S, 60 * S]), Some(60 * S));
        assert_eq!(three_in_a_minute(&[0, 100 * S, 120 * S, 150 * S]), Some(150 * S));
    }

    #[test]
    fn a_check_is_pass_fail_or_not_judged() {
        assert_eq!(Check::judge("x", true, "").result, "pass");
        assert_eq!(Check::judge("not-listed", false, "").result, "fail");
        assert_eq!(Check::not_judged("y", "short run").result, "not_judged");
    }
}
