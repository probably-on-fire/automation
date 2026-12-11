//! One station's set of processes: one `aired-output` per output, engines A and B, the fallback
//! player and the library watcher. [`Station::start`] adopts what is still running from an
//! earlier supervisor and starts the rest; [`Station::tick`] restarts what died and kills what
//! hung; [`Station::stop`] stops everything politely.
//!
//! **Child records.** Right after starting a process the supervisor writes
//! `<runtime>/<station>/<kind>.child` (pid, the process's operating-system start time, the
//! supervisor's wall clock) and removes it once it has seen the process dead. A supervisor
//! that starts finds each process it would start through that record: a pid that
//! [`os::is_ours`] verifies (alive, the right program, the recorded start time) is adopted
//! whatever its heartbeat says: Running when the heartbeat moved in the last 2 s, otherwise
//! Starting, with its grace counted from now, so one that never comes up is killed for a hang
//! and replaced, never duplicated. Without a verified record, a pid the process published
//! itself (output: control file; engine: status record; fallback: its ring; library: pid
//! file) cannot be verified. It counts only with positive evidence that it is this station's
//! process of this kind: alive, the right program, and either its command line names this
//! runtime folder, station and output or role (Linux; elsewhere the command line is not read)
//! or the record naming it has a heartbeat newer than 2 s. Such a process is never adopted
//! or signalled; it is reported (`Unknown`, again every minute), and nothing of that kind is
//! started while it keeps that evidence (looked at every second; without evidence for 5 s it
//! is given up and the kind started), because a second output on one device or a second
//! engine of one role is worse than waiting. A published pid without that evidence (a stale
//! status record naming a pid given since to another station's engine, say) is ignored.
//!
//! **Spawning markers.** Just before a start the supervisor writes `<kind>.spawning` and
//! removes it once the child record is in place (or the start failed). A supervisor that finds
//! a marker younger than 30 s and no child record waits, until the marker is 30 s old, for a
//! published pid with the evidence above (then `Unknown`); otherwise it starts the kind. An
//! older marker is removed.
//!
//! **Heartbeats** (read-only, never creating or writing any file of a process on air):
//!
//! | process | heartbeat from |
//! |---|---|
//! | output | its control file (`aired_ring::ControlView`) |
//! | engine | `state/status-<role>.bin` (`aired_engine::read_status`) |
//! | fallback | its ring's writer heartbeat (`aired_ring::RingView`) |
//! | library | none: never killed for a hang; its pid file only marks it Running |
//!
//! A heartbeat counts only while the record names the process's own pid, so a record an
//! earlier process left behind is never taken for a live one. Views are kept open and opened
//! again when their path names another file (checked once a second). If the supervisor itself
//! was not running for over a second between two ticks (a machine-wide stall), every heartbeat
//! is timed afresh from that tick and every hang check starts that much later: a period it did
//! not watch is never judged. It is reported (`WatchGap`) at most once a minute.
//!
//! **Kills.** Own children are killed and stopped through their `Child`. Every signal to an
//! adopted pid goes through [`os::is_ours`] immediately before it. Engines: every stop or kill
//! the supervisor makes is first written to `kills.jsonl` (`aired_engine::mark_deliberate_kill`,
//! with the run id read just before) so it is never taken for a crash, except a kill for a
//! hang, which counts against the file the engine was reading.

use crate::os;
use crate::procs::{
    ADOPT_HEARTBEAT_WITHIN, Change, GapReport, Kind, Probe, Proc, ProcState, Recorded, STOP_GRACE, UNKNOWN_REPEAT,
    UnknownCheck, UnknownVerdict, child_record_path, read_child_record, read_spawning_marker, remove_child_record,
    remove_spawning_marker, spawn, spawn_marker_wait, spawning_marker_path, write_child_record,
    write_spawning_marker,
};
use crate::restart::{Action, Engine, Health, RestartMachine};
use crate::settings::{Settings, StationSettings};
use aired_ring::{ControlView, Role, RingView, ctl_path, ring_path};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often a process's own record (status, control file, ring, pid file) is read.
const PROBE_EVERY: Duration = Duration::from_millis(100);
/// How often a kept view is checked against its path.
const VIEW_CHECK_EVERY: Duration = Duration::from_secs(1);
/// A gap between two ticks longer than this means the supervisor was not watching.
const WATCH_GAP: Duration = Duration::from_secs(1);
/// An output counts as playing while its heartbeat is this fresh.
const PLAYING_HEARTBEAT_MS: u64 = 1_000;
/// A restarted engine counts as rendering again while its status heartbeat is this fresh.
const RENDERING_HEARTBEAT_MS: u64 = 1_000;

