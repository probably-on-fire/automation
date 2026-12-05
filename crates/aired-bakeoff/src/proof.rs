//! What a `--engines real` run must show to count as proof, and the figures that judge it.
//!
//! The claim a real-engine run backs is, for engine faults: every engine block that reached the
//! output equalled the fault-free render; nothing was lost and nothing was off air; the
//! fallback player was on air only in the planted hole and while both engines were down; a
//! file that crashes both engines is skipped and air continues. Killing or freezing the
//! *output* is off air by design for the time it takes to restart (or thaw); that time is
//! reported per fault (`reports`, `totals`) and is not judged here.
//!
//! [`failures`] turns a run's figures into the list of reasons it does not back that claim
//! (empty: it does). `failover` and `dropouts` both use it: a reason fails the row (its
//! `error`) and makes the command exit 1.
//!
//! [`DownTime`] is when both engines were down at once, measured from the harness's record of
//! each engine process's life and from the tap: from the moment both had died until one was
//! back and caught up. [`DownTime::fallback_outside`] lists the fallback blocks played at any
//! other time, across the whole run. One kind of those is an output fault's doing, not the
//! engines': a block or so at the edge where an output resuming after a freeze or restart
//! catches up with what the writers had ready ([`output_resume_edge`]); `failover` reports
//! those apart and does not count them against the claim.

use crate::analyze::{Counts, FaultKind};
use aired_output::{Source, TapRecord};

/// The planted hole (`content::GAP_ITEM`): 5 s, in blocks.
pub const HOLE_BLOCKS: u64 = crate::content::GAP_FRAMES as u64 / 480;
/// Blocks either side of the hole that may also fall to the fallback player: where the fade-out
/// before it and the cart's end mark fall on block boundaries.
pub const HOLE_TOLERANCE_BLOCKS: u64 = 6;

/// A fault of the output process (freeze or kill): it is off air by design while the output
/// is frozen or restarting, so what it costs is reported, not judged.
pub fn output_fault(kind: FaultKind) -> bool {
    matches!(kind, FaultKind::FreezeOutput | FaultKind::KillOutput)
}

/// What the run lost to engine faults: the whole run's counts less what the output faults own
/// (by `analyze`'s attribution: the latest output fault within 10 s). With no output faults
/// it is the whole run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineFaultLoss {
    /// Blocks never played (index gaps and silence), the tail after the last record included.
    pub lost_blocks: u64,
    /// Blocks played out of order (again, or after a later one).
    pub out_of_order_blocks: u64,
    /// Time with nothing on air, in ns (stalled time plus the air time lost blocks took).
    pub off_air_ns: u64,
}

impl EngineFaultLoss {
    /// From the counts no output fault owns (`analyze_counts` run with the output faults only)
    /// and the tail lost after the last record if no output fault owns it.
    pub fn from_counts(c: &Counts, unowned_tail_blocks: u64) -> EngineFaultLoss {
        EngineFaultLoss {
            lost_blocks: c.lost_blocks + unowned_tail_blocks,
            out_of_order_blocks: c.out_of_order_blocks,
            off_air_ns: c.off_air_ns + unowned_tail_blocks * 10_000_000,
        }
    }
}

/// What a `--test-crash-item` run must also show.
#[derive(Debug, Clone, Copy)]
pub struct CrashItem<'a> {
    /// The item both engines abort on.
    pub item: &'a str,
    /// Engine A and B processes running when the run ended.
    pub running_at_end: [bool; 2],
    /// Engine A and B each had written blocks ahead of the playhead at the end (see
    /// [`WRITING_AHEAD_BLOCKS`]).
    pub writing_ahead_at_end: [bool; 2],
}

/// An engine counts as writing ahead at the end of a run if its ring held at least this many
/// blocks in a row from the playhead on (100 ms; the engines are run with a 300 ms look-ahead,
/// and this is the smallest look-ahead an engine accepts).
pub const WRITING_AHEAD_BLOCKS: u64 = aired_ring::MIN_LOOKAHEAD_BLOCKS;

