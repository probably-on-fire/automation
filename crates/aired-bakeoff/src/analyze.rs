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
#[derive(Serialize, Debug, Clone, Copy, PartialEq)]
pub struct LossReport {
    pub kind: FaultKind,
    pub wall_ns: u64,
    pub lost_blocks: u64,
    pub fallback_blocks: u64,
    pub mismatched_blocks: u64,
    /// Added to the brief's fields: records whose index is not above the previous record's.
    pub out_of_order_blocks: u64,
    /// Blocks of wall-clock time in which the output was not fetching blocks at all (see
    /// [`analyze`]). Not part of `lost_blocks`: the two add up to the time off air.
    pub stalled_blocks: u64,
    /// The longest wall-clock gap between two consecutive tap records this fault owns, in ms.
    pub max_callback_gap_ms: f64,
}

/// How long after a fault a loss can still be blamed on it.
pub const ATTRIBUTION_WINDOW_NS: u64 = 10_000_000_000;

/// Length of one block.
const BLOCK_NS: u64 = 10_000_000;

/// How late a record may be, beyond its block-index spacing, before the lateness counts as a
/// stall: two device periods (a callback may fetch two blocks at once and the next one may come
/// a period late) plus 20 ms of scheduling jitter.
pub fn stall_slack_ns(period_frames: u32, sample_rate: u32) -> u64 {
    let period_ns = u64::from(period_frames).saturating_mul(1_000_000_000) / u64::from(sample_rate.max(1));
    period_ns.saturating_mul(2).saturating_add(20_000_000)
}

/// Finds the fault that owns a loss revealed at a given wall time.
struct Owners<'a> {
    faults: &'a [FaultEvent],
    /// Fault positions sorted by wall time; ties keep list order, so the later-listed one wins.
    order: Vec<usize>,
}

impl Owners<'_> {
    fn new(faults: &[FaultEvent]) -> Owners<'_> {
        let mut order: Vec<usize> = (0..faults.len()).collect();
        order.sort_by_key(|&i| faults[i].wall_ns);
        Owners { faults, order }
    }

    /// The latest fault at or before `wall`, if it is at most 10 s earlier.
    fn owner(&self, wall: u64) -> Option<usize> {
        let n = self.order.partition_point(|&i| self.faults[i].wall_ns <= wall);
        let i = *self.order.get(n.checked_sub(1)?)?;
        (wall - self.faults[i].wall_ns <= ATTRIBUTION_WINDOW_NS).then_some(i)
    }
}

/// Counts what each fault cost, from the tap records (in the order the output wrote them).
///
/// - A **lost** block is an index missing between consecutive records (each record compared
///   with the one before it, so `[100, 50, 60]` loses 51..=59), or a `Silence` record. Records
///   the output fetched but never wrote to the tap (a killed output's undrained queue, a
///   `tap_overflow`) show up as gaps and so count as lost: conservative.
/// - A **fallback** block is a `Fallback` record: on air, but not with the program.
/// - A **mismatched** block is an `EngineA`/`EngineB` record whose checksum is not
///   `expected(block_index)`.
/// - An **out-of-order** block is a record whose index is not above the previous record's: a
///   block played twice, or a clock that went backwards. The output never rewinds by design,
///   so this is an on-air fault too.
/// - **Stalled** blocks are wall-clock time in which the output fetched nothing: the output
///   never skips an index after a pause (it resumes at the next one), so a frozen output, a
///   device that stops calling back, or the open time of a restarted output leaves no index
///   gap. For consecutive records, `late = Δwall − Δindex × 10 ms` (Δindex taken as 1 when the
///   index did not go up); a `late` above `slack_ns` (see [`stall_slack_ns`]) counts as
///   `late / 10 ms` stalled blocks, rounded. Lost and stalled blocks add up to the time off air.
///
/// Each one belongs to the latest fault at or before the wall time of the record that reveals
/// it (for a gap, the record after it), if that fault is at most 10 s earlier; otherwise it is
/// unattributed. Nothing before the first record counts; loss after the last record is
/// [`tail_loss`]'s job.
///
/// Returns one report per fault, in the order of `faults`, and the number of unattributed
/// blocks: lost + fallback + mismatched + out-of-order + stalled. (Mismatched and out-of-order
/// blocks are included on purpose: a wrong block with no fault to blame must not vanish from
/// the totals.) A fault's `max_callback_gap_ms` is the longest gap revealed by a record it owns.
pub fn analyze(
    taps: &[TapRecord],
    faults: &[FaultEvent],
    expected: &dyn Fn(u64) -> u64,
    slack_ns: u64,
) -> (Vec<LossReport>, u64) {
    let mut reports: Vec<LossReport> = faults
        .iter()
        .map(|f| LossReport {
            kind: f.kind,
            wall_ns: f.wall_ns,
            lost_blocks: 0,
            fallback_blocks: 0,
            mismatched_blocks: 0,
            out_of_order_blocks: 0,
            stalled_blocks: 0,
            max_callback_gap_ms: 0.0,
        })
        .collect();
    let owners = Owners::new(faults);
    let mut unattributed = 0u64;
    let mut prev: Option<&TapRecord> = None;
    for r in taps {
        let c = classify(prev, r, expected, slack_ns);
        let gap_ms = prev.map_or(0.0, |p| r.wall_ns.saturating_sub(p.wall_ns) as f64 / 1e6);
        prev = Some(r);
        let owner = owners.owner(r.wall_ns);
        if let Some(i) = owner {
            let rep = &mut reports[i];
            rep.max_callback_gap_ms = rep.max_callback_gap_ms.max(gap_ms);
        }
        let all = c.total();
        if all == 0 {
            continue;
        }
        match owner {
            Some(i) => {
                let rep = &mut reports[i];
                rep.lost_blocks += c.lost_blocks;
                rep.fallback_blocks += c.fallback_blocks;
                rep.mismatched_blocks += c.mismatched_blocks;
                rep.out_of_order_blocks += c.out_of_order_blocks;
                rep.stalled_blocks += c.stalled_blocks;
            }
            None => unattributed += all,
        }
    }
    (reports, unattributed)
}