/// What happened to a station's processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StationEvent {
    /// Started (or started again) as process `pid`.
    Started { kind: Kind, pid: u32 },
    /// It exited (`code` when known: an adopted process's exit code is not) or could not be
    /// started.
    Died { kind: Kind, code: Option<i32> },
    /// Its heartbeat stopped for `HANG_AFTER`; it was killed and will be started again.
    HangKilled(Kind),
    /// Its third death in a minute (see `procs::CRASH_LOOP_DEATHS`).
    CrashLoop(Kind),
    /// Found running from an earlier supervisor (verified by its child record); not started
    /// again.
    Adopted { kind: Kind, pid: u32 },
    /// A process of this kind is running that cannot be verified as one this supervisor (or
    /// an earlier one) started, but shows it is this station's; it is left alone and nothing
    /// of this kind is started while it does. Repeated every minute while waited for.
    Unknown { kind: Kind, pid: u32 },
    /// Started as `pid`, but its child record could not be written: it is supervised as
    /// usual, but a later supervisor will not be able to adopt it.
    RecordFailed { kind: Kind, pid: u32, error: String },
    /// The supervisor itself was not running for `ms` between two looks (a frozen or sleeping
    /// machine); every heartbeat was timed afresh. `gaps` is how many such gaps there were in
    /// the last minute, this one included. At most one a minute, and one more when the third
    /// gap of a minute is seen (a supervisor that is slow all the time judges no hang).
    WatchGap { ms: u64, gaps: u32 },
    /// Killed on purpose to be started again at once (an engine, so that it renders a command
    /// that arrived late; see [`Station::restart_engines`]). Its start follows.
    Restarted(Kind),
    /// A deliberate restart of both engines for a late command gave up after 30 s without
    /// being able to restart them safely (see [`crate::restart`]); both play on as they are.
    LateCommandGaveUp,
    /// A command found the station's clock had moved back (more than 2 s before the previous
    /// command's from_block) and took effect from now ([`crate::commands`]).
    ClockMovedBack,
    /// A log for `date` (YYYY-MM-DD) was loaded by a reload command; `fixed` is whether its
    /// first item is marked as having a fixed time (information for the event line).
    LogStart { date: String, fixed: bool },
    /// Part of the supervisor's main loop (named) panicked and carried on.
    SupervisorError(String),
    /// Its heartbeat stopped (a hang), but it could not be killed: it is a process adopted
    /// from an earlier supervisor that cannot be verified at this moment (the system would
    /// not say what it is), or the kill was refused. It is not counted dead and nothing is
    /// started in its place; the kill is tried again at every look. Repeated every minute
    /// while it lasts.
    HangKillWithheld(Kind),
    /// Its status record has been unreadable to the supervisor for `secs` (a fault on the
    /// supervisor's side of the read): whether it hangs cannot be judged meanwhile. Repeated
    /// every minute while it lasts.
    StatusUnreadable { kind: Kind, secs: u64 },
}

impl StationEvent {
    /// The process it is about (None for [`StationEvent::WatchGap`]).
    pub fn kind(&self) -> Option<&Kind> {
        match self {
            StationEvent::HangKilled(k)
            | StationEvent::Restarted(k)
            | StationEvent::CrashLoop(k)
            | StationEvent::Started { kind: k, .. }
            | StationEvent::Adopted { kind: k, .. }
            | StationEvent::Unknown { kind: k, .. }
            | StationEvent::RecordFailed { kind: k, .. }
            | StationEvent::HangKillWithheld(k)
            | StationEvent::StatusUnreadable { kind: k, .. }
            | StationEvent::Died { kind: k, .. } => Some(k),
            StationEvent::WatchGap { .. }
            | StationEvent::LateCommandGaveUp
            | StationEvent::ClockMovedBack
            | StationEvent::LogStart { .. }
            | StationEvent::SupervisorError(_) => None,
        }
    }
}

/// A process the supervisor has killed (or found dead) whose child record waits for its end.
struct Reap {
    child: Option<Child>,
    pid: u32,
    program: &'static str,
    os_start: Option<u64>,
    record: PathBuf,
}

impl Reap {
    /// Whether it has ended (an own child: reaped by this).
    fn done(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => !matches!(c.try_wait(), Ok(None)),
            // "Cannot tell" is not "ended": its record is kept until it is known gone.
            None => self.os_start.is_none_or(|s| os::identity(self.pid, self.program, s) == os::Identity::NotOurs),
        }
    }
}

/// Read-only views kept open for one process's probes.
#[derive(Default)]
struct Views {
    ctl: Option<ControlView>,
    ring: Option<RingView>,
    checked_at: Option<Instant>,
}

/// What [`Station::find_running`] found for one kind.
enum Found {
    /// Verified by its child record.
    Ours { pid: u32, os_start: u64, fresh: bool, start_wall: Option<SystemTime> },
    /// Alive, the right program, but not verifiable.
    Unknown(u32),
    /// Named by a child record, but what it is cannot be told at this moment
    /// ([`os::Identity::Unknown`]): its record is kept and it is waited for.
    Unverified(u32),
    Nothing,
}

/// One station's processes.
pub struct Station {
    settings: StationSettings,
    runtime_dir: PathBuf,
    state_dir: PathBuf,
    exe_dir: PathBuf,
    crash_dumps: bool,
    procs: Vec<Proc>,
    /// The last probe of each process and when it was read.
    probes: Vec<Option<(Instant, Probe)>>,
    views: Vec<Views>,
    /// Killed or dead processes whose end (and child record) is still to be seen to.
    reaping: Vec<Reap>,
    /// Events from `start`, handed out by the first `tick`.
    queued: Vec<StationEvent>,
    last_tick: Option<Instant>,
    gap_report: GapReport,
    unknown_repeat: Duration,
    restart: RestartMachine,
    /// The latest `from_block` of a command (see [`crate::commands`]).
    last_from_block: u64,
    /// The planner commands plan with, kept open between them.
    command_planner: Option<aired_render::Planner>,
}

