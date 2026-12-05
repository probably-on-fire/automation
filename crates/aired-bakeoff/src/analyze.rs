//! Turns the output's tap file and the list of injected faults into loss figures.

use aired_output::{Source, TapRecord};
use serde::Serialize;
use std::ops::Range;

/// What an engine block should hold: `Some(checksum)` of the block the engines are to write,
/// or `None` when they would write nothing there (a gap in the programme, or no log), so the
/// output is right to play the fallback player.
pub trait Expected {
    fn checksum(&self, block: u64) -> Option<u64>;
}

/// Any `Fn(u64) -> u64` is an expectation that every block is written: the stand-in engines'
/// kind, where the checksum is worked out from the block index.
impl<F: Fn(u64) -> u64 + ?Sized> Expected for F {
    fn checksum(&self, block: u64) -> Option<u64> {
        Some(self(block))
    }
}

/// The real engines' expectation: the checksums `aired-render --checksums` wrote for a
/// fault-free render, one little-endian u64 per block from `first` on, 0 for a block the
/// engine would not write. Blocks outside the rendered range have no expectation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    first: u64,
    sums: Vec<u64>,
}

impl Reference {
    /// Reads `bytes` as the checksums of blocks `first`, `first + 1`, ...; a trailing partial
    /// entry is ignored.
    pub fn from_le_bytes(first: u64, bytes: &[u8]) -> Reference {
        let sums = bytes.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().expect("8 bytes"))).collect();
        Reference { first, sums }
    }

    /// Reads a whole checksum file that must hold exactly `blocks` entries for blocks
    /// `first`, `first + 1`, ...: a file that is shorter, longer, or ends in a partial entry is
    /// an error (a short file would turn every fallback block past its end into a gap).
    pub fn from_checksum_file(first: u64, blocks: u64, bytes: &[u8]) -> Result<Reference, String> {
        let want = blocks.checked_mul(8).ok_or_else(|| format!("{blocks} blocks is too many"))?;
        if bytes.len() as u64 != want {
            return Err(format!(
                "the checksum file holds {} bytes; {blocks} blocks need exactly {want}",
                bytes.len()
            ));
        }
        Ok(Reference::from_le_bytes(first, bytes))
    }

    /// The blocks rendered.
    pub fn blocks(&self) -> Range<u64> {
        self.first..self.first + self.sums.len() as u64
    }
}

