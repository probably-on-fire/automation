//! The soak's timetable: which fault, on which station, when. A pure function of the seed, so
//! a run can be repeated and a failure looked at again.
//!
//! One fault every 3 to 7 minutes. The kinds are dealt like cards: every kind once, in an order
//! drawn from the seed, then every kind again in a new order, and so on; with at most 7
//! minutes between faults and 24 kinds, a kind comes round again within 47 faults (under
//! 5.5 hours), so every kind happens at least once in any 6 hours of a long run. The stations
//! are dealt the same way, so the faults are spread over them evenly. The last fault is at
//! least [`END_MARGIN_S`] before the end, so what it set going (a load, a frozen process) is
//! over before the run stops. No fault lasts longer than 150 s and faults are at least 180 s
//! apart, so at full speed none is still going when the next starts. (The hidden
//! `--test-time-scale` shortens the gaps but not the faults: there they can overlap.)

use std::time::Duration;

/// Shortest and longest time between two faults.
pub const MIN_GAP_S: u64 = 180;
pub const MAX_GAP_S: u64 = 420;
/// No fault starts later than this before the run's end.
pub const END_MARGIN_S: u64 = 180;
/// The two clock steps a station's output is given: a small one, slewed, and a jump.
pub const SMALL_STEP_MS: i64 = 500;
pub const JUMP_STEP_MS: i64 = 8_000;
/// How long a killed supervisor stays down, and an invalid log stays in the log folder.
pub const SUPERVISOR_DOWN: Duration = Duration::from_secs(2);
pub const INVALID_LOG_FOR: Duration = Duration::from_secs(15);

/// One of a station's two engines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    A,
    B,
}

impl Role {
    /// The supervisor's kind label of this engine: `engine-a` or `engine-b`.
    pub fn kind(self) -> &'static str {
        match self {
            Role::A => "engine-a",
            Role::B => "engine-b",
        }
    }
}

/// One fault, or one command a station's staff (or the assistant) would give.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    KillEngine(Role),
    FreezeEngine(Role, Duration),
    KillBothEngines,
    KillOutput,
    FreezeOutput(Duration),
    KillFallback,
    KillLibrary,
    KillSupervisor,
    FreezeSupervisor(Duration),
    /// A new version of today's log names a damaged audio file a few minutes ahead.
    CorruptFileInLog,
    /// A new version of today's log names an audio file that is not there.
    MissingFileInLog,
    /// Remove tomorrow's log until 10 minutes before it is due, then never deliver one hour.
    MissingLog,
    /// A log that is not valid is dropped in the log folder, and deleted 15 s later.
    InvalidLogDropped,
    DiskFull(Duration),
    /// Move the station's clock by this many milliseconds.
    ClockStep(i64),
    CpuLoad(Duration),
    DiskLoad(Duration),
    Skip,
    StopAndResume(Duration),
    PlayNow,
    ReloadLog,
    AssistantAskAllowed,
    AssistantAskUnanswered,
    McpKilledMidCall,
}

/// Every kind of fault, by name; [`Fault::name`] gives one of these.
pub const KINDS: [&str; 24] = [
    "kill-engine",
    "freeze-engine",
    "kill-both-engines",
    "kill-output",
    "freeze-output",
    "kill-fallback",
    "kill-library",
    "kill-supervisor",
    "freeze-supervisor",
    "corrupt-file-in-log",
    "missing-file-in-log",
    "missing-log",
    "invalid-log-dropped",
    "disk-full",
    "clock-step",
    "cpu-load",
    "disk-load",
    "skip",
    "stop-and-resume",
    "play-now",
    "reload-log",
    "assistant-ask-allowed",
    "assistant-ask-unanswered",
    "mcp-killed-mid-call",
];