/// A real-engine run's figures, as [`failures`] judges them.
#[derive(Debug, Clone, Copy)]
pub struct Figures<'a> {
    /// Engine blocks that differed from the reference, or that it had no audio for.
    pub mismatched_blocks: u64,
    /// Engine blocks equal to the reference.
    pub engine_blocks_matched: u64,
    /// Fallback blocks where the reference has no audio either (the planted hole).
    pub gap_fallback_blocks: u64,
    /// Fallback blocks outside the hole played while an engine was up, over the whole run
    /// ([`DownTime::fallback_outside`]).
    pub fallback_outside_down: u64,
    /// Loss to engine faults; `None`: not judged (a dropouts row measures the device under
    /// load and injects no faults).
    pub engine_fault_loss: Option<EngineFaultLoss>,
    /// Items skipped during the run (`skips.jsonl`, each item once).
    pub skips: &'a [String],
    /// `--test-crash-item`: the crash item and what the end of the run showed.
    pub crash_item: Option<CrashItem<'a>>,
}

/// Why a real-engine run does not count as proof; empty when it does.
///
/// - an engine block differed from the reference (`mismatched_blocks` > 0);
/// - no engine block matched it at all (the other counts then prove nothing);
/// - the fallback player played outside the planted hole while an engine was up, anywhere in
///   the run ([`DownTime`]; the caller leaves out blocks at an [`output_resume_edge`]);
/// - more gap fallback than the planted 5 s hole and its tolerance ([`HOLE_BLOCKS`] +
///   [`HOLE_TOLERANCE_BLOCKS`]);
/// - blocks lost, played out of order, or time off air that no output fault owns (when
///   judged);
/// - without `--test-crash-item`: any skip;
/// - with it: no skip of the crash item, a skip of any other item, an engine not running at
///   the end, or an engine not writing ahead at the end.
pub fn failures(f: &Figures) -> Vec<String> {
    let mut out = Vec::new();
    if f.mismatched_blocks > 0 {
        out.push(format!("{} engine blocks differed from the fault-free reference", f.mismatched_blocks));
    }
    if f.engine_blocks_matched == 0 {
        out.push("no engine block matched the reference".to_owned());
    }
    if f.fallback_outside_down > 0 {
        out.push(format!(
            "{} fallback blocks played while an engine was up (outside the planted hole and the times both engines were down)",
            f.fallback_outside_down
        ));
    }
    let hole = HOLE_BLOCKS + HOLE_TOLERANCE_BLOCKS;
    if f.gap_fallback_blocks > hole {
        out.push(format!(
            "{} gap fallback blocks: more than the planted 5 s hole ({HOLE_BLOCKS} + {HOLE_TOLERANCE_BLOCKS} blocks)",
            f.gap_fallback_blocks
        ));
    }
    if let Some(l) = f.engine_fault_loss {
        if l.lost_blocks > 0 {
            out.push(format!("{} blocks lost that no output fault accounts for", l.lost_blocks));
        }
        if l.out_of_order_blocks > 0 {
            out.push(format!("{} blocks played out of order that no output fault accounts for", l.out_of_order_blocks));
        }
        if l.off_air_ns > 0 {
            out.push(format!("{:.1} ms off air that no output fault accounts for", l.off_air_ns as f64 / 1e6));
        }
    }
    let allowed = f.crash_item.map(|c| c.item);
    for item in f.skips.iter().filter(|s| Some(s.as_str()) != allowed) {
        let why = if allowed.is_some() { "only the --test-crash-item item may be" } else { "no item may be in this run" };
        out.push(format!("item {item:?} was skipped ({why})"));
    }
    if let Some(c) = f.crash_item {
        if !f.skips.iter().any(|s| s == c.item) {
            out.push(format!("the crash item {:?} was never skipped", c.item));
        }
        for (i, role) in ["A", "B"].iter().enumerate() {
            if !c.running_at_end[i] {
                out.push(format!("engine {role} was not running at the end of the run"));
            } else if !c.writing_ahead_at_end[i] {
                out.push(format!("engine {role} was not writing ahead of the playhead at the end of the run"));
            }
        }
    }
    out
}