impl Expected for Reference {
    fn checksum(&self, block: u64) -> Option<u64> {
        let i = usize::try_from(block.checked_sub(self.first)?).ok()?;
        self.sums.get(i).copied().filter(|&c| c != 0)
    }
}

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
    /// `Fallback` records for blocks the engines were not to write (a gap in the programme):
    /// the right thing on air, so neither lost nor off air. Always 0 with stand-in engines.
    pub gap_fallback_blocks: u64,
    pub mismatched_blocks: u64,
    /// Added to the brief's fields: records whose index is not above the previous record's.
    pub out_of_order_blocks: u64,
    /// How far the output fell behind real time, counted cumulatively, in 10 ms blocks (see
    /// [`analyze`]). Not part of `lost_blocks`.
    pub stalled_blocks: u64,
    /// Wall-clock time with nothing on air, in ms: stalled time plus the air time the lost
    /// blocks took, each moment once (see [`analyze`]). Not lost + stalled, which counts a
    /// freeze and the catch-up burst after it twice.
    pub off_air_ms: f64,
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
///   `tap_overflow`) show up as gaps and so count as lost: conservative. A lost block is
///   program that never played; it is not always time off air (see below).
/// - A **fallback** block is a `Fallback` record for a block the engines should have written
///   (`expected` has a checksum for it): on air, but not with the program.
/// - A **gap fallback** block is a `Fallback` record for a block the engines were not to write
///   (`expected` has none: a gap in the programme). It is what should be on air, so it is not
///   lost, not off air and not unattributed.
/// - A **mismatched** block is an `EngineA`/`EngineB` record whose checksum is not
///   `expected.checksum(block_index)`, or for which `expected` has no checksum at all.
/// - An **out-of-order** block is a record whose index is not above the previous record's: a
///   block played twice, or a clock that went backwards. The output never rewinds by design,
///   so this is an on-air fault too.
/// - **Stalled** time is how far the output fell behind real time, counted cumulatively by
///   the air queue below: a frozen output, a device that stops calling back, the open time of
///   a restarted output, and also an output that runs steadily slow by a little at every step.
///   The output never skips an index after a pause (it resumes at the next one), so a stall
///   leaves no index gap. `stalled_blocks` is that time in 10 ms blocks, rounded.
/// - **Off air** is wall-clock time in which no program and no fallback was on air: the stalled
///   time plus the air time the lost blocks took. Each moment counts once, so it is not
///   lost + stalled: a frozen output that then fetches the blocks it missed in a burst (some
///   of them silence because the engines' rings had moved on) is off air for the freeze, and
///   the burst's silent blocks add only the little air time they could have taken.
///
/// The **air queue** follows how much audio the output had fetched ahead of the wall clock. It
/// starts at `slack_ns` (see [`stall_slack_ns`]) before the first record; every record adds
/// 10 ms and the wall clock drains it. Between two records the blocks of an index gap are
/// queued first (as dead air) and the time between the records drains the queue; time the
/// queue cannot cover is stalled. The queue holds at most `slack_ns` + 10 ms after a record:
/// what does not fit takes no air time (an index gap's blocks first, as the output skipped
/// them; then the record, fetched to catch up). So lateness within the slack is forgiven,
/// early blocks (a bursty callback, a catch-up) refill the forgiveness up to the slack and no
/// further, and lateness that keeps adding up is counted however small each step is.
///
/// Each one belongs to the latest fault at or before the wall time of the record that reveals
/// it (for a gap, the record after it), if that fault is at most 10 s earlier; otherwise it is
/// unattributed. Nothing before the first record counts; loss after the last record is
/// [`tail_loss`]'s job.
///
/// Returns one report per fault, in the order of `faults`, and the number of unattributed
/// blocks: lost + fallback + mismatched + out-of-order + stalled (not gap fallback). (Mismatched and out-of-order
/// blocks are included on purpose: a wrong block with no fault to blame must not vanish from
/// the totals.) A fault's `max_callback_gap_ms` is the longest gap revealed by a record it owns.
pub fn analyze<E: Expected + ?Sized>(
    taps: &[TapRecord],
    faults: &[FaultEvent],
    expected: &E,
    slack_ns: u64,
) -> (Vec<LossReport>, u64) {
    let (reports, unattributed) = analyze_counts(taps, faults, expected, slack_ns);
    (reports, unattributed.total())
}

