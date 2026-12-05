//! What a `--engines real` run must show to count as proof, and the figures that judge it.
//!
//! The claim a real-engine run backs is: with faults injected, every engine block that reached
//! the output equalled the fault-free render; nothing was lost or off air; a file that crashes
//! both engines is skipped and air continues. [`failures`] turns a run's figures into the list
//! of reasons it does not back that claim (empty: it does). `failover` and `dropouts` both use
//! it: a reason fails the row (its `error`) and makes the command exit 1.
//!
//! [`DownTime`] is how long both engines were down at once, from the harness's record of each
//! engine process's life. The fallback player is only right on air (outside the planted hole)
//! while both engines are down; [`DownTime::fallback_outside`] counts the fallback blocks it
//! played at any other time.

use crate::analyze::{FaultKind, LossReport};
use aired_output::{Source, TapRecord};

/// The planted hole (`content::GAP_ITEM`): 5 s, in blocks.
pub const HOLE_BLOCKS: u64 = crate::content::GAP_FRAMES as u64 / 480;
/// Blocks either side of the hole that may also fall to the fallback player: where the fade-out
/// before it and the cart's end mark fall on block boundaries.
pub const HOLE_TOLERANCE_BLOCKS: u64 = 6;

/// A fault that leaves the other engine running: the fallback player has no business on air
/// during it.
pub fn single_engine(kind: FaultKind) -> bool {
    matches!(kind, FaultKind::KillA | FaultKind::KillB | FaultKind::FreezeA | FaultKind::FreezeB)
}

/// A real-engine run's figures, as [`failures`] judges them.
#[derive(Debug, Clone, Copy)]
pub struct Figures<'a> {
    /// Engine blocks that differed from the reference, or that it had no audio for.
    pub mismatched_blocks: u64,
    /// Engine blocks equal to the reference.
    pub engine_blocks_matched: u64,
    /// Fallback blocks where the reference has no audio either (the planted hole).
    pub gap_fallback_blocks: u64,
    /// One report per injected fault (empty for a run without faults).
    pub reports: &'a [LossReport],
    /// Items skipped during the run (`skips.jsonl`, each item once).
    pub skips: &'a [String],
    /// The one item a skip is allowed for: the `--test-crash-item` item, when given.
    pub allowed_skip: Option<&'a str>,
}

/// Why a real-engine run does not count as proof; empty when it does.
///
/// - an engine block differed from the reference (`mismatched_blocks` > 0);
/// - no engine block matched it at all (the other counts then prove nothing);
/// - the fallback player played during a fault that left one engine running (KillA, KillB,
///   FreezeA, FreezeB; by the attribution rule of `analyze`);
/// - more gap fallback than the planted 5 s hole and its tolerance ([`HOLE_BLOCKS`] +
///   [`HOLE_TOLERANCE_BLOCKS`]);
/// - a skip of any item other than `allowed_skip`.
pub fn failures(f: &Figures) -> Vec<String> {
    let mut out = Vec::new();
    if f.mismatched_blocks > 0 {
        out.push(format!("{} engine blocks differed from the fault-free reference", f.mismatched_blocks));
    }
    if f.engine_blocks_matched == 0 {
        out.push("no engine block matched the reference".to_owned());
    }
    for r in f.reports.iter().filter(|r| single_engine(r.kind) && r.fallback_blocks > 0) {
        out.push(format!(
            "{:?} at wall {} ns: {} fallback blocks while the other engine was running",
            r.kind, r.wall_ns, r.fallback_blocks
        ));
    }
    let hole = HOLE_BLOCKS + HOLE_TOLERANCE_BLOCKS;
    if f.gap_fallback_blocks > hole {
        out.push(format!(
            "{} gap fallback blocks: more than the planted 5 s hole ({HOLE_BLOCKS} + {HOLE_TOLERANCE_BLOCKS} blocks)",
            f.gap_fallback_blocks
        ));
    }
    for item in f.skips.iter().filter(|s| Some(s.as_str()) != f.allowed_skip) {
        out.push(format!("item {item:?} was skipped (only the --test-crash-item item may be)"));
    }
    out
}

/// How long before the watchdog noticed an engine had exited its death may have come (the
/// watchdog polls every 20 ms; this is generous).
pub const DEATH_MARGIN_NS: u64 = 1_000_000_000;
/// How long after a restarted engine process starts it may take to write blocks again (start,
/// load the log and index, decode the item on air from its first frame up to the playhead).
pub const RESTART_ALLOWANCE_NS: u64 = 2_000_000_000;

/// Wall-clock spans (Unix ns, half open) in which both engines were down at once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownTime {
    pub spans: Vec<(u64, u64)>,
}

