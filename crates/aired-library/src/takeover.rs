//! From when a log published now is in force: the one rule, as a function with no I/O.
//!
//! A published version must never come into force at a moment the station has already
//! played or made ready, and never in the past. What can be known about "where the station
//! is" comes from four sources, each of which can mislead on its own:
//!
//! - **this computer's clock**: it may be another computer than the station's, or wrong;
//! - **a sound output's position** (the next block it plays): only worth anything while the
//!   output is alive;
//! - **an engine's "made ready up to"**: 0 before it has rendered anything, and it stays
//!   where the sound output stopped for as long as that output is away, while the engine
//!   itself is alive and well;
//! - **the time a sound output or engine last said it was alive**: written with the station
//!   computer's clock, so it tells that clock's time whoever reads it.
//!
//! [`take_over`] weighs them all at once. The caller ([`crate`]'s `import-playlist`) only
//! reads the records and hands them in; `aired_log::publish_checked` is given
//! [`TakeOver::block`] and [`TakeOver::floor`] of the same answer.

/// A sign of life older than this is stale: the record is left out altogether.
pub const FRESH_MS: u64 = 2_000;
/// How far past what the station is playing, or has made ready, a published log comes into
/// force, in 10 ms blocks: the largest look-ahead a station may have
/// ([`aired_ring::MAX_LOOKAHEAD_BLOCKS`], so past any block an engine can have rendered for
/// that position) plus 2 s for the publishing itself. 250 blocks, 2.5 s.
pub const PAST_POSITION_BLOCKS: u64 = aired_ring::MAX_LOOKAHEAD_BLOCKS + 200;
/// How far past a clock a published log comes into force when no sound output is seen
/// playing: 8 s. A sound output that plays unseen follows the station's clock to within 5 s
/// (it slews up to that, and jumps beyond), and the engines render 0.5 s ahead of it at
/// most: 5.5 s, plus the same 2 s, is 7.5 s.
pub const PAST_CLOCK_BLOCKS: u64 = 800;
/// Past a position a sound output is seen playing, at the least, whatever else: part of the
/// floor a publisher is held to.
pub const PAST_PLAYING_AT_LEAST: u64 = 40;
/// Two clocks further apart than this are worth a warning (5 s).
pub const APART_BLOCKS: u64 = 500;
/// A station playing, or having made ready, further ahead of its own computer's clock than
/// this is worth a warning: 5.5 s, the 5 s a sound output may be from that clock plus the
/// look-ahead. Up to here the log takes over within 8 s by the station's clock all the same.
pub const STATION_AHEAD_BLOCKS: u64 = PAST_CLOCK_BLOCKS - PAST_POSITION_BLOCKS;
/// A record that is not fresh but says a position ahead of "now" by up to this (1 hour) is
/// honoured: the log takes over after it. Further ahead it is taken for a leftover.
pub const STOPPED_AHEAD_BLOCKS: u64 = 360_000;
/// A record that is not fresh, whose written time is within this of this computer's clock
/// (60 s), "looks recent": worth a warning when nothing of the station is seen alive.
pub const LOOKS_RECENT_MS: u64 = 60_000;
/// A block or a time outside 2000-01-01 .. 2200-01-01 is not a time at all (a field never
/// written, or damaged): it is left out.
const EARLIEST_BLOCK: u64 = 94_668_480_000;
const LATEST_BLOCK: u64 = 725_811_840_000;

/// One sound output's control record, as read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputSeen {
    /// The next block it plays (0 when it has published none).
    pub playhead: u64,
    /// When it last said it was alive: Unix ms by the station computer's clock.
    pub heartbeat_ms: u64,
    /// How long ago that was, measured without comparing clocks (the caller watches the
    /// record change).
    pub heartbeat_age_ms: u64,
}

/// One engine's status record, as read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineSeen {
    /// The first block it has not made ready yet (0 before it has made any).
    pub next_unrendered: u64,
    /// When it last said it was alive: Unix ms by the station computer's clock.
    pub heartbeat_ms: u64,
    /// As [`OutputSeen::heartbeat_age_ms`].
    pub heartbeat_age_ms: u64,
}

/// Which part of the rule set the take-over block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// 2.5 s past what a sound output is playing.
    PastPlaying,
    /// 2.5 s past what an engine has made ready.
    PastMadeReady,
    /// Past the station computer's clock, as its programs tell it: 2.5 s when a sound output
    /// is seen playing, else 8 s.
    PastStationClock,
    /// 8 s past this computer's clock: nothing of the station tells the time.
    PastThisClock,
    /// 2.5 s past what a program that has since stopped had played or made ready, ahead of
    /// "now" by up to an hour.
    PastStopped,
}

/// What [`take_over`] answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakeOver {
    /// The block the published version is in force from.
    pub block: u64,
    /// The earliest block the same evidence allows: never above `block`. For
    /// `aired_log::publish_checked`.
    pub floor: u64,
    pub rule: Rule,
    /// The margin `rule` added, in blocks.
    pub margin: u64,
    /// The furthest position a sound output was seen playing, if any was.
    pub playing: Option<u64>,
    /// The best estimate of "now", as a block, on the station computer's clock (on this
    /// computer's when nothing of the station tells the time).
    pub now: u64,
    /// "Now", as a block, by the station computer's clock alone, when something of the
    /// station tells it (a sign of life; a playhead only when no sign of life is a time).
    pub station_clock: Option<u64>,
    /// This computer's clock is this far (blocks) from the station computer's, more than
    /// [`APART_BLOCKS`]: `(this computer is ahead, by how much)`.
    pub clocks_apart: Option<(bool, u64)>,
    /// The station is playing, or has made ready, this far (blocks) ahead of its own
    /// computer's clock, more than [`STATION_AHEAD_BLOCKS`]: the log takes over that much
    /// later.
    pub station_ahead: Option<u64>,
    /// A record that is not fresh says this block was played or made ready, ahead of `now`
    /// by up to an hour, and the log takes over later because of it.
    pub stopped_ahead: Option<u64>,
    /// A record that is not fresh says this block, more than an hour ahead of `now`: taken
    /// for a leftover, not waited for.
    pub ignored_ahead: Option<u64>,
    /// No record is fresh, yet one was written within a minute of this computer's clock:
    /// whether the station is running could not be told.
    pub unsure: bool,
}

fn is_a_time(block: u64) -> bool {
    (EARLIEST_BLOCK..=LATEST_BLOCK).contains(&block)
}