/// [`analyze`], with what no fault owns given as [`Counts`] (by kind, and stalled and off-air
/// time in ns) rather than as one total. Every record's counts go either to one fault or to
/// the unattributed counts, so the reports and the unattributed counts add up to [`count`].
pub fn analyze_counts<E: Expected + ?Sized>(
    taps: &[TapRecord],
    faults: &[FaultEvent],
    expected: &E,
    slack_ns: u64,
) -> (Vec<LossReport>, Counts) {
    let mut reports: Vec<LossReport> = faults
        .iter()
        .map(|f| LossReport {
            kind: f.kind,
            wall_ns: f.wall_ns,
            lost_blocks: 0,
            fallback_blocks: 0,
            gap_fallback_blocks: 0,
            mismatched_blocks: 0,
            out_of_order_blocks: 0,
            stalled_blocks: 0,
            off_air_ms: 0.0,
            max_callback_gap_ms: 0.0,
        })
        .collect();
    // Stalled and off-air ns per fault, then unattributed; rounded to blocks / ms at the end.
    let mut times = vec![(0u64, 0u64); faults.len()];
    let owners = Owners::new(faults);
    let mut unattributed = Counts::default();
    let mut queue = AirQueue::new(slack_ns);
    let mut prev: Option<&TapRecord> = None;
    for r in taps {
        let c = classify(prev, r, expected, &mut queue);
        let gap_ms = prev.map_or(0.0, |p| r.wall_ns.saturating_sub(p.wall_ns) as f64 / 1e6);
        prev = Some(r);
        match owners.owner(r.wall_ns) {
            Some(i) => {
                let rep = &mut reports[i];
                rep.max_callback_gap_ms = rep.max_callback_gap_ms.max(gap_ms);
                rep.lost_blocks += c.lost_blocks;
                rep.fallback_blocks += c.fallback_blocks;
                rep.gap_fallback_blocks += u64::from(in_gap(r, expected));
                rep.mismatched_blocks += c.mismatched_blocks;
                rep.out_of_order_blocks += c.out_of_order_blocks;
                times[i].0 += c.stalled_ns;
                times[i].1 += c.off_air_ns;
            }
            None => unattributed.add(&c),
        }
    }
    for (rep, (stalled_ns, off_air_ns)) in reports.iter_mut().zip(times) {
        rep.stalled_blocks = ns_to_blocks(stalled_ns);
        rep.off_air_ms = off_air_ns as f64 / 1e6;
    }
    (reports, unattributed)
}

/// Nanoseconds as 10 ms blocks, rounded to the nearest.
fn ns_to_blocks(ns: u64) -> u64 {
    ns.saturating_add(BLOCK_NS / 2) / BLOCK_NS
}

/// Lost, fallback, mismatched and out-of-order blocks, stalled and off-air time, by
/// [`analyze`]'s definitions.
#[derive(Serialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub lost_blocks: u64,
    pub fallback_blocks: u64,
    pub mismatched_blocks: u64,
    pub out_of_order_blocks: u64,
    /// Time behind real time, in ns.
    pub stalled_ns: u64,
    /// Time off air, in ns (stalled time plus the air time lost blocks took; not lost + stalled).
    pub off_air_ns: u64,
}

impl Counts {
    /// Stalled time in 10 ms blocks, rounded.
    pub fn stalled_blocks(&self) -> u64 {
        ns_to_blocks(self.stalled_ns)
    }

    /// Every block that was not the right program block at the right time: lost + fallback +
    /// mismatched + out-of-order + stalled blocks. (Gap fallback, the right thing on air, is not
    /// a count here: see [`gap_fallback_blocks`].)
    pub fn total(&self) -> u64 {
        self.lost_blocks
            + self.fallback_blocks
            + self.mismatched_blocks
            + self.out_of_order_blocks
            + self.stalled_blocks()
    }

    fn add(&mut self, c: &Counts) {
        self.lost_blocks += c.lost_blocks;
        self.fallback_blocks += c.fallback_blocks;
        self.mismatched_blocks += c.mismatched_blocks;
        self.out_of_order_blocks += c.out_of_order_blocks;
        self.stalled_ns += c.stalled_ns;
        self.off_air_ns += c.off_air_ns;
    }
}

/// The air queue of [`analyze`]: audio fetched ahead of the wall clock, in ns.
struct AirQueue {
    queued_ns: u64,
    /// The most the queue holds after a record: the slack plus one block.
    cap_ns: u64,
}

impl AirQueue {
    fn new(slack_ns: u64) -> AirQueue {
        AirQueue { queued_ns: slack_ns, cap_ns: slack_ns.saturating_add(BLOCK_NS) }
    }

