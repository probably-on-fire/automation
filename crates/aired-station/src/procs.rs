//! One supervised process: what it is, how it is started, how its life is judged (exit, hang),
//! and when it is started again.
//!
//! A process is either the supervisor's own child (a `Child`, whose exit code it gets) or one
//! it adopted from an earlier supervisor (only a pid: its death is seen as the pid going away,
//! with no exit code). Either way the rules are the same:
//!
//! - **Restart.** A process that dies is started again after [`backoff`] of the number of its
//!   deaths in the last [`DEATH_WINDOW`]: 100 ms for the first, then 250 ms, 500 ms, 1 s, 2 s,
//!   5 s and at most 10 s. At the [`CRASH_LOOP_DEATHS`]th death in the window it is in a crash
//!   loop (reported once); the loop ends when a whole window passes without a death.
//! - **Hang.** A process with a heartbeat (everything but the library) whose heartbeat has not
//!   moved for [`HANG_AFTER`] is killed at once and restarted like any death. Its grace after a
//!   (re)start ([`Kind::grace`]) must pass first, and a heartbeat that cannot be read (a file
//!   not there yet, or one still naming an earlier process) is never a hang before that.
//! - **Start-up.** A process is `Starting` until its first heartbeat (the library: until its
//!   pid file names it), then `Running`.

use std::collections::VecDeque;
use std::fmt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

/// The wait before restarting a process that died once (in [`DEATH_WINDOW`]).
pub const FIRST_RESTART: Duration = Duration::from_millis(100);
/// The longest wait before a restart.
pub const MAX_BACKOFF: Duration = Duration::from_secs(10);
/// A heartbeat that has not moved for this long is a hang.
pub const HANG_AFTER: Duration = Duration::from_secs(5);
/// Deaths are counted over this window, for the back-off and the crash loop.
pub const DEATH_WINDOW: Duration = Duration::from_secs(60);
/// The death in [`DEATH_WINDOW`] that makes a crash loop. (my call: the third, when the
/// back-off first goes past 250 ms.)
pub const CRASH_LOOP_DEATHS: usize = 3;
/// A running process is adopted only if its heartbeat moved this recently.
pub const ADOPT_HEARTBEAT_WITHIN: Duration = Duration::from_secs(2);
/// How long a process asked to stop gets before it is killed.
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// The wait before a restart, after `recent_deaths_in_60s` deaths (this one included).
pub fn backoff(recent_deaths_in_60s: u32) -> Duration {
    const STEPS_MS: [u64; 7] = [100, 250, 500, 1_000, 2_000, 5_000, 10_000];
    let i = (recent_deaths_in_60s.max(1) - 1) as usize;
    Duration::from_millis(STEPS_MS[i.min(STEPS_MS.len() - 1)])
}

/// Which of a station's processes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Kind {
    /// One `aired-output` per sound device, by output name.
    Output(String),
    EngineA,
    EngineB,
    Fallback,
    Library,
}

impl Kind {
    /// `output-<name>`, `engine-a`, `engine-b`, `fallback`, `library`: names its log file
    /// and its events.
    pub fn label(&self) -> String {
        match self {
            Kind::Output(name) => format!("output-{name}"),
            Kind::EngineA => "engine-a".into(),
            Kind::EngineB => "engine-b".into(),
            Kind::Fallback => "fallback".into(),
            Kind::Library => "library".into(),
        }
    }

