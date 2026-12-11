//! The mock's wall clock. Normally the computer's own; tests start it at a chosen moment (the
//! moment of the example files), may freeze it, and move it on by hand, so that every answer
//! is exact and nothing waits for real time to pass. Pacing (four statuses a second, pings,
//! delays, time limits) always uses the real steady clock.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;
use time::{Duration as TDuration, OffsetDateTime};

/// A wall clock: the real one, or one started at a chosen moment.
#[derive(Debug)]
pub struct Clock {
    base: OffsetDateTime,
    started: Instant,
    /// Frozen: time moves only when [`Clock::advance`] moves it.
    frozen: bool,
    /// Moved on by hand (nanoseconds).
    jumped_ns: AtomicI64,
}

impl Clock {
    /// The computer's clock.
    pub fn real() -> Clock {
        Clock { base: OffsetDateTime::now_utc(), started: Instant::now(), frozen: false, jumped_ns: AtomicI64::new(0) }
    }

    /// A clock that reads `at` now and then runs at real speed (`frozen` false) or stands
    /// still until moved on (`frozen` true).
    pub fn starting_at(at: OffsetDateTime, frozen: bool) -> Clock {
        Clock { base: at, started: Instant::now(), frozen, jumped_ns: AtomicI64::new(0) }
    }

    /// What the clock reads now (UTC).
    pub fn now(&self) -> OffsetDateTime {
        let run = if self.frozen { TDuration::ZERO } else { TDuration::try_from(self.started.elapsed()).unwrap_or(TDuration::ZERO) };
        self.base + run + TDuration::nanoseconds(self.jumped_ns.load(Ordering::SeqCst))
    }

    /// Moves the clock on by `by`.
    pub fn advance(&self, by: std::time::Duration) {
        let ns = i64::try_from(by.as_nanos()).unwrap_or(i64::MAX);
        self.jumped_ns.fetch_add(ns, Ordering::SeqCst);
    }
}

/// The 10 ms block that `t` falls in: block k starts at Unix time k × 10 ms.
pub fn block_of(t: OffsetDateTime) -> u64 {
    u64::try_from(t.unix_timestamp_nanos().div_euclid(10_000_000)).unwrap_or(0)
}

/// When block `b` starts.
pub fn block_time(b: u64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(b) * 10_000_000).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// `t` rounded down to a whole multiple of `ms` milliseconds (of Unix time).
pub fn floor_ms(t: OffsetDateTime, ms: i64) -> OffsetDateTime {
    let step = i128::from(ms) * 1_000_000;
    let ns = t.unix_timestamp_nanos();
    OffsetDateTime::from_unix_timestamp_nanos(ns - ns.rem_euclid(step)).unwrap_or(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn a_frozen_clock_moves_only_when_moved() {
        let at = datetime!(2026-12-11 20:14:07.25 UTC);
        let c = Clock::starting_at(at, true);
        assert_eq!(c.now(), at);
        c.advance(std::time::Duration::from_millis(1500));
        assert_eq!(c.now(), datetime!(2026-12-11 20:14:08.75 UTC));
    }

    #[test]
    fn blocks_are_ten_milliseconds_of_unix_time() {
        let at = datetime!(2026-12-11 20:14:07.25 UTC);
        assert_eq!(block_of(at), 179_702_004_725);
        assert_eq!(block_time(179_702_004_765), datetime!(2026-12-11 20:14:07.65 UTC));
        assert_eq!(floor_ms(datetime!(2026-12-11 20:14:07.3 UTC), 250), at);
    }
}