/// One engine process's life, as the harness saw it (wall clock, Unix ns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Life {
    /// When it was started.
    pub started_ns: u64,
    /// The last moment the harness knew it was running: the last watchdog pass that found it
    /// running, or the moment just before the harness killed it.
    pub last_alive_ns: u64,
    /// When the watchdog noticed it had exited; `None` if it ran to the end.
    pub exited_ns: Option<u64>,
}

/// Wall-clock spans (Unix ns, half open) in which both engines were down at once: from when
/// both had died until one was back and caught up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownTime {
    pub spans: Vec<(u64, u64)>,
}

impl DownTime {
    /// From each engine's lives (in start order), the tap, and the end of the run.
    ///
    /// An engine is dead from the last moment it was known to be running
    /// ([`Life::last_alive_ns`]) to the start of its next process (or `end_ns`). Both are down
    /// from the start of a span in which both were dead until the first engine block on air
    /// that only a process started at the end of that span (or later) can have written;
    /// without one, to `end_ns`. Spans that meet that way (a crash loop) join.
    ///
    /// Two tolerances, both for what the harness cannot see:
    /// - Death: a process that dies on its own is noticed by the next watchdog pass (every
    ///   20 ms), so it is taken as dead from the pass before. (An injected kill is exact.) A
    ///   dead engine's ring still holds up to its look-ahead of blocks, so the output does not
    ///   need the fallback player inside that slack anyway.
    /// - Back and caught up: the tap does not say which process wrote a block, and blocks a
    ///   dead engine wrote before dying stay in its ring. So "back" is the first engine block on
    ///   air beyond any block that can have been written before the restart: an index above
    ///   the highest one played by the restart plus the look-ahead (`lookahead_blocks`; the
    ///   harness runs the engines with 300 ms). Fallback among the stale blocks before that is
    ///   forgiven: at most that look-ahead, and only right after both engines died.
    pub fn measure(a: &[Life], b: &[Life], taps: &[TapRecord], end_ns: u64, lookahead_blocks: u64) -> DownTime {
        let (da, db) = (dead_spans(a, end_ns), dead_spans(b, end_ns));
        let mut both = Vec::new();
        for &(a0, a1) in &da {
            for &(b0, b1) in &db {
                let (lo, hi) = (a0.max(b0), a1.min(b1));
                if lo < hi {
                    both.push((lo, hi));
                }
            }
        }
        both.sort_unstable();
        let mut spans: Vec<(u64, u64)> = Vec::new();
        for (d0, d1) in both {
            let end = back_on_air(taps, d1, lookahead_blocks).unwrap_or(end_ns).max(d1);
            match spans.last_mut() {
                Some(last) if d0 <= last.1 => last.1 = last.1.max(end),
                _ => spans.push((d0, end)),
            }
        }
        DownTime { spans }
    }

    /// The spans' total length in 10 ms blocks, rounded up.
    pub fn blocks(&self) -> u64 {
        self.spans.iter().map(|(a, b)| (b - a).div_ceil(10_000_000)).sum()
    }

    /// Whether wall time `t` lies in a span.
    pub fn contains(&self, t: u64) -> bool {
        self.spans.iter().any(|&(a, b)| a <= t && t < b)
    }

    /// `Fallback` records in `taps` for blocks the engines were to write (`program(block)`)
    /// that were played outside every span.
    pub fn fallback_outside<'t>(&self, taps: &'t [TapRecord], program: &dyn Fn(u64) -> bool) -> Vec<&'t TapRecord> {
        taps.iter()
            .filter(|r| r.source == Source::Fallback && program(r.block_index) && !self.contains(r.wall_ns))
            .collect()
    }
}