/// Lost, fallback, mismatched, out-of-order and stalled blocks, by [`analyze`]'s definitions.
#[derive(Serialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub lost_blocks: u64,
    pub fallback_blocks: u64,
    pub mismatched_blocks: u64,
    pub out_of_order_blocks: u64,
    pub stalled_blocks: u64,
}

impl Counts {
    /// Every block that was not the right program block at the right time.
    pub fn total(&self) -> u64 {
        self.lost_blocks
            + self.fallback_blocks
            + self.mismatched_blocks
            + self.out_of_order_blocks
            + self.stalled_blocks
    }
}

/// Stalled blocks between record `p` and the next record `r` (see [`analyze`]).
fn stalled(p: &TapRecord, r: &TapRecord, slack_ns: u64) -> u64 {
    let advance = if r.block_index > p.block_index { r.block_index - p.block_index } else { 1 };
    let late = r.wall_ns.saturating_sub(p.wall_ns).saturating_sub(advance.saturating_mul(BLOCK_NS));
    if late > slack_ns { late.saturating_add(BLOCK_NS / 2) / BLOCK_NS } else { 0 }
}

/// What record `r` reveals, given the record before it (None for the first).
fn classify(prev: Option<&TapRecord>, r: &TapRecord, expected: &dyn Fn(u64) -> u64, slack_ns: u64) -> Counts {
    let mut c = Counts::default();
    if let Some(p) = prev {
        if r.block_index > p.block_index {
            c.lost_blocks += r.block_index - p.block_index - 1;
        } else {
            c.out_of_order_blocks += 1;
        }
        c.stalled_blocks += stalled(p, r, slack_ns);
    }
    match r.source {
        Source::Silence => c.lost_blocks += 1,
        Source::Fallback => c.fallback_blocks += 1,
        Source::EngineA | Source::EngineB => {
            if r.checksum != expected(r.block_index) {
                c.mismatched_blocks += 1;
            }
        }
    }
    c
}

/// The same counts as [`analyze`] for a run without faults: everything, nothing attributed.
/// Loss after the last record is [`tail_loss`]'s job.
pub fn count(taps: &[TapRecord], expected: &dyn Fn(u64) -> u64, slack_ns: u64) -> Counts {
    let mut total = Counts::default();
    let mut prev: Option<&TapRecord> = None;
    for r in taps {
        let c = classify(prev, r, expected, slack_ns);
        prev = Some(r);
        total.lost_blocks += c.lost_blocks;
        total.fallback_blocks += c.fallback_blocks;
        total.mismatched_blocks += c.mismatched_blocks;
        total.out_of_order_blocks += c.out_of_order_blocks;
        total.stalled_blocks += c.stalled_blocks;
    }
    total
}