impl DownTime {
    /// From each engine's lives (when each process was started, and when the watchdog saw it
    /// exit; `None` if it ran to the end): an engine is down from [`DEATH_MARGIN_NS`] before an
    /// exit was noticed to [`RESTART_ALLOWANCE_NS`] after the next start (or to `end_ns` if it
    /// was not restarted). Both are down where those spans overlap.
    pub fn from_lives(a: &[(u64, Option<u64>)], b: &[(u64, Option<u64>)], end_ns: u64) -> DownTime {
        let (da, db) = (down_spans(a, end_ns), down_spans(b, end_ns));
        let mut spans = Vec::new();
        for &(a0, a1) in &da {
            for &(b0, b1) in &db {
                let (lo, hi) = (a0.max(b0), a1.min(b1));
                if lo < hi {
                    spans.push((lo, hi));
                }
            }
        }
        spans.sort_unstable();
        DownTime { spans: merge(spans) }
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
    pub fn fallback_outside(&self, taps: &[TapRecord], program: &dyn Fn(u64) -> bool) -> u64 {
        taps.iter()
            .filter(|r| r.source == Source::Fallback && program(r.block_index) && !self.contains(r.wall_ns))
            .count() as u64
    }
}

/// One engine's down spans: see [`DownTime::from_lives`]. `lives` is in start order.
fn down_spans(lives: &[(u64, Option<u64>)], end_ns: u64) -> Vec<(u64, u64)> {
    let mut spans = Vec::new();
    for (i, &(_, exited)) in lives.iter().enumerate() {
        let Some(exited) = exited else { continue };
        let from = exited.saturating_sub(DEATH_MARGIN_NS);
        let to = lives.get(i + 1).map_or(end_ns, |&(next, _)| next.saturating_add(RESTART_ALLOWANCE_NS));
        if from < to {
            spans.push((from, to));
        }
    }
    merge(spans)
}

/// Sorted spans with overlapping or touching ones joined.
fn merge(spans: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(kind: FaultKind, fallback: u64) -> LossReport {
        LossReport {
            kind,
            wall_ns: 7,
            lost_blocks: 0,
            fallback_blocks: fallback,
            gap_fallback_blocks: 0,
            mismatched_blocks: 0,
            out_of_order_blocks: 0,
            stalled_blocks: 0,
            off_air_ms: 0.0,
            max_callback_gap_ms: 0.0,
        }
    }

    fn good<'a>(reports: &'a [LossReport], skips: &'a [String]) -> Figures<'a> {
        Figures {
            mismatched_blocks: 0,
            engine_blocks_matched: 1000,
            gap_fallback_blocks: 501,
            reports,
            skips,
            allowed_skip: None,
        }
    }

    #[test]
    fn a_clean_run_is_proof() {
        let reports = [report(FaultKind::KillBoth, 40), report(FaultKind::KillA, 0), report(FaultKind::KillOutput, 3)];
        assert_eq!(failures(&good(&reports, &[])), Vec::<String>::new());
        // No faults and no hole on air (a later dropouts row): still proof.
        let f = Figures { gap_fallback_blocks: 0, ..good(&[], &[]) };
        assert!(failures(&f).is_empty());
        // The hole at its largest allowed.
        let f = Figures { gap_fallback_blocks: HOLE_BLOCKS + HOLE_TOLERANCE_BLOCKS, ..good(&[], &[]) };
        assert!(failures(&f).is_empty());
    }

    #[test]
    fn each_rule_fails_the_run() {
        let one = |f: Figures| {
            let v = failures(&f);
            assert_eq!(v.len(), 1, "{v:?}");
            v[0].clone()
        };
        assert!(one(Figures { mismatched_blocks: 1, ..good(&[], &[]) }).contains("differed"));
        assert!(one(Figures { engine_blocks_matched: 0, ..good(&[], &[]) }).contains("no engine block"));
        assert!(one(Figures { gap_fallback_blocks: 507, ..good(&[], &[]) }).contains("hole"));
        for kind in [FaultKind::KillA, FaultKind::KillB, FaultKind::FreezeA, FaultKind::FreezeB] {
            let reports = [report(kind, 1)];
            assert!(one(good(&reports, &[])).contains("other engine was running"), "{kind:?}");
        }
        let skips = vec!["song-0003".to_owned()];
        assert!(one(good(&[], &skips)).contains("song-0003"));
        // The crash item may be skipped, and only it.
        let skips = vec!["mp3".to_owned()];
        assert!(failures(&Figures { allowed_skip: Some("mp3"), ..good(&[], &skips) }).is_empty());
        let skips = vec!["mp3".to_owned(), "ogg".to_owned()];
        assert!(one(Figures { allowed_skip: Some("mp3"), ..good(&[], &skips) }).contains("\"ogg\""));
    }

    const S: u64 = 1_000_000_000;

    #[test]
    fn both_engines_down_only_where_their_down_spans_overlap() {
        // A: died (noticed) at 10 s, restarted at 10.1 s. B: died at 10 s, restarted at 10.1 s,
        // died again at 30 s and was never restarted. End of run 40 s.
        let a = [(0, Some(10 * S)), (10 * S + S / 10, None)];
        let b = [(0, Some(10 * S)), (10 * S + S / 10, Some(30 * S))];
        let d = DownTime::from_lives(&a, &b, 40 * S);
        assert_eq!(d.spans, vec![(9 * S, 12 * S + S / 10)]);
        assert_eq!(d.blocks(), 310);
        // One engine down alone: no span.
        let d = DownTime::from_lives(&[(0, Some(10 * S)), (11 * S, None)], &[(0, None)], 40 * S);
        assert_eq!(d, DownTime::default());
        // Never restarted: down to the end.
        let d = DownTime::from_lives(&[(0, Some(10 * S))], &[(0, Some(20 * S))], 40 * S);
        assert_eq!(d.spans, vec![(19 * S, 40 * S)]);
        // A crash loop: one engine's spans join into one.
        let a = [(0, Some(10 * S)), (10 * S + S / 10, Some(10 * S + S / 2)), (11 * S, None)];
        assert_eq!(down_spans(&a, 40 * S), vec![(9 * S, 13 * S)]);
    }

    #[test]
    fn fallback_outside_the_spans_is_counted() {
        let d = DownTime { spans: vec![(100, 200)] };
        let rec = |block_index, source, wall_ns| TapRecord { block_index, source, checksum: 0, wall_ns };
        let taps = [
            rec(1, Source::Fallback, 150),  // inside
            rec(2, Source::Fallback, 250),  // outside
            rec(3, Source::Fallback, 50),   // outside, but a hole block
            rec(4, Source::EngineA, 260),   // not fallback
            rec(5, Source::Fallback, 200),  // the end is open
        ];
        assert_eq!(d.fallback_outside(&taps, &|b| b != 3), 2);
    }
}