/// The block a log published now comes into force from.
///
/// `clock_ms` is this computer's clock (Unix ms). `outputs` and `engines` are every record
/// found, fresh or not. A record is **fresh** when its `heartbeat_age_ms` is at most
/// [`FRESH_MS`]. A field **counts** when its record is fresh and it is a time at all (a
/// block from 2000 to 2200; for a sign of life, a millisecond in those years).
///
/// With `P` the furthest playhead that counts, `R` the furthest `next_unrendered` that
/// counts, `C` the latest station clock reading that counts (`(heartbeat_ms +
/// heartbeat_age_ms) / 10` of outputs and engines), and `now` = the later of `P` and `C`, or
/// this computer's clock when there is neither:
///
/// `block = max(P + 250, R + 250, now + (250 if there is a P, else 800))`
///
/// It guarantees, for every input:
///
/// 1. **Past everything played or made ready.** `block >= P' + 250` for every playhead `P'`
///    that counts (so at least `P' + 40`), and `block >= R' + 250` for every
///    `next_unrendered` `R'` that counts.
/// 2. **Never in the past.** `block >= now + 250`, and `>= now + 800` when no playhead
///    counts. `now` is at least every playhead that counts and every station clock reading
///    that counts; this computer's clock is used only when there is none of either. So an
///    engine that is alive but idle (its `next_unrendered` 0, or left where a sound output
///    stopped an hour ago) still pins `now` to the station computer's present, and a wrong
///    clock on the importing computer never decides while anything of the station tells the
///    time.
/// 3. **Stale records never decide what time it is, and never bring the take-over forward.**
///    `now`, `station_clock`, `clocks_apart` and `station_ahead` are the same with every
///    stale record removed. A stale record does one thing: when its playhead or
///    `next_unrendered` is a time ahead of `now` by at most an hour (a program played ahead
///    of the clock after the clock was set back, then stopped), the block is at least that
///    position + 250, and `stopped_ahead` says so. A record left months ago lies behind
///    `now` and changes nothing. One more than an hour ahead is not waited for (one bad
///    value must not hold every later import back): `ignored_ahead` says so. And when no
///    record at all is fresh but one was written within 60 s of this computer's clock,
///    `unsure` is set: this computer's clock is used, and the person is told.
/// 4. **A field that is no time changes nothing.** 0, or anything outside 2000..2200, is as
///    if its field were absent; the record's other fields still count.
/// 5. **No overflow, no panic.** Every sum saturates.
/// 6. **Not later than needed.** `block <= max(P, R, now, S) + 800`, `S` being the stale
///    position honoured under 3, at most `now` + 1 hour.
/// 7. **The floor agrees.** `floor = max(P + 40, R, now, S) <= block - 210`: a publisher held
///    to `floor` can never refuse `block`.
/// 8. **Warnings name what is really apart.** `clocks_apart` compares this computer's clock
///    with `C` (the station computer's clock; with `P` only when no sign of life tells the
///    time), never with `R`: an idle engine's old position is not a clock. `station_ahead`
///    is set when `P` or `R` is more than 5.5 s ahead of `C` (so that it, not the clock,
///    makes the log take over later than 8 s from now): then the station is ahead of its own
///    clock, and neither computer's clock is blamed.
pub fn take_over(clock_ms: u64, outputs: &[OutputSeen], engines: &[EngineSeen]) -> TakeOver {
    let fresh = |age: u64| age <= FRESH_MS;
    // A sign of life, as a block of the station computer's clock now.
    let clock_reading = |heartbeat_ms: u64, age: u64| {
        is_a_time(heartbeat_ms / 10).then(|| heartbeat_ms.saturating_add(age) / 10)
    };
    let playing = outputs.iter().filter(|o| fresh(o.heartbeat_age_ms)).map(|o| o.playhead).filter(|&p| is_a_time(p)).max();
    let made_ready =
        engines.iter().filter(|e| fresh(e.heartbeat_age_ms)).map(|e| e.next_unrendered).filter(|&r| is_a_time(r)).max();
    let station_clock = outputs
        .iter()
        .map(|o| (o.heartbeat_ms, o.heartbeat_age_ms))
        .chain(engines.iter().map(|e| (e.heartbeat_ms, e.heartbeat_age_ms)))
        .filter(|&(_, age)| fresh(age))
        .filter_map(|(ms, age)| clock_reading(ms, age))
        .max();
    let this_clock = clock_ms / 10;
    let station_now = playing.max(station_clock);
    let now = station_now.unwrap_or(this_clock);
    let clock_margin = if playing.is_some() { PAST_POSITION_BLOCKS } else { PAST_CLOCK_BLOCKS };

    let past_playing = playing.map(|p| p.saturating_add(PAST_POSITION_BLOCKS));
    let past_made_ready = made_ready.map(|r| r.saturating_add(PAST_POSITION_BLOCKS));
    let past_now = now.saturating_add(clock_margin);
    let block = past_now.max(past_playing.unwrap_or(0)).max(past_made_ready.unwrap_or(0));
    let (rule, margin) = if past_playing == Some(block) {
        (Rule::PastPlaying, PAST_POSITION_BLOCKS)
    } else if past_now == block {
        (if station_now.is_some() { Rule::PastStationClock } else { Rule::PastThisClock }, clock_margin)
    } else {
        (Rule::PastMadeReady, PAST_POSITION_BLOCKS)
    };
    let floor = now
        .max(playing.map_or(0, |p| p.saturating_add(PAST_PLAYING_AT_LEAST)))
        .max(made_ready.unwrap_or(0));

    // Records that are not fresh: positions ahead of now, and whether any looks recent.
    let stale_positions = || {
        outputs
            .iter()
            .filter(|o| !fresh(o.heartbeat_age_ms))
            .map(|o| o.playhead)
            .chain(engines.iter().filter(|e| !fresh(e.heartbeat_age_ms)).map(|e| e.next_unrendered))
            .filter(|&at| is_a_time(at) && at > now)
    };
    let honoured = stale_positions().filter(|&at| at - now <= STOPPED_AHEAD_BLOCKS).max();
    let ignored_ahead = stale_positions().filter(|&at| at - now > STOPPED_AHEAD_BLOCKS).max();
    let past_stopped = honoured.map_or(0, |at| at.saturating_add(PAST_POSITION_BLOCKS));
    let stopped_ahead = honoured.filter(|_| past_stopped > block);
    let (block, rule, margin) =
        if stopped_ahead.is_some() { (past_stopped, Rule::PastStopped, PAST_POSITION_BLOCKS) } else { (block, rule, margin) };
    let floor = floor.max(honoured.unwrap_or(0));
    let none_fresh = !outputs.iter().map(|o| o.heartbeat_age_ms).chain(engines.iter().map(|e| e.heartbeat_age_ms)).any(fresh);
    let unsure = none_fresh
        && outputs
            .iter()
            .map(|o| o.heartbeat_ms)
            .chain(engines.iter().map(|e| e.heartbeat_ms))
            .any(|ms| is_a_time(ms / 10) && ms.abs_diff(clock_ms) <= LOOKS_RECENT_MS);

    // What tells the station computer's time: a sign of life; a playhead only without one.
    let told = station_clock.or(playing);
    let clocks_apart = told
        .filter(|c| c.abs_diff(this_clock) > APART_BLOCKS)
        .map(|c| (this_clock > c, c.abs_diff(this_clock)));
    let station_ahead = station_clock
        .and_then(|c| playing.max(made_ready).map(|at| at.saturating_sub(c)))
        .filter(|&ahead| ahead > STATION_AHEAD_BLOCKS);
    TakeOver { block, floor, rule, margin, playing, now, station_clock: told, clocks_apart, station_ahead, stopped_ahead, ignored_ahead, unsure }
}