impl Station {
    /// Adopts whatever of this station is still running and starts the rest. The programs are
    /// looked for in `exe_dir`. Never fails: a program that cannot be started is a death, tried
    /// again after the back-off. The events (adoptions, starts) come out of the first
    /// [`Station::tick`].
    pub fn start(settings: &StationSettings, global: &Settings, exe_dir: &Path) -> Station {
        let mut kinds: Vec<Kind> = settings.outputs.iter().map(|o| Kind::Output(o.name.clone())).collect();
        kinds.extend([Kind::EngineA, Kind::EngineB, Kind::Fallback, Kind::Library]);
        let mut st = Station {
            settings: settings.clone(),
            runtime_dir: global.runtime_dir.clone(),
            state_dir: settings.dir.join("state"),
            exe_dir: exe_dir.to_path_buf(),
            crash_dumps: global.crash_dumps,
            probes: vec![None; kinds.len()],
            views: kinds.iter().map(|_| Views::default()).collect(),
            procs: kinds.into_iter().map(Proc::new).collect(),
            reaping: Vec::new(),
            queued: Vec::new(),
            last_tick: None,
            gap_report: GapReport::default(),
            unknown_repeat: global.test_unknown_repeat_ms.map_or(UNKNOWN_REPEAT, Duration::from_millis),
            restart: RestartMachine::default(),
            last_from_block: 0,
            command_planner: None,
        };
        let _ = std::fs::create_dir_all(st.runtime_dir.join(&st.settings.id));
        let now = Instant::now();
        let mut events = Vec::new();
        for i in 0..st.procs.len() {
            let kind = st.procs[i].kind().clone();
            let marker = spawning_marker_path(&st.runtime_dir, &st.settings.id, &kind);
            match st.find_running(i) {
                Found::Ours { pid, os_start, fresh, start_wall } => {
                    remove_spawning_marker(&marker);
                    st.procs[i].adopt(pid, os_start, now, fresh, start_wall);
                    events.push(StationEvent::Adopted { kind, pid });
                }
                Found::Unknown(pid) | Found::Unverified(pid) => {
                    remove_spawning_marker(&marker);
                    st.procs[i].wait_for_unknown(pid, now);
                    events.push(StationEvent::Unknown { kind, pid });
                }
                Found::Nothing => match read_spawning_marker(&marker).and_then(|ms| spawn_marker_wait(ms, wall_ms())) {
                    Some(wait) => st.procs[i].wait_for_spawn(now + wait),
                    None => remove_spawning_marker(&marker),
                },
            }
        }
        for i in 0..st.procs.len() {
            if st.procs[i].due(now) {
                st.start_proc(i, now, &mut events);
            }
        }
        st.queued = events;
        st
    }

    /// One look at every process: restarts what is due, reports what died, kills what hung.
    /// Never waits on a process (a killed child is reaped on later ticks) and never blocks on
    /// a file: it reads a few small mapped words, at most every 100 ms per process.
    pub fn tick(&mut self, now: Instant) -> Vec<StationEvent> {
        let mut events = std::mem::take(&mut self.queued);
        if let Some(gap) = self.last_tick.map(|t| now.saturating_duration_since(t)).filter(|g| *g > WATCH_GAP) {
            for p in &mut self.procs {
                p.rebase(now, gap);
            }
            if let Some(gaps) = self.gap_report.note(now) {
                events.push(StationEvent::WatchGap { ms: gap.as_millis() as u64, gaps });
            }
        }
        self.last_tick = Some(now);
        self.reaping.retain_mut(|r| {
            let done = r.done();
            if done {
                remove_child_record(&r.record, r.pid);
            }
            !done
        });
        for i in 0..self.procs.len() {
            self.procs[i].forget_old_deaths(now);
            self.look_at_waits(i, now, &mut events);
            if self.procs[i].due(now) {
                self.start_proc(i, now, &mut events);
                continue;
            }
            let Some(pid) = self.procs[i].pid() else { continue };
            let probe = match self.probes[i] {
                Some((at, p)) if now.saturating_duration_since(at) < PROBE_EVERY => p,
                _ => {
                    let p = self.probe(i, pid, now);
                    self.probes[i] = Some((now, p));
                    p
                }
            };
            let program = self.procs[i].kind().program();
            let os_start = self.procs[i].os_start();
            // "Cannot tell" (the process table could not be read just now) is not "gone": a
            // second copy must never be started beside a process that may still be there.
            let still_ours = |pid: u32| os_start.is_some_and(|s| os::identity(pid, program, s) != os::Identity::NotOurs);
            let kind = self.procs[i].kind().clone();
            let change = self.procs[i].look(now, still_ours, || probe);
            if let Some(lasted) = self.procs[i].unreadable_to_report(now) {
                events.push(StationEvent::StatusUnreadable { kind: kind.clone(), secs: lasted.as_secs() });
            }
            match change {
                None => {}
                Some(Change::Exited(code)) => {
                    remove_child_record(&self.record_path(&kind), pid);
                    events.push(StationEvent::Died { kind, code });
                    self.died(i, now, &mut events);
                }
                Some(Change::Hung) => {
                    // Not marked deliberate: a hung engine's kill counts against its file.
                    // Counted dead (and started again) only once the kill was sent or the
                    // process is known gone; otherwise this is tried again at the next look.
                    if self.kill_hard(i) {
                        events.push(StationEvent::HangKilled(kind));
                        self.died(i, now, &mut events);
                    } else if self.procs[i].withheld_kill_to_report(now) {
                        events.push(StationEvent::HangKillWithheld(kind));
                    }
                }
            }
        }
        self.advance_restart(now, &mut events);
        events
    }