/// Blocks after an output fault in which a fallback block is the output fault's doing, not the
/// engines': see [`output_resume_edge`].
pub const OUTPUT_EDGE_BLOCKS: u64 = 10;

/// The block indices, after an output fault at `fault_ns`, where the output catches up with
/// the edge of what the writers had written, and the fallback player can win the race to the
/// next block with both engines running.
///
/// Why this happens, from the code: every writer (engines and fallback player) writes
/// `lookahead_blocks` ahead of the output's *playhead* (`aired_ring::plan_render`), and the
/// playhead stands still while the output is frozen or dead. When the output resumes (thawed:
/// it fetches the blocks it is behind in one burst; restarted: it skips ahead by the time it
/// was gone, `aired_output::start_block`), it reaches the last block the writers had written
/// within a few ms, and all of them then write the next blocks from the new playhead at once.
/// The fallback player looks at the playhead every 2 ms, an idle engine every 5 ms, so the
/// fallback player can be first for a block or so. (Seen in the 2026-12-05 rehearsal: one
/// fallback block 304 ms after a freeze-output, right after the 30 blocks engine A had ready.)
///
/// The edge is the first block no writer can have written before the fault: the highest block
/// played by then plus 1 plus the look-ahead, or the first block played after the fault if the
/// output skipped beyond that. The range runs [`OUTPUT_EDGE_BLOCKS`] (100 ms) from there: up to
/// 5 blocks for records a killed output fetched but never wrote to its tap (it drains its tap
/// every 50 ms), and 5 for the writers to react (an engine looks every 5 ms).
pub fn output_resume_edge(taps: &[TapRecord], fault_ns: u64, lookahead_blocks: u64) -> std::ops::Range<u64> {
    let before = taps.iter().filter(|r| r.wall_ns <= fault_ns).map(|r| r.block_index).max();
    let after = taps.iter().find(|r| r.wall_ns > fault_ns).map(|r| r.block_index);
    let edge = before.map_or(0, |b| b.saturating_add(1).saturating_add(lookahead_blocks)).max(after.unwrap_or(0));
    edge..edge.saturating_add(OUTPUT_EDGE_BLOCKS)
}

/// When an engine was back on air after a restart at `restart_ns`: the wall time of the first
/// engine record played at or after it for a block beyond the highest one played by then plus
/// `lookahead_blocks` (anything up to that may have been written before the restart).
fn back_on_air(taps: &[TapRecord], restart_ns: u64, lookahead_blocks: u64) -> Option<u64> {
    let played = taps.iter().filter(|r| r.wall_ns <= restart_ns).map(|r| r.block_index).max().unwrap_or(0);
    let limit = played.saturating_add(lookahead_blocks);
    taps.iter()
        .find(|r| {
            r.wall_ns >= restart_ns && matches!(r.source, Source::EngineA | Source::EngineB) && r.block_index > limit
        })
        .map(|r| r.wall_ns)
}