/// Watching records for signs of life, as a state machine with no clock and no I/O: the
/// caller looks at every record's sign-of-life field now and then and hands in what it read,
/// with the time of the look on its own monotonic clock (ms since it began).
///
/// A record is alive when its field is seen to change. How old its last sign of life is, is
/// counted from the look *before* the one that last saw a change: the change came some time
/// between the two, so this is the oldest it can be, and a slow computer (looks far apart)
/// makes a record look older, never fresher. A record never seen to change is as old as the
/// whole watch.
///
/// The watch is over ([`Watching::done`]) as soon as every record is settled: seen changing
/// within [`FRESH_MS`], or watched for longer than [`FRESH_MS`]. So a station on air with no
/// leftovers is settled at the first change of its slowest record, and a leftover record
/// costs the full 2 s but costs the live records nothing: theirs are counted from their own
/// last change.
#[derive(Debug, Clone)]
pub struct Watching {
    /// Per record: the last reading, and the time of the look before the last change seen.
    records: Vec<(Option<u64>, Option<u64>)>,
    last_look_ms: u64,
}

impl Watching {
    /// Begins with the first look (time 0). A reading of `None` or 0 is "could not be read"
    /// (a record being replaced, or not written yet): it is no change, whatever came before.
    pub fn begin(first: &[Option<u64>]) -> Watching {
        Watching { records: first.iter().map(|r| (r.filter(|&v| v != 0), None)).collect(), last_look_ms: 0 }
    }

    /// One more look at every record, `at_ms` after the first (never earlier than the last).
    pub fn look(&mut self, at_ms: u64, readings: &[Option<u64>]) {
        let at_ms = at_ms.max(self.last_look_ms);
        for ((last, changed), reading) in self.records.iter_mut().zip(readings) {
            let Some(reading) = reading.filter(|&v| v != 0) else { continue };
            // The first reading ever, after looks that could not read it, is no change: it
            // may have been written long ago.
            if last.is_some_and(|l| l != reading) {
                *changed = Some(self.last_look_ms);
            }
            *last = Some(reading);
        }
        self.last_look_ms = at_ms;
    }

    /// How old each record's last sign of life is at the last look, at the most (ms); for a
    /// record never seen to change, the length of the watch, and more than [`FRESH_MS`] once
    /// the watch is done.
    pub fn ages_ms(&self) -> Vec<u64> {
        self.records.iter().map(|&(_, changed)| self.last_look_ms - changed.unwrap_or(0)).collect()
    }

    /// Every record is settled: there is nothing more to learn by watching on.
    pub fn done(&self) -> bool {
        self.last_look_ms > FRESH_MS || self.records.iter().all(|&(_, changed)| changed.is_some_and(|c| self.last_look_ms - c <= FRESH_MS))
    }
}

/// Blocks as seconds, in plain words ("2.5 s", "3600 s").
fn seconds(blocks: u64) -> String {
    if blocks % 100 == 0 { format!("{} s", blocks / 100) } else { format!("{:.1} s", blocks as f64 / 100.0) }
}

impl TakeOver {
    /// When the log takes over and why, for a person: a UTC time and seconds.
    pub fn words(&self) -> String {
        let at = aired_log::utc_time_of_block(self.block);
        let margin = seconds(self.margin);
        let unseen = if self.playing.is_some() { "" } else { " (no sound output was found playing)" };
        match (self.rule, self.playing) {
            // Also when the engines are further on than the sound output: said from what is
            // heard, which is what a person can check.
            (Rule::PastPlaying | Rule::PastMadeReady, Some(playing)) => format!(
                "it takes over at {at}, {} after what the station is playing now",
                seconds(self.block.saturating_sub(playing))
            ),
            (Rule::PastPlaying | Rule::PastMadeReady, None) => {
                format!("it takes over at {at}, {margin} after what the station's engines have made ready{unseen}")
            }
            (Rule::PastStationClock, _) => {
                format!("it takes over at {at}, {margin} from now by the station computer's clock{unseen}")
            }
            (Rule::PastStopped, _) => format!(
                "it takes over at {at}, {margin} after the last sound that a program of this station, stopped since, had \
                 played or made ready"
            ),
            (Rule::PastThisClock, _) => format!(
                "it takes over at {at}, {margin} from now by this computer's clock, as nothing of this station was found \
                 running"
            ),
        }
    }