    /// The furthest playhead of the station's outputs that are playing (running, the control
    /// file naming the running process, its heartbeat under a second old); None when none is.
    /// Reads the mapped control files (opening one not mapped yet).
    pub fn playhead(&mut self) -> Option<u64> {
        let now = Instant::now();
        let wall = wall_ms();
        let mut best: Option<u64> = None;
        for i in 0..self.procs.len() {
            let Kind::Output(name) = self.procs[i].kind().clone() else { continue };
            let Some(pid) = self.procs[i].pid() else { continue };
            let Ok(path) = ctl_path(&self.runtime_dir, &self.settings.id, &name) else { continue };
            let v = &mut self.views[i];
            if v.ctl.as_ref().is_none_or(|c| c.pid() != pid) {
                v.ctl = ControlView::open(&path);
                v.checked_at = Some(now);
            }
            let Some(c) = v.ctl.as_ref().filter(|c| c.pid() == pid) else { continue };
            if c.heartbeat_ms() == 0 || wall.abs_diff(c.heartbeat_ms()) > PLAYING_HEARTBEAT_MS {
                continue;
            }
            if let Some(p) = c.playhead_block() {
                best = Some(best.map_or(p, |b| b.max(p)));
            }
        }
        best
    }

    /// Restarts both engines, one after the other, never leaving both down: engine A once
    /// engine B is rendering, then B once A renders again; given up (with
    /// [`StationEvent::LateCommandGaveUp`]) when that cannot be done within 30 s. Each kill is
    /// marked deliberate first, so it never counts as a crash. For a command that may have met
    /// a block an engine had already rendered ([`crate::commands`]): an engine started afresh
    /// renders everything from the records as they are. Never waits; the restart goes on in
    /// [`Station::tick`] ([`crate::restart`] has the rules). Asked again while one is under
    /// way, another follows it.
    pub fn restart_engines(&mut self) {
        self.restart.request(Instant::now());
    }

    /// The latest `from_block` a command of this station took effect from (0: none yet).
    pub fn last_from_block(&mut self) -> &mut u64 {
        &mut self.last_from_block
    }

    /// A command found the clock had moved back: reported ([`StationEvent::ClockMovedBack`])
    /// by the next tick.
    pub fn note_clock_moved_back(&mut self) {
        self.queued.push(StationEvent::ClockMovedBack);
    }

    /// Where the planner commands plan with is kept between them ([`crate::commands`]).
    pub fn command_planner(&mut self) -> &mut Option<aired_render::Planner> {
        &mut self.command_planner
    }

    /// A reload command loaded the log for `date`: reported ([`StationEvent::LogStart`]) by
    /// the next tick.
    pub fn note_log_start(&mut self, date: time::Date, fixed: bool) {
        self.queued.push(StationEvent::LogStart { date: crate::commands::date_text(date), fixed });
    }

    /// Whether a deliberate engine restart is under way.
    pub fn restarting_engines(&self) -> bool {
        self.restart.busy()
    }

    fn advance_restart(&mut self, now: Instant, events: &mut Vec<StationEvent>) {
        if !self.restart.busy() {
            return;
        }
        let (a, b) = (self.engine_health(&Kind::EngineA), self.engine_health(&Kind::EngineB));
        match self.restart.step(now, a, b) {
            Some(Action::Kill(engine)) => {
                let kind = if engine == Engine::A { Kind::EngineA } else { Kind::EngineB };
                let Some(i) = self.procs.iter().position(|p| *p.kind() == kind) else { return };
                let Some(pid) = self.procs[i].pid() else { return };
                // A kill that cannot be marked deliberate would count as a crash of the item
                // on air (two of them skip it): not made. Tried again at every look until the
                // cycle gives up (the `late-command` alarm). And nothing is marked for a kill
                // that cannot be made now: the mark would stand for this run of the engine,
                // and a later crash of it would be taken for deliberate.
                if !self.can_kill(i) || !self.mark_deliberate(i, pid) || !self.kill_hard(i) {
                    self.restart.kill_refused(engine);
                    return;
                }
                self.procs[i].killed_for_restart(now);
                self.probes[i] = None;
                self.views[i] = Views::default();
                events.push(StationEvent::Restarted(kind));
            }
            Some(Action::GaveUp) => events.push(StationEvent::LateCommandGaveUp),
            Some(Action::Finished) | None => {}
        }
    }

    /// How an engine is doing, for the restart rules: rendering (its status record names its
    /// pid, heartbeat under a second old, past the playhead), behind (a record of its own but
    /// not that), starting (running with no record of its own yet) or down.
    fn engine_health(&mut self, kind: &Kind) -> Health {
        let Some(i) = self.procs.iter().position(|p| p.kind() == kind) else { return Health::Down };
        let running = matches!(self.procs[i].state(), ProcState::Starting | ProcState::Running);
        let (Some(pid), Some(role)) = (self.procs[i].pid().filter(|_| running), kind.engine_role()) else { return Health::Down };
        if aired_engine::read_status(&self.state_dir, role).is_none_or(|s| s.pid != pid) {
            return Health::Starting;
        }
        if self.engine_rendering(i) { Health::Rendering } else { Health::Behind }
    }

    /// Whether engine process `i` runs and renders: its status record names its pid, with a
    /// heartbeat under a second old and the first block not yet rendered past the playhead.
    fn engine_rendering(&mut self, i: usize) -> bool {
        let (Some(pid), Some(role)) = (self.procs[i].pid(), self.procs[i].kind().engine_role()) else { return false };
        let Some(s) = aired_engine::read_status(&self.state_dir, role) else { return false };
        let fresh = s.pid == pid && wall_ms().abs_diff(s.heartbeat_ms) <= RENDERING_HEARTBEAT_MS;
        fresh && self.playhead().is_none_or(|p| s.next_unrendered > p)
    }