    /// The program it runs (without the platform's extension).
    pub fn program(&self) -> &'static str {
        match self {
            Kind::Output(_) => "aired-output",
            Kind::EngineA | Kind::EngineB => "aired-engine",
            Kind::Fallback => "aired-fallback",
            Kind::Library => "aired-library",
        }
    }

    /// How long after a (re)start before a missing or still heartbeat counts as a hang. None:
    /// never checked for a hang (the library: a long conversion is not a hang).
    pub fn grace(&self) -> Option<Duration> {
        match self {
            Kind::Output(_) => Some(Duration::from_secs(15)),
            Kind::EngineA | Kind::EngineB | Kind::Fallback => Some(Duration::from_secs(10)),
            Kind::Library => None,
        }
    }

    /// The engine role (`a`, `b`) as the engine's own files name it.
    pub fn engine_role(&self) -> Option<&'static str> {
        match self {
            Kind::EngineA => Some("a"),
            Kind::EngineB => Some("b"),
            _ => None,
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// Where a process is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcState {
    /// Started or restarted; no heartbeat seen yet.
    Starting,
    /// Its heartbeat has been seen (or it was adopted alive).
    Running,
    /// Dead, waiting for its restart.
    BackingOff,
    /// Stopped by the supervisor's own stop; not restarted.
    Stopped,
}

/// What the supervisor could read of a process's own record at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Probe {
    /// The record names this process (its pid), so the record is its own.
    pub names_it: bool,
    /// Its heartbeat (wall ms), when the record is its own and has one.
    pub heartbeat_ms: Option<u64>,
}

/// One supervised process.
#[derive(Debug)]
pub struct Proc {
    kind: Kind,
    child: Option<Child>,
    pid: Option<u32>,
    state: ProcState,
    restarts: u32,
    started: Option<Instant>,
    started_wall: Option<SystemTime>,
    /// Hang checks start here (the start plus the grace; an adoption: at once).
    hang_checks_from: Option<Instant>,
    /// The last heartbeat value seen and when it was first seen.
    heartbeat: Option<(u64, Instant)>,
    deaths: VecDeque<Instant>,
    restart_at: Option<Instant>,
    in_crash_loop: bool,
    last_error: Option<String>,
}

/// What happened to a process at one look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// It exited (code when known).
    Exited(Option<i32>),
    /// Its heartbeat stopped for [`HANG_AFTER`]: it must be killed.
    Hung,
}