    /// What a person should be warned of, each a full sentence or more: clocks that differ,
    /// a station ahead of its own clock.
    pub fn warnings(&self) -> Vec<String> {
        let at = aired_log::utc_time_of_block(self.block);
        let mut out = Vec::new();
        if let Some((this_ahead, apart)) = self.clocks_apart {
            let way = if this_ahead { "ahead of" } else { "behind" };
            out.push(format!(
                "warning: this computer's clock is {} {way} the station computer's clock. The station computer's clock \
                 decides: the new log takes over at {at} by that clock, {} from now there. Check both clocks, or import \
                 on the station's own computer.",
                seconds(apart),
                seconds(self.block.saturating_sub(self.station_clock.unwrap_or(self.now))),
            ));
        }
        if let Some(ahead) = self.station_ahead {
            out.push(format!(
                "warning: the station is playing, or has made ready, sound {} ahead of its own computer's clock (this \
                 happens for a while after that clock is set back). The new log takes over once the station is past \
                 that: at {at}. Nothing needs doing unless that is too late; then check the station computer's clock.",
                seconds(ahead),
            ));
        }
        if let Some(stopped) = self.stopped_ahead {
            out.push(format!(
                "warning: a program of this station that has stopped had played, or made ready, sound up to {}, which \
                 is {} ahead of now (this happens when the clock was set back). So that nothing already played is \
                 changed, the new log takes over after that: at {at}. If the station's clock was not set back, import \
                 again once the station is running.",
                aired_log::utc_time_of_block(stopped),
                seconds(stopped.saturating_sub(self.now)),
            ));
        }
        if let Some(ignored) = self.ignored_ahead {
            out.push(format!(
                "warning: a record left by a program of this station that has stopped says it had played, or made \
                 ready, sound up to {}, more than an hour ahead of now. Aired took that for a leftover and did not wait \
                 for it: the new log takes over at {at}. Only if the station's clock was set back by more than an hour \
                 today can that be too early; then import the log again after {}.",
                aired_log::utc_time_of_block(ignored),
                aired_log::utc_time_of_block(ignored),
            ));
        }
        if self.unsure {
            out.push(format!(
                "warning: Aired could not tell whether this station is running: its programs wrote their records \
                 within the last minute, but nothing in them changed during the 2 s Aired watched. Aired went by this \
                 computer's clock: the new log takes over at {at}. If the station is on air, import again; if this \
                 comes again, check that the station's programs are running."
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The station computer's true "now" in every test: 2026-12-11 00:00:00 UTC, as a block.
    const T: u64 = 179_694_720_000;
    const HOUR: u64 = 360_000;

    fn output(playhead: u64, clock_block: u64, age: u64) -> OutputSeen {
        OutputSeen { playhead, heartbeat_ms: clock_block * 10, heartbeat_age_ms: age }
    }

    fn engine(next: u64, clock_block: u64, age: u64) -> EngineSeen {
        EngineSeen { next_unrendered: next, heartbeat_ms: clock_block * 10, heartbeat_age_ms: age }
    }

    const BANNED_WORDS: [&str; 7] = ["block", "blocks", "playhead", "ring", "segment", "segments", "lease"];

    /// What a person reads says UTC times and seconds, never Aired's inner names.
    fn assert_plain(t: &TakeOver) {
        let text = format!("{} {}", t.words(), t.warnings().join(" "));
        assert!(text.contains("UTC") || !is_a_time(t.block), "{text}");
        for word in BANNED_WORDS {
            assert!(!text.split(|c: char| !c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case(word)), "{word:?} in {text}");
        }
    }

    // ---- the rule as a property ----

    /// A small deterministic generator (SplitMix64): the same cases on every run and PC.
    struct Gen(u64);

    impl Gen {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn pick<V: Copy>(&mut self, of: &[V]) -> V {
            of[(self.next() % of.len() as u64) as usize]
        }

        /// A block near the station's now: on it, or off by blocks, seconds, minutes, hours
        /// or days, either way.
        fn near(&mut self) -> u64 {
            const OFF: [u64; 16] = [0, 1, 39, 40, 50, 250, 499, 500, 501, 549, 551, 800, 3_000, 30_000, HOUR, 24 * HOUR];
            let off = self.pick(&OFF) + self.next() % 3;
            if self.next() % 2 == 0 { T + off } else { T - off }
        }

        /// A block field: mostly a time near now, sometimes no time at all.
        fn block(&mut self) -> u64 {
            if self.next() % 5 == 0 { self.pick(&NOT_BLOCKS) } else { self.near() }
        }

        /// A sign-of-life field (ms): mostly a time near now, sometimes no time at all.
        fn ms(&mut self) -> u64 {
            if self.next() % 6 == 0 { self.pick(&NOT_MS) } else { self.near() * 10 + self.next() % 10 }
        }

        fn age(&mut self) -> u64 {
            self.pick(&[0, 0, 0, 0, 30, 100, 1_999, FRESH_MS, FRESH_MS + 1, 10_000, 3_600_000, u64::MAX])
        }

        fn outputs(&mut self) -> Vec<OutputSeen> {
            (0..self.next() % 4)
                .map(|_| OutputSeen { playhead: self.block(), heartbeat_ms: self.ms(), heartbeat_age_ms: self.age() })
                .collect()
        }

        fn engines(&mut self) -> Vec<EngineSeen> {
            (0..self.next() % 4)
                .map(|_| EngineSeen { next_unrendered: self.block(), heartbeat_ms: self.ms(), heartbeat_age_ms: self.age() })
                .collect()
        }

        /// This computer's clock: right, wrong by seconds to days, or absurd.
        fn clock_ms(&mut self) -> u64 {
            if self.next() % 20 == 0 { self.pick(&[0, 9, u64::MAX, u64::MAX - 7]) } else { self.near() * 10 + self.next() % 10 }
        }
    }

    const NOT_BLOCKS: [u64; 7] = [0, 1, 250, EARLIEST_BLOCK - 1, LATEST_BLOCK + 1, u64::MAX - 10, u64::MAX];
    const NOT_MS: [u64; 7] = [0, 1, 5_678, EARLIEST_BLOCK * 10 - 1, (LATEST_BLOCK + 1) * 10, u64::MAX - 10, u64::MAX];

    /// What counts, found the long way round (loops and plain comparisons, not the rule's
    /// own code): playheads, made-ready blocks, station clock readings.
    fn counted(outputs: &[OutputSeen], engines: &[EngineSeen]) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
        let time_block = |b: u64| b >= EARLIEST_BLOCK && b <= LATEST_BLOCK;
        let (mut p, mut r, mut c) = (Vec::new(), Vec::new(), Vec::new());
        for o in outputs {
            if o.heartbeat_age_ms > 2_000 {
                continue;
            }
            if time_block(o.playhead) {
                p.push(o.playhead);
            }
            if time_block(o.heartbeat_ms / 10) {
                c.push((o.heartbeat_ms + o.heartbeat_age_ms) / 10);
            }
        }
        for e in engines {
            if e.heartbeat_age_ms > 2_000 {
                continue;
            }
            if time_block(e.next_unrendered) {
                r.push(e.next_unrendered);
            }
            if time_block(e.heartbeat_ms / 10) {
                c.push((e.heartbeat_ms + e.heartbeat_age_ms) / 10);
            }
        }
        (p, r, c)
    }

    /// Every numbered guarantee of [`take_over`], for one input.
    fn check(g: &mut Gen, clock_ms: u64, outputs: &[OutputSeen], engines: &[EngineSeen]) {
        let whole = take_over(clock_ms, outputs, engines);
        // What the records that are not fresh add (guarantee 3), found the long way round;
        // `t` is the answer with those effects taken out again, checked as before.
        let fresh_outputs: Vec<OutputSeen> = outputs.iter().copied().filter(|o| o.heartbeat_age_ms <= 2_000).collect();
        let fresh_engines: Vec<EngineSeen> = engines.iter().copied().filter(|e| e.heartbeat_age_ms <= 2_000).collect();
        let t = take_over(clock_ms, &fresh_outputs, &fresh_engines);
        let case = format!("clock {clock_ms} outputs {outputs:?} engines {engines:?} -> {whole:?}");
        {
            let (mut honoured, mut ignored, mut recent) = (None::<u64>, None::<u64>, false);
            let mut stale = Vec::new();
            for o in outputs.iter().filter(|o| o.heartbeat_age_ms > 2_000) {
                stale.push((o.playhead, o.heartbeat_ms));
            }
            for e in engines.iter().filter(|e| e.heartbeat_age_ms > 2_000) {
                stale.push((e.next_unrendered, e.heartbeat_ms));
            }
            for &(at, ms) in &stale {
                if at >= EARLIEST_BLOCK && at <= LATEST_BLOCK && at > t.now {
                    if at - t.now <= 360_000 {
                        honoured = honoured.max(Some(at));
                    } else {
                        ignored = ignored.max(Some(at));
                    }
                }
                let a_time = ms / 10 >= EARLIEST_BLOCK && ms / 10 <= LATEST_BLOCK;
                recent |= a_time && (ms.max(clock_ms) - ms.min(clock_ms)) <= 60_000;
            }
            let raised = honoured.filter(|h| h + 250 > t.block);
            assert_eq!(whole.block, raised.map_or(t.block, |h| h + 250), "3 block: {case}");
            assert!(whole.block >= t.block, "3 never earlier: {case}");
            assert_eq!(whole.stopped_ahead, raised, "3 stopped ahead: {case}");
            assert_eq!(whole.ignored_ahead, ignored, "3 ignored: {case}");
            assert_eq!(whole.unsure, recent && fresh_outputs.is_empty() && fresh_engines.is_empty(), "3 unsure: {case}");
            assert_eq!(whole.floor, t.floor.max(honoured.unwrap_or(0)), "3 floor: {case}");
            assert!(whole.floor + 210 <= whole.block, "7 with stale: {case}");
            if let Some(h) = raised {
                assert!(whole.rule == Rule::PastStopped && h - t.now <= 360_000 && whole.block <= t.now + 360_250, "3: {case}");
            } else {
                assert_eq!((whole.rule, whole.margin), (t.rule, t.margin), "3 rule: {case}");
            }
            // What time it is never comes from a stale record.
            assert_eq!(
                (whole.now, whole.station_clock, whole.clocks_apart, whole.station_ahead, whole.playing),
                (t.now, t.station_clock, t.clocks_apart, t.station_ahead, t.playing),
                "3 time: {case}"
            );
            let extra = usize::from(raised.is_some()) + usize::from(ignored.is_some()) + usize::from(whole.unsure);
            assert_eq!(whole.warnings().len(), t.warnings().len() + extra, "3 warnings: {case}");
            assert_plain(&whole);
            assert!(!t.unsure && t.stopped_ahead.is_none() && t.ignored_ahead.is_none(), "{case}");
        }
        let (p, r, c) = counted(outputs, engines);
        let (p_max, r_max, c_max) = (p.iter().copied().max(), r.iter().copied().max(), c.iter().copied().max());

        // 1. Past everything played or made ready.
        for &playhead in &p {
            assert!(t.block >= playhead + 250 && t.block >= playhead + 40, "1 playhead: {case}");
        }
        for &made_ready in &r {
            assert!(t.block >= made_ready + 250, "1 made ready: {case}");
        }
        assert_eq!(t.playing, p_max, "playing: {case}");

        // 2. Never in the past: by the station's own evidence, this clock only without any.
        let now = match (p_max, c_max) {
            (None, None) => clock_ms / 10,
            (a, b) => a.max(b).unwrap(),
        };
        assert_eq!(t.now, now, "2 now: {case}");
        for &at in p.iter().chain(&c) {
            assert!(t.now >= at, "2 now behind the station: {case}");
        }
        assert!(t.block >= now + 250, "2: {case}");
        if p.is_empty() {
            assert!(t.block >= now + 800, "2 with no sound output seen: {case}");
        }
        if !(p.is_empty() && c.is_empty()) {
            // This computer's clock has no say while the station tells the time.
            for other in [0, clock_ms / 2, clock_ms.saturating_add(36_000_000), u64::MAX] {
                let u = take_over(other, &fresh_outputs, &fresh_engines);
                assert_eq!((u.block, u.floor, u.rule, u.now), (t.block, t.floor, t.rule, t.now), "2 clock {other}: {case}");
            }
        }

        // 6. Not later than needed, and exactly the documented sum.
        let furthest = now.max(p_max.unwrap_or(0)).max(r_max.unwrap_or(0));
        assert!(t.block <= furthest + 800, "6: {case}");
        let expected = (now + if p.is_empty() { 800 } else { 250 })
            .max(p_max.map_or(0, |x| x + 250))
            .max(r_max.map_or(0, |x| x + 250));
        assert_eq!(t.block, expected, "the sum: {case}");
        match t.rule {
            Rule::PastPlaying => assert_eq!(Some(t.block), p_max.map(|x| x + 250), "rule: {case}"),
            Rule::PastMadeReady => assert_eq!(Some(t.block), r_max.map(|x| x + 250), "rule: {case}"),
            Rule::PastStationClock => assert!(t.block == now + t.margin && !(p.is_empty() && c.is_empty()), "rule: {case}"),
            Rule::PastThisClock => assert!(t.block == clock_ms / 10 + 800 && p.is_empty() && c.is_empty(), "rule: {case}"),
            Rule::PastStopped => panic!("no stale record here: {case}"),
        }
        assert!(t.margin == 250 || t.margin == 800, "margin: {case}");

        // 7. The floor agrees.
        let floor = now.max(p_max.map_or(0, |x| x + 40)).max(r_max.unwrap_or(0));
        assert_eq!(t.floor, floor, "7: {case}");
        assert!(t.floor + 210 <= t.block, "7: {case}");

        // 8. Warnings name what is really apart.
        let this = clock_ms / 10;
        let told = c_max.or(p_max);
        assert_eq!(t.station_clock, told, "8: {case}");
        let apart = match told {
            Some(s) if s > this && s - this > 500 => Some((false, s - this)),
            Some(s) if this > s && this - s > 500 => Some((true, this - s)),
            _ => None,
        };
        assert_eq!(t.clocks_apart, apart, "8 clocks: {case}");
        let position = match (p_max, r_max) {
            (None, None) => None,
            (a, b) => a.max(b),
        };
        let ahead = match (c_max, position) {
            (Some(clock), Some(at)) if at > clock && at - clock > 550 => Some(at - clock),
            _ => None,
        };
        assert_eq!(t.station_ahead, ahead, "8 station ahead: {case}");
        assert_eq!(t.warnings().len(), usize::from(apart.is_some()) + usize::from(ahead.is_some()), "8: {case}");
        assert_plain(&t);

        // 3, the rest: a stale record behind now, with no time in it that looks recent, and
        // the order of the records, change nothing at all.
        let mut more_outputs: Vec<OutputSeen> = outputs.iter().rev().copied().collect();
        more_outputs.push(OutputSeen { playhead: whole.now.saturating_sub(g.next() % 50_000_000), heartbeat_ms: g.pick(&NOT_MS), heartbeat_age_ms: 2_001 });
        let mut more_engines: Vec<EngineSeen> = engines.iter().rev().copied().collect();
        more_engines.push(EngineSeen { next_unrendered: whole.now.saturating_sub(g.next() % 50_000_000), heartbeat_ms: 0, heartbeat_age_ms: u64::MAX });
        assert_eq!(take_over(clock_ms, &more_outputs, &more_engines), whole, "3 left months ago: {case}");

        // 4. A field that is no time changes nothing, whatever it holds.
        let block_field = |g: &mut Gen, b: u64| if b < EARLIEST_BLOCK || b > LATEST_BLOCK { g.pick(&NOT_BLOCKS) } else { b };
        let ms_field = |g: &mut Gen, ms: u64| if ms / 10 < EARLIEST_BLOCK || ms / 10 > LATEST_BLOCK { g.pick(&NOT_MS) } else { ms };
        let same_outputs: Vec<OutputSeen> = outputs
            .iter()
            .map(|o| OutputSeen { playhead: block_field(g, o.playhead), heartbeat_ms: ms_field(g, o.heartbeat_ms), ..*o })
            .collect();
        let same_engines: Vec<EngineSeen> = engines
            .iter()
            .map(|e| EngineSeen { next_unrendered: block_field(g, e.next_unrendered), heartbeat_ms: ms_field(g, e.heartbeat_ms), ..*e })
            .collect();
        assert_eq!(take_over(clock_ms, &same_outputs, &same_engines), whole, "4: {case}");
    }

    /// 20 000 made-up stations: records fresh and stale, fields zero and absurd, positions
    /// behind and ahead by blocks to days, this computer's clock right, wrong and absurd, and
    /// no records at all. Every guarantee holds for each. (5, no overflow: the test build
    /// panics on one.)
    #[test]
    fn every_guarantee_holds_for_thousands_of_stations() {
        let mut g = Gen(0x0a1e_d000_2026_1211);
        let mut seen = [0u32; 5];
        let (mut none_at_all, mut warned) = (0, 0);
        for _ in 0..20_000 {
            let (clock_ms, outputs, engines) = (g.clock_ms(), g.outputs(), g.engines());
            check(&mut g, clock_ms, &outputs, &engines);
            let t = take_over(clock_ms, &outputs, &engines);
            seen[t.rule as usize] += 1;
            none_at_all += u32::from(outputs.is_empty() && engines.is_empty());
            warned += u32::from(!t.warnings().is_empty());
        }
        // The generator reaches every part of the rule, often.
        assert!(seen.iter().all(|&n| n > 500), "{seen:?}");
        assert!(none_at_all > 500 && warned > 2_000, "{none_at_all} {warned}");
    }

    /// The same, for the extremes of every field at once (no generator: each combination).
    #[test]
    fn extremes_never_overflow() {
        let values = [0, 1, T, T * 10, u64::MAX / 10, u64::MAX - 2_000, u64::MAX - 1, u64::MAX];
        let ages = [0, FRESH_MS, FRESH_MS + 1, u64::MAX];
        let mut g = Gen(7);
        for &clock in &values {
            for &a in &values {
                for &b in &values {
                    for &age in &ages {
                        let outputs = [OutputSeen { playhead: a, heartbeat_ms: b, heartbeat_age_ms: age }];
                        let engines = [EngineSeen { next_unrendered: b, heartbeat_ms: a, heartbeat_age_ms: age }];
                        check(&mut g, clock, &outputs, &engines);
                        check(&mut g, clock, &outputs, &[]);
                        check(&mut g, clock, &[], &engines);
                    }
                }
            }
        }
    }

    // ---- the four holes this rule was written to close, each by name ----

    /// Review, Important 4: an import with no runtime folder to look in sees no sound
    /// output. With nothing of the station running, 8 s past this computer's clock; with the
    /// station on air unseen (its sound output anywhere within the 5 s it may be from the
    /// station's clock, its engines following it), still past everything played.
    #[test]
    fn important_4_no_sound_output_can_be_seen() {
        let t = take_over(T * 10, &[], &[]);
        assert_eq!((t.block, t.floor, t.rule, t.playing), (T + 800, T, Rule::PastThisClock, None));
        assert!(t.warnings().is_empty());
        assert!(t.words().contains("8 s from now by this computer's clock"), "{}", t.words());
        for playing_unseen in [T - 500, T - 1, T, T + 500] {
            let engines = [engine(playing_unseen + 50, T, 0), engine(playing_unseen + 49, T, 100)];
            let t = take_over(T * 10, &[], &engines);
            assert!(t.block >= playing_unseen + 50 + 250 && t.block >= T + 800, "{t:?}");
            assert!(t.warnings().is_empty(), "{:?}", t.warnings());
        }
    }

    /// Re-review C-1: an engine that has just started, or has opened its ring again, says it
    /// has made ready up to 0. That once published a log in force from 1970. It is no
    /// position; the engine's sign of life still tells the station's time.
    #[test]
    fn c_1_an_engine_that_has_made_nothing_ready() {
        for engines in [
            vec![engine(0, T, 0)],
            vec![engine(0, T, 0), engine(0, T, 5)],
            // One at 0, one far behind, one a few seconds behind after a stall.
            vec![engine(0, T, 0), engine(T - 100_000, T, 0)],
            vec![engine(0, T, 0), engine(T - 210, T, 0)],
        ] {
            let t = take_over(T * 10, &[], &engines);
            assert_eq!((t.block, t.floor, t.rule), (T + 800, T, Rule::PastStationClock), "{engines:?}");
            assert!(t.warnings().is_empty(), "{:?}", t.warnings());
        }
        // With a sound output playing as well, never below what it plays.
        let t = take_over(T * 10, &[output(T, T, 0)], &[engine(0, T, 0), engine(T - 210, T, 0)]);
        assert_eq!((t.block, t.floor, t.rule), (T + 250, T + 40, Rule::PastPlaying));
    }

    /// Re-review round 2, I-R2-1: the import runs on a computer whose clock is an hour fast
    /// or slow (or the station's own while its clock is being corrected) while the station
    /// plays. The station decides, the log is neither an hour late nor an hour in the past,
    /// and the person is told which clock is which way off.
    #[test]
    fn i_r2_1_another_computers_clock_an_hour_out_while_the_station_plays() {
        let outputs = [output(T, T, 0)];
        let engines = [engine(T + 50, T, 0), engine(T + 50, T, 5)];
        let right = take_over(T * 10, &outputs, &engines);
        assert_eq!((right.block, right.floor, right.now), (T + 300, T + 50, T));
        assert!(right.warnings().is_empty(), "{:?}", right.warnings());
        assert!(right.words().contains("3 s after what the station is playing now"), "{}", right.words());
        for (this_clock, ahead) in [(T + HOUR, true), (T - HOUR, false), (T + 501, true), (T - 501, false)] {
            let t = take_over(this_clock * 10, &outputs, &engines);
            assert_eq!((t.block, t.floor, t.now, t.rule), (right.block, right.floor, right.now, right.rule));
            assert_eq!(t.clocks_apart, Some((ahead, this_clock.abs_diff(T))));
            assert_eq!(t.station_ahead, None);
            let w = t.warnings().join(" ");
            let way = if ahead { "ahead of" } else { "behind" };
            assert!(w.contains(&format!("{way} the station computer's clock")) && w.contains("3 s from now there"), "{w}");
            if this_clock.abs_diff(T) == HOUR {
                assert!(w.contains("this computer's clock is 3600 s"), "{w}");
            }
        }
        // Up to 5 s apart is no news.
        assert!(take_over((T + 500) * 10, &outputs, &engines).warnings().is_empty());
        // The sound output alone (the fallback player on air, no engine): the same.
        let t = take_over((T + HOUR) * 10, &outputs, &[]);
        assert_eq!((t.block, t.rule, t.clocks_apart), (T + 250, Rule::PastPlaying, Some((true, HOUR))));
    }

    /// Re-review round 3, I-R3-1: the sound output has been down for an hour. Its record is
    /// stale; the engines are alive and idle, their "made ready up to" left where the output
    /// stopped. An import now must not put the log in force from an hour ago, and must not
    /// tell the person that this computer's clock is an hour ahead: it is not.
    #[test]
    fn i_r3_1_output_down_for_an_hour_engines_idle_and_alive() {
        let stopped_at = T - HOUR;
        let outputs = [output(stopped_at, stopped_at, 3_600_000)];
        let engines = [engine(stopped_at + 50, T, 0), engine(stopped_at + 50, T, 5)];
        let t = take_over(T * 10, &outputs, &engines);
        assert_eq!((t.block, t.floor, t.rule, t.playing), (T + 800, T, Rule::PastStationClock, None));
        assert!(t.warnings().is_empty(), "{:?}", t.warnings());
        assert!(t.words().contains("8 s from now by the station computer's clock"), "{}", t.words());
        // The same from another computer whose clock is an hour out: the station's clock
        // still decides, and the warning is about the two clocks.
        for (this_clock, way) in [(T + HOUR, "3600 s ahead of"), (T - HOUR, "3600 s behind")] {
            let u = take_over(this_clock * 10, &outputs, &engines);
            assert_eq!((u.block, u.floor, u.rule), (t.block, t.floor, t.rule));
            let w = u.warnings();
            assert!(w.len() == 1 && w[0].contains(way) && w[0].contains("8 s from now there"), "{w:?}");
        }
        // The runtime folder is not known and the engines have lost sight of the sound
        // output, which plays on (within 5 s of the station's clock): still past what it plays.
        for playing_unseen in [T - 500, T, T + 500] {
            let t = take_over(T * 10, &[], &engines);
            assert!(t.block >= playing_unseen + 50 + 200, "{t:?}");
        }
        // An engine whose own sign of life has gone stale too says nothing: this clock.
        let t = take_over(T * 10, &[], &[engine(stopped_at, stopped_at, 3_600_000)]);
        assert_eq!((t.block, t.rule), (T + 800, Rule::PastThisClock));
    }

    /// A station ahead of its own clock (the clock was set back, the sound output has not
    /// caught up yet): past what it plays, and the warning blames neither computer's clock.
    #[test]
    fn a_station_ahead_of_its_own_clock_is_said_so() {
        let t = take_over(T * 10, &[output(T + 3_000, T, 0)], &[engine(T + 3_050, T, 0)]);
        assert_eq!((t.block, t.clocks_apart, t.station_ahead), (T + 3_300, None, Some(3_050)));
        let w = t.warnings();
        assert!(w.len() == 1 && w[0].contains("30.5 s ahead of its own computer's clock"), "{w:?}");
        assert!(!w[0].contains("this computer"), "{w:?}");
    }

    /// Round-4 review, m-R4-1: a sound output played ahead of the clock (the clock was set
    /// back) and then stopped; no engine is alive that remembers. Its record is not fresh,
    /// but it says a position ahead of now: up to an hour ahead it is honoured, with a
    /// warning; further, it is a leftover, and the warning says it was not waited for. A
    /// record behind now (left months ago, or a minute ago) changes nothing.
    #[test]
    fn m_r4_1_a_stopped_program_ahead_of_now() {
        let plain = take_over(T * 10, &[], &[]);
        for ahead in [551, 3_000, HOUR] {
            let t = take_over(T * 10, &[output(T + ahead, T - 400, 5_000)], &[]);
            assert_eq!((t.block, t.rule, t.floor, t.now), (T + ahead + 250, Rule::PastStopped, T + ahead, T), "{ahead}");
            assert_eq!((t.stopped_ahead, t.ignored_ahead), (Some(T + ahead), None));
            let w = t.warnings().join(" ");
            assert!(w.contains("a program of this station that has stopped") && w.contains("takes over after that"), "{w}");
            assert!(t.words().contains("2.5 s after the last sound"), "{}", t.words());
            assert_plain(&t);
        }
        // An engine's record the same; with the station alive, measured from its own now.
        let t = take_over((T + HOUR) * 10, &[], &[engine(0, T, 0), engine(T + 3_000, T - 400, 5_000)]);
        assert_eq!((t.block, t.rule, t.now), (T + 3_250, Rule::PastStopped, T));
        // Ahead, but not past what the rule gives anyway: honoured without a word.
        let t = take_over(T * 10, &[output(T + 550, T - 400, 5_000)], &[]);
        assert_eq!((t.block, t.rule, t.floor, t.stopped_ahead), (T + 800, Rule::PastThisClock, T + 550, None));
        // More than an hour ahead: not waited for, and said.
        let t = take_over(T * 10, &[output(T + HOUR + 1, T - 400 - 2 * HOUR, 5_000)], &[]);
        assert_eq!((t.block, t.rule, t.floor), (plain.block, plain.rule, plain.floor));
        assert_eq!((t.stopped_ahead, t.ignored_ahead, t.unsure), (None, Some(T + HOUR + 1), false));
        let w = t.warnings();
        assert!(w.len() == 1 && w[0].contains("more than an hour ahead") && w[0].contains("did not wait"), "{w:?}");
        // Behind now: nothing, not even a warning (its time is an hour old).
        let t = take_over(T * 10, &[output(T - 1, T - HOUR, 3_600_000)], &[engine(T - 30_000, T - HOUR, u64::MAX)]);
        assert_eq!(t, plain);
    }

    /// Round-4 review: when nothing of the station is seen alive, yet its records were
    /// written within the last minute, this computer's clock is used, but not silently.
    #[test]
    fn nothing_alive_but_records_that_look_recent_is_said() {
        let plain = take_over(T * 10, &[], &[]);
        for (outputs, engines) in [
            (vec![output(T - 300, T - 300, 2_001)], vec![]),
            (vec![], vec![engine(T - 250, T - 5_999, 2_500)]),
            (vec![output(0, T + 6_000, u64::MAX)], vec![engine(0, T - HOUR, 4_000)]),
        ] {
            let t = take_over(T * 10, &outputs, &engines);
            assert_eq!((t.block, t.rule, t.floor), (plain.block, Rule::PastThisClock, plain.floor));
            assert!(t.unsure);
            let w = t.warnings();
            assert!(w.len() == 1 && w[0].contains("could not tell whether this station is running"), "{w:?}");
            assert!(w[0].contains("went by this computer's clock"), "{w:?}");
            assert_plain(&t);
        }
        // Written more than a minute from this clock, either way: a leftover, no word.
        assert!(!take_over(T * 10, &[output(T - 300, T - 6_001, 2_001)], &[]).unsure);
        assert!(!take_over(T * 10, &[], &[engine(T - 300, T + 6_001, 2_001)]).unsure);
        // Anything alive: the station tells the time, nothing is unsure.
        assert!(!take_over(T * 10, &[output(T, T, 2_001)], &[engine(0, T, 0)]).unsure);
    }

    // ---- watching for signs of life, without sleeping ----

    /// Looks every `step` ms from 0 until the watch is done; `beat(record, time)` is what
    /// record number `record` reads at that time. The ages, and how long the watch took.
    fn watch(records: usize, step: u64, beat: impl Fn(usize, u64) -> Option<u64>) -> (Vec<u64>, u64) {
        let read = |at: u64| (0..records).map(|r| beat(r, at)).collect::<Vec<_>>();
        let mut w = Watching::begin(&read(0));
        let mut at = 0;
        while !w.done() {
            at += step;
            assert!(at <= 10_000, "the watch never ended");
            w.look(at, &read(at));
        }
        (w.ages_ms(), at)
    }

    /// A program that writes its sign of life every `every` ms (the time written, as real
    /// ones do), and one that stopped at `until`.
    fn beating(every: u64) -> impl Fn(u64) -> Option<u64> {
        move |at| Some(1_800_000_000_000 + at / every * every)
    }

    /// Round-4 review, I-R4-1: a leftover record that never moves, beside a sound output
    /// (every 50 ms) and an engine (every 100 ms) that are alive. The watch runs its 2 s for
    /// the leftover, and the live records are as fresh at the end as at the start: their age
    /// is counted from their last change, not their first.
    #[test]
    fn i_r4_1_a_leftover_record_costs_live_ones_nothing() {
        let (sound, maker) = (beating(50), beating(100));
        let (ages, took) = watch(3, 20, |r, at| match r {
            0 => sound(at),
            1 => Some(1_799_999_000_000),
            _ => maker(at),
        });
        assert_eq!(took, 2_020);
        assert!(ages[0] <= 80 && ages[2] <= 120, "{ages:?}");
        assert!(ages[1] > FRESH_MS, "{ages:?}");
        // What the rule makes of it: the live ones count, the leftover does not.
        let t = take_over(
            T * 10,
            &[OutputSeen { playhead: T, heartbeat_ms: T * 10, heartbeat_age_ms: ages[0] }, output(T - 9_000, T - 9_000, ages[1])],
            &[EngineSeen { next_unrendered: T + 50, heartbeat_ms: T * 10, heartbeat_age_ms: ages[2] }],
        );
        assert_eq!((t.playing, t.rule, t.unsure), (Some(T), Rule::PastMadeReady, false));
        // Without the leftover the watch is over at the first change of the slower record.
        let (ages, took) = watch(2, 20, |r, at| if r == 0 { sound(at) } else { maker(at) });
        assert_eq!(took, 100);
        assert!(ages.iter().all(|&a| a <= 100), "{ages:?}");
    }

    /// A slow computer: the looks come 300 ms apart. Live records still count (each look
    /// sees a change; the age is at most one gap), a leftover is still left out, and the
    /// watch still ends at the first look past 2 s.
    #[test]
    fn watching_on_a_slow_computer() {
        let (sound, maker) = (beating(50), beating(100));
        let (ages, took) = watch(3, 300, |r, at| match r {
            0 => sound(at),
            1 => maker(at),
            _ => Some(42),
        });
        assert_eq!((ages[0], ages[1], took), (300, 300, 2_100));
        assert!(ages[2] > FRESH_MS);
        let (ages, took) = watch(2, 300, |r, at| if r == 0 { sound(at) } else { maker(at) });
        assert_eq!((ages, took), (vec![300, 300], 300));
        // One look that came 5 s late (the computer was held up): what changed in between
        // may have stopped long ago, so it is not fresh on that look alone; the next looks
        // settle it.
        let mut w = Watching::begin(&[sound(0)]);
        w.look(5_000, &[sound(5_000)]);
        assert_eq!(w.ages_ms(), [5_000]);
        w.look(5_020, &[sound(5_020)]);
        w.look(5_060, &[sound(5_060)]);
        assert!(w.done() && w.ages_ms()[0] <= 40, "{:?}", w.ages_ms());
    }

    /// Nothing moves at all: every record is stale, after one look past 2 s. No records: done
    /// at once.
    #[test]
    fn watching_records_that_are_all_still() {
        let (ages, took) = watch(3, 20, |r, _| [Some(1_800_000_000_000), Some(7), None][r]);
        assert_eq!(took, 2_020);
        assert!(ages.iter().all(|&a| a > FRESH_MS), "{ages:?}");
        let (ages, took) = watch(0, 20, |_, _| None);
        assert_eq!((ages, took), (vec![], 0));
    }

    /// A record that changes once and then stops (its program died just then), beside a live
    /// one and a leftover: it is as old as the time since that one change, so fresh if that
    /// was under 2 s before the end of the watch and stale if not. A reading that cannot be
    /// made (the record is being replaced), or a first reading after none, is no change.
    #[test]
    fn watching_a_record_that_changes_once_then_stops() {
        let live = beating(50);
        let died_at = |when: u64| move |at: u64| Some(1_800_000_000_000 + at.min(when) / 10);
        let (early, late) = (died_at(10), died_at(900));
        let (ages, took) = watch(4, 20, |r, at| match r {
            0 => live(at),
            1 => early(at),
            2 => late(at),
            _ => Some(1),
        });
        assert_eq!(took, 2_020);
        // Last seen changing at the look at 20 (so alive after 0), and at 900 (alive after 880).
        assert_eq!((ages[1], ages[2]), (2_020, 2_020 - 880), "{ages:?}");
        assert!(ages[0] <= 80 && ages[1] > FRESH_MS && ages[2] <= FRESH_MS && ages[3] > FRESH_MS, "{ages:?}");
        // Unreadable now and then, and 0 (not written yet): never a sign of life.
        let (ages, _) = watch(2, 20, |r, at| match r {
            0 => (at / 20 % 2 == 0).then_some(5),
            _ => (at >= 500).then_some(1_800_000_000_000).or(Some(0)),
        });
        assert!(ages.iter().all(|&a| a > FRESH_MS), "{ages:?}");
    }

    /// The margins are the documented ones.
    #[test]
    fn the_margins() {
        assert_eq!((PAST_POSITION_BLOCKS, PAST_CLOCK_BLOCKS, PAST_PLAYING_AT_LEAST, FRESH_MS), (250, 800, 40, 2_000));
        // 8 s covers a sound output playing unseen: 5 s of slew, the look-ahead, 2 s.
        assert!(PAST_CLOCK_BLOCKS >= 500 + aired_ring::MAX_LOOKAHEAD_BLOCKS + 200);
        assert_eq!(aired_log::utc_time_of_block(T), "2026-12-11 00:00:00 UTC");
    }
}
