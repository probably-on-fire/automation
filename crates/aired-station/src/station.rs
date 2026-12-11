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
//! itself (output: control file; engine: status record; fallback and library: pid file) that
//! is alive and names the right program cannot be verified: it is never adopted or signalled,
//! it is reported once (`Unknown`), and nothing of that kind is started until it is gone,
//! because a second output on one device or a second engine of one role is worse than
//! waiting.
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
//! is timed afresh from that tick: a period it did not watch is never judged.
//!
//! **Kills.** Own children are killed and stopped through their `Child`. Every signal to an
//! adopted pid goes through [`os::is_ours`] immediately before it. Engines: every stop or kill
//! the supervisor makes is first written to `kills.jsonl` (`aired_engine::mark_deliberate_kill`,
//! with the run id read just before) so it is never taken for a crash, except a kill for a
//! hang, which counts against the file the engine was reading.

use crate::os;
use crate::procs::{
    ADOPT_HEARTBEAT_WITHIN, Change, Kind, Probe, Proc, ProcState, STOP_GRACE, child_record_path, read_child_record,
    remove_child_record, spawn, write_child_record,
};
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
    /// an earlier one) started; it is left alone and nothing of this kind is started until it
    /// is gone.
    Unknown { kind: Kind, pid: u32 },
}

impl StationEvent {
    pub fn kind(&self) -> &Kind {
        match self {
            StationEvent::HangKilled(k)
            | StationEvent::CrashLoop(k)
            | StationEvent::Started { kind: k, .. }
            | StationEvent::Adopted { kind: k, .. }
            | StationEvent::Unknown { kind: k, .. }
            | StationEvent::Died { kind: k, .. } => k,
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
            None => self.os_start.is_none_or(|s| !os::is_ours(self.pid, self.program, s)),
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
        };
        let _ = std::fs::create_dir_all(st.runtime_dir.join(&st.settings.id));
        let now = Instant::now();
        let mut events = Vec::new();
        for i in 0..st.procs.len() {
            let kind = st.procs[i].kind().clone();
            match st.find_running(i) {
                Found::Ours { pid, os_start, fresh, start_wall } => {
                    st.procs[i].adopt(pid, os_start, now, fresh, start_wall);
                    events.push(StationEvent::Adopted { kind, pid });
                }
                Found::Unknown(pid) => {
                    st.procs[i].wait_for_unknown(pid);
                    events.push(StationEvent::Unknown { kind, pid });
                }
                Found::Nothing => {}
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
        if self.last_tick.is_some_and(|t| now.saturating_duration_since(t) > WATCH_GAP) {
            for p in &mut self.procs {
                p.rebase(now);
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
            if self.procs[i].state() == ProcState::WaitingForUnknown {
                let program = self.procs[i].kind().program();
                if self.procs[i].unknown_pid().is_none_or(|p| !(os::alive(p) && os::name_is(p, program))) {
                    self.procs[i].unknown_gone();
                }
            }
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
            let still_ours = |pid: u32| os_start.is_some_and(|s| os::is_ours(pid, program, s));
            let kind = self.procs[i].kind().clone();
            match self.procs[i].look(now, still_ours, || probe) {
                None => {}
                Some(Change::Exited(code)) => {
                    remove_child_record(&self.record_path(&kind), pid);
                    events.push(StationEvent::Died { kind, code });
                    self.died(i, now, &mut events);
                }
                Some(Change::Hung) => {
                    // Not marked deliberate: a hung engine's kill counts against its file.
                    self.kill_hard(i);
                    events.push(StationEvent::HangKilled(kind));
                    self.died(i, now, &mut events);
                }
            }
        }
        events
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
            self.mark_deliberate(i, pid);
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
                        self.mark_deliberate(i, pid);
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
        let still_ours = |pid: u32| os_start.is_some_and(|s| os::is_ours(pid, program, s));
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
        match spawn(&program, &self.args(&kind), &log) {
            Ok(child) => {
                let pid = child.id();
                // Read at once, while the child cannot have been reaped: an own unreaped child's
                // pid cannot have been reused.
                let os_start = os::start_time(pid);
                if let Some(s) = os_start {
                    let _ = write_child_record(&self.record_path(&kind), pid, s);
                }
                self.procs[i].started(child, os_start, now);
                events.push(StationEvent::Started { kind, pid });
            }
            Err(e) => {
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
        let kind = self.procs[i].kind().clone();
        let program = kind.program();
        let path = self.record_path(&kind);
        if let Some(rec) = read_child_record(&path) {
            if os::is_ours(rec.pid, program, rec.os_start) {
                let fresh = match kind {
                    Kind::Library => true,
                    _ => self.probe(i, rec.pid, Instant::now()).heartbeat_ms.is_some_and(|hb| {
                        wall_ms().abs_diff(hb) <= ADOPT_HEARTBEAT_WITHIN.as_millis() as u64
                    }),
                };
                let start_wall = os::start_wall(rec.pid);
                return Found::Ours { pid: rec.pid, os_start: rec.os_start, fresh, start_wall };
            }
            // Names a process that is gone (or a pid given since to another).
            remove_child_record(&path, rec.pid);
        }
        match self.published_pid(i) {
            Some(pid) if pid != 0 && os::alive(pid) && os::name_is(pid, program) => Found::Unknown(pid),
            _ => Found::Nothing,
        }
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
        let (owner, heartbeat) = match &kind {
            Kind::Library => (aired_proc::read_pid_file(&self.pid_file("library")).map(|r| r.pid), None),
            Kind::EngineA | Kind::EngineB => match kind.engine_role().and_then(|r| aired_engine::read_status(&self.state_dir, r)) {
                Some(s) => (Some(s.pid), Some(s.heartbeat_ms)),
                None => (None, None),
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
                    Some(c) => (Some(c.pid()), Some(c.heartbeat_ms())),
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
        Probe { names_it: true, heartbeat_ms: heartbeat.filter(|&h| h != 0) }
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

    /// Kills process `i` at once: an own child through its handle; an adopted pid only if it
    /// is still verified as ours. Its child record is removed once it is seen dead.
    fn kill_hard(&mut self, i: usize) {
        let kind = self.procs[i].kind().clone();
        let program = kind.program();
        let (Some(pid), os_start) = (self.procs[i].pid(), self.procs[i].os_start()) else { return };
        let child = self.procs[i].take_child().map(|mut c| {
            let _ = c.kill();
            c
        });
        if child.is_none() {
            if let Some(s) = os_start {
                os::kill_if_ours(pid, program, s);
            }
        }
        self.reaping.push(Reap { child, pid, program, os_start, record: self.record_path(&kind) });
    }

    /// For an engine, writes the coming kill to `kills.jsonl` with the run id its status
    /// record shows now, if that record is this process's.
    fn mark_deliberate(&self, i: usize, pid: u32) {
        let Some(role) = self.procs[i].kind().engine_role() else { return };
        if let Some(s) = aired_engine::read_status(&self.state_dir, role).filter(|s| s.pid == pid) {
            let _ = aired_engine::mark_deliberate_kill(&self.state_dir, role, s.run_id);
        }
    }
}

fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