impl Fault {
    /// The kind's name (one of [`KINDS`]).
    pub fn name(&self) -> &'static str {
        match self {
            Fault::KillEngine(_) => "kill-engine",
            Fault::FreezeEngine(..) => "freeze-engine",
            Fault::KillBothEngines => "kill-both-engines",
            Fault::KillOutput => "kill-output",
            Fault::FreezeOutput(_) => "freeze-output",
            Fault::KillFallback => "kill-fallback",
            Fault::KillLibrary => "kill-library",
            Fault::KillSupervisor => "kill-supervisor",
            Fault::FreezeSupervisor(_) => "freeze-supervisor",
            Fault::CorruptFileInLog => "corrupt-file-in-log",
            Fault::MissingFileInLog => "missing-file-in-log",
            Fault::MissingLog => "missing-log",
            Fault::InvalidLogDropped => "invalid-log-dropped",
            Fault::DiskFull(_) => "disk-full",
            Fault::ClockStep(_) => "clock-step",
            Fault::CpuLoad(_) => "cpu-load",
            Fault::DiskLoad(_) => "disk-load",
            Fault::Skip => "skip",
            Fault::StopAndResume(_) => "stop-and-resume",
            Fault::PlayNow => "play-now",
            Fault::ReloadLog => "reload-log",
            Fault::AssistantAskAllowed => "assistant-ask-allowed",
            Fault::AssistantAskUnanswered => "assistant-ask-unanswered",
            Fault::McpKilledMidCall => "mcp-killed-mid-call",
        }
    }

    /// Its settings, for the results: the engine, how long, how far.
    pub fn detail(&self) -> serde_json::Value {
        use serde_json::json;
        let ms = |d: &Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        match self {
            Fault::KillEngine(r) => json!({ "engine": r.kind() }),
            Fault::FreezeEngine(r, d) => json!({ "engine": r.kind(), "ms": ms(d) }),
            Fault::FreezeOutput(d) | Fault::FreezeSupervisor(d) | Fault::DiskFull(d) | Fault::CpuLoad(d) | Fault::DiskLoad(d) | Fault::StopAndResume(d) => {
                json!({ "ms": ms(d) })
            }
            Fault::ClockStep(ms) => json!({ "step_ms": ms }),
            _ => json!({}),
        }
    }

    /// How long what the fault sets going lasts (a freeze, a load, a stop, a supervisor down,
    /// an invalid log in the folder); zero for one that is over at once.
    pub fn lasts(&self) -> Duration {
        match self {
            Fault::FreezeEngine(_, d)
            | Fault::FreezeOutput(d)
            | Fault::FreezeSupervisor(d)
            | Fault::DiskFull(d)
            | Fault::CpuLoad(d)
            | Fault::DiskLoad(d)
            | Fault::StopAndResume(d) => *d,
            Fault::KillSupervisor => SUPERVISOR_DOWN,
            Fault::InvalidLogDropped => INVALID_LOG_FOR,
            _ => Duration::ZERO,
        }
    }

    /// Whether the fault is on every station at once (the supervisor, the machine's load, disk
    /// and clock: one computer has one clock), rather than on the one it is planned for.
    pub fn whole_machine(&self) -> bool {
        matches!(
            self,
            Fault::KillSupervisor | Fault::FreezeSupervisor(_) | Fault::CpuLoad(_) | Fault::DiskLoad(_) | Fault::DiskFull(_) | Fault::ClockStep(_)
        )
    }
}

/// One fault of the timetable: when (from the moment every station plays), on which station
/// (its index), and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    pub at: Duration,
    pub station: usize,
    pub fault: Fault,
}

/// SplitMix64: small, fast, the same on every system.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A whole number from `lo` to `hi`, both included.
    fn between(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    fn ms(&mut self, lo: u64, hi: u64) -> Duration {
        Duration::from_millis(self.between(lo, hi))
    }

    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.between(0, i as u64) as usize;
            v.swap(i, j);
        }
    }

    fn role(&mut self) -> Role {
        if self.next() % 2 == 0 { Role::A } else { Role::B }
    }
}