    /// Moves on to record `r` (`prev` is the record before it): `skipped` index-gap blocks
    /// first, then the wall time since `prev`, then `r` itself (`r_silent`: a silence record).
    /// Returns the stalled and the off-air ns this step reveals.
    fn step(&mut self, prev: Option<&TapRecord>, r: &TapRecord, skipped: u64, r_silent: bool) -> (u64, u64) {
        let gap_ns = skipped.saturating_mul(BLOCK_NS);
        let mut stalled = 0;
        if let Some(p) = prev {
            let dt = r.wall_ns.saturating_sub(p.wall_ns);
            let have = self.queued_ns.saturating_add(gap_ns);
            if have < dt {
                stalled = dt - have;
                self.queued_ns = 0;
            } else {
                self.queued_ns = have - dt;
            }
        }
        let with_r = self.queued_ns.saturating_add(BLOCK_NS);
        // What does not fit takes no air time: the gap's blocks first (the output skipped
        // them, they were never fetched), then `r` (fetched to catch up).
        let over = with_r.saturating_sub(self.cap_ns);
        self.queued_ns = with_r - over;
        let gap_over = over.min(gap_ns);
        let r_over = (over - gap_over).min(BLOCK_NS);
        let mut dead = gap_ns - gap_over;
        if r_silent {
            dead += BLOCK_NS - r_over;
        }
        (stalled, stalled.saturating_add(dead))
    }
}

/// What record `r` reveals, given the record before it (None for the first); moves `queue` on.
fn classify<E: Expected + ?Sized>(
    prev: Option<&TapRecord>,
    r: &TapRecord,
    expected: &E,
    queue: &mut AirQueue,
) -> Counts {
    let mut c = Counts::default();
    let mut skipped = 0;
    if let Some(p) = prev {
        if r.block_index > p.block_index {
            skipped = r.block_index - p.block_index - 1;
            c.lost_blocks += skipped;
        } else {
            c.out_of_order_blocks += 1;
        }
    }
    match r.source {
        Source::Silence => c.lost_blocks += 1,
        Source::Fallback => {
            if !in_gap(r, expected) {
                c.fallback_blocks += 1;
            }
        }
        Source::EngineA | Source::EngineB => {
            if expected.checksum(r.block_index) != Some(r.checksum) {
                c.mismatched_blocks += 1;
            }
        }
    }
    let (stalled, off_air) = queue.step(prev, r, skipped, r.source == Source::Silence);
    c.stalled_ns = stalled;
    c.off_air_ns = off_air;
    c
}

/// Whether `r` is a gap fallback block: a `Fallback` record for a block the engines were not to
/// write.
fn in_gap<E: Expected + ?Sized>(r: &TapRecord, expected: &E) -> bool {
    r.source == Source::Fallback && expected.checksum(r.block_index).is_none()
}

/// The gap fallback blocks of [`analyze`] in `taps`: `Fallback` records for blocks `expected`
/// has no checksum for. Always 0 with stand-in engines, which write every block.
pub fn gap_fallback_blocks<E: Expected + ?Sized>(taps: &[TapRecord], expected: &E) -> u64 {
    taps.iter().filter(|r| in_gap(r, expected)).count() as u64
}

/// Engine A and B records whose checksum is the one `expected` gives: the program the engines
/// got right. A run that played the real engines and matched none of their blocks proves
/// nothing, whatever its other counts say.
pub fn engine_blocks_matched<E: Expected + ?Sized>(taps: &[TapRecord], expected: &E) -> u64 {
    taps.iter()
        .filter(|r| matches!(r.source, Source::EngineA | Source::EngineB))
        .filter(|r| expected.checksum(r.block_index) == Some(r.checksum))
        .count() as u64
}