/// How the output kept time over a run.
#[derive(Serialize, Debug, Clone, Copy, Default, PartialEq)]
pub struct Timing {
    /// The longest wall-clock gap between two consecutive tap records, in ms. Records of one
    /// callback carry almost the same time, so this is in effect the longest wait between two
    /// callbacks that fetched a block. None with fewer than two records.
    pub max_callback_gap_ms: Option<f64>,
    /// Records per second of wall clock from the first record to the last: 100 is real time.
    /// Well below 100 means the output played slower than real time or stopped; above 100 (by
    /// more than a few tenths) means the device ran faster than real time, like a clockless
    /// device. None with fewer than two records or no time between them.
    pub played_blocks_per_second: Option<f64>,
}

/// [`Timing`] of `taps`.
pub fn timing(taps: &[TapRecord]) -> Timing {
    let max_gap = taps.windows(2).map(|w| w[1].wall_ns.saturating_sub(w[0].wall_ns)).max();
    let rate = match (taps.first(), taps.last()) {
        (Some(a), Some(b)) if taps.len() >= 2 && b.wall_ns > a.wall_ns => {
            Some((taps.len() - 1) as f64 / ((b.wall_ns - a.wall_ns) as f64 / 1e9))
        }
        _ => None,
    };
    Timing { max_callback_gap_ms: max_gap.map(|g| g as f64 / 1e6), played_blocks_per_second: rate }
}