impl Proc {
    /// A process not started yet: due to start at once.
    pub fn new(kind: Kind) -> Proc {
        Proc {
            kind,
            child: None,
            pid: None,
            state: ProcState::BackingOff,
            restarts: 0,
            started: None,
            started_wall: None,
            hang_checks_from: None,
            heartbeat: None,
            deaths: VecDeque::new(),
            restart_at: None,
            in_crash_loop: false,
            last_error: None,
        }
    }

    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    /// The pid of the running process (own child or adopted); None while backing off.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn state(&self) -> ProcState {
        self.state
    }

    /// How many times it was started again after a death.
    pub fn restarts(&self) -> u32 {
        self.restarts
    }

    /// When it was last started (or adopted).
    pub fn last_start(&self) -> Option<SystemTime> {
        self.started_wall
    }

    /// Whether the running process was adopted from an earlier supervisor.
    pub fn adopted(&self) -> bool {
        self.pid.is_some() && self.child.is_none()
    }

    /// Why the last start failed, if it did.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Whether it is due to be (re)started at `now`.
    pub fn due(&self, now: Instant) -> bool {
        self.state == ProcState::BackingOff && self.restart_at.is_none_or(|t| now >= t)
    }

    /// Records a start: `child` is the supervisor's own.
    pub fn started(&mut self, child: Child, now: Instant) {
        let pid = child.id();
        if self.started.is_some() {
            self.restarts += 1;
        }
        self.child = Some(child);
        self.begin(pid, now, self.kind.grace().map(|g| now + g));
        self.state = ProcState::Starting;
    }

    /// Records an adoption of `pid`, found alive with a fresh heartbeat (or, for the library,
    /// alive).
    pub fn adopted_pid(&mut self, pid: u32, now: Instant, start_wall: Option<SystemTime>) {
        self.child = None;
        self.begin(pid, now, self.kind.grace().map(|_| now));
        self.started_wall = start_wall.or(self.started_wall);
        self.state = ProcState::Running;
    }

    fn begin(&mut self, pid: u32, now: Instant, hang_checks_from: Option<Instant>) {
        self.pid = Some(pid);
        self.started = Some(now);
        self.started_wall = Some(SystemTime::now());
        self.hang_checks_from = hang_checks_from;
        self.heartbeat = None;
        self.restart_at = None;
        self.last_error = None;
    }

    /// Looks at the process: has it exited, or hung? `alive` judges an adopted pid; `probe`
    /// is its own record (read only when needed).
    pub fn look(&mut self, now: Instant, alive: impl Fn(u32) -> bool, probe: impl FnOnce() -> Probe) -> Option<Change> {
        if !matches!(self.state, ProcState::Starting | ProcState::Running) {
            return None;
        }
        let pid = self.pid?;
        let exited = match self.child.as_mut() {
            Some(c) => match c.try_wait() {
                Ok(Some(status)) => Some(status.code()),
                Ok(None) => None,
                // Cannot be waited for (should not happen): judge it by its pid.
                Err(_) => (!alive(pid)).then_some(None),
            },
            None => (!alive(pid)).then_some(None),
        };
        if let Some(code) = exited {
            return Some(Change::Exited(code));
        }
        let p = probe();
        if p.names_it && self.kind.grace().is_none() {
            self.state = ProcState::Running;
        }
        if let Some(hb) = p.heartbeat_ms {
            if self.heartbeat.is_none_or(|(v, _)| v != hb) {
                self.heartbeat = Some((hb, now));
                self.state = ProcState::Running;
            }
        }
        let Some(from) = self.hang_checks_from else { return None };
        if now < from {
            return None;
        }
        // Still since the current heartbeat value was first seen; never seen: since the start.
        let still_since = self.heartbeat.map(|(_, at)| at).or(self.started).unwrap_or(from);
        (now.saturating_duration_since(still_since) >= HANG_AFTER).then_some(Change::Hung)
    }

    /// The child, taken away to be killed and reaped (None for an adopted process).
    pub fn take_child(&mut self) -> Option<Child> {
        self.child.take()
    }

    /// Records its death (an exit, a hang kill, or a failed start): it will be started again
    /// after the back-off. Returns true when this death starts a crash loop.
    pub fn died(&mut self, now: Instant) -> bool {
        self.child = None;
        self.pid = None;
        self.heartbeat = None;
        self.forget_old_deaths(now);
        self.deaths.push_back(now);
        let n = u32::try_from(self.deaths.len()).unwrap_or(u32::MAX);
        self.restart_at = Some(now + backoff(n));
        self.state = ProcState::BackingOff;
        let looped = self.deaths.len() >= CRASH_LOOP_DEATHS && !self.in_crash_loop;
        if looped {
            self.in_crash_loop = true;
        }
        looped
    }

    /// Records a start that failed (the program could not be run): a death with a reason.
    pub fn start_failed(&mut self, now: Instant, why: String) -> bool {
        let looped = self.died(now);
        self.last_error = Some(why);
        looped
    }

    /// Ends a crash loop once a whole window has passed without a death.
    pub fn forget_old_deaths(&mut self, now: Instant) {
        while self.deaths.front().is_some_and(|t| now.saturating_duration_since(*t) >= DEATH_WINDOW) {
            self.deaths.pop_front();
        }
        if self.deaths.is_empty() {
            self.in_crash_loop = false;
        }
    }

    /// Whether it is in a crash loop now.
    pub fn in_crash_loop(&self) -> bool {
        self.in_crash_loop
    }

    /// Records that the supervisor stopped it for good.
    pub fn stopped(&mut self) {
        self.child = None;
        self.pid = None;
        self.state = ProcState::Stopped;
        self.restart_at = None;
    }
}