    /// For a process waited for (unknown, or a spawn in progress), once a second: is it still
    /// this station's (see the module docs)?
    fn look_at_waits(&mut self, i: usize, now: Instant, events: &mut Vec<StationEvent>) {
        let state = self.procs[i].state();
        if !matches!(state, ProcState::WaitingForUnknown | ProcState::WaitingForSpawn) || !self.procs[i].unknown_check_due(now) {
            return;
        }
        let kind = self.procs[i].kind().clone();
        if state == ProcState::WaitingForUnknown {
            let Some(pid) = self.procs[i].unknown_pid() else {
                self.procs[i].unknown_gone();
                return;
            };
            // One a child record names (it could not be verified when found): by its record.
            let check = match self.by_record(i) {
                Some(Found::Ours { pid, os_start, fresh, start_wall }) => {
                    self.procs[i].adopt(pid, os_start, now, fresh, start_wall);
                    events.push(StationEvent::Adopted { kind, pid });
                    return;
                }
                Some(Found::Unverified(p)) if p == pid => UnknownCheck { cannot_tell: true, fresh: self.shows_life(i, pid, now), ..UnknownCheck::default() },
                _ => self.unknown_check(i, pid, now),
            };
            match self.procs[i].judge_unknown(now, check, self.unknown_repeat) {
                UnknownVerdict::Report(pid) => events.push(StationEvent::Unknown { kind, pid }),
                // Given up: a child record that still names it must not bring it back.
                UnknownVerdict::Gone => remove_child_record(&self.record_path(&kind), pid),
                UnknownVerdict::Wait => {}
            }
            return;
        }
        self.procs[i].wait_checked(now);
        let marker = spawning_marker_path(&self.runtime_dir, &self.settings.id, &kind);
        if let Some(pid) = self.evidenced_published(i, now) {
            remove_spawning_marker(&marker);
            self.procs[i].wait_for_unknown(pid, now);
            events.push(StationEvent::Unknown { kind, pid });
        } else if self.procs[i].spawn_wait_over(now) {
            remove_spawning_marker(&marker);
            self.procs[i].unknown_gone();
        }
    }

