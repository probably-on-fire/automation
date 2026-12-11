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
//!   An output whose playhead still moves (its audio thread plays, only its housekeeping
//!   thread, which writes the heartbeat, is held up: by a disk that stalls under its events
//!   file, say) is not killed for 5 s of that: killing it is a certain break on air, and its
//!   replacement would be held up by the same disk. It is killed when the heartbeat has not
//!   moved for [`HANG_AFTER_PLAYING`] (60 s).
//! - **Start-up.** A process is `Starting` until its first heartbeat (the library: until its
//!   pid file names it), then `Running`.
//! - **Adoption.** A process is adopted only through its [`ChildRecord`] (pid plus the OS start
//!   time): Running if its heartbeat is fresh, otherwise Starting with the grace from now. A
//!   live process with no matching record that shows it is this station's ([`UnknownCheck`])
//!   is `WaitingForUnknown`: never signalled, never duplicated, reported every
//!   [`UNKNOWN_REPEAT`], and started for again once it has gone or stops showing it. A young
//!   spawning marker without a record is `WaitingForSpawn`.
//! - **Freeze.** [`Proc::rebase`] times every heartbeat from now and moves the hang checks on
//!   by the gap; the station calls it when its own ticks were more than a second apart.

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The wait before restarting a process that died once (in [`DEATH_WINDOW`]).
pub const FIRST_RESTART: Duration = Duration::from_millis(100);
/// The longest wait before a restart.
pub const MAX_BACKOFF: Duration = Duration::from_secs(10);
/// A heartbeat that has not moved for this long is a hang.
pub const HANG_AFTER: Duration = Duration::from_secs(5);
/// ...unless the process shows another sign of life ([`Probe::activity`]: an output's playhead
/// moving); then only a heartbeat still for this long is.
pub const HANG_AFTER_PLAYING: Duration = Duration::from_secs(60);
/// Deaths are counted over this window, for the back-off and the crash loop.
pub const DEATH_WINDOW: Duration = Duration::from_secs(60);
/// The death in [`DEATH_WINDOW`] that makes a crash loop. (my call: the third, when the
/// back-off first goes past 250 ms.)
pub const CRASH_LOOP_DEATHS: usize = 3;
/// A running process is adopted only if its heartbeat moved this recently.
pub const ADOPT_HEARTBEAT_WITHIN: Duration = Duration::from_secs(2);
/// How long a process asked to stop gets before it is killed.
pub const STOP_GRACE: Duration = Duration::from_secs(2);
/// How often a process waited for (an unknown one, or a spawn in progress) is looked at again.
pub const WAIT_CHECK_EVERY: Duration = Duration::from_secs(1);
/// How often the `unknown` event is repeated while a process is waited for.
pub const UNKNOWN_REPEAT: Duration = Duration::from_secs(60);
/// A spawning marker younger than this means an earlier supervisor may have just started the
/// process and not yet written its child record.
pub const SPAWN_MARKER_WAIT: Duration = Duration::from_secs(30);
/// A gap in watching is reported at most this often.
pub const WATCH_GAP_REPORT_EVERY: Duration = Duration::from_secs(60);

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
    /// Not started, because a process of this kind that this supervisor cannot verify as its
    /// own (no child record with its start time) is running and shows that it is this
    /// station's (see [`UnknownCheck`]): starting a second output or engine would be worse than
    /// waiting. Started once that process is gone or no longer shows it.
    WaitingForUnknown,
    /// Not started yet, because an earlier supervisor left a spawning marker younger than
    /// [`SPAWN_MARKER_WAIT`] and no child record: it may have started this process just before
    /// it died. Started when the marker reaches that age with no such process found.
    WaitingForSpawn,
}

/// What the supervisor could find out about a process it waits for (see
/// [`ProcState::WaitingForUnknown`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnknownCheck {
    /// Alive and runs the right program.
    pub alive_named: bool,
    /// Its command line names this station and this process (Linux only; false elsewhere).
    pub names_this: bool,
    /// The record it published (status, control file, ring, pid file) names it and has a
    /// heartbeat newer than [`ADOPT_HEARTBEAT_WITHIN`].
    pub fresh: bool,
    /// The process could not be looked at this time (see `os::Presence::Unknown`: it could
    /// not be opened, or its name not read, and the system did not say it is gone). Such a
    /// look says nothing about the process itself, so only what the process **publishes**
    /// counts ([`UnknownCheck::fresh`], see [`shows_life`]): with it the process stays waited
    /// for; without it for [`HANG_AFTER`] the pid is taken for some other program's (a
    /// record left from before a reboot, its number given to a process this supervisor may
    /// not look at) and this kind is started.
    pub cannot_tell: bool,
}

/// What a supervisor does with a process named by a child record, by what can be said of it
/// (`os::identity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// It is the recorded process: adopt it.
    Adopt,
    /// It is gone (or its pid is another process's now): forget the record, start the kind.
    Forget,
    /// Cannot tell at this moment: keep the record, wait, start nothing of this kind, look
    /// again every [`WAIT_CHECK_EVERY`].
    Wait,
}

/// See [`Recorded`]. The whole decision, apart from every system call.
pub fn recorded(identity: crate::os::Identity) -> Recorded {
    match identity {
        crate::os::Identity::Ours => Recorded::Adopt,
        crate::os::Identity::NotOurs => Recorded::Forget,
        crate::os::Identity::Unknown => Recorded::Wait,
    }
}

/// The library has no heartbeat: a pass finished within this long is its sign of life.
pub const LIBRARY_ALIVE_WITHIN: Duration = Duration::from_secs(300);

