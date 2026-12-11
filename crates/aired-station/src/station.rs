//! One station's set of processes: one `aired-output` per output, engines A and B, the fallback
//! player and the library watcher. [`Station::start`] adopts what is still running from an
//! earlier supervisor and starts the rest; [`Station::tick`] restarts what died and kills what
//! hung; [`Station::stop`] stops everything politely.
//!
//! What each process publishes about itself, and so how it is adopted and hang-checked:
//!
//! | process | pid from | heartbeat from |
//! |---|---|---|
//! | output | its control block | its control block |
//! | engine | `state/status-<role>.bin` | the same record |
//! | fallback | `<runtime>/<station>/fallback.pid` | its ring's writer heartbeat |
//! | library | `<runtime>/<station>/library.pid` | none: never killed for a hang |
//!
//! A heartbeat counts only while the record names the process's own pid, so a record an
//! earlier process left behind is never taken for a live one. A process is adopted when its
//! pid is alive, runs the right program, and its heartbeat moved in the last 2 s (the library:
//! alive and the right program).
//!
//! Engines: every stop or kill the supervisor makes is first written to `kills.jsonl`
//! (`aired_engine::mark_deliberate_kill`, with the run id read just before) so it is never
//! taken for a crash, except a kill for a hang, which counts against the file the engine was
//! reading.

use crate::os;
use crate::procs::{ADOPT_HEARTBEAT_WITHIN, Change, Kind, Probe, Proc, STOP_GRACE, spawn};
use crate::settings::{Settings, StationSettings};
use aired_ring::{ControlBlock, Geometry, RingReader, Role, ctl_path, ring_path};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often a process's own record (status, control block, ring, pid file) is read.
const PROBE_EVERY: Duration = Duration::from_millis(100);

/// What happened to a station's processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StationEvent {
    Started(Kind),
    /// It exited (`code` when known: an adopted process's exit code is not) or could not be
    /// started.
    Died { kind: Kind, code: Option<i32> },
    /// Its heartbeat stopped for `HANG_AFTER`; it was killed and will be started again.
    HangKilled(Kind),
    /// Its third death in a minute (see `procs::CRASH_LOOP_DEATHS`).
    CrashLoop(Kind),
    /// Found running from an earlier supervisor; not started again.
    Adopted(Kind),
}

