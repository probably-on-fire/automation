//! Turns the output's tap file and the list of injected faults into loss figures.

use aired_output::{Source, TapRecord};
use serde::Serialize;

/// One kind of injected fault. The failover run injects them in this order, cycling.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FaultKind {
    KillA,
    KillB,
    KillBoth,
    FreezeA,
    FreezeB,
    FreezeOutput,
    KillOutput,
    KillFallback,
}

/// A fault as injected: what, and the wall clock (ns since the Unix epoch) just before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultEvent {
    pub kind: FaultKind,
    pub wall_ns: u64,
}

/// What one fault cost.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LossReport {
    pub kind: FaultKind,
    pub wall_ns: u64,
    pub lost_blocks: u64,
    pub fallback_blocks: u64,
    pub mismatched_blocks: u64,
}

/// How long after a fault a loss can still be blamed on it.
pub const ATTRIBUTION_WINDOW_NS: u64 = 10_000_000_000;

/// Counts what each fault cost, from the tap records (in the order the output wrote them).
///
/// - A **lost** block is an index missing between consecutive records (a gap above the highest
///   index seen so far; a repeated or lower index is not a gap and is not counted), or a
///   `Silence` record.
/// - A **fallback** block is a `Fallback` record: on air, but not with the program.
/// - A **mismatched** block is an `EngineA`/`EngineB` record whose checksum is not
///   `expected(block_index)`.
///
/// Each one belongs to the latest fault at or before the wall time of the record that reveals
/// it (for a gap, the record after it), if that fault is at most 10 s earlier; otherwise it is
/// unattributed. Nothing before the first record counts.
///
/// Returns one report per fault, in the order of `faults`, and the number of unattributed
/// blocks: lost + fallback + mismatched. (Unattributed mismatches are included on purpose: a
/// wrong block with no fault to blame must not vanish from the totals.)
pub fn analyze(
    taps: &[TapRecord],
    faults: &[FaultEvent],
    expected: &dyn Fn(u64) -> u64,
) -> (Vec<LossReport>, u64) {
    let mut reports: Vec<LossReport> = faults
        .iter()
        .map(|f| LossReport {
            kind: f.kind,
            wall_ns: f.wall_ns,
            lost_blocks: 0,
            fallback_blocks: 0,
            mismatched_blocks: 0,
        })
        .collect();
    // Fault positions sorted by wall time; ties keep list order, so the later-listed one wins.
    let mut order: Vec<usize> = (0..faults.len()).collect();
    order.sort_by_key(|&i| faults[i].wall_ns);
    let owner = |wall: u64| -> Option<usize> {
        let n = order.partition_point(|&i| faults[i].wall_ns <= wall);
        let i = *order.get(n.checked_sub(1)?)?;
        (wall - faults[i].wall_ns <= ATTRIBUTION_WINDOW_NS).then_some(i)
    };
    let mut unattributed = 0u64;
    let mut highest: Option<u64> = None;
    for r in taps {
        let mut lost = 0u64;
        let mut fallback = 0u64;
        let mut mismatched = 0u64;
        if let Some(h) = highest {
            if r.block_index > h {
                lost += r.block_index - h - 1;
            }
        }
        highest = Some(highest.map_or(r.block_index, |h| h.max(r.block_index)));
        match r.source {
            Source::Silence => lost += 1,
            Source::Fallback => fallback += 1,
            Source::EngineA | Source::EngineB => {
                if r.checksum != expected(r.block_index) {
                    mismatched += 1;
                }
            }
        }
        if lost + fallback + mismatched == 0 {
            continue;
        }
        match owner(r.wall_ns) {
            Some(i) => {
                let rep = &mut reports[i];
                rep.lost_blocks += lost;
                rep.fallback_blocks += fallback;
                rep.mismatched_blocks += mismatched;
            }
            None => unattributed += lost + fallback + mismatched,
        }
    }
    (reports, unattributed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 1_800_000_000_000_000_000;
    const BLOCK_NS: u64 = 10_000_000;

    fn expected(index: u64) -> u64 {
        index.wrapping_mul(0x9e37_79b9_7f4a_7c15)
    }

    fn rec(index: u64, source: Source) -> TapRecord {
        TapRecord { block_index: index, source, checksum: expected(index), wall_ns: BASE + index * BLOCK_NS }
    }

    fn engine_a(indices: impl IntoIterator<Item = u64>) -> Vec<TapRecord> {
        indices.into_iter().map(|i| rec(i, Source::EngineA)).collect()
    }

    fn fault(kind: FaultKind, wall_ns: u64) -> FaultEvent {
        FaultEvent { kind, wall_ns }
    }

    fn report(kind: FaultKind, wall_ns: u64, lost: u64, fallback: u64, mismatched: u64) -> LossReport {
        LossReport { kind, wall_ns, lost_blocks: lost, fallback_blocks: fallback, mismatched_blocks: mismatched }
    }

    #[test]
    fn gap_after_kill_output_is_attributed() {
        let taps = engine_a((0..=10).chain(13..=20));
        let at = taps[9].wall_ns;
        let (reports, unattributed) = analyze(&taps, &[fault(FaultKind::KillOutput, at)], &expected);
        assert_eq!(reports, vec![report(FaultKind::KillOutput, at, 2, 0, 0)]);
        assert_eq!(unattributed, 0);
    }

    #[test]
    fn silence_counts_as_lost_fallback_counted_apart() {
        let mut taps = engine_a(0..20);
        taps[5].source = Source::Silence;
        taps[6].source = Source::Silence;
        for r in &mut taps[10..13] {
            r.source = Source::Fallback;
        }
        let at = taps[2].wall_ns;
        let (reports, unattributed) = analyze(&taps, &[fault(FaultKind::KillBoth, at)], &expected);
        assert_eq!(reports, vec![report(FaultKind::KillBoth, at, 2, 3, 0)]);
        assert_eq!(unattributed, 0);
    }

    #[test]
    fn checksum_mismatch_counted_separately() {
        let mut taps = engine_a(0..20);
        taps[7].checksum ^= 1;
        taps[8].source = Source::EngineB;
        taps[8].checksum ^= 1;
        taps[9].source = Source::EngineB; // right samples from B: fine
        let at = taps[0].wall_ns;
        let (reports, unattributed) = analyze(&taps, &[fault(FaultKind::FreezeA, at)], &expected);
        assert_eq!(reports, vec![report(FaultKind::FreezeA, at, 0, 0, 2)]);
        assert_eq!(unattributed, 0);
    }

    #[test]
    fn loss_without_recent_fault_is_unattributed() {
        let taps = engine_a((0..=10).chain(13..=20));
        let at = taps[11].wall_ns - 11_000_000_000; // 11 s before record 13
        let (reports, unattributed) = analyze(&taps, &[fault(FaultKind::KillOutput, at)], &expected);
        assert_eq!(reports, vec![report(FaultKind::KillOutput, at, 0, 0, 0)]);
        assert_eq!(unattributed, 2);
    }

    #[test]
    fn edges_of_the_attribution_rule() {
        // A fault exactly at the revealing record's wall time is "at or before" it.
        let mut taps = engine_a(0..10);
        taps[4].source = Source::Silence;
        let at = taps[4].wall_ns;
        let (r, u) = analyze(&taps, &[fault(FaultKind::KillA, at)], &expected);
        assert_eq!((r[0].lost_blocks, u), (1, 0));
        // A fault 1 ns after the record does not own it.
        let (r, u) = analyze(&taps, &[fault(FaultKind::KillA, at + 1)], &expected);
        assert_eq!((r[0].lost_blocks, u), (0, 1));
        // Exactly 10 s before is still within the window; 10 s + 1 ns is not.
        let (r, u) = analyze(&taps, &[fault(FaultKind::KillA, at - 10_000_000_000)], &expected);
        assert_eq!((r[0].lost_blocks, u), (1, 0));
        let (r, u) = analyze(&taps, &[fault(FaultKind::KillA, at - 10_000_000_001)], &expected);
        assert_eq!((r[0].lost_blocks, u), (0, 1));
        // The latest of several faults takes it, whatever order they are listed in.
        let faults = [fault(FaultKind::KillB, at - 2), fault(FaultKind::KillA, at - 1), fault(FaultKind::FreezeA, at - 3)];
        let (r, u) = analyze(&taps, &faults, &expected);
        assert_eq!(r.iter().map(|x| x.lost_blocks).collect::<Vec<_>>(), vec![0, 1, 0]);
        assert_eq!(r.iter().map(|x| x.kind).collect::<Vec<_>>(), vec![FaultKind::KillB, FaultKind::KillA, FaultKind::FreezeA]);
        assert_eq!(u, 0);
    }

    #[test]
    fn nothing_before_the_first_record_counts() {
        // The tap starts at block 1000: the blocks before it are not losses.
        let taps = engine_a(1000..1010);
        let (r, u) = analyze(&taps, &[fault(FaultKind::KillOutput, 0)], &expected);
        assert_eq!((r[0].lost_blocks, u), (0, 0));
        // Empty input: one zero report per fault, nothing unattributed.
        let (r, u) = analyze(&[], &[fault(FaultKind::KillA, 5)], &expected);
        assert_eq!(r, vec![report(FaultKind::KillA, 5, 0, 0, 0)]);
        assert_eq!(u, 0);
        // A silent first record is still a record: it counts.
        let mut taps = engine_a(0..3);
        taps[0].source = Source::Silence;
        let (_, u) = analyze(&taps, &[], &expected);
        assert_eq!(u, 1);
    }

    #[test]
    fn mismatch_without_recent_fault_is_unattributed_too() {
        let mut taps = engine_a(0..10);
        taps[3].checksum ^= 1;
        taps[4].source = Source::Fallback;
        let (_, u) = analyze(&taps, &[], &expected);
        assert_eq!(u, 2);
    }

    #[test]
    fn repeated_or_backward_index_is_not_a_gap() {
        let taps = engine_a([0, 1, 2, 2, 1, 3, 4]);
        let (_, u) = analyze(&taps, &[], &expected);
        assert_eq!(u, 0);
    }
}