/// Whether a process that cannot be looked at shows, by what it publishes, that it is alive
/// now and this station's: the record of its kind (control file, status record, ring) names
/// its pid with a heartbeat under [`ADOPT_HEARTBEAT_WITHIN`] old (`heartbeat_age`; never one
/// from the future by more than a second, which the caller turns into None), or, for the
/// library, its pid file names it and its last pass ended within [`LIBRARY_ALIVE_WITHIN`].
/// A file left by a process that died (a power cut) shows nothing within seconds of the
/// next start, whatever process has its number now.
pub fn shows_life(library: bool, names_it: bool, heartbeat_age: Option<Duration>, last_pass_age: Option<Duration>) -> bool {
    names_it
        && if library { last_pass_age.is_some_and(|a| a <= LIBRARY_ALIVE_WITHIN) } else { heartbeat_age.is_some_and(|a| a <= ADOPT_HEARTBEAT_WITHIN) }
}

/// How long a condition that is reported again and again while it lasts (a hang kill that
/// cannot be made, a status record that cannot be read) waits between two reports.
pub const REPEAT_EVERY: Duration = Duration::from_secs(60);
/// An engine's status record unreadable to the supervisor for this long is reported (its hang
/// check is suspended meanwhile).
pub const UNREADABLE_REPORT_AFTER: Duration = Duration::from_secs(60);

/// What [`Proc::judge_unknown`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownVerdict {
    /// Still waited for.
    Wait,
    /// Still waited for; report it again (the `unknown` event).
    Report(u32),
    /// Gone, or no longer shown to be this station's: due to be started.
    Gone,
}

/// While waiting for an unknown process.
#[derive(Debug, Clone, Copy)]
struct UnknownWait {
    pid: u32,
    /// The last time it showed it is this station's.
    evidence_at: Instant,
    /// The last time it was reported.
    reported_at: Instant,
}

/// Rate-limits the `watch_gap` event to one per [`WATCH_GAP_REPORT_EVERY`], plus one when the
/// [`SLOW_GAPS`]th gap within that time is seen.
#[derive(Debug, Default)]
pub struct GapReport {
    last: Option<Instant>,
    /// The gaps of the last [`WATCH_GAP_REPORT_EVERY`] (at most [`SLOW_GAPS`] kept).
    recent: std::collections::VecDeque<Instant>,
}

/// This many gaps within [`WATCH_GAP_REPORT_EVERY`]: the supervisor is slow all the time. Every
/// gap times the heartbeats afresh, so while it lasts no hang is ever judged; the
/// `supervisor-stalled` alarm says so.
pub const SLOW_GAPS: u32 = 3;

impl GapReport {
    /// A gap was seen at `now`: None when it is not to be reported, else how many gaps there
    /// were in the last [`WATCH_GAP_REPORT_EVERY`] with this one (counted up to [`SLOW_GAPS`]).
    pub fn note(&mut self, now: Instant) -> Option<u32> {
        while self.recent.front().is_some_and(|t| now.saturating_duration_since(*t) >= WATCH_GAP_REPORT_EVERY) {
            self.recent.pop_front();
        }
        let was_slow = self.recent.len() >= SLOW_GAPS as usize;
        if was_slow {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
        let gaps = self.recent.len() as u32;
        let due = self.last.is_none_or(|l| now.saturating_duration_since(l) >= WATCH_GAP_REPORT_EVERY);
        // The gap that makes it "slow all the time" is reported at once.
        let became_slow = gaps >= SLOW_GAPS && !was_slow;
        if due {
            self.last = Some(now);
        }
        (due || became_slow).then_some(gaps)
    }
}

/// What the supervisor could read of a process's own record at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Probe {
    /// The record names this process (its pid), so the record is its own.
    pub names_it: bool,
    /// Its heartbeat (wall ms), when the record is its own and has one.
    pub heartbeat_ms: Option<u64>,
    /// A second sign of life written by another thread of the process than the heartbeat (an
    /// output's playhead, moved by its audio callback). While it keeps changing, a still
    /// heartbeat is a hang only after [`HANG_AFTER_PLAYING`].
    pub activity: Option<u64>,
    /// The record is there but the supervisor could not read it at this moment (a failure on
    /// the supervisor's side: out of file handles or memory). Once a heartbeat of this process
    /// has been seen, such a look is no evidence that it stands still: the time is not counted.
    pub unreadable: bool,
}

/// One supervised process.
#[derive(Debug)]
pub struct Proc {
    kind: Kind,
    child: Option<Child>,
    pid: Option<u32>,
    /// The running process's operating-system start time (see `os::start_time`).
    os_start: Option<u64>,
    /// While waiting for an unknown process.
    unknown: Option<UnknownWait>,
    /// While waiting for a spawn in progress: until when.
    spawn_until: Option<Instant>,
    /// When a process waited for was last looked at.
    wait_checked_at: Option<Instant>,
    state: ProcState,
    restarts: u32,
    started: Option<Instant>,
    started_wall: Option<SystemTime>,
    /// Hang checks start here (the start plus the grace; an adoption: at once).
    hang_checks_from: Option<Instant>,
    /// The last heartbeat value seen and when it was first seen.
    heartbeat: Option<(u64, Instant)>,
    /// The last activity value seen and when it was last seen to change (None: only one
    /// value seen so far).
    activity: Option<(u64, Option<Instant>)>,
    /// Nothing before this is judged: the supervisor was not watching (see [`Proc::rebase`]).
    watched_from: Option<Instant>,
    deaths: VecDeque<Instant>,
    restart_at: Option<Instant>,
    in_crash_loop: bool,
    last_error: Option<String>,
    /// Since when every look found its record unreadable to the supervisor.
    unreadable_since: Option<Instant>,
    /// When the unreadable record was last reported.
    unreadable_reported: Option<Instant>,
    /// When a hang kill that could not be made was last reported.
    withheld_reported: Option<Instant>,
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
            os_start: None,
            unknown: None,
            spawn_until: None,
            wait_checked_at: None,
            state: ProcState::BackingOff,
            restarts: 0,
            started: None,
            started_wall: None,
            hang_checks_from: None,
            heartbeat: None,
            activity: None,
            watched_from: None,
            deaths: VecDeque::new(),
            restart_at: None,
            in_crash_loop: false,
            last_error: None,
            unreadable_since: None,
            unreadable_reported: None,
            withheld_reported: None,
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