impl StationEvent {
    pub fn kind(&self) -> &Kind {
        match self {
            StationEvent::Started(k)
            | StationEvent::HangKilled(k)
            | StationEvent::CrashLoop(k)
            | StationEvent::Adopted(k)
            | StationEvent::Died { kind: k, .. } => k,
        }
    }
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
    /// Killed children not yet reaped.
    reaping: Vec<Child>,
    /// Events from `start`, handed out by the first `tick`.
    queued: Vec<StationEvent>,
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
            procs: kinds.into_iter().map(Proc::new).collect(),
            reaping: Vec::new(),
            queued: Vec::new(),
        };
        let _ = std::fs::create_dir_all(st.runtime_dir.join(&st.settings.id));
        let now = Instant::now();
        for i in 0..st.procs.len() {
            if let Some((pid, start_wall)) = st.find_running(st.procs[i].kind()) {
                st.procs[i].adopted_pid(pid, now, start_wall);
                let kind = st.procs[i].kind().clone();
                st.queued.push(StationEvent::Adopted(kind));
            }
        }
        let mut events = Vec::new();
        for i in 0..st.procs.len() {
            if st.procs[i].due(now) {
                st.start_proc(i, now, &mut events);
            }
        }
        st.queued.extend(events);
        st
    }

    /// One look at every process: restarts what is due, reports what died, kills what hung.
    /// Never waits on a process (a killed child is reaped on later ticks); a tick reads a few
    /// small files at most every 100 ms per process.
    pub fn tick(&mut self, now: Instant) -> Vec<StationEvent> {
        let mut events = std::mem::take(&mut self.queued);
        self.reaping.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        for i in 0..self.procs.len() {
            self.procs[i].forget_old_deaths(now);
            if self.procs[i].due(now) {
                self.start_proc(i, now, &mut events);
                continue;
            }
            let Some(pid) = self.procs[i].pid() else { continue };
            let probe = match self.probes[i] {
                Some((at, p)) if now.saturating_duration_since(at) < PROBE_EVERY => p,
                _ => {
                    let p = self.probe(self.procs[i].kind(), pid);
                    self.probes[i] = Some((now, p));
                    p
                }
            };
            let program = self.procs[i].kind().program();
            let alive = |pid: u32| os::alive(pid) && os::is_program(pid, program);
            let kind = self.procs[i].kind().clone();
            match self.procs[i].look(now, alive, || probe) {
                None => {}
                Some(Change::Exited(code)) => {
                    events.push(StationEvent::Died { kind: kind.clone(), code });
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
    /// first. Nothing is restarted afterwards. Blocks for up to about 4 s.
    pub fn stop(&mut self) {
        let outputs: Vec<usize> =
            (0..self.procs.len()).filter(|&i| matches!(self.procs[i].kind(), Kind::Output(_))).collect();
        let others: Vec<usize> =
            (0..self.procs.len()).filter(|&i| !matches!(self.procs[i].kind(), Kind::Output(_))).collect();
        for group in [outputs, others] {
            self.stop_group(&group);
        }
        for c in &mut self.reaping {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.reaping.clear();
    }

    fn stop_group(&mut self, group: &[usize]) {
        let mut asked = Vec::new();
        for &i in group {
            let Some(pid) = self.procs[i].pid() else {
                self.procs[i].stopped();
                continue;
            };
            self.mark_deliberate(i, pid);
            if os::ask_to_stop(pid) {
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
        for i in asked {
            if let Some(pid) = self.procs[i].pid() {
                self.mark_deliberate(i, pid);
            }
            self.kill_hard(i);
        }
        for &i in group {
            if let Some(mut c) = self.procs[i].take_child() {
                let _ = c.wait();
            }
            self.procs[i].stopped();
        }
    }

    /// Whether process `i` has exited (a child is reaped by this).
    fn gone(&mut self, i: usize) -> bool {
        let Some(pid) = self.procs[i].pid() else { return true };
        let program = self.procs[i].kind().program();
        match self.procs[i].look(Instant::now(), |p| os::alive(p) && os::is_program(p, program), Probe::default) {
            Some(Change::Exited(_)) => true,
            _ => !os::alive(pid),
        }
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
        match spawn(&program, &self.args(&kind), &log) {
            Ok(child) => {
                self.procs[i].started(child, now);
                events.push(StationEvent::Started(kind));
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

    /// A running copy of `kind` an earlier supervisor left: its pid and, if known, when it
    /// started.
    fn find_running(&self, kind: &Kind) -> Option<(u32, Option<SystemTime>)> {
        let program = kind.program();
        let live = |pid: u32| pid != 0 && os::alive(pid) && os::is_program(pid, program);
        let fresh = |hb: u64| hb != 0 && wall_ms().abs_diff(hb) <= ADOPT_HEARTBEAT_WITHIN.as_millis() as u64;
        match kind {
            Kind::Library => {
                let rec = aired_proc::read_pid_file(&self.pid_file("library"))?;
                live(rec.pid).then(|| (rec.pid, Some(UNIX_EPOCH + Duration::from_millis(rec.start_wall_ms))))
            }
            Kind::Fallback => {
                let rec = aired_proc::read_pid_file(&self.pid_file("fallback"))?;
                let ring = self.fallback_ring()?;
                (live(rec.pid) && ring.writer_pid() == rec.pid && fresh(ring.writer_heartbeat_ms()))
                    .then(|| (rec.pid, Some(UNIX_EPOCH + Duration::from_millis(rec.start_wall_ms))))
            }
            _ => {
                let (pid, hb) = self.record(kind)?;
                (live(pid) && fresh(hb)).then_some((pid, None))
            }
        }
    }

    /// What process `pid` of `kind` has published about itself.
    fn probe(&self, kind: &Kind, pid: u32) -> Probe {
        let (owner, heartbeat) = match kind {
            Kind::Library => {
                let named = aired_proc::read_pid_file(&self.pid_file("library")).map(|r| r.pid);
                (named, None)
            }
            Kind::Fallback => match self.fallback_ring() {
                Some(r) => (Some(r.writer_pid()), Some(r.writer_heartbeat_ms())),
                None => (None, None),
            },
            _ => match self.record(kind) {
                Some((p, hb)) => (Some(p), Some(hb)),
                None => (None, None),
            },
        };
        if owner != Some(pid) {
            return Probe::default();
        }
        Probe { names_it: true, heartbeat_ms: heartbeat.filter(|&h| h != 0) }
    }

    /// (pid, heartbeat) from an engine's status record or an output's control block.
    fn record(&self, kind: &Kind) -> Option<(u32, u64)> {
        match kind {
            Kind::Output(name) => {
                let path = ctl_path(&self.runtime_dir, &self.settings.id, name).ok()?;
                let ctl = ControlBlock::open_existing(&path).ok()?;
                Some((ctl.pid(), ctl.heartbeat_ms()))
            }
            Kind::EngineA | Kind::EngineB => {
                let s = aired_engine::read_status(&self.state_dir, kind.engine_role()?)?;
                Some((s.pid, s.heartbeat_ms))
            }
            Kind::Fallback | Kind::Library => None,
        }
    }

    fn fallback_ring(&self) -> Option<RingReader> {
        let path = ring_path(&self.runtime_dir, &self.settings.id, Role::Fallback).ok()?;
        RingReader::open_existing(&path, Geometry::program(48_000)).ok()
    }

    fn pid_file(&self, kind: &str) -> PathBuf {
        aired_proc::pid_file_path(&self.runtime_dir, &self.settings.id, kind)
    }

    // --- deaths and kills ----------------------------------------------------------------------

    fn died(&mut self, i: usize, now: Instant, events: &mut Vec<StationEvent>) {
        self.probes[i] = None;
        if self.procs[i].died(now) {
            events.push(StationEvent::CrashLoop(self.procs[i].kind().clone()));
        }
    }

    /// Kills process `i` at once. An own child is killed through its handle and reaped later;
    /// an adopted pid only if it still runs the right program.
    fn kill_hard(&mut self, i: usize) {
        let pid = self.procs[i].pid();
        if let Some(mut c) = self.procs[i].take_child() {
            let _ = c.kill();
            self.reaping.push(c);
        } else if let Some(pid) = pid {
            if os::is_program(pid, self.procs[i].kind().program()) {
                let _ = os::kill_hard(pid);
            }
        }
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