    /// Stops every process politely: the outputs first (asked to stop, killed after 2 s if
    /// they have not), then the rest the same way. Every engine is marked as killed on purpose
    /// first. Nothing is restarted afterwards. A process adopted on Windows is stopped hard
    /// (no console event can safely reach it). Blocks for up to about 5 s.
    pub fn stop(&mut self) {
        let outputs: Vec<usize> =
            (0..self.procs.len()).filter(|&i| matches!(self.procs[i].kind(), Kind::Output(_))).collect();
        let others: Vec<usize> =
            (0..self.procs.len()).filter(|&i| !matches!(self.procs[i].kind(), Kind::Output(_))).collect();
        for group in [outputs, others] {
            self.stop_group(&group);
        }
        let end = Instant::now() + Duration::from_millis(500);
        while !self.reaping.is_empty() && Instant::now() < end {
            self.reaping.retain_mut(|r| {
                let done = r.done();
                if done {
                    remove_child_record(&r.record, r.pid);
                }
                !done
            });
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn stop_group(&mut self, group: &[usize]) {
        let mut asked = Vec::new();
        for &i in group {
            let Some(pid) = self.procs[i].pid() else {
                self.procs[i].stopped();
                continue;
            };
            // (A stop goes ahead whether or not the mark could be written: the station is
            // being stopped anyway.)
            let _ = self.mark_deliberate(i, pid);
            if self.ask_to_stop(i) {
                asked.push(i);
            } else {
                self.kill_hard(i);
                self.procs[i].stopped();
            }
        }
        let end = Instant::now() + STOP_GRACE;
        while !asked.is_empty() && Instant::now() < end {
            asked.retain(|&i| !self.gone(i));
            std::thread::sleep(Duration::from_millis(20));
        }
        for &i in group {
            if self.procs[i].pid().is_some() {
                if asked.contains(&i) {
                    if let Some(pid) = self.procs[i].pid() {
                        let _ = self.mark_deliberate(i, pid);
                    }
                }
                // Gone (its record goes now) or killed (its record goes once it is seen dead).
                self.kill_hard(i);
            }
            self.procs[i].stopped();
        }
    }

    /// Whether process `i` has exited (an own child is reaped by this).
    fn gone(&mut self, i: usize) -> bool {
        let program = self.procs[i].kind().program();
        let os_start = self.procs[i].os_start();
        let still_ours = |pid: u32| os_start.is_some_and(|s| os::identity(pid, program, s) != os::Identity::NotOurs);
        matches!(self.procs[i].look(Instant::now(), still_ours, Probe::default), Some(Change::Exited(_)))
    }

    /// This station's settings.
    pub fn settings(&self) -> &StationSettings {
        &self.settings
    }

    /// The runtime folder (shared by every station of this supervisor).
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    /// `<station dir>/state`.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Every process: kind, pid, state, restarts, last start.
    pub fn procs(&self) -> &[Proc] {
        &self.procs
    }

    // --- starting ---------------------------------------------------------------------------

    fn start_proc(&mut self, i: usize, now: Instant, events: &mut Vec<StationEvent>) {
        let kind = self.procs[i].kind().clone();
        let program = self.exe_dir.join(format!("{}{}", kind.program(), std::env::consts::EXE_SUFFIX));
        let log = self.runtime_dir.join("logs").join(format!("{}-{}.log", self.settings.id, kind.label()));
        self.probes[i] = None;
        self.views[i] = Views::default();
        let marker = spawning_marker_path(&self.runtime_dir, &self.settings.id, &kind);
        // Best effort: without it a supervisor dying in the next moment leaves no trace of this
        // start (the next one then finds the process by its command line or heartbeat only).
        let _ = write_spawning_marker(&marker);
        let spawned = spawn(&program, &self.args(&kind), &log);
        match spawned {
            Ok(child) => {
                let pid = child.id();
                // Read at once, while the child cannot have been reaped: an own unreaped child's
                // pid cannot have been reused.
                let os_start = os::start_time(pid);
                let written = match os_start {
                    Some(s) => write_child_record(&self.record_path(&kind), pid, s).map_err(|e| e.to_string()),
                    None => Err("its start time could not be read".to_owned()),
                };
                remove_spawning_marker(&marker);
                self.procs[i].started(child, os_start, now);
                events.push(StationEvent::Started { kind: kind.clone(), pid });
                if let Err(error) = written {
                    events.push(StationEvent::RecordFailed { kind, pid, error });
                }
            }
            Err(e) => {
                remove_spawning_marker(&marker);
                let looped = self.procs[i].start_failed(now, format!("cannot start {}: {e}", program.display()));
                events.push(StationEvent::Died { kind: kind.clone(), code: None });
                if looped {
                    events.push(StationEvent::CrashLoop(kind));
                }
            }
        }
    }

    /// The command line of `kind`, from the settings.
    fn args(&self, kind: &Kind) -> Vec<String> {
        let s = &self.settings;
        let rt = self.runtime_dir.display().to_string();
        let dir = s.dir.display().to_string();
        let mut a: Vec<String> = Vec::new();
        let mut push = |v: &[&str]| a.extend(v.iter().map(|x| (*x).to_owned()));
        match kind {
            Kind::Output(name) => {
                let Some(o) = s.outputs.iter().find(|o| &o.name == name) else { return a };
                let (first, period) = (o.first_channel.to_string(), o.period_frames.to_string());
                push(&["--runtime-dir", &rt, "--station", &s.id, "--name", &o.name, "--backend", &o.backend]);
                if let Some(h) = &o.host_api {
                    push(&["--host-api", h]);
                }
                push(&["--device", &o.device, "--first-channel", &first, "--period-frames", &period]);
                if o.exclusive {
                    push(&["--exclusive"]);
                }
                if self.crash_dumps {
                    push(&["--crash-dumps"]);
                }
                a.extend(o.test_args.iter().cloned());
            }
            Kind::EngineA | Kind::EngineB => {
                let role = kind.engine_role().unwrap_or("a");
                let lookahead = s.lookahead_blocks.to_string();
                let lufs = format!("--target-lufs={}", s.target_lufs);
                push(&["--runtime-dir", &rt, "--station", &s.id, "--role", role, "--station-dir", &dir]);
                push(&["--lookahead-blocks", &lookahead, &lufs]);
                if self.crash_dumps {
                    push(&["--crash-dumps"]);
                }
            }
            Kind::Fallback => {
                let audio = s.dir.join("fallback").display().to_string();
                let lookahead = s.lookahead_blocks.to_string();
                push(&["--runtime-dir", &rt, "--station", &s.id, "--audio-dir", &audio, "--lookahead-blocks", &lookahead]);
                if self.crash_dumps {
                    push(&["--crash-dumps"]);
                }
            }
            Kind::Library => {
                push(&["--station-dir", &dir, "watch", "--runtime-dir", &rt, "--station", &s.id]);
            }
        }
        a
    }

    // --- what each process publishes -------------------------------------------------------------

    fn record_path(&self, kind: &Kind) -> PathBuf {
        child_record_path(&self.runtime_dir, &self.settings.id, kind)
    }

    /// A running copy of process `i`'s kind that an earlier supervisor left (see the module
    /// docs).
    fn find_running(&mut self, i: usize) -> Found {
        if let Some(found) = self.by_record(i) {
            return found;
        }
        match self.evidenced_published(i, Instant::now()) {
            Some(pid) => Found::Unknown(pid),
            None => Found::Nothing,
        }
    }

    /// What process `i`'s child record says, if there is one: the recorded process, verified
    /// ([`Found::Ours`]), or one that cannot be told at this moment ([`Found::Unverified`]: the
    /// record is kept). A record naming a process that is gone (or a pid given since to
    /// another) is removed: None, as with no record.
    fn by_record(&mut self, i: usize) -> Option<Found> {
        let kind = self.procs[i].kind().clone();
        let program = kind.program();
        let path = self.record_path(&kind);
        let rec = read_child_record(&path)?;
        match crate::procs::recorded(os::identity(rec.pid, program, rec.os_start)) {
            Recorded::Adopt => {
                let fresh = match kind {
                    Kind::Library => true,
                    _ => self.probe(i, rec.pid, Instant::now()).heartbeat_ms.is_some_and(|hb| {
                        wall_ms().abs_diff(hb) <= ADOPT_HEARTBEAT_WITHIN.as_millis() as u64
                    }),
                };
                let start_wall = os::start_wall(rec.pid);
                Some(Found::Ours { pid: rec.pid, os_start: rec.os_start, fresh, start_wall })
            }
            Recorded::Wait => Some(Found::Unverified(rec.pid)),
            Recorded::Forget => {
                remove_child_record(&path, rec.pid);
                None
            }
        }
    }

    /// The pid process `i`'s kind published, if that process shows it is this station's (see
    /// [`Station::unknown_check`]).
    fn evidenced_published(&mut self, i: usize, now: Instant) -> Option<u32> {
        let pid = self.published_pid(i).filter(|p| *p != 0)?;
        let c = self.unknown_check(i, pid, now);
        (c.alive_named && (c.names_this || c.fresh)).then_some(pid)
    }

    /// What shows that `pid` is this station's process `i`.
    fn unknown_check(&mut self, i: usize, pid: u32, now: Instant) -> UnknownCheck {
        let program = self.procs[i].kind().program();
        match (os::presence(pid), os::name_check(pid, program)) {
            // Gone, or another program.
            (os::Presence::Gone, _) | (_, Some(false)) => return UnknownCheck::default(),
            (os::Presence::Alive, Some(true)) => {}
            // It could not be looked at: only what it publishes counts.
            _ => return UnknownCheck { cannot_tell: true, fresh: self.shows_life(i, pid, now), ..UnknownCheck::default() },
        }
        let rt = self.runtime_dir.display().to_string();
        let kind = self.procs[i].kind();
        let names_this = os::command_line(pid).is_some_and(|args| names_this(&args, &rt, &self.settings.id, kind));
        let fresh = self.probe(i, pid, now).heartbeat_ms.is_some_and(|hb| {
            hb <= wall_ms() + 1_000 && wall_ms().saturating_sub(hb) <= ADOPT_HEARTBEAT_WITHIN.as_millis() as u64
        });
        UnknownCheck { alive_named: true, names_this, fresh, cannot_tell: false }
    }

    /// Whether `pid`, which cannot be looked at, shows by what it publishes that it is this
    /// station's process `i`, alive now ([`crate::procs::shows_life`]).
    fn shows_life(&mut self, i: usize, pid: u32, now: Instant) -> bool {
        let probe = self.probe(i, pid, now);
        let wall = wall_ms();
        let age = |ms: u64| (ms <= wall + 1_000).then(|| Duration::from_millis(wall.saturating_sub(ms)));
        let library = matches!(self.procs[i].kind(), Kind::Library);
        let last_pass = if library { aired_library::read_status(&self.settings.dir).ok().flatten().and_then(|s| age(s.last_pass_wall_ms)) } else { None };
        crate::procs::shows_life(library, probe.names_it, probe.heartbeat_ms.and_then(age), last_pass)
    }

    /// The pid process `i`'s kind published about itself, if any.
    fn published_pid(&mut self, i: usize) -> Option<u32> {
        match self.procs[i].kind().clone() {
            Kind::Library => aired_proc::read_pid_file(&self.pid_file("library")).map(|r| r.pid),
            Kind::Fallback => aired_proc::read_pid_file(&self.pid_file("fallback")).map(|r| r.pid),
            Kind::EngineA | Kind::EngineB => {
                aired_engine::read_status(&self.state_dir, self.procs[i].kind().engine_role()?).map(|s| s.pid)
            }
            Kind::Output(name) => {
                let path = ctl_path(&self.runtime_dir, &self.settings.id, &name).ok()?;
                ControlView::open(&path).map(|v| v.pid())
            }
        }
    }

    /// What process `pid` (process `i`) has published about itself.
    fn probe(&mut self, i: usize, pid: u32, now: Instant) -> Probe {
        let kind = self.procs[i].kind().clone();
        // An output's second sign of life: its playhead (see `procs::Probe::activity`).
        let mut activity = None;
        let (owner, heartbeat) = match &kind {
            Kind::Library => (aired_proc::read_pid_file(&self.pid_file("library")).map(|r| r.pid), None),
            Kind::EngineA | Kind::EngineB => match kind.engine_role().map(|r| aired_engine::try_read_status(&self.state_dir, r)) {
                Some(Ok(Some(s))) => (Some(s.pid), Some(s.heartbeat_ms)),
                // The record is there but this process could not read it just now: says
                // nothing about the engine.
                Some(Err(_)) => return Probe { unreadable: true, ..Probe::default() },
                Some(Ok(None)) | None => (None, None),
            },
            Kind::Output(name) => {
                let Ok(path) = ctl_path(&self.runtime_dir, &self.settings.id, name) else { return Probe::default() };
                let v = &mut self.views[i];
                let due = v.checked_at.is_none_or(|t| now.saturating_duration_since(t) >= VIEW_CHECK_EVERY);
                if v.ctl.is_none() || (due && !v.ctl.as_ref().is_some_and(|c| c.still_at(&path))) {
                    v.ctl = ControlView::open(&path);
                    v.checked_at = Some(now);
                } else if due {
                    v.checked_at = Some(now);
                }
                match &v.ctl {
                    Some(c) => {
                        activity = c.playhead_block();
                        (Some(c.pid()), Some(c.heartbeat_ms()))
                    }
                    None => (None, None),
                }
            }
            Kind::Fallback => {
                let Ok(path) = ring_path(&self.runtime_dir, &self.settings.id, Role::Fallback) else {
                    return Probe::default();
                };
                let v = &mut self.views[i];
                let due = v.checked_at.is_none_or(|t| now.saturating_duration_since(t) >= VIEW_CHECK_EVERY);
                if v.ring.is_none() || (due && !v.ring.as_ref().is_some_and(|r| r.still_at(&path))) {
                    v.ring = RingView::open(&path);
                    v.checked_at = Some(now);
                } else if due {
                    v.checked_at = Some(now);
                }
                match &v.ring {
                    Some(r) => (Some(r.writer_pid()), Some(r.writer_heartbeat_ms())),
                    None => (None, None),
                }
            }
        };
        if owner != Some(pid) {
            return Probe::default();
        }
        Probe { names_it: true, heartbeat_ms: heartbeat.filter(|&h| h != 0), activity, unreadable: false }
    }

    fn pid_file(&self, kind: &str) -> PathBuf {
        aired_proc::pid_file_path(&self.runtime_dir, &self.settings.id, kind)
    }

    // --- deaths and kills ----------------------------------------------------------------------

    fn died(&mut self, i: usize, now: Instant, events: &mut Vec<StationEvent>) {
        self.probes[i] = None;
        self.views[i] = Views::default();
        if self.procs[i].died(now) {
            events.push(StationEvent::CrashLoop(self.procs[i].kind().clone()));
        }
    }

    /// Asks process `i` to stop: an own child through its handle; an adopted pid only if it
    /// is still verified as ours (and never on Windows). False when nothing was sent.
    fn ask_to_stop(&mut self, i: usize) -> bool {
        let program = self.procs[i].kind().program();
        let (pid, os_start) = (self.procs[i].pid(), self.procs[i].os_start());
        match self.procs[i].child_mut() {
            Some(c) => os::ask_child_to_stop(c),
            None => match (pid, os_start) {
                (Some(pid), Some(s)) => os::ask_to_stop_if_ours(pid, program, s),
                _ => false,
            },
        }
    }

    /// Whether [`Station::kill_hard`] can act on process `i` now: an own child, or an adopted
    /// pid that is not "cannot tell" at this moment.
    fn can_kill(&mut self, i: usize) -> bool {
        let program = self.procs[i].kind().program();
        let (Some(pid), os_start) = (self.procs[i].pid(), self.procs[i].os_start()) else { return true };
        self.procs[i].child_mut().is_some() || os_start.is_none_or(|s| os::identity(pid, program, s) != os::Identity::Unknown)
    }

    /// Kills process `i` at once: an own child through its handle; an adopted pid only if it
    /// is still verified as ours. Its child record is removed once it is seen dead.
    ///
    /// Returns false, having done nothing, only for an adopted pid that exists but could not
    /// be verified at this moment ([`os::Identity::Unknown`]) or whose kill was refused: it
    /// may still be running, so the caller must not start another copy yet.
    fn kill_hard(&mut self, i: usize) -> bool {
        let kind = self.procs[i].kind().clone();
        let program = kind.program();
        let (Some(pid), os_start) = (self.procs[i].pid(), self.procs[i].os_start()) else { return true };
        let child = self.procs[i].take_child().map(|mut c| {
            let _ = c.kill();
            c
        });
        if child.is_none() {
            if let Some(s) = os_start {
                let gone_or_killed = match os::identity(pid, program, s) {
                    os::Identity::NotOurs => true,
                    os::Identity::Ours => os::kill_if_ours(pid, program, s),
                    os::Identity::Unknown => false,
                };
                if !gone_or_killed {
                    return false;
                }
            }
        }
        self.reaping.push(Reap { child, pid, program, os_start, record: self.record_path(&kind) });
        true
    }

    /// For an engine, writes the coming kill to `kills.jsonl` with the run id its status
    /// record shows now, if that record is this process's. False only when there was a kill
    /// to write and it could not be written (a full disk): the kill would then be counted as
    /// a crash of the item on air.
    fn mark_deliberate(&self, i: usize, pid: u32) -> bool {
        let Some(role) = self.procs[i].kind().engine_role() else { return true };
        match aired_engine::read_status(&self.state_dir, role).filter(|s| s.pid == pid) {
            Some(s) => aired_engine::mark_deliberate_kill(&self.state_dir, role, s.run_id).is_ok(),
            None => true,
        }
    }
}

/// Whether a command line is that of `kind` of station `station` in runtime folder
/// `runtime_dir`: each value must equal the flag's argument exactly (`wxyz` is not
/// `wxyz-hd2`, `main` is not `main2`).
fn names_this(args: &[String], runtime_dir: &str, station: &str, kind: &Kind) -> bool {
    let has = |flag: &str, value: &str| args.windows(2).any(|w| w[0] == flag && w[1] == value);
    if !(has("--runtime-dir", runtime_dir) && has("--station", station)) {
        return false;
    }
    match kind {
        Kind::Output(name) => has("--name", name),
        Kind::EngineA | Kind::EngineB => kind.engine_role().is_some_and(|r| has("--role", r)),
        Kind::Fallback => args.iter().any(|a| a == "--audio-dir"),
        Kind::Library => args.iter().any(|a| a == "watch"),
    }
}

fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn command_lines_match_only_their_own_station_and_process() {
        let rt = "/run/aired";
        let engine = |id: &str, role: &str| {
            line(&["aired-engine", "--runtime-dir", rt, "--station", id, "--role", role, "--station-dir", "/s"])
        };
        let output = |id: &str, name: &str| {
            line(&["aired-output", "--runtime-dir", rt, "--station", id, "--name", name, "--backend", "null"])
        };
        let ids = ["wxyz", "wxyz-hd2"];
        let roles = [(Kind::EngineA, "a"), (Kind::EngineB, "b")];
        let outputs = ["main", "main2"];
        for id in ids {
            for (kind, _) in &roles {
                for (other_kind, other_role) in &roles {
                    for other_id in ids {
                        let want = id == other_id && kind == other_kind;
                        assert_eq!(names_this(&engine(other_id, other_role), rt, id, kind), want, "{id} {kind} vs {other_id} {other_role}");
                    }
                }
            }
            for name in outputs {
                let kind = Kind::Output(name.into());
                for other_id in ids {
                    for other_name in outputs {
                        let want = id == other_id && name == other_name;
                        assert_eq!(names_this(&output(other_id, other_name), rt, id, &kind), want, "{id} {name} vs {other_id} {other_name}");
                    }
                }
                // An engine's command line is never an output's, nor the reverse.
                assert!(!names_this(&engine(id, "a"), rt, id, &kind));
            }
            assert!(!names_this(&output(id, "main"), rt, id, &Kind::EngineA));
        }
        // Another runtime folder (another supervisor's) never matches, nor a prefix of it.
        assert!(!names_this(&engine("wxyz", "a"), "/run/aired2", "wxyz", &Kind::EngineA));
        assert!(!names_this(&engine("wxyz", "a"), "/run", "wxyz", &Kind::EngineA));
    }
}