    /// The running process's operating-system start time, as recorded at its start.
    pub fn os_start(&self) -> Option<u64> {
        self.os_start
    }

    /// While [`ProcState::WaitingForUnknown`]: the pid of the process waited for.
    pub fn unknown_pid(&self) -> Option<u32> {
        self.unknown.map(|u| u.pid)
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

    /// Records a start: `child` is the supervisor's own; `os_start` its start time as read
    /// right after the spawn.
    pub fn started(&mut self, child: Child, os_start: Option<u64>, now: Instant) {
        let pid = child.id();
        if self.started.is_some() {
            self.restarts += 1;
        }
        self.child = Some(child);
        self.begin(pid, os_start, now, self.kind.grace().map(|g| now + g));
        self.state = ProcState::Starting;
    }

    /// Records an adoption of `pid` (verified as the process an earlier supervisor started,
    /// with start time `os_start`). With a `fresh` heartbeat it is Running and hang-checked at
    /// once; without one it is Starting and gets its kind's grace from now, so one that never
    /// comes up is killed for a hang and replaced, never duplicated.
    pub fn adopt(&mut self, pid: u32, os_start: u64, now: Instant, fresh: bool, start_wall: Option<SystemTime>) {
        self.child = None;
        let from = self.kind.grace().map(|g| if fresh { now } else { now + g });
        self.begin(pid, Some(os_start), now, from);
        self.started_wall = start_wall.or(self.started_wall);
        self.state = if fresh || self.kind.grace().is_none() { ProcState::Running } else { ProcState::Starting };
    }

    /// Waits for unknown process `pid` instead of starting this kind (see
    /// [`ProcState::WaitingForUnknown`]).
    /// It was reported (the `unknown` event) at `now`.
    pub fn wait_for_unknown(&mut self, pid: u32, now: Instant) {
        self.unknown = Some(UnknownWait { pid, evidence_at: now, reported_at: now });
        self.spawn_until = None;
        self.wait_checked_at = Some(now);
        self.state = ProcState::WaitingForUnknown;
    }

    /// Waits until `until` for a spawn an earlier supervisor may have made (see
    /// [`ProcState::WaitingForSpawn`]).
    pub fn wait_for_spawn(&mut self, until: Instant) {
        self.unknown = None;
        self.spawn_until = Some(until);
        self.wait_checked_at = None;
        self.state = ProcState::WaitingForSpawn;
    }

    /// A process waited for was looked at, at `now`.
    pub fn wait_checked(&mut self, now: Instant) {
        self.wait_checked_at = Some(now);
    }

    /// Whether the wait for a spawn in progress is over.
    pub fn spawn_wait_over(&self, now: Instant) -> bool {
        self.spawn_until.is_some_and(|u| now >= u)
    }

    /// Whether a process waited for is due to be looked at again ([`WAIT_CHECK_EVERY`]).
    pub fn unknown_check_due(&self, now: Instant) -> bool {
        self.wait_checked_at.is_none_or(|t| now.saturating_duration_since(t) >= WAIT_CHECK_EVERY)
    }

    /// One look at the unknown process waited for. It stays waited for while it is alive, runs
    /// the right program and shows it is this station's (its command line, or a fresh
    /// heartbeat in its record) at least once every [`HANG_AFTER`]; otherwise this kind is due
    /// to start. Reported again every `repeat`.
    pub fn judge_unknown(&mut self, now: Instant, check: UnknownCheck, repeat: Duration) -> UnknownVerdict {
        self.wait_checked_at = Some(now);
        let Some(u) = self.unknown.as_mut() else { return UnknownVerdict::Wait };
        if check.cannot_tell {
            // Not looked at: only what it publishes counts.
            if check.fresh {
                u.evidence_at = now;
            } else if now.saturating_duration_since(u.evidence_at) > HANG_AFTER {
                self.unknown_gone();
                return UnknownVerdict::Gone;
            }
        } else if !check.alive_named {
            self.unknown_gone();
            return UnknownVerdict::Gone;
        } else if check.names_this || check.fresh {
            u.evidence_at = now;
        } else if now.saturating_duration_since(u.evidence_at) > HANG_AFTER {
            self.unknown_gone();
            return UnknownVerdict::Gone;
        }
        if now.saturating_duration_since(u.reported_at) >= repeat {
            u.reported_at = now;
            return UnknownVerdict::Report(u.pid);
        }
        UnknownVerdict::Wait
    }

    /// The process waited for (unknown, or a spawn in progress) is gone or the wait is over:
    /// due to start now.
    pub fn unknown_gone(&mut self) {
        self.unknown = None;
        self.spawn_until = None;
        self.wait_checked_at = None;
        self.restart_at = None;
        self.state = ProcState::BackingOff;
    }

    /// The supervisor was not watching for `gap`, until `now` (its own process stood still: a
    /// VM pause, a machine-wide stall). Heartbeats are timed from now, so the gap is never
    /// taken for a hang of the processes, which stood still with it, and the hang checks start
    /// `gap` later than they would have (a start-up grace keeps the part not yet used). The
    /// same for a process waited for: an unknown one's evidence is timed from now, and a wait
    /// for a spawn in progress is extended by `gap`.
    pub fn rebase(&mut self, now: Instant, gap: Duration) {
        self.watched_from = Some(now);
        if let Some((v, _)) = self.heartbeat {
            self.heartbeat = Some((v, now));
        }
        if let Some((v, Some(_))) = self.activity {
            self.activity = Some((v, Some(now)));
        }
        if let Some(from) = self.hang_checks_from {
            self.hang_checks_from = Some(from + gap);
        }
        // A process waited for is judged only over time actually watched: its evidence counts
        // as seen now, and a wait for a spawn in progress lasts the gap longer.
        if let Some(u) = self.unknown.as_mut() {
            u.evidence_at = now;
        }
        if let Some(until) = self.spawn_until {
            self.spawn_until = Some(until + gap);
        }
    }

    fn begin(&mut self, pid: u32, os_start: Option<u64>, now: Instant, hang_checks_from: Option<Instant>) {
        self.pid = Some(pid);
        self.os_start = os_start;
        self.unknown = None;
        self.spawn_until = None;
        self.started = Some(now);
        self.started_wall = Some(SystemTime::now());
        self.hang_checks_from = hang_checks_from;
        self.heartbeat = None;
        self.activity = None;
        self.restart_at = None;
        self.last_error = None;
        self.unreadable_since = None;
        self.unreadable_reported = None;
        self.withheld_reported = None;
    }

    /// The record of this process has been unreadable to the supervisor at every look for
    /// [`UNREADABLE_REPORT_AFTER`] or more (so no hang of it can be judged): for how long, when
    /// that is due to be reported (once it has lasted that long, then every [`REPEAT_EVERY`]).
    pub fn unreadable_to_report(&mut self, now: Instant) -> Option<Duration> {
        let lasted = now.saturating_duration_since(self.unreadable_since?);
        let due = self.unreadable_reported.is_none_or(|t| now.saturating_duration_since(t) >= REPEAT_EVERY);
        (lasted >= UNREADABLE_REPORT_AFTER && due).then(|| {
            self.unreadable_reported = Some(now);
            lasted
        })
    }

    /// A hang kill of this process could not be made (it could not be verified at this
    /// moment): whether that is due to be reported (at once, then every [`REPEAT_EVERY`]).
    pub fn withheld_kill_to_report(&mut self, now: Instant) -> bool {
        let due = self.withheld_reported.is_none_or(|t| now.saturating_duration_since(t) >= REPEAT_EVERY);
        if due {
            self.withheld_reported = Some(now);
        }
        due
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
        if p.unreadable {
            // Not looked at: nothing is judged, and what is known of it is timed from now (as
            // after a gap of the supervisor's own).
            if let Some((v, _)) = self.heartbeat {
                self.heartbeat = Some((v, now));
            }
            self.unreadable_since.get_or_insert(now);
            return None;
        }
        self.unreadable_since = None;
        self.unreadable_reported = None;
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
        let still_since = self.watched_from.map_or(still_since, |w| still_since.max(w));
        if let Some(a) = p.activity {
            self.activity = match self.activity {
                Some((v, at)) if v == a => Some((v, at)),
                Some(_) => Some((a, Some(now))),
                None => Some((a, None)),
            };
        }
        let still = now.saturating_duration_since(still_since);
        let active = self.activity.is_some_and(|(_, at)| at.is_some_and(|t| now.saturating_duration_since(t) < HANG_AFTER));
        let limit = if active { HANG_AFTER_PLAYING } else { HANG_AFTER };
        (still >= limit).then_some(Change::Hung)
    }

    /// The supervisor's own child, if the running process is one.
    pub fn child_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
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
        self.os_start = None;
        self.heartbeat = None;
        self.activity = None;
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

    /// Records that the supervisor killed it on purpose to start it again (not a death: no
    /// back-off is counted); it is started again after [`FIRST_RESTART`].
    pub fn killed_for_restart(&mut self, now: Instant) {
        self.child = None;
        self.pid = None;
        self.os_start = None;
        self.heartbeat = None;
        self.activity = None;
        self.restart_at = Some(now + FIRST_RESTART);
        self.state = ProcState::BackingOff;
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
        self.os_start = None;
        self.unknown = None;
        self.spawn_until = None;
        self.state = ProcState::Stopped;
        self.restart_at = None;
    }
}

/// What the supervisor wrote right after starting a process: its pid, its operating-system
/// start time and the supervisor's wall clock then. With [`crate::os::is_ours`] it tells a
/// later supervisor that a live pid is the very process started, not a pid reused since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildRecord {
    pub pid: u32,
    pub os_start: u64,
    pub supervisor_wall_ms: u64,
}