/// The same counts as [`analyze`] for a run without faults: everything, nothing attributed.
/// Loss after the last record is [`tail_loss`]'s job.
pub fn count<E: Expected + ?Sized>(taps: &[TapRecord], expected: &E, slack_ns: u64) -> Counts {
    let mut total = Counts::default();
    let mut queue = AirQueue::new(slack_ns);
    let mut prev: Option<&TapRecord> = None;
    for r in taps {
        total.add(&classify(prev, r, expected, &mut queue));
        prev = Some(r);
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
                stalled_ns: 0,
                // Only the silent block took air time: the jumps forward skipped program while
                // the queue was full, so they are lost but not off air.
                off_air_ns: 10_000_000,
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

    /// Slack + one block: the most the air queue holds after a record.
    const CAP: u64 = SLACK + BLOCK_NS;

    /// The review's first case: the output is not called for 300 ms, then carries on at the
    /// next index. No index gap, so nothing is lost, but the 310 ms gap less the queue's
    /// 40.7 ms (slack + one block) is stalled, and off air.
    #[test]
    fn wall_gap_without_index_gap_is_stalled() {
        let mut taps = engine_a(0..40);
        for r in &mut taps[20..] {
            r.wall_ns += 300_000_000;
        }
        let at = taps[10].wall_ns;
        let (r, u) = analyze(&taps, &[fault(FaultKind::FreezeOutput, at)], &expected);
        assert_eq!(r[0].lost_blocks, 0);
        assert_eq!(r[0].stalled_blocks, 27, "{:?}", r[0]);
        assert!((r[0].off_air_ms - (310_000_000 - CAP) as f64 / 1e6).abs() < 1e-6, "{:?}", r[0]);
        assert!((r[0].max_callback_gap_ms - 310.0).abs() < 1e-6, "{:?}", r[0]);
        assert_eq!(u, 0);
        let c = count(&taps, &expected);
        assert_eq!((c.lost_blocks, c.stalled_blocks()), (0, r[0].stalled_blocks));
        assert_eq!(c.off_air_ns, 310_000_000 - CAP);
        // With no fault to own it, the stall is unattributed.
        let (_, u) = analyze(&taps, &[], &expected);
        assert_eq!(u, r[0].stalled_blocks);
    }

    /// The review's second case: after a kill the index jumps by 21 (20 lost blocks, 200 ms)
    /// but 450 ms pass on the wall clock: the other 250 ms less the queue's 40.7 ms are
    /// stalled. Off air is both, each moment once: 450 ms less the queue.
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
        assert_eq!(r[0].stalled_blocks, 21, "{:?}", r[0]);
        assert!((r[0].off_air_ms - (450_000_000 - CAP) as f64 / 1e6).abs() < 1e-6, "{:?}", r[0]);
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
        assert_eq!(count(&taps, &expected).stalled_ns, 0);
        // The 30 ms used up the slack and nothing came early to refill it: 41 ms more is
        // 71 ms behind in all, 40.3 ms beyond the slack.
        for r in &mut taps[8..] {
            r.wall_ns += 41_000_000;
        }
        let c = count(&taps, &expected);
        assert_eq!((c.stalled_ns, c.stalled_blocks()), (71_000_000 - SLACK, 4));
        assert_eq!(c.off_air_ns, c.stalled_ns);
    }

    /// One block every 25 ms: 40 % of real time. Each step is 15 ms late, under the 30.7 ms
    /// slack, so a step-by-step judgement sees nothing; the queue sees the lateness add up.
    #[test]
    fn steadily_slow_output_is_behind() {
        let taps: Vec<TapRecord> =
            (0..200).map(|i| TapRecord { wall_ns: BASE + i * 25_000_000, ..rec(i, Source::EngineA) }).collect();
        let c = count(&taps, &expected);
        // 199 steps of 15 ms, less the slack forgiven once.
        assert_eq!(c.stalled_ns, 199 * 15_000_000 - SLACK);
        assert_eq!(c.stalled_blocks(), 295);
        assert_eq!(c.off_air_ns, c.stalled_ns);
        assert_eq!(c.lost_blocks, 0);
        assert!((timing(&taps).played_blocks_per_second.unwrap() - 40.0).abs() < 1e-9);
        // A fault owns it all, as with any other stall.
        let (r, u) = analyze(&taps, &[fault(FaultKind::FreezeOutput, BASE)], &expected);
        assert_eq!((r[0].stalled_blocks, u), (295, 0));
    }

    /// Exact real time with ordinary jitter (each record 0 to 20 ms late, at random, never
    /// stamped before the record ahead of it, as one callback thread writes them): nothing
    /// behind, nothing off air.
    #[test]
    fn real_time_with_jitter_is_not_behind() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut last = 0;
        let taps: Vec<TapRecord> = (0..20_000u64)
            .map(|i| {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                let jitter = (seed >> 33) % 20_000_001;
                last = (BASE + i * BLOCK_NS + jitter).max(last);
                TapRecord { wall_ns: last, ..rec(i, Source::EngineA) }
            })
            .collect();
        assert!(taps.windows(2).any(|w| w[1].wall_ns - w[0].wall_ns > BLOCK_NS + SLACK / 2));
        assert_eq!(count(&taps, &expected), Counts::default());
        assert!((timing(&taps).played_blocks_per_second.unwrap() - 100.0).abs() < 0.01);
    }

    /// What the null backend does on a 0.3 s output freeze: no callbacks for 310 ms, then a
    /// burst that fetches the 31 blocks it missed at once, the first 20 silent (the engines'
    /// rings had moved on), then real time again. 20 lost + 27 stalled would read 0.47 s; the
    /// time off air is the 310 ms, counted once.
    #[test]
    fn freeze_then_catch_up_burst_is_off_air_once() {
        let mut taps = engine_a(0..20);
        let resume = taps[19].wall_ns + 310_000_000;
        for (k, i) in (20..=50u64).enumerate() {
            let source = if i < 40 { Source::Silence } else { Source::EngineA };
            taps.push(TapRecord { wall_ns: resume + k as u64 * 1_000, ..rec(i, source) });
        }
        taps.extend((51..100u64).map(|i| TapRecord { wall_ns: resume + (i - 50) * BLOCK_NS, ..rec(i, Source::EngineA) }));
        let at = taps[10].wall_ns;
        let (r, u) = analyze(&taps, &[fault(FaultKind::FreezeOutput, at)], &expected);
        assert_eq!(u, 0);
        assert_eq!(r[0].lost_blocks, 20, "{:?}", r[0]);
        assert_eq!(r[0].stalled_blocks, 27, "{:?}", r[0]);
        // 269.3 ms stalled, then the queue (40.7 ms) refills with silence: 310 ms off air,
        // plus the few µs the burst itself took.
        assert!((r[0].off_air_ms - 310.0).abs() < 0.1, "{:?}", r[0]);
        let c = count(&taps, &expected);
        assert_eq!(c.off_air_ns as f64 / 1e6, r[0].off_air_ms);
    }

    /// A reference that expects `expected(index)` everywhere except at the blocks in `gaps`,
    /// which the engine would not write.
    fn reference(first: u64, len: u64, gaps: &[u64]) -> Reference {
        let mut bytes = Vec::new();
        for k in first..first + len {
            let c = if gaps.contains(&k) { 0 } else { expected(k) };
            bytes.extend_from_slice(&c.to_le_bytes());
        }
        Reference::from_le_bytes(first, &bytes)
    }

    #[test]
    fn reference_reads_little_endian_checksums_and_zero_is_none() {
        let r = reference(100, 5, &[102]);
        assert_eq!(r.checksum(99), None, "before the range");
        assert_eq!(r.checksum(100), Some(expected(100)));
        assert_eq!(r.checksum(102), None, "0 means the engine would not write it");
        assert_eq!(r.checksum(104), Some(expected(104)));
        assert_eq!(r.checksum(105), None, "after the range");
        assert_eq!(r.blocks(), 100..105);
        // A trailing partial entry is ignored.
        let r = Reference::from_le_bytes(7, &[1, 0, 0, 0, 0, 0, 0, 0, 9, 9]);
        assert_eq!((r.checksum(7), r.checksum(8)), (Some(1), None));
        assert_eq!(r.blocks(), 7..8);
    }

    #[test]
    fn closures_are_stand_in_expectations() {
        let f = |k: u64| k + 1;
        assert_eq!(Expected::checksum(&f, 41), Some(42));
    }

    #[test]
    fn checksum_files_must_hold_exactly_the_blocks_asked_for() {
        let bytes: Vec<u8> = [7u64, 0, 9].iter().flat_map(|c| c.to_le_bytes()).collect();
        let r = Reference::from_checksum_file(100, 3, &bytes).unwrap();
        assert_eq!(r.blocks(), 100..103);
        assert_eq!((r.checksum(100), r.checksum(101), r.checksum(102)), (Some(7), None, Some(9)));
        // Short: one entry missing.
        assert!(Reference::from_checksum_file(100, 4, &bytes).unwrap_err().contains("24 bytes"));
        // A trailing partial entry.
        let mut partial = bytes.clone();
        partial.extend([1, 2, 3]);
        assert!(Reference::from_checksum_file(100, 3, &partial).is_err());
        assert!(Reference::from_checksum_file(100, 4, &partial).is_err());
        // Over-long.
        assert!(Reference::from_checksum_file(100, 2, &bytes).is_err());
        // Empty, when blocks were asked for.
        assert!(Reference::from_checksum_file(100, 3, &[]).is_err());
        assert!(Reference::from_checksum_file(100, 0, &[]).is_ok());
    }

    #[test]
    fn engine_blocks_matched_counts_right_engine_blocks_only() {
        let r = reference(1, 30, &[6, 7, 8, 9, 10]);
        let mut taps = engine_a(1..31);
        // Block 3 wrong, block 4 from B (right), 6..11 fallback in the hole, 20 silence.
        taps[2].checksum ^= 1;
        taps[3].source = Source::EngineB;
        for t in &mut taps[5..10] {
            t.source = Source::Fallback;
        }
        taps[19].source = Source::Silence;
        assert_eq!(engine_blocks_matched(&taps, &r), 30 - 1 - 5 - 1);
        assert_eq!(engine_blocks_matched(&taps, &Reference::from_le_bytes(0, &[])), 0);
    }

    #[test]
    fn gap_blocks_judged_by_the_reference() {
        // Blocks 6..=10 (taps[5..10]) are a gap: the engines write nothing there. (Block 0 is
        // left out: its test checksum is 0, which a reference file reads as "not written".)
        let gaps: Vec<u64> = (6..11).collect();
        let r = reference(1, 30, &gaps);
        let mut taps = engine_a(1..31);
        for t in &mut taps[5..10] {
            t.source = Source::Fallback;
        }
        // Fallback in the gap: neither lost, nor fallback for a failure, nor off air.
        let c = super::count(&taps, &r, SLACK);
        assert_eq!(c, Counts::default());
        assert_eq!(gap_fallback_blocks(&taps, &r), 5);
        // Fallback where the engines should have written: a failure, as before.
        taps[12].source = Source::Fallback;
        // An engine block where the reference has none is mismatched.
        taps[7].source = Source::EngineB;
        // An engine block with the wrong samples is mismatched; silence is lost.
        taps[20].checksum ^= 1;
        taps[21].source = Source::Silence;
        let c = super::count(&taps, &r, SLACK);
        assert_eq!((c.fallback_blocks, c.mismatched_blocks, c.lost_blocks), (1, 2, 1), "{c:?}");
        assert_eq!(gap_fallback_blocks(&taps, &r), 4);
        assert_eq!(c.off_air_ns, BLOCK_NS, "only the silent block is off air");
        // Faults own gap fallback like everything else; it is not unattributed.
        let at = taps[0].wall_ns;
        let (reports, unattributed) = super::analyze(&taps, &[fault(FaultKind::KillA, at)], &r, SLACK);
        assert_eq!(reports[0].gap_fallback_blocks, 4);
        assert_eq!((reports[0].fallback_blocks, reports[0].mismatched_blocks), (1, 2));
        assert_eq!(unattributed, 0);
        let (_, unattributed) = super::analyze(&taps, &[], &r, SLACK);
        assert_eq!(unattributed, 1 + 2 + 1, "gap fallback is not counted as unattributed");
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