/// One fault of kind `name`, its settings drawn from `rng`. A clock step goes back towards
/// the right time (`offset_ms`, the sum of the machine's clock steps so far), so a long run
/// never leaves the clock more than 8 s off.
fn fault_of(name: &str, rng: &mut Rng, offset_ms: i64) -> Fault {
    match name {
        "kill-engine" => Fault::KillEngine(rng.role()),
        "freeze-engine" => Fault::FreezeEngine(rng.role(), rng.ms(1_000, 5_000)),
        "kill-both-engines" => Fault::KillBothEngines,
        "kill-output" => Fault::KillOutput,
        "freeze-output" => Fault::FreezeOutput(rng.ms(100, 500)),
        "kill-fallback" => Fault::KillFallback,
        "kill-library" => Fault::KillLibrary,
        "kill-supervisor" => Fault::KillSupervisor,
        "freeze-supervisor" => Fault::FreezeSupervisor(rng.ms(3_000, 20_000)),
        "corrupt-file-in-log" => Fault::CorruptFileInLog,
        "missing-file-in-log" => Fault::MissingFileInLog,
        "missing-log" => Fault::MissingLog,
        "invalid-log-dropped" => Fault::InvalidLogDropped,
        "disk-full" => Fault::DiskFull(rng.ms(60_000, 120_000)),
        "clock-step" => {
            let size = if rng.next() % 2 == 0 { SMALL_STEP_MS } else { JUMP_STEP_MS };
            Fault::ClockStep(if offset_ms > 0 { -size } else { size })
        }
        "cpu-load" => Fault::CpuLoad(rng.ms(60_000, 150_000)),
        "disk-load" => Fault::DiskLoad(rng.ms(60_000, 150_000)),
        "skip" => Fault::Skip,
        "stop-and-resume" => Fault::StopAndResume(rng.ms(10_000, 30_000)),
        "play-now" => Fault::PlayNow,
        "reload-log" => Fault::ReloadLog,
        "assistant-ask-allowed" => Fault::AssistantAskAllowed,
        "assistant-ask-unanswered" => Fault::AssistantAskUnanswered,
        _ => Fault::McpKilledMidCall,
    }
}