/// `<runtime>/<station>/<kind label>.child` (e.g. `output-main.child`, `engine-a.child`).
pub fn child_record_path(runtime_dir: &Path, station: &str, kind: &Kind) -> PathBuf {
    runtime_dir.join(station).join(format!("{}.child", kind.label()))
}

/// Writes a child record ("pid\nos-start\nsupervisor-wall-ms\n") through a temporary file
/// in the same folder and a rename, so a reader never sees half of one.
pub fn write_child_record(path: &Path, pid: u32, os_start: u64) -> io::Result<()> {
    write_atomic(path, &format!("{pid}\n{os_start}\n{}\n", wall_ms_now()))
}

/// Reads a child record; None when missing or malformed.
pub fn read_child_record(path: &Path) -> Option<ChildRecord> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut n = text.lines().map(|l| l.trim().parse::<u64>());
    let pid = u32::try_from(n.next()?.ok()?).ok()?;
    Some(ChildRecord { pid, os_start: n.next()?.ok()?, supervisor_wall_ms: n.next()?.ok()? })
}

/// Removes the child record at `path` if it still names `pid` (a newer process's record at
/// the same path is kept).
pub fn remove_child_record(path: &Path, pid: u32) {
    if read_child_record(path).is_some_and(|r| r.pid == pid) {
        let _ = std::fs::remove_file(path);
    }
}

/// `<runtime>/<station>/<kind label>.spawning`: written just before a process is started,
/// removed once its child record is in place (see [`ProcState::WaitingForSpawn`]).
pub fn spawning_marker_path(runtime_dir: &Path, station: &str, kind: &Kind) -> PathBuf {
    runtime_dir.join(station).join(format!("{}.spawning", kind.label()))
}

/// Writes a spawning marker holding the supervisor's wall clock (ms).
pub fn write_spawning_marker(path: &Path) -> io::Result<()> {
    write_atomic(path, &format!("{}\n", wall_ms_now()))
}