/// Starts `program` with `args`, detached (see [`crate::os::detach`]): stdin closed, stdout
/// and stderr appended to `log` (never a pipe the supervisor must drain), no parent-death
/// signal, no job object. It outlives the supervisor.
pub fn spawn(program: &Path, args: &[String], log: &Path) -> std::io::Result<Child> {
    let out = crate::os::append(log)?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(out).stderr(err);
    crate::os::detach(&mut cmd);
    cmd.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hb(ms: u64) -> Probe {
        Probe { names_it: true, heartbeat_ms: Some(ms) }
    }

    /// A Proc that "runs" this test process's pid, as if adopted (no child to wait for).
    fn adopted(kind: Kind, now: Instant) -> Proc {
        let mut p = Proc::new(kind);
        p.adopted_pid(std::process::id(), now, None);
        p
    }

    #[test]
    fn a_still_heartbeat_is_a_hang_after_5_s() {
        let t0 = Instant::now();
        let mut p = adopted(Kind::EngineA, t0);
        let s = Duration::from_secs;
        assert_eq!(p.look(t0, |_| true, || hb(1)), None);
        assert_eq!(p.look(t0 + s(3), |_| true, || hb(2)), None);
        assert_eq!(p.look(t0 + s(7), |_| true, || hb(2)), None);
        assert_eq!(p.look(t0 + s(8), |_| true, || hb(2)), Some(Change::Hung));
    }

    #[test]
    fn no_hang_during_the_grace_and_a_missing_heartbeat_waits_for_it() {
        let t0 = Instant::now();
        let mut p = Proc::new(Kind::Output("main".into()));
        // A start, without a child to wait for: give it this test's own pid.
        p.begin(std::process::id(), t0, Some(t0 + Duration::from_secs(15)));
        p.state = ProcState::Starting;
        let none = || Probe::default();
        assert_eq!(p.look(t0 + Duration::from_secs(14), |_| true, none), None);
        assert_eq!(p.state(), ProcState::Starting);
        // The grace is over and nothing was ever read: a hang.
        assert_eq!(p.look(t0 + Duration::from_secs(15), |_| true, none), Some(Change::Hung));
    }

    #[test]
    fn a_heartbeat_seen_in_the_grace_counts_from_when_it_stopped() {
        let t0 = Instant::now();
        let mut p = Proc::new(Kind::EngineB);
        p.begin(std::process::id(), t0, Some(t0 + Duration::from_secs(10)));
        p.state = ProcState::Starting;
        assert_eq!(p.look(t0 + Duration::from_secs(1), |_| true, || hb(5)), None);
        assert_eq!(p.state(), ProcState::Running);
        // Stopped moving at 1 s; the grace ends at 10 s, so the hang shows then.
        assert_eq!(p.look(t0 + Duration::from_millis(9_900), |_| true, || hb(5)), None);
        assert_eq!(p.look(t0 + Duration::from_secs(10), |_| true, || hb(5)), Some(Change::Hung));
    }

    #[test]
    fn the_library_is_never_hung() {
        let t0 = Instant::now();
        let mut p = adopted(Kind::Library, t0);
        assert_eq!(p.look(t0 + Duration::from_secs(3_600), |_| true, Probe::default), None);
    }

    #[test]
    fn an_adopted_pid_that_goes_away_has_exited() {
        let t0 = Instant::now();
        let mut p = adopted(Kind::Fallback, t0);
        assert_eq!(p.look(t0, |_| false, || hb(1)), Some(Change::Exited(None)));
    }

    #[test]
    fn deaths_back_off_and_a_third_in_a_minute_is_a_crash_loop() {
        let t0 = Instant::now();
        let mut p = adopted(Kind::EngineA, t0);
        let ms = Duration::from_millis;
        assert!(!p.died(t0));
        assert_eq!(p.restart_at, Some(t0 + ms(100)));
        assert!(!p.due(t0 + ms(99)) && p.due(t0 + ms(100)));
        assert!(!p.died(t0 + ms(200)));
        assert_eq!(p.restart_at, Some(t0 + ms(450)));
        assert!(p.died(t0 + ms(500)));
        assert!(p.in_crash_loop());
        // Reported once.
        assert!(!p.died(t0 + ms(1_000)));
        // A minute after the last death the loop is over and the back-off starts again.
        p.forget_old_deaths(t0 + ms(61_000));
        assert!(!p.in_crash_loop());
        assert!(!p.died(t0 + ms(61_000)));
        assert_eq!(p.restart_at, Some(t0 + ms(61_100)));
    }
}
