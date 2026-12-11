//! The restart back-off and the per-kind rules, without starting anything.

use aired_station::procs::{FIRST_RESTART, HANG_AFTER, Kind, MAX_BACKOFF, backoff};
use std::time::Duration;

#[test]
fn backoff_table() {
    let ms = Duration::from_millis;
    let want = [
        (0, ms(100)),
        (1, ms(100)),
        (2, ms(250)),
        (3, ms(500)),
        (4, ms(1_000)),
        (5, ms(2_000)),
        (6, ms(5_000)),
        (7, ms(10_000)),
        (8, ms(10_000)),
        (1_000, ms(10_000)),
        (u32::MAX, ms(10_000)),
    ];
    for (deaths, delay) in want {
        assert_eq!(backoff(deaths), delay, "{deaths} deaths in the last minute");
    }
    assert_eq!(FIRST_RESTART, ms(100));
    assert_eq!(MAX_BACKOFF, Duration::from_secs(10));
    assert_eq!(HANG_AFTER, Duration::from_secs(5));
}

#[test]
fn kinds_name_their_program_and_grace() {
    let s = Duration::from_secs;
    let o = Kind::Output("main".into());
    assert_eq!((o.label(), o.program(), o.grace()), ("output-main".to_string(), "aired-output", Some(s(15))));
    assert_eq!((Kind::EngineA.label(), Kind::EngineA.program(), Kind::EngineA.grace()), ("engine-a".into(), "aired-engine", Some(s(10))));
    assert_eq!(Kind::EngineB.label(), "engine-b");
    assert_eq!((Kind::Fallback.label(), Kind::Fallback.program(), Kind::Fallback.grace()), ("fallback".into(), "aired-fallback", Some(s(10))));
    // The library is never killed for a hang: a long conversion is not a hang.
    assert_eq!((Kind::Library.label(), Kind::Library.program(), Kind::Library.grace()), ("library".into(), "aired-library", None));
}