/// The wall clock (ms) in a spawning marker; None when missing or unreadable.
pub fn read_spawning_marker(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub fn remove_spawning_marker(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// How much longer to wait for a spawn whose marker says `marker_ms`, at wall clock `now_ms`:
/// None once the marker is [`SPAWN_MARKER_WAIT`] old. A marker from the future (the clock was
/// set back) gets the whole wait, no more.
pub fn spawn_marker_wait(marker_ms: u64, now_ms: u64) -> Option<Duration> {
    let age = Duration::from_millis(now_ms.saturating_sub(marker_ms));
    SPAWN_MARKER_WAIT.checked_sub(age).filter(|d| !d.is_zero())
}

fn wall_ms_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Writes `text` to `path` through a temporary file in the same folder and a rename, so a
/// reader never sees half of it.
fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.{}.tmp", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// A child's log file larger than this when the child is started is first moved to
/// `<name>.1` (replacing the one before): two files of at most about this size are kept.
pub const CHILD_LOG_MAX: u64 = 8 * 1024 * 1024;

/// Moves `log` aside to `<log>.1` when it is larger than `max`. Failures are ignored (the
/// log is diagnostics only; on Windows a file another process still has open is not moved).
pub fn rotate_if_large(log: &Path, max: u64) {
    if std::fs::metadata(log).is_ok_and(|m| m.len() > max) {
        let mut aside = log.as_os_str().to_owned();
        aside.push(".1");
        let _ = std::fs::rename(log, aside);
    }
}

/// Starts `program` with `args`, detached (see [`crate::os::detach`]): stdin closed, stdout
/// and stderr appended to `log` (never a pipe the supervisor must drain), no parent-death
/// signal, no job object. It outlives the supervisor.
///
/// The log is diagnostics only: when it cannot be opened (its folder gone or not writable) the
/// process is started all the same, with its output thrown away.
pub fn spawn(program: &Path, args: &[String], log: &Path) -> std::io::Result<Child> {
    rotate_if_large(log, CHILD_LOG_MAX);
    let files = crate::os::append(log).and_then(|out| out.try_clone().map(|err| (out, err)));
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null());
    match files {
        Ok((out, err)) => cmd.stdout(out).stderr(err),
        Err(_) => cmd.stdout(Stdio::null()).stderr(Stdio::null()),
    };
    crate::os::detach(&mut cmd);
    cmd.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hb(ms: u64) -> Probe {
        Probe { names_it: true, heartbeat_ms: Some(ms), activity: None, unreadable: false }
    }

    /// A heartbeat and a playhead.
    fn hb_at(ms: u64, playhead: u64) -> Probe {
        Probe { names_it: true, heartbeat_ms: Some(ms), activity: Some(playhead), unreadable: false }
    }

    #[test]
    fn a_playing_output_with_a_still_heartbeat_is_a_hang_only_after_a_minute() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut p = adopted(Kind::Output("main".into()), t0);
        assert_eq!(p.look(t0, |_| true, || hb_at(1, 100)), None);
        // The heartbeat stops; the playhead goes on (the audio thread plays).
        for k in 1..60u64 {
            assert_eq!(p.look(t0 + s(k), |_| true, || hb_at(1, 100 + k * 100)), None, "killed after {k} s though it plays");
        }
        assert_eq!(p.look(t0 + s(60), |_| true, || hb_at(1, 6_100)), Some(Change::Hung));
    }

    #[test]
    fn a_still_heartbeat_and_a_still_playhead_is_a_hang_after_5_s() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut p = adopted(Kind::Output("main".into()), t0);
        assert_eq!(p.look(t0, |_| true, || hb_at(1, 100)), None);
        assert_eq!(p.look(t0 + s(4), |_| true, || hb_at(1, 100)), None);
        assert_eq!(p.look(t0 + s(5), |_| true, || hb_at(1, 100)), Some(Change::Hung));
        // The playhead stopped a while after the heartbeat: 5 s from when it stopped.
        let mut p = adopted(Kind::Output("main".into()), t0);
        assert_eq!(p.look(t0, |_| true, || hb_at(1, 100)), None);
        assert_eq!(p.look(t0 + s(3), |_| true, || hb_at(1, 400)), None);
        assert_eq!(p.look(t0 + s(7), |_| true, || hb_at(1, 400)), None);
        assert_eq!(p.look(t0 + s(8), |_| true, || hb_at(1, 400)), Some(Change::Hung));
    }

    #[test]
    fn a_freeze_while_only_the_playhead_moves_is_not_judged() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut p = adopted(Kind::Output("main".into()), t0);
        assert_eq!(p.look(t0, |_| true, || hb_at(1, 100)), None);
        assert_eq!(p.look(t0 + s(2), |_| true, || hb_at(1, 300)), None);
        // The machine stood still for 30 s.
        p.rebase(t0 + s(32), s(30));
        assert_eq!(p.look(t0 + s(32), |_| true, || hb_at(1, 300)), None);
        assert_eq!(p.look(t0 + s(36), |_| true, || hb_at(1, 300)), None);
        // Neither moved for 5 s of watching since.
        assert_eq!(p.look(t0 + s(37), |_| true, || hb_at(1, 300)), Some(Change::Hung));
    }

    /// A Proc that "runs" this test process's pid, as if adopted (no child to wait for).
    fn adopted(kind: Kind, now: Instant) -> Proc {
        let mut p = Proc::new(kind);
        p.adopt(std::process::id(), 1, now, true, None);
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
        p.begin(std::process::id(), None, t0, Some(t0 + Duration::from_secs(15)));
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
        p.begin(std::process::id(), None, t0, Some(t0 + Duration::from_secs(10)));
        p.state = ProcState::Starting;
        assert_eq!(p.look(t0 + Duration::from_secs(1), |_| true, || hb(5)), None);
        assert_eq!(p.state(), ProcState::Running);
        // Stopped moving at 1 s; the grace ends at 10 s, so the hang shows then.
        assert_eq!(p.look(t0 + Duration::from_millis(9_900), |_| true, || hb(5)), None);
        assert_eq!(p.look(t0 + Duration::from_secs(10), |_| true, || hb(5)), Some(Change::Hung));
    }

    #[test]
    fn a_gap_in_watching_is_never_judged() {
        // The whole machine stood still for 20 s: on the first look after it, the children have
        // not written a new heartbeat yet. Nothing is a hang until 5 s of watching.
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut p = adopted(Kind::Output("main".into()), t0);
        assert_eq!(p.look(t0, |_| true, || hb(1)), None);
        p.rebase(t0 + s(20), s(20));
        assert_eq!(p.look(t0 + s(20), |_| true, || hb(1)), None);
        assert_eq!(p.look(t0 + s(24), |_| true, || hb(1)), None);
        assert_eq!(p.look(t0 + s(25), |_| true, || hb(1)), Some(Change::Hung));
    }

    #[test]
    fn adopted_without_a_fresh_heartbeat_gets_the_grace_then_is_hung() {
        let t0 = Instant::now();
        let mut p = Proc::new(Kind::EngineA);
        p.adopt(std::process::id(), 7, t0, false, None);
        assert_eq!(p.state(), ProcState::Starting);
        assert_eq!(p.os_start(), Some(7));
        assert_eq!(p.look(t0 + Duration::from_millis(9_999), |_| true, Probe::default), None);
        assert_eq!(p.look(t0 + Duration::from_secs(10), |_| true, Probe::default), Some(Change::Hung));
        // Fresh: running at once, hang checks from now.
        let mut q = Proc::new(Kind::EngineB);
        q.adopt(std::process::id(), 7, t0, true, None);
        assert_eq!(q.state(), ProcState::Running);
    }

    #[test]
    fn waiting_for_an_unknown_process_never_starts_it() {
        let t0 = Instant::now();
        let mut p = Proc::new(Kind::EngineA);
        p.wait_for_unknown(1234, t0);
        assert_eq!(p.state(), ProcState::WaitingForUnknown);
        assert_eq!(p.unknown_pid(), Some(1234));
        assert!(!p.due(t0 + Duration::from_secs(60)));
        p.unknown_gone();
        assert!(p.due(t0));
    }

    #[test]
    fn a_freeze_moves_the_start_up_grace_on_by_the_gap() {
        // Started at t0 with a 10 s grace; at t0 + 5 s the supervisor finds it was not
        // watching for 3 s. The grace ends 3 s later than it would have (13 s), not at once.
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut p = Proc::new(Kind::EngineA);
        p.begin(std::process::id(), None, t0, Some(t0 + s(10)));
        p.state = ProcState::Starting;
        p.rebase(t0 + s(5), s(3));
        assert_eq!(p.look(t0 + Duration::from_millis(12_999), |_| true, Probe::default), None);
        assert_eq!(p.look(t0 + s(13), |_| true, Probe::default), Some(Change::Hung));
        // Already past its grace: hang checks go on at once, timed from the re-base.
        let mut q = adopted(Kind::EngineB, t0);
        assert_eq!(q.look(t0, |_| true, || hb(1)), None);
        q.rebase(t0 + s(30), s(30));
        assert_eq!(q.look(t0 + Duration::from_millis(34_999), |_| true, || hb(1)), None);
        assert_eq!(q.look(t0 + s(35), |_| true, || hb(1)), Some(Change::Hung));
    }

    #[test]
    fn a_freeze_while_waiting_for_an_unknown_process_is_not_a_lack_of_evidence() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let repeat = Duration::from_secs(600);
        let none = UnknownCheck { alive_named: true, names_this: false, fresh: false, cannot_tell: false };
        let fresh = UnknownCheck { alive_named: true, names_this: false, fresh: true, cannot_tell: false };
        let mut p = Proc::new(Kind::EngineA);
        p.wait_for_unknown(77, t0);
        assert_eq!(p.judge_unknown(t0 + ms(1_000), fresh, repeat), UnknownVerdict::Wait);
        // The machine stood still for 60 s; on the first look after it the heartbeat is not
        // fresh (the process has not run yet either). Not given up.
        p.rebase(t0 + ms(61_000), ms(60_000));
        assert_eq!(p.judge_unknown(t0 + ms(61_000), none, repeat), UnknownVerdict::Wait);
        assert_eq!(p.judge_unknown(t0 + ms(66_000), none, repeat), UnknownVerdict::Wait);
        // Given up only after more than HANG_AFTER of watched time without evidence.
        assert_eq!(p.judge_unknown(t0 + ms(66_001), none, repeat), UnknownVerdict::Gone);
    }

    #[test]
    fn a_freeze_extends_the_wait_for_a_spawn_in_progress() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut p = Proc::new(Kind::Fallback);
        p.wait_for_spawn(t0 + s(25));
        p.rebase(t0 + s(10), s(8));
        assert!(!p.spawn_wait_over(t0 + s(32)));
        assert!(p.spawn_wait_over(t0 + s(33)));
    }

    #[test]
    fn a_large_child_log_is_moved_aside_when_the_child_is_started() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("engine-a.log");
        std::fs::write(&log, vec![b'x'; 100]).unwrap();
        rotate_if_large(&log, 100);
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 100);
        assert!(!dir.path().join("engine-a.log.1").exists());
        std::fs::write(dir.path().join("engine-a.log.1"), b"older").unwrap();
        rotate_if_large(&log, 99);
        assert!(!log.exists());
        assert_eq!(std::fs::metadata(dir.path().join("engine-a.log.1")).unwrap().len(), 100);
        // Nothing there: nothing happens.
        rotate_if_large(&log, 99);
    }

    #[test]
    fn watch_gaps_are_reported_at_most_once_a_minute() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut r = GapReport::default();
        assert_eq!(r.note(t0), Some(1));
        assert_eq!(r.note(t0 + s(1)), None);
        // Past the minute: the two before are forgotten.
        assert_eq!(r.note(t0 + s(61)), Some(1));
        assert_eq!(r.note(t0 + s(62)), None);
    }

    /// A supervisor that is slow all the time: the third gap of a minute is reported at
    /// once (the `supervisor-stalled` alarm), then once a minute while it lasts.
    #[test]
    fn the_third_watch_gap_of_a_minute_is_reported_at_once() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut r = GapReport::default();
        assert_eq!(r.note(t0), Some(1));
        assert_eq!(r.note(t0 + s(2)), None);
        assert_eq!(r.note(t0 + s(4)), Some(SLOW_GAPS));
        let later: Vec<_> = (3..40).filter_map(|k| r.note(t0 + s(2 * k)).map(|g| (2 * k, g))).collect();
        assert_eq!(later, [(60, SLOW_GAPS)]);
        // Two gaps a minute apart are not "slow all the time".
        let mut r = GapReport::default();
        assert_eq!(r.note(t0), Some(1));
        assert_eq!(r.note(t0 + s(45)), None);
        assert_eq!(r.note(t0 + s(100)), Some(2));
    }

    /// A status record the supervisor itself could not read is no sign of a hang, however
    /// long it lasts; the count starts when it can be read again.
    #[test]
    fn a_record_the_supervisor_cannot_read_is_not_a_hang() {
        let t0 = Instant::now();
        let mut p = adopted(Kind::EngineA, t0);
        let s = Duration::from_secs;
        let unreadable = || Probe { unreadable: true, ..Probe::default() };
        assert_eq!(p.look(t0, |_| true, || hb(1)), None);
        for k in 1..60 {
            assert_eq!(p.look(t0 + s(k), |_| true, unreadable), None, "at {k} s");
        }
        // Readable again with the same value: a hang only 5 s after the last look that could
        // not read it (59 s).
        assert_eq!(p.look(t0 + s(60), |_| true, || hb(1)), None);
        assert_eq!(p.look(t0 + s(63), |_| true, || hb(1)), None);
        assert_eq!(p.look(t0 + s(64), |_| true, || hb(1)), Some(Change::Hung));
        // An exit is still seen while the record cannot be read.
        let mut p = adopted(Kind::EngineA, t0);
        assert_eq!(p.look(t0, |_| true, || hb(1)), None);
        assert_eq!(p.look(t0 + s(1), |_| false, unreadable), Some(Change::Exited(None)));
    }

    #[test]
    fn an_unknown_process_is_reported_again_and_given_up_without_evidence() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let repeat = Duration::from_secs(60);
        let both = UnknownCheck { alive_named: true, names_this: true, fresh: true, cannot_tell: false };
        let cmdline = UnknownCheck { alive_named: true, names_this: true, fresh: false, cannot_tell: false };
        let none = UnknownCheck { alive_named: true, names_this: false, fresh: false, cannot_tell: false };
        let gone = UnknownCheck { alive_named: false, names_this: true, fresh: true, cannot_tell: false };

        let mut p = Proc::new(Kind::EngineA);
        p.wait_for_unknown(77, t0);
        // Checked once a second.
        assert!(!p.unknown_check_due(t0 + ms(999)));
        assert!(p.unknown_check_due(t0 + ms(1_000)));
        assert_eq!(p.judge_unknown(t0 + ms(1_000), both, repeat), UnknownVerdict::Wait);
        assert!(!p.unknown_check_due(t0 + ms(1_500)));
        // Its own command line keeps it waited for, heartbeat or not; reported every minute.
        assert_eq!(p.judge_unknown(t0 + ms(30_000), cmdline, repeat), UnknownVerdict::Wait);
        assert_eq!(p.judge_unknown(t0 + ms(60_000), cmdline, repeat), UnknownVerdict::Report(77));
        assert_eq!(p.judge_unknown(t0 + ms(61_000), cmdline, repeat), UnknownVerdict::Wait);
        assert_eq!(p.judge_unknown(t0 + ms(120_000), cmdline, repeat), UnknownVerdict::Report(77));
        assert_eq!(p.state(), ProcState::WaitingForUnknown);
        // No evidence for longer than HANG_AFTER: given up, due to start.
        assert_eq!(p.judge_unknown(t0 + ms(121_000), none, repeat), UnknownVerdict::Wait);
        assert_eq!(p.judge_unknown(t0 + ms(125_000), none, repeat), UnknownVerdict::Wait);
        assert_eq!(p.judge_unknown(t0 + ms(125_001), none, repeat), UnknownVerdict::Gone);
        assert!(p.due(t0 + ms(125_001)));

        // Gone (or another program now): at once.
        let mut q = Proc::new(Kind::Fallback);
        q.wait_for_unknown(78, t0);
        assert_eq!(q.judge_unknown(t0 + ms(1_000), gone, repeat), UnknownVerdict::Gone);
        assert!(q.due(t0 + ms(1_000)));
    }

    /// A process that cannot be looked at (its child record names it, or it published its
    /// pid, but the system will not say whether it is there) is waited for however long that
    /// lasts: this kind is never started beside it. It is reported again every minute.
    #[test]
    fn a_process_that_cannot_be_looked_at_is_waited_for_only_while_it_shows_life() {
        use crate::os::Identity;
        assert_eq!(recorded(Identity::Ours), Recorded::Adopt);
        assert_eq!(recorded(Identity::NotOurs), Recorded::Forget);
        assert_eq!(recorded(Identity::Unknown), Recorded::Wait);

        let t0 = Instant::now();
        let s = Duration::from_secs;
        let repeat = Duration::from_secs(60);
        // It cannot be looked at, but its record has a fresh heartbeat from it: a live
        // process of this station. Waited for however long, never a second copy.
        let alive = UnknownCheck { cannot_tell: true, fresh: true, ..UnknownCheck::default() };
        let mut p = Proc::new(Kind::EngineA);
        p.wait_for_unknown(77, t0);
        let mut reports = 0;
        for k in 1..=600 {
            match p.judge_unknown(t0 + s(k), alive, repeat) {
                UnknownVerdict::Gone => panic!("given up after {k} s though it shows life"),
                UnknownVerdict::Report(77) => reports += 1,
                _ => {}
            }
            assert!(!p.due(t0 + s(k)), "due to start at {k} s");
        }
        assert_eq!(reports, 10);
        // It stops showing life: given up after 5 s of that.
        let silent = UnknownCheck { cannot_tell: true, ..UnknownCheck::default() };
        assert_eq!(p.judge_unknown(t0 + s(605), silent, repeat), UnknownVerdict::Wait);
        assert_eq!(p.judge_unknown(t0 + s(606), silent, repeat), UnknownVerdict::Gone);
        assert!(p.due(t0 + s(606)));

        // A record left from before a reboot whose pid is now a process the supervisor may
        // not look at, and which publishes nothing here: the kind is started within seconds,
        // not kept off air for ever.
        let mut p = Proc::new(Kind::Output("main".into()));
        p.wait_for_unknown(4312, t0);
        let mut started_after = None;
        for k in 1..=30 {
            if p.judge_unknown(t0 + s(k), silent, repeat) == UnknownVerdict::Gone {
                started_after = Some(k);
                break;
            }
        }
        assert_eq!(started_after, Some(6), "a stale record must not hold its kind up");
        assert!(p.due(t0 + s(6)));
    }

    /// What counts as a sign of life from a process that cannot be looked at.
    #[test]
    fn only_what_a_process_publishes_now_shows_life() {
        let ms = Duration::from_millis;
        assert!(shows_life(false, true, Some(ms(1_500)), None));
        assert!(!shows_life(false, true, Some(ms(2_500)), None), "a stale heartbeat (a file from before a reboot)");
        assert!(!shows_life(false, true, None, None));
        assert!(!shows_life(false, false, Some(ms(100)), None), "another process's heartbeat");
        // The library: its last pass.
        assert!(shows_life(true, true, None, Some(Duration::from_secs(200))));
        assert!(!shows_life(true, true, None, Some(Duration::from_secs(400))));
        assert!(!shows_life(true, true, None, None));
        assert!(!shows_life(true, false, None, Some(ms(100))));
    }

    /// An engine's record unreadable to the supervisor suspends its hang check; that is said
    /// once it has lasted a minute, and every minute after, and no more once it reads again.
    #[test]
    fn a_record_unreadable_for_a_minute_is_reported_every_minute() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut p = adopted(Kind::EngineA, t0);
        let unreadable = || Probe { unreadable: true, ..Probe::default() };
        assert_eq!(p.look(t0, |_| true, || hb(1)), None);
        let mut reported = Vec::new();
        for k in 1..=200u64 {
            assert_eq!(p.look(t0 + s(k), |_| true, unreadable), None);
            if let Some(d) = p.unreadable_to_report(t0 + s(k)) {
                reported.push((k, d.as_secs()));
            }
        }
        assert_eq!(reported, [(61, 60), (121, 120), (181, 180)]);
        // Read again: over.
        assert_eq!(p.look(t0 + s(201), |_| true, || hb(2)), None);
        assert_eq!(p.unreadable_to_report(t0 + s(300)), None);
        // A hang kill that cannot be made: said at once, then once a minute.
        let said: Vec<u64> = (0..130).filter(|k| p.withheld_kill_to_report(t0 + s(*k))).collect();
        assert_eq!(said, [0, 60, 120]);
    }

    #[test]
    fn a_spawn_in_progress_is_waited_for_until_its_marker_is_30_s_old() {
        let dir = tempfile::tempdir().unwrap();
        let path = spawning_marker_path(dir.path(), "wtst", &Kind::EngineB);
        assert_eq!(path, dir.path().join("wtst").join("engine-b.spawning"));
        assert_eq!(read_spawning_marker(&path), None);
        write_spawning_marker(&path).unwrap();
        let ms = read_spawning_marker(&path).unwrap();
        assert!(ms > 1_700_000_000_000);
        remove_spawning_marker(&path);
        assert!(!path.exists());
        // Injected states: what a supervisor starting at `now` makes of a marker.
        let now = 2_000_000_000_000u64;
        assert_eq!(spawn_marker_wait(now - 5_000, now), Some(Duration::from_secs(25)));
        assert_eq!(spawn_marker_wait(now - 29_999, now), Some(Duration::from_millis(1)));
        assert_eq!(spawn_marker_wait(now - 30_000, now), None);
        assert_eq!(spawn_marker_wait(now - 3_600_000, now), None);
        // A marker from the future (the clock was set back): at most the full wait.
        assert_eq!(spawn_marker_wait(now + 10_000, now), Some(SPAWN_MARKER_WAIT));
        // Unreadable marker text counts as no marker.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "garbage").unwrap();
        assert_eq!(read_spawning_marker(&path), None);

        let t0 = Instant::now();
        let mut p = Proc::new(Kind::EngineB);
        p.wait_for_spawn(t0 + Duration::from_secs(25));
        assert_eq!(p.state(), ProcState::WaitingForSpawn);
        assert!(!p.due(t0 + Duration::from_secs(24)));
        assert!(!p.spawn_wait_over(t0 + Duration::from_secs(24)));
        assert!(p.spawn_wait_over(t0 + Duration::from_secs(25)));
        p.unknown_gone();
        assert!(p.due(t0 + Duration::from_secs(25)));
    }

    #[test]
    fn child_records_round_trip_and_are_removed_only_for_their_pid() {
        let dir = tempfile::tempdir().unwrap();
        let path = child_record_path(dir.path(), "wtst", &Kind::Output("main".into()));
        assert_eq!(path, dir.path().join("wtst").join("output-main.child"));
        write_child_record(&path, 42, 99).unwrap();
        let r = read_child_record(&path).unwrap();
        assert_eq!((r.pid, r.os_start), (42, 99));
        assert!(r.supervisor_wall_ms > 1_700_000_000_000);
        remove_child_record(&path, 43);
        assert!(path.exists());
        remove_child_record(&path, 42);
        assert!(!path.exists());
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