/// One engine's dead spans: from the last moment it was known to be running to the start of
/// the next process (or `end_ns`). `lives` is in start order.
fn dead_spans(lives: &[Life], end_ns: u64) -> Vec<(u64, u64)> {
    let mut spans = Vec::new();
    for (i, life) in lives.iter().enumerate() {
        if life.exited_ns.is_none() {
            continue;
        }
        let to = lives.get(i + 1).map_or(end_ns, |next| next.started_ns);
        if life.last_alive_ns < to {
            spans.push((life.last_alive_ns, to));
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;
    const MS: u64 = 1_000_000;
    const LOOKAHEAD: u64 = 30;

    fn good<'a>(skips: &'a [String]) -> Figures<'a> {
        Figures {
            mismatched_blocks: 0,
            engine_blocks_matched: 1000,
            gap_fallback_blocks: 501,
            fallback_outside_down: 0,
            engine_fault_loss: Some(EngineFaultLoss::default()),
            skips,
            crash_item: None,
        }
    }

    fn one(f: Figures) -> String {
        let v = failures(&f);
        assert_eq!(v.len(), 1, "{v:?}");
        v[0].clone()
    }

    #[test]
    fn a_clean_run_is_proof() {
        assert_eq!(failures(&good(&[])), Vec::<String>::new());
        // No faults and no hole on air (a later dropouts row, loss not judged): still proof.
        let f = Figures { gap_fallback_blocks: 0, engine_fault_loss: None, ..good(&[]) };
        assert!(failures(&f).is_empty());
        // The hole at its largest allowed.
        let f = Figures { gap_fallback_blocks: HOLE_BLOCKS + HOLE_TOLERANCE_BLOCKS, ..good(&[]) };
        assert!(failures(&f).is_empty());
    }

    #[test]
    fn each_rule_fails_the_run() {
        assert!(one(Figures { mismatched_blocks: 1, ..good(&[]) }).contains("differed"));
        assert!(one(Figures { engine_blocks_matched: 0, ..good(&[]) }).contains("no engine block"));
        assert!(one(Figures { gap_fallback_blocks: 507, ..good(&[]) }).contains("hole"));
        assert!(one(Figures { fallback_outside_down: 1, ..good(&[]) }).contains("while an engine was up"));
        let loss = |l: EngineFaultLoss| Figures { engine_fault_loss: Some(l), ..good(&[]) };
        assert!(one(loss(EngineFaultLoss { lost_blocks: 1, ..Default::default() })).contains("lost"));
        assert!(one(loss(EngineFaultLoss { out_of_order_blocks: 1, ..Default::default() })).contains("out of order"));
        assert!(one(loss(EngineFaultLoss { off_air_ns: 1, ..Default::default() })).contains("off air"));
        let skips = vec!["song-0003".to_owned()];
        assert!(one(good(&skips)).contains("song-0003"));
    }

    #[test]
    fn engine_fault_loss_adds_the_unowned_tail() {
        let c = Counts { lost_blocks: 2, out_of_order_blocks: 1, off_air_ns: 5 * MS, ..Counts::default() };
        let l = EngineFaultLoss::from_counts(&c, 3);
        assert_eq!(l, EngineFaultLoss { lost_blocks: 5, out_of_order_blocks: 1, off_air_ns: 35 * MS });
    }

    fn crash(running: [bool; 2], ahead: [bool; 2]) -> Option<CrashItem<'static>> {
        Some(CrashItem { item: "mp3", running_at_end: running, writing_ahead_at_end: ahead })
    }

    #[test]
    fn a_crash_item_run_needs_exactly_its_skip_and_both_engines_writing_at_the_end() {
        let ok = crash([true, true], [true, true]);
        let mp3 = vec!["mp3".to_owned()];
        assert!(failures(&Figures { crash_item: ok, ..good(&mp3) }).is_empty());
        // Without the skip.
        assert!(one(Figures { crash_item: ok, ..good(&[]) }).contains("never skipped"));
        // With an extra skip.
        let two = vec!["mp3".to_owned(), "ogg".to_owned()];
        assert!(one(Figures { crash_item: ok, ..good(&two) }).contains("\"ogg\""));
        // Another item skipped instead: two reasons.
        let v = failures(&Figures { crash_item: ok, ..good(&two[1..]) });
        assert_eq!(v.len(), 2, "{v:?}");
        // An engine dead at the end, or running but not writing ahead.
        let dead_b = Figures { crash_item: crash([true, false], [true, false]), ..good(&mp3) };
        assert!(one(dead_b).contains("engine B was not running"));
        let idle_a = Figures { crash_item: crash([true, true], [false, true]), ..good(&mp3) };
        assert!(one(idle_a).contains("engine A was not writing ahead"));
        // And it is judged like any other run: fallback while an engine was up fails it.
        assert!(one(Figures { crash_item: ok, fallback_outside_down: 2, ..good(&mp3) }).contains("while an engine was up"));
    }

    fn life(started: u64, last_alive: u64, exited: Option<u64>) -> Life {
        Life { started_ns: started, last_alive_ns: last_alive, exited_ns: exited }
    }

    fn running_from(t: u64) -> Life {
        life(t, t, None)
    }

    /// A tap in real time from wall `from` to `to` (block = wall / 10 ms), each block played
    /// from `source(wall)`.
    fn tap(from: u64, to: u64, source: &dyn Fn(u64) -> Source) -> Vec<TapRecord> {
        (from / (10 * MS)..to / (10 * MS))
            .map(|b| TapRecord { block_index: b, source: source(b * 10 * MS), checksum: 0, wall_ns: b * 10 * MS })
            .collect()
    }

    #[test]
    fn one_engine_down_is_never_down_time() {
        // KillA at 10 s, A back at 10.12 s; B ran throughout.
        let a = [life(0, 10 * S, Some(10 * S + 15 * MS)), running_from(10 * S + 120 * MS)];
        let b = [running_from(0)];
        let taps = tap(0, 40 * S, &|_| Source::EngineA);
        assert_eq!(DownTime::measure(&a, &b, &taps, 40 * S, LOOKAHEAD), DownTime::default());
    }

    #[test]
    fn a_fallback_block_twenty_seconds_after_a_kill_a_fails_the_run() {
        let a = [life(0, 10 * S, Some(10 * S + 15 * MS)), running_from(10 * S + 120 * MS)];
        let b = [running_from(0)];
        let at = 30 * S;
        let taps = tap(0, 40 * S, &|t| if t == at { Source::Fallback } else { Source::EngineB });
        let d = DownTime::measure(&a, &b, &taps, 40 * S, LOOKAHEAD);
        let outside = d.fallback_outside(&taps, &|_| true);
        assert_eq!(outside.iter().map(|r| r.wall_ns).collect::<Vec<_>>(), [at]);
        let f = Figures { fallback_outside_down: outside.len() as u64, ..good(&[]) };
        assert!(one(f).contains("1 fallback blocks"));
    }

    #[test]
    fn fallback_while_both_engines_are_down_after_kill_both_passes() {
        // KillBoth at 10 s; both restarted about 120 ms later; the rings carry 300 ms, then
        // fallback until A has caught up and is on air again at 10.6 s.
        let a = [life(0, 10 * S, Some(10 * S + 5 * MS)), running_from(10 * S + 120 * MS)];
        let b = [life(0, 10 * S, Some(10 * S + 5 * MS)), running_from(10 * S + 125 * MS)];
        let fallback = |t: u64| (10 * S + 300 * MS..10 * S + 600 * MS).contains(&t);
        let taps = tap(0, 20 * S, &|t| if fallback(t) { Source::Fallback } else { Source::EngineA });
        let d = DownTime::measure(&a, &b, &taps, 20 * S, LOOKAHEAD);
        assert_eq!(d.spans, vec![(10 * S, 10 * S + 600 * MS)]);
        assert!(d.fallback_outside(&taps, &|_| true).is_empty());
        assert_eq!(d.blocks(), 60);
        // A fallback block after A was back on air is outside.
        let late = 10 * S + 900 * MS;
        let taps = tap(0, 20 * S, &|t| if fallback(t) || t == late { Source::Fallback } else { Source::EngineA });
        let d = DownTime::measure(&a, &b, &taps, 20 * S, LOOKAHEAD);
        let outside = d.fallback_outside(&taps, &|_| true);
        assert_eq!(outside.iter().map(|r| r.wall_ns).collect::<Vec<_>>(), [late]);
    }

    #[test]
    fn stale_blocks_from_a_dead_engines_ring_do_not_end_the_down_time() {
        // Both die at 10 s and are restarted at 10.1 s; the rings' stale blocks play until
        // 10.25 s (written before the deaths), then fallback to 10.5 s, then A again. The
        // stale engine blocks after the restart are not "back".
        let a = [life(0, 10 * S, Some(10 * S + 5 * MS)), running_from(10 * S + 100 * MS)];
        let b = [life(0, 10 * S, Some(10 * S + 5 * MS)), running_from(10 * S + 100 * MS)];
        let fallback = |t: u64| (10 * S + 250 * MS..10 * S + 500 * MS).contains(&t);
        let taps = tap(0, 20 * S, &|t| if fallback(t) { Source::Fallback } else { Source::EngineA });
        let d = DownTime::measure(&a, &b, &taps, 20 * S, LOOKAHEAD);
        assert!(d.fallback_outside(&taps, &|_| true).is_empty(), "{d:?}");
        assert_eq!(d.spans, vec![(10 * S, 10 * S + 500 * MS)]);
    }

    #[test]
    fn the_edge_after_an_output_fault_is_where_the_writers_look_ahead_ran_out() {
        // Freeze output at 10 s for 300 ms: the output then fetches the 30 blocks the writers
        // had ready in a burst; the next one is the edge.
        let taps = tap(0, 10 * S, &|_| Source::EngineA);
        let fault = 10 * S - 5 * MS; // just after block 999 was played
        let mut taps = taps;
        let burst = (1000..1031).map(|b| TapRecord { block_index: b, source: Source::EngineA, checksum: 0, wall_ns: 10 * S + 300 * MS });
        taps.extend(burst);
        assert_eq!(output_resume_edge(&taps, fault, LOOKAHEAD), 1030..1040);
        // A restarted output that skipped far beyond the look-ahead: the edge is where it
        // started.
        let mut taps = tap(0, 10 * S, &|_| Source::EngineA);
        taps.push(TapRecord { block_index: 1200, source: Source::Fallback, checksum: 0, wall_ns: 12 * S });
        assert_eq!(output_resume_edge(&taps, fault, LOOKAHEAD), 1200..1210);
    }

    #[test]
    fn fallback_in_the_planted_hole_passes() {
        let a = [running_from(0)];
        let b = [running_from(0)];
        let hole = |t: u64| (8 * S..13 * S).contains(&t);
        let taps = tap(0, 20 * S, &|t| if hole(t) { Source::Fallback } else { Source::EngineA });
        let d = DownTime::measure(&a, &b, &taps, 20 * S, LOOKAHEAD);
        // `program` says which blocks the engines were to write: none in the hole.
        assert!(d.fallback_outside(&taps, &|b| !hole(b * 10 * MS)).is_empty());
        // Were they program blocks, all 500 would be outside.
        assert_eq!(d.fallback_outside(&taps, &|_| true).len(), 500);
    }

    #[test]
    fn a_crash_loop_is_one_down_span_and_a_never_restarted_engine_is_down_to_the_end() {
        // Both abort at 5 s; restarted at 5.1 s, abort again at 5.3 s before writing anything;
        // restarted at 5.6 s; A on air again at 6 s.
        let lives = [
            life(0, 5 * S, Some(5 * S + 10 * MS)),
            life(5 * S + 100 * MS, 5 * S + 290 * MS, Some(5 * S + 300 * MS)),
            running_from(5 * S + 600 * MS),
        ];
        let fallback = |t: u64| (5 * S + 300 * MS..6 * S).contains(&t);
        let taps = tap(0, 10 * S, &|t| if fallback(t) { Source::Fallback } else { Source::EngineA });
        let d = DownTime::measure(&lives, &lives, &taps, 10 * S, LOOKAHEAD);
        assert_eq!(d.spans, vec![(5 * S, 6 * S)]);
        assert!(d.fallback_outside(&taps, &|_| true).is_empty());
        // Never restarted: down to the end.
        let a = [life(0, 10 * S, Some(10 * S))];
        let b = [life(0, 20 * S, Some(20 * S))];
        let d = DownTime::measure(&a, &b, &tap(0, 40 * S, &|_| Source::Fallback), 40 * S, LOOKAHEAD);
        assert_eq!(d.spans, vec![(20 * S, 40 * S)]);
    }
}