/// The same seed gives the same timetable. One fault every 3 to 7 minutes, spread over the stations,
/// every kind at least once every 6 hours, never two faults on one station within 90 s.
pub fn schedule(seed: u64, hours: u32, stations: usize) -> Vec<Planned> {
    let mut out = Vec::new();
    if stations == 0 {
        return out;
    }
    let mut rng = Rng(seed);
    let last = (u64::from(hours) * 3600).saturating_sub(END_MARGIN_S);
    let mut kinds: Vec<&str> = Vec::new();
    let mut deck: Vec<usize> = Vec::new();
    // One computer, one clock: the offset is the machine's, whatever station a step is
    // planned on.
    let mut clock_offset_ms = 0i64;
    let mut at = 0;
    loop {
        at += rng.between(MIN_GAP_S, MAX_GAP_S);
        if at > last {
            return out;
        }
        if kinds.is_empty() {
            kinds = KINDS.to_vec();
            rng.shuffle(&mut kinds);
        }
        if deck.is_empty() {
            deck = (0..stations).collect();
            rng.shuffle(&mut deck);
        }
        let (name, station) = (kinds.remove(0), deck.remove(0));
        let fault = fault_of(name, &mut rng, clock_offset_ms);
        if let Fault::ClockStep(ms) = fault {
            clock_offset_ms += ms;
        }
        out.push(Planned { at: Duration::from_secs(at), station, fault });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIX_HOURS: Duration = Duration::from_secs(6 * 3600);

    #[test]
    fn schedule_is_the_same_for_the_same_seed() {
        let a = schedule(7, 72, 4);
        assert!(!a.is_empty());
        assert_eq!(a, schedule(7, 72, 4));
        assert_ne!(a, schedule(8, 72, 4), "another seed, another timetable");
        // One fault every 3 to 7 minutes, the last one well before the end.
        let mut prev = Duration::ZERO;
        for p in &a {
            let gap = (p.at - prev).as_secs();
            assert!((MIN_GAP_S..=MAX_GAP_S).contains(&gap), "gap {gap} s before {p:?}");
            prev = p.at;
        }
        assert!(prev.as_secs() <= 72 * 3600 - END_MARGIN_S);
        // Spread over the stations: each has a quarter of them, give or take one.
        for s in 0..4 {
            let n = a.iter().filter(|p| p.station == s).count();
            assert!(n.abs_diff(a.len() / 4) <= 1, "station {s}: {n} of {}", a.len());
        }
    }

    #[test]
    fn every_kind_at_least_every_six_hours() {
        for seed in 0..20 {
            let end = Duration::from_secs(72 * 3600);
            let t = schedule(seed, 72, 4);
            for kind in KINDS {
                let at: Vec<Duration> = t.iter().filter(|p| p.fault.name() == kind).map(|p| p.at).collect();
                assert!(!at.is_empty(), "seed {seed}: {kind} never happens");
                let mut prev = Duration::ZERO;
                for a in at.iter().chain([end].iter()) {
                    assert!(*a - prev <= SIX_HOURS, "seed {seed}: {kind}: {:?} without one before {a:?}", *a - prev);
                    prev = *a;
                }
            }
        }
    }

    #[test]
    fn clock_steps_are_one_machine_clock_within_8_s() {
        // One computer has one clock: the steps of every station add up on it, and the sum
        // never leaves +-8 s.
        for seed in 0..50 {
            let t = schedule(seed, 72, 4);
            let mut off = 0;
            let mut n = 0;
            for p in &t {
                if let Fault::ClockStep(ms) = p.fault {
                    assert!(p.fault.whole_machine(), "a clock step is on the whole machine");
                    off += ms;
                    n += 1;
                    assert!(off.abs() <= JUMP_STEP_MS, "seed {seed}: the machine's clock {off} ms off");
                }
            }
            assert!(n >= 12, "seed {seed}: {n} clock steps");
        }
    }

    #[test]
    fn no_fault_overlaps_the_next_at_full_speed() {
        // At full speed (no --test-time-scale) what a fault sets going is over before the
        // next fault starts, so two never add up (only kill-both-engines takes both engines).
        for seed in 0..20 {
            let t = schedule(seed, 72, 4);
            for w in t.windows(2) {
                assert!(w[0].at + w[0].fault.lasts() < w[1].at, "seed {seed}: {:?} still going at {:?}", w[0], w[1].at);
            }
            let last = t.last().unwrap();
            assert!(last.at + last.fault.lasts() <= Duration::from_secs(72 * 3600));
        }
        assert_eq!(Fault::FreezeEngine(Role::A, Duration::from_secs(3)).lasts(), Duration::from_secs(3));
        assert_eq!(Fault::KillSupervisor.lasts(), Duration::from_secs(2));
        assert_eq!(Fault::InvalidLogDropped.lasts(), Duration::from_secs(15));
    }

    #[test]
    fn never_two_faults_on_a_station_within_90_s() {
        for seed in 0..20 {
            for stations in [1, 2, 4, 8] {
                let t = schedule(seed, 72, stations);
                assert!(t.len() > 600, "seed {seed}: {} faults in 72 hours", t.len());
                for s in 0..stations {
                    let at: Vec<Duration> = t.iter().filter(|p| p.station == s).map(|p| p.at).collect();
                    for w in at.windows(2) {
                        assert!(w[1] - w[0] >= Duration::from_secs(90), "seed {seed}, {stations} stations: station {s} at {w:?}");
                    }
                }
                // A whole-machine fault touches every station: it too is 90 s from any other.
                for w in t.windows(2) {
                    assert!(w[1].at - w[0].at >= Duration::from_secs(90));
                }
            }
        }
    }
}