/// Blocks lost after the last tap record: the time from the last record to `stop_wall_ns`
/// (when the harness stopped the output) in blocks, less `allowance_blocks` for records the
/// output had played but not yet written when it was stopped. Returns the count and the index
/// in `faults` of the fault that owns it, by the same rule as [`analyze`] with `stop_wall_ns`
/// as the moment that reveals it (None: unattributed, or nothing lost). No records: nothing.
pub fn tail_loss(
    taps: &[TapRecord],
    faults: &[FaultEvent],
    stop_wall_ns: u64,
    allowance_blocks: u64,
) -> (u64, Option<usize>) {
    let Some(last) = taps.last() else { return (0, None) };
    let blocks = (stop_wall_ns.saturating_sub(last.wall_ns) / BLOCK_NS).saturating_sub(allowance_blocks);
    if blocks == 0 {
        return (0, None);
    }
    (blocks, Owners::new(faults).owner(stop_wall_ns))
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

    /// Slack for a 256-frame period at 48 kHz: about 30.7 ms.
    const SLACK: u64 = 30_666_666;

    /// A report's kind, time, lost, fallback and mismatched blocks.
    type Brief = (FaultKind, u64, u64, u64, u64);

    fn brief(r: &[LossReport]) -> Vec<Brief> {
        r.iter().map(|r| (r.kind, r.wall_ns, r.lost_blocks, r.fallback_blocks, r.mismatched_blocks)).collect()
    }

    fn analyze(taps: &[TapRecord], faults: &[FaultEvent], expected: &dyn Fn(u64) -> u64) -> (Vec<LossReport>, u64) {
        super::analyze(taps, faults, expected, SLACK)
    }

    fn count(taps: &[TapRecord], expected: &dyn Fn(u64) -> u64) -> Counts {
        super::count(taps, expected, SLACK)
    }

    /// Engine A records in the given order, one block apart on the wall clock by position.
    fn in_order_played(indices: &[u64]) -> Vec<TapRecord> {
        indices
            .iter()
            .enumerate()
            .map(|(pos, &i)| TapRecord { wall_ns: BASE + pos as u64 * BLOCK_NS, ..rec(i, Source::EngineA) })
            .collect()
    }

    #[test]
    fn gap_after_kill_output_is_attributed() {
        let taps = engine_a((0..=10).chain(13..=20));
        let at = taps[9].wall_ns;
        let (reports, unattributed) = analyze(&taps, &[fault(FaultKind::KillOutput, at)], &expected);
        assert_eq!(brief(&reports), vec![(FaultKind::KillOutput, at, 2, 0, 0)]);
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
        assert_eq!(brief(&reports), vec![(FaultKind::KillBoth, at, 2, 3, 0)]);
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
        assert_eq!(brief(&reports), vec![(FaultKind::FreezeA, at, 0, 0, 2)]);
        assert_eq!(unattributed, 0);
    }

    #[test]
    fn loss_without_recent_fault_is_unattributed() {
        let taps = engine_a((0..=10).chain(13..=20));
        let at = taps[11].wall_ns - 11_000_000_000; // 11 s before record 13
        let (reports, unattributed) = analyze(&taps, &[fault(FaultKind::KillOutput, at)], &expected);
        assert_eq!(brief(&reports), vec![(FaultKind::KillOutput, at, 0, 0, 0)]);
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
        assert_eq!(brief(&r), vec![(FaultKind::KillA, 5, 0, 0, 0)]);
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
    fn backward_jump_is_counted_not_hidden() {
        let taps = in_order_played(&[0, 1, 2, 100, 50, 60]);
        let at = taps[0].wall_ns;
        let (r, u) = analyze(&taps, &[fault(FaultKind::KillOutput, at)], &expected);
        // 3..=99 (97) and 51..=59 (9) are gaps between consecutive records; 50 went backwards.
        assert_eq!((r[0].lost_blocks, r[0].out_of_order_blocks), (97 + 9, 1));
        assert_eq!(u, 0);
        // With no fault to own them, all of them are unattributed.
        let (_, u) = analyze(&taps, &[], &expected);
        assert_eq!(u, 97 + 9 + 1);
    }

    #[test]
    fn repeated_index_is_counted() {
        let taps = in_order_played(&[0, 1, 2, 2, 3, 4]);
        let at = taps[0].wall_ns;
        let (r, u) = analyze(&taps, &[fault(FaultKind::FreezeOutput, at)], &expected);
        assert_eq!((r[0].lost_blocks, r[0].out_of_order_blocks), (0, 1));
        assert_eq!(u, 0);
        let (_, u) = analyze(&taps, &[], &expected);
        assert_eq!(u, 1);
    }

    #[test]
    fn count_agrees_with_analyze() {
        let mut taps = in_order_played(&[0, 1, 2, 100, 50, 60]);
        taps[1].source = Source::Silence;
        taps[2].source = Source::Fallback;
        taps[5].checksum ^= 1;
        let c = count(&taps, &expected);
        assert_eq!(
            c,
            Counts {
                lost_blocks: 97 + 9 + 1,
                fallback_blocks: 1,
                mismatched_blocks: 1,
                out_of_order_blocks: 1,
                stalled_blocks: 0
            }
        );
        let (_, u) = analyze(&taps, &[], &expected);
        assert_eq!(c.total(), u);
        assert_eq!(count(&[], &expected), Counts::default());
    }

    #[test]
    fn tail_after_the_last_record_is_counted() {
        let taps = engine_a(0..10);
        let last = taps[9].wall_ns;
        let at = taps[5].wall_ns;
        let faults = [fault(FaultKind::KillOutput, at)];
        // Output gone 1 s before the stop: 100 blocks, less the 10-block allowance.
        let stop = last + 100 * BLOCK_NS;
        assert_eq!(tail_loss(&taps, &faults, stop, 10), (90, Some(0)));
        // Within the allowance: nothing.
        assert_eq!(tail_loss(&taps, &faults, last + 10 * BLOCK_NS, 10), (0, None));
        // The stop is more than 10 s after the last fault: unattributed.
        let late = at + 10_000_000_001;
        assert_eq!(tail_loss(&taps, &faults, late, 10).1, None);
        assert!(tail_loss(&taps, &faults, late, 10).0 > 0);
        // No records, or a stop before the last record: nothing.
        assert_eq!(tail_loss(&[], &faults, stop, 10), (0, None));
        assert_eq!(tail_loss(&taps, &faults, last - 1, 10), (0, None));
    }

    #[test]
    fn slack_is_two_periods_plus_twenty_ms() {
        assert_eq!(stall_slack_ns(256, 48_000), 2 * 5_333_333 + 20_000_000);
        assert_eq!(stall_slack_ns(1024, 48_000), 2 * 21_333_333 + 20_000_000);
        assert_eq!(stall_slack_ns(480, 0), 2 * 480_000_000_000 + 20_000_000);
    }

    /// The review's first case: the output is not called for 300 ms, then carries on at the
    /// next index. No index gap, so nothing is lost, but about 30 blocks are stalled.
    #[test]
    fn wall_gap_without_index_gap_is_stalled() {
        let mut taps = engine_a(0..40);
        for r in &mut taps[20..] {
            r.wall_ns += 300_000_000;
        }
        let at = taps[10].wall_ns;
        let (r, u) = analyze(&taps, &[fault(FaultKind::FreezeOutput, at)], &expected);
        assert_eq!(r[0].lost_blocks, 0);
        assert!((29..=31).contains(&r[0].stalled_blocks), "{:?}", r[0]);
        assert!((r[0].max_callback_gap_ms - 310.0).abs() < 1e-6, "{:?}", r[0]);
        assert_eq!(u, 0);
        let c = count(&taps, &expected);
        assert_eq!((c.lost_blocks, c.stalled_blocks), (0, r[0].stalled_blocks));
        // With no fault to own it, the stall is unattributed.
        let (_, u) = analyze(&taps, &[], &expected);
        assert_eq!(u, r[0].stalled_blocks);
    }

    /// The review's second case: after a kill the index jumps by 21 (20 lost blocks, 200 ms)
    /// but 450 ms pass on the wall clock: the other 240 ms are stalled.
    #[test]
    fn kill_gap_counts_lost_and_stalled() {
        let mut taps = engine_a((0..=10).chain(31..=60));
        for r in &mut taps[11..] {
            r.wall_ns = r.wall_ns - 210_000_000 + 450_000_000;
        }
        assert_eq!(taps[11].wall_ns - taps[10].wall_ns, 450_000_000);
        let at = taps[5].wall_ns;
        let (r, u) = analyze(&taps, &[fault(FaultKind::KillOutput, at)], &expected);
        assert_eq!(r[0].lost_blocks, 20);
        assert!((23..=26).contains(&r[0].stalled_blocks), "{:?}", r[0]);
        assert!((r[0].max_callback_gap_ms - 450.0).abs() < 1e-6, "{:?}", r[0]);
        assert_eq!(u, 0);
    }

    /// The review's third case: a 1024-frame period at 48 kHz fetches two or three blocks per
    /// callback, all stamped at the callback's time, one callback every 21.3 ms. Bursty, but
    /// on time: nothing stalled.
    #[test]
    fn bursty_delivery_on_time_is_not_stalled() {
        let period: u64 = 1024;
        let block_frames: u64 = 480;
        let mut taps = Vec::new();
        let mut next = 0u64;
        for k in 0..2000u64 {
            let t = BASE + k * period * 1_000_000_000 / 48_000 + (k % 7) * 1_000_000; // jitter
            // Fetch every block that starts before the end of this callback's buffer.
            while next * block_frames < (k + 1) * period {
                taps.push(TapRecord { wall_ns: t + 2_000, ..rec(next, Source::EngineA) });
                next += 1;
            }
        }
        let slack = stall_slack_ns(1024, 48_000);
        let c = super::count(&taps, &expected, slack);
        assert_eq!(c, Counts::default());
        let t = timing(&taps);
        assert!((t.played_blocks_per_second.unwrap() - 100.0).abs() < 0.5, "{t:?}");
        assert!(t.max_callback_gap_ms.unwrap() < 30.0, "{t:?}");
    }

    #[test]
    fn lateness_within_the_slack_is_not_stalled() {
        let mut taps = engine_a(0..10);
        // 30 ms late, slack 30.7 ms: fine. 41 ms late: 4 blocks.
        for r in &mut taps[5..] {
            r.wall_ns += 30_000_000;
        }
        assert_eq!(count(&taps, &expected).stalled_blocks, 0);
        for r in &mut taps[8..] {
            r.wall_ns += 41_000_000;
        }
        assert_eq!(count(&taps, &expected).stalled_blocks, 4);
    }

    #[test]
    fn timing_of_a_run() {
        assert_eq!(timing(&[]), Timing::default());
        assert_eq!(timing(&engine_a(0..1)), Timing::default());
        let t = timing(&engine_a(0..101));
        assert_eq!(t.max_callback_gap_ms, Some(10.0));
        assert!((t.played_blocks_per_second.unwrap() - 100.0).abs() < 1e-9);
        // A device running at twice real time.
        let fast: Vec<TapRecord> =
            (0..101).map(|i| TapRecord { wall_ns: BASE + i * BLOCK_NS / 2, ..rec(i, Source::EngineA) }).collect();
        assert!((timing(&fast).played_blocks_per_second.unwrap() - 200.0).abs() < 1e-9);
    }
}
