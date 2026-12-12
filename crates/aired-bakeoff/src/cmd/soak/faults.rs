//! Carrying out the soak's timetable: each [`Fault`] on the running stations, what it sets
//! going for later (a thaw, a resume, a new supervisor, the end of a load), and the handing in
//! of each day's log.
//!
//! Processes are killed and frozen through the station run's [`Rig`], which signals only Aired
//! programs this run started. Commands go through the control API as a person's would.

use super::schedule::{Fault, INVALID_LOG_FOR, Planned, SUPERVISOR_DOWN};
use super::{SoakArgs, SoakPlan};
use crate::cmd::station::rig::{Api, Rig, wall_ns};
use crate::cmd::station::timetable::play_now_candidate;
use crate::cmd::station::{date_text, frame_at, plan};
use aired_bakeoff::load::{self, CpuLoad, DiskLoad};
use aired_log::{Kind, Log, Timing};
use aired_output::{Source, read_taps};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use time::OffsetDateTime;

/// A log handed in this long before it is due, when a missing-log fault holds it back.
const HELD_UNTIL_BEFORE_DUE: Duration = Duration::from_secs(600);
/// A damaged or missing file is put in the log for a song this far ahead (from, to).
const EDIT_AHEAD: (Duration, Duration) = (Duration::from_secs(240), Duration::from_secs(1800));
/// The ballast file of a disk-full fault, in the run folder (removed after the fault, and at
/// the next start if a killed run left it).
pub const BALLAST: &str = "aired-soak-ballast.bin";
/// A disk-full fault writes at most this many GiB unless `--disk-fill-max-gib` says otherwise.
pub const DISK_FILL_DEFAULT_GIB: u64 = 2;
/// ... and never leaves less than this free.
pub const KEEP_FREE_BYTES: u64 = 20 << 30;
/// Load faults: busy threads (at the lowest priority) and disk-load MB, unless the
/// `AIRED_LOAD_*` variables say otherwise (never more on the build server).
pub const CPU_THREADS_DEFAULT: usize = 4;
pub const DISK_MB_DEFAULT: u64 = 64;

/// One station of the soak.
pub struct SoakStation {
    pub id: String,
    pub dir: PathBuf,
    pub plan: SoakPlan,
    /// The output's test clock file (None: the real clock is stepped).
    pub clock_file: Option<PathBuf>,
}

/// One day's log of one station, and when it is (or was) handed in.
pub struct Delivery {
    pub station: usize,
    pub log: Log,
    pub due_ns: u64,
    /// Held back by a missing-log fault: the local hour left out of it.
    pub held: Option<u8>,
    pub delivered_ns: Option<u64>,
}

/// What a fault came to.
pub enum Outcome {
    Done(Value),
    /// Not carried out, and why (said in the results).
    Skipped(String),
    /// Begun; its verdict is written into this step when it ends (a disk-full fault is
    /// judged by whether the library reported a full disk).
    Pending(Value),
}

/// The plain reason a disk-full fault is skipped when it could not make the library see a
/// full disk.
pub const DISK_FULL_NOT_REACHED: &str = "disk full not reached (cap leaves 20 GiB free)";

/// How a disk-full fault is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskFullBy {
    /// The library's test flag ([`PRETEND_DISK_FULL_FLAG`]), through the settings.
    Pretend,
    /// A ballast file (`--allow-disk-fill`, never on the build server).
    Ballast,
    /// Neither: the fault is skipped.
    Nothing,
}

/// A disk-full fault under way on one station.
struct DiskFullWatch {
    station: usize,
    since_ns: u64,
    by: DiskFullBy,
    /// The library's status said so during the fault.
    seen: bool,
}

/// Something a fault set going, to be done later.
enum Later {
    Thaw(u32),
    StartSupervisor,
    Resume(usize),
    DeleteInvalidLog(PathBuf),
    EndCpuLoad,
    EndDiskLoad,
    /// Ends a disk-full fault: removes the pretend file or the ballast and judges it.
    EndDiskFull(usize, Option<PathBuf>),
}

impl Later {
    fn name(&self) -> &'static str {
        match self {
            Later::Thaw(_) => "thaw",
            Later::StartSupervisor => "start-supervisor",
            Later::Resume(_) => "resume",
            Later::DeleteInvalidLog(_) => "delete-invalid-log",
            Later::EndCpuLoad => "end-cpu-load",
            Later::EndDiskLoad => "end-disk-load",
            Later::EndDiskFull(..) => "end-disk-full",
        }
    }
}

/// The running soak.
pub struct Soak {
    pub rig: Rig,
    pub stations: Vec<SoakStation>,
    pub deliveries: Vec<Delivery>,
    /// Every step done, in order, as written to the results.
    pub steps: Vec<Value>,
    api: Option<Api>,
    later: Vec<(Instant, Later)>,
    cpu: Option<CpuLoad>,
    disk: Option<DiskLoad>,
    root: PathBuf,
    /// The most a disk-full fault may write (None: no `--allow-disk-fill`, the fault is
    /// skipped).
    disk_fill_cap: Option<u64>,
    /// How a disk-full fault is made on this run.
    pub disk_full_by: DiskFullBy,
    disk_full: Vec<DiskFullWatch>,
    /// Busy threads and disk-load MB of the load faults.
    loads: (usize, u64),
    pub clock: MachineClock,
    seed: u64,
    pub requests: u64,
    pub edits: u64,
    /// The hourly results file every step is written to as it happens.
    pub journal: Option<super::results::Journal>,
    /// The processes' samples (memory, open files), each minute.
    pub samples: Vec<super::checks::Sample>,
    /// The results file could not be written: the run stops (what it proves from then on
    /// would be lost).
    pub journal_error: Option<String>,
}

impl Soak {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        rig: Rig,
        stations: Vec<SoakStation>,
        deliveries: Vec<Delivery>,
        args: &SoakArgs,
        root: &Path,
        results: &Path,
        loads: (usize, u64),
        disk_full_by: DiskFullBy,
    ) -> Soak {
        let clock = MachineClock {
            offset_ms: 0,
            files: stations.iter().filter_map(|s| s.clock_file.clone()).collect(),
            real: args.allow_clock_steps.then_some(step_system_clock as fn(i64) -> Result<(), String>),
            record: args.allow_clock_steps.then(|| results.join(CLOCK_RECORD)),
        };
        Soak {
            rig,
            stations,
            deliveries,
            steps: Vec::new(),
            api: None,
            later: Vec::new(),
            cpu: None,
            disk: None,
            root: root.to_path_buf(),
            disk_fill_cap: args.allow_disk_fill.is_some().then(|| args.disk_fill_max_gib.saturating_mul(1 << 30)),
            disk_full_by,
            disk_full: Vec::new(),
            loads,
            clock,
            seed: args.seed(),
            requests: 0,
            edits: 0,
            journal: None,
            samples: Vec::new(),
            journal_error: None,
        }
    }

    /// Whether every station's output has played an engine block.
    pub fn all_playing(&self) -> bool {
        self.stations.iter().all(|st| {
            let Ok(tap) = aired_ring::tap_path(&self.rig.rt, &st.id, "main") else { return false };
            read_taps(&std::fs::read(tap).unwrap_or_default()).iter().any(|r| matches!(r.source, Source::EngineA | Source::EngineB))
        })
    }

    fn after(&mut self, d: Duration, what: Later) {
        self.later.push((Instant::now() + d, what));
    }

    /// Sends `command` (with `extra` fields) to station `i` through the control API.
    fn command(&mut self, i: usize, command: &str, extra: Value) -> Result<Value, String> {
        if self.api.is_none() {
            self.api = Some(Api::of(&self.rig.rt, Duration::from_secs(15))?);
        }
        let api = self.api.as_ref().ok_or("no control API")?;
        self.requests += 1;
        let mut body = json!({ "command": command, "who": "soak", "reason": format!("soak: {command}"), "request_id": format!("soak-{}", self.requests) });
        if let (Some(b), Some(x)) = (body.as_object_mut(), extra.as_object()) {
            b.extend(x.clone());
        }
        let answer = api.command(&self.stations[i].id, &body)?;
        if answer.status != 200 {
            return Err(format!("{command} answered {}: {}", answer.status, answer.body));
        }
        Ok(json!({ "request": body, "answer": answer.body, "sent_wall_ns": answer.sent_ns, "answered_wall_ns": answer.answered_ns }))
    }

    /// Carries out `p`.
    pub fn carry_out(&mut self, p: &Planned) -> Result<Outcome, String> {
        let i = p.station;
        let id = self.stations[i].id.clone();
        let done = |v: Value| Ok(Outcome::Done(v));
        match &p.fault {
            Fault::KillEngine(r) => done(json!({ "pid": self.rig.kill(&id, r.kind())? })),
            Fault::FreezeEngine(r, d) => {
                let pid = self.rig.freeze(&id, r.kind())?;
                self.after(*d, Later::Thaw(pid));
                done(json!({ "pid": pid }))
            }
            Fault::KillBothEngines => {
                let a = self.rig.kill(&id, "engine-a")?;
                let b = self.rig.kill(&id, "engine-b")?;
                done(json!({ "pids": [a, b] }))
            }
            Fault::KillOutput => done(json!({ "pid": self.rig.kill(&id, "output-main")? })),
            Fault::FreezeOutput(d) => {
                let pid = self.rig.freeze(&id, "output-main")?;
                self.after(*d, Later::Thaw(pid));
                done(json!({ "pid": pid }))
            }
            Fault::KillFallback => done(json!({ "pid": self.rig.kill(&id, "fallback")? })),
            Fault::KillLibrary => done(json!({ "pid": self.rig.kill(&id, "library")? })),
            Fault::KillSupervisor => {
                let at = self.rig.kill_supervisor(self.rig.current())?;
                self.api = None;
                let _ = std::fs::remove_file(self.rig.rt.join("api-port"));
                self.after(SUPERVISOR_DOWN, Later::StartSupervisor);
                done(json!({ "killed_wall_ns": at, "down_ms": SUPERVISOR_DOWN.as_millis() as u64 }))
            }
            Fault::FreezeSupervisor(d) => {
                let pid = self.rig.freeze_supervisor(self.rig.current())?;
                self.after(*d, Later::Thaw(pid));
                done(json!({ "pid": pid }))
            }
            Fault::CorruptFileInLog => {
                self.edits += 1;
                let rel = format!("damaged/damaged-{}.wav", self.edits);
                let path = self.stations[i].dir.join("audio").join(&rel);
                if let Some(d) = path.parent() {
                    std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
                }
                // A WAV header and then nothing that decodes.
                let mut bytes = b"RIFF\x24\x10\x00\x00WAVEfmt ".to_vec();
                bytes.extend((0..4096u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8));
                std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
                self.edit_log(i, &rel)
            }
            Fault::MissingFileInLog => {
                self.edits += 1;
                let rel = format!("missing/not-there-{}.wav", self.edits);
                self.edit_log(i, &rel)
            }
            Fault::MissingLog => Ok(self.hold_back(i)),
            Fault::InvalidLogDropped => {
                let st = &self.stations[i];
                let date = date_text(st.plan.first_date + time::Duration::days(20));
                let text = format!("{{\"aired_log\": 1, \"station\": \"{id}\", \"date\": \"{date}\", \"items\": [{{\"id\": \"broken\"");
                let tmp = st.dir.join(".invalid.json");
                let file = st.dir.join("logs").join(format!("{date}.json"));
                std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
                std::fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
                self.after(INVALID_LOG_FOR, Later::DeleteInvalidLog(file.clone()));
                done(json!({ "file": file }))
            }
            Fault::DiskFull(d) => self.disk_full(i, *d),
            Fault::ClockStep(ms) => {
                self.clock.step(*ms)?;
                done(json!({ "machine_offset_ms": self.clock.offset_ms, "real_clock": self.clock.real.is_some() }))
            }
            Fault::CpuLoad(d) => {
                let l = load::cpu_with(self.loads.0, true);
                let threads = l.threads();
                self.cpu = Some(l);
                self.after(*d, Later::EndCpuLoad);
                done(json!({ "threads": threads }))
            }
            Fault::DiskLoad(d) => {
                let dir = self.root.join("disk-load");
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let l = load::disk_with(&dir, self.loads.1).map_err(|e| format!("disk load: {e}"))?;
                let mb = l.mb();
                self.disk = Some(l);
                self.after(*d, Later::EndDiskLoad);
                done(json!({ "mb": mb }))
            }
            Fault::Skip => done(self.command(i, "skip", json!({}))?),
            Fault::StopAndResume(d) => {
                let v = self.command(i, "stop", json!({}))?;
                self.after(*d, Later::Resume(i));
                done(v)
            }
            Fault::PlayNow => {
                let (item_id, log_date, start_frame) = play_now_candidate(&self.stations[i].dir, frame_at(wall_ns()))?;
                let mut v = self.command(i, "play_now", json!({ "item_id": item_id, "log_date": date_text(log_date) }))?;
                v["scheduled_block"] = json!(start_frame / 480);
                done(v)
            }
            Fault::ReloadLog => done(self.command(i, "reload_log", json!({}))?),
            Fault::AssistantAskAllowed | Fault::AssistantAskUnanswered | Fault::McpKilledMidCall => {
                Ok(Outcome::Skipped("the assistant's faults are wired to the control API in task H3, once the access levels and aired-mcp are merged in".into()))
            }
        }
    }

    /// Starts a disk-full fault on station `i` for `d`: the library is told to pretend its disk
    /// is full (its test flag), or (`--allow-disk-fill`, off the build server) a ballast file
    /// is written. Either way a new audio file is dropped in, for the library to refuse. The
    /// fault counts as done only if the library then reports a full disk (see
    /// [`Soak::end_disk_full`]).
    fn disk_full(&mut self, i: usize, d: Duration) -> Result<Outcome, String> {
        let since_ns = wall_ns();
        let (file, detail) = match (self.disk_full_by, self.disk_fill_cap) {
            (DiskFullBy::Pretend, _) => {
                let f = pretend_file(&self.root, &self.stations[i].id);
                std::fs::write(&f, b"soak: pretend the disk is full\n").map_err(|e| format!("{}: {e}", f.display()))?;
                (Some(f.clone()), json!({ "by": "library test flag", "file": f }))
            }
            (DiskFullBy::Ballast, Some(cap)) => {
                let free = aired_library::free_bytes(&self.root).map_err(|e| format!("free space of {}: {e}", self.root.display()))?;
                let bytes = disk_fill_bytes(free, cap);
                if bytes == 0 {
                    return Ok(Outcome::Skipped(DISK_FULL_NOT_REACHED.into()));
                }
                let path = self.root.join(BALLAST);
                fill(&path, bytes)?;
                (Some(path.clone()), json!({ "by": "ballast", "ballast": path, "bytes": bytes, "free_before": free }))
            }
            _ => return Ok(Outcome::Skipped(format!("{DISK_FULL_NOT_REACHED}; the library has no {PRETEND_DISK_FULL_FLAG} flag"))),
        };
        // Something new for the library to take in, which it must refuse.
        self.edits += 1;
        let probe = self.stations[i].dir.join("audio").join("disk-full").join(format!("probe-{}.wav", self.edits));
        if let Some(p) = probe.parent() {
            std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        plan::write(&probe, &aired_media::tone(48_000, 2, plan::shape(2_000, 660.0)))?;
        self.disk_full.push(DiskFullWatch { station: i, since_ns, by: self.disk_full_by, seen: false });
        self.after(d, Later::EndDiskFull(i, file));
        Ok(Outcome::Pending(detail))
    }

    /// Looks at the library's status of each station with a disk-full fault under way.
    fn watch_disk_full(&mut self) {
        for w in &mut self.disk_full {
            if !w.seen {
                let text = std::fs::read_to_string(aired_library::status_path(&self.stations[w.station].dir)).ok();
                w.seen = disk_full_reported(text.as_deref(), &[]);
            }
        }
    }

    /// Ends station `i`'s disk-full fault: removes `file` and writes the verdict into the
    /// fault's step: done if the library reported a full disk (its status, or a `disk-low`
    /// alarm since the fault began); otherwise failed when the library was told to pretend,
    /// and skipped ([`DISK_FULL_NOT_REACHED`]) for a ballast.
    fn end_disk_full(&mut self, i: usize, file: Option<PathBuf>) -> Result<Value, String> {
        self.watch_disk_full();
        let removed = file.as_ref().map(|f| std::fs::remove_file(f).map_err(|e| format!("{}: {e}", f.display())));
        let Some(k) = self.disk_full.iter().position(|w| w.station == i) else { return Err("no disk-full fault under way".into()) };
        let w = self.disk_full.remove(k);
        let alarms: Vec<Value> = aired_bakeoff::procs::read_events(self.stations[i].dir.join("state").join("alarms.jsonl"))
            .into_iter()
            .filter(|l| alarm_line_ns(l) >= w.since_ns)
            .collect();
        let reported = w.seen || disk_full_reported(None, &alarms);
        let (result, detail) = match (reported, w.by) {
            (true, _) => ("done", json!({ "library_reported_disk_full": true })),
            (false, DiskFullBy::Pretend) => ("failed", json!("the library was told its disk is full and did not report it")),
            (false, _) => ("skipped", json!(DISK_FULL_NOT_REACHED)),
        };
        let id = self.stations[i].id.clone();
        if let Some(step) = self.steps.iter_mut().rev().find(|s| s["step"] == "disk-full" && s["station"] == id.as_str() && s["result"] == "pending") {
            step["result"] = json!(result);
            step["started"] = step["detail"].take();
            step["detail"] = detail.clone();
            let n = step["n"].clone();
            if let Some(j) = &self.journal {
                if let Err(e) = j.append("verdict", json!({ "n": n, "result": result, "detail": detail })) {
                    eprintln!("aired-bakeoff soak: {e}");
                    self.journal_error.get_or_insert(e);
                }
            }
        }
        if let Some(Err(e)) = removed {
            return Err(e);
        }
        Ok(json!({ "file": file, "verdict": result, "detail": detail }))
    }

    /// A new version of a delivered log of station `i`, a song between 4 and 30 minutes ahead
    /// now naming `rel` (under `audio/`), dropped in the log folder for the supervisor to
    /// publish.
    fn edit_log(&mut self, i: usize, rel: &str) -> Result<Outcome, String> {
        let now = OffsetDateTime::from_unix_timestamp_nanos(i128::from(wall_ns())).map_err(|e| e.to_string())?;
        let (from, to) = (now + EDIT_AHEAD.0, now + EDIT_AHEAD.1);
        let found = self.deliveries.iter_mut().filter(|d| d.station == i && d.delivered_ns.is_some()).find_map(|d| {
            let n = d.log.items.iter().position(|it| it.kind == Kind::Song && it.timing == Timing::None && it.time >= from && it.time < to)?;
            Some((d, n))
        });
        let Some((d, n)) = found else {
            return Ok(Outcome::Skipped("no song of a delivered log between 4 and 30 minutes ahead".into()));
        };
        let item = &mut d.log.items[n];
        let was = item.audio.replace(rel.to_owned());
        item.title = Some(rel.to_owned());
        let item_ns = u64::try_from(item.time.unix_timestamp_nanos()).unwrap_or(0);
        let detail = json!({ "date": d.log.date.to_string(), "item_id": item.id, "time": item.time.to_string(), "item_ns": item_ns, "was": was, "now": rel });
        plan::drop_log(&self.stations[i].dir, &d.log)?;
        Ok(Outcome::Done(detail))
    }

    /// Holds back station `i`'s next log not yet handed in until 10 minutes before it is due,
    /// and leaves one hour out of it.
    fn hold_back(&mut self, i: usize) -> Outcome {
        let hour = 6 + ((self.seed + i as u64) % 12) as u8;
        let Some(d) = self.deliveries.iter_mut().find(|d| d.station == i && d.delivered_ns.is_none() && d.held.is_none()) else {
            return Outcome::Skipped("every log of the run is already handed in or held back".into());
        };
        let first_ns = d.log.items.first().map_or(0, |it| u64::try_from(it.time.unix_timestamp_nanos()).unwrap_or(0));
        d.due_ns = first_ns.saturating_sub(HELD_UNTIL_BEFORE_DUE.as_nanos() as u64);
        d.held = Some(hour);
        let before = d.log.items.len();
        let ns = |t: OffsetDateTime| u64::try_from(t.unix_timestamp_nanos()).unwrap_or(0);
        let missing: Vec<u64> = d.log.items.iter().filter(|it| it.hour == Some(hour)).map(|it| ns(it.time)).collect();
        d.log.items.retain(|it| it.hour != Some(hour));
        Outcome::Done(json!({
            "date": d.log.date.to_string(), "handed_in_wall_ns": d.due_ns, "missing_hour": hour, "items_left_out": before - d.log.items.len(),
            "missing_from_ns": missing.iter().min(), "missing_to_ns": missing.iter().max().map(|m| m + 3_600_000_000_000),
        }))
    }

    /// Hands in every log that is due (dropped in the station's log folder).
    pub fn deliver_due(&mut self, play_ns: u64) {
        let now = wall_ns();
        for k in 0..self.deliveries.len() {
            let d = &self.deliveries[k];
            if d.delivered_ns.is_some() || d.due_ns > now {
                continue;
            }
            let st = &self.stations[d.station];
            let res = plan::drop_log(&st.dir, &d.log).map(|()| json!({ "date": d.log.date.to_string(), "held_back": d.held.is_some() }));
            let station = st.id.clone();
            self.deliveries[k].delivered_ns = Some(now);
            self.record("deliver-log", &station, now, play_ns, res);
        }
    }

    /// Does what faults set going: what is due, or (`all`) everything still pending.
    pub fn follow_ups(&mut self, all: bool, play_ns: u64) {
        self.watch_disk_full();
        let now = Instant::now();
        let (due, keep): (Vec<_>, Vec<_>) = self.later.drain(..).partition(|(at, _)| all || *at <= now);
        self.later = keep;
        for (_, what) in due {
            let at = wall_ns();
            let name = what.name();
            let (station, res) = self.follow_up(what);
            self.record(name, &station, at, play_ns, res);
        }
    }

    fn follow_up(&mut self, what: Later) -> (String, Result<Value, String>) {
        match what {
            Later::Thaw(pid) => {
                self.rig.thaw(pid);
                (String::new(), Ok(json!({ "pid": pid })))
            }
            Later::StartSupervisor => (String::new(), self.rig.start_supervisor().map(|n| json!({ "supervisor": n }))),
            Later::Resume(i) => (self.stations[i].id.clone(), self.command(i, "resume", json!({}))),
            Later::DeleteInvalidLog(f) => (String::new(), std::fs::remove_file(&f).map(|()| json!({ "file": f })).map_err(|e| format!("{}: {e}", f.display()))),
            Later::EndCpuLoad => (String::new(), Ok(json!({ "threads": self.cpu.take().map(|l| l.threads()) }))),
            Later::EndDiskLoad => {
                let l = self.disk.take();
                (String::new(), Ok(json!({ "passes": l.as_ref().map(DiskLoad::passes), "error": l.as_ref().and_then(DiskLoad::error) })))
            }
            Later::EndDiskFull(i, f) => (self.stations[i].id.clone(), self.end_disk_full(i, f)),
        }
    }

    fn record(&mut self, what: &str, station: &str, at_ns: u64, play_ns: u64, res: Result<Value, String>) {
        let (result, detail) = match res {
            Ok(v) => ("done", v),
            Err(e) => ("failed", json!(e)),
        };
        println!("aired-bakeoff soak: +{:.0} s {what} {station}: {result} {detail}", at_ns.saturating_sub(play_ns) as f64 / 1e9);
        self.push_step(json!({ "at_s": at_ns.saturating_sub(play_ns) as f64 / 1e9, "wall_ns": at_ns, "station": station, "step": what, "result": result, "detail": detail }));
    }

    /// Adds a step (numbered `n`) and writes it to the results file at once.
    pub fn push_step(&mut self, mut v: Value) {
        v["n"] = json!(self.steps.len());
        if let Some(j) = &self.journal {
            if let Err(e) = j.append("step", v.clone()) {
                eprintln!("aired-bakeoff soak: {e}");
                self.journal_error.get_or_insert(e);
            }
        }
        self.steps.push(v);
    }
}

impl Soak {
    /// Puts right what a killed harness left (see [`repairs`]); each written as a step marked
    /// `"repair": true`. Thaws are done earlier, by the rig that stops the old supervisor:
    /// `thawed` says how they went. Call it once the stations play again.
    pub fn repair(&mut self, repairs: &[Repair], thawed: &[(u32, bool)], play_ns: u64) {
        for r in repairs {
            let at = wall_ns();
            let (name, station, res) = match r {
                Repair::Thaw(pid, program) => {
                    let ok = thawed.iter().any(|t| t.0 == *pid && t.1);
                    ("thaw", String::new(), Ok(json!({ "pid": pid, "program": program, "was_still_ours": ok })))
                }
                Repair::Resume(id) => {
                    let i = self.stations.iter().position(|s| s.id == *id);
                    ("resume", id.clone(), i.map_or_else(|| Err(format!("no station {id}")), |i| self.command(i, "resume", json!({}))))
                }
                Repair::DeleteInvalidLog(f) => (
                    "delete-invalid-log",
                    String::new(),
                    match std::fs::remove_file(f) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", f.display())),
                        _ => Ok(json!({ "file": f })),
                    },
                ),
                Repair::EndDiskFull { n, station, file, since_ns } => ("end-disk-full", station.clone(), self.end_disk_full_after_resume(*n, station, file.as_deref(), *since_ns)),
            };
            let (result, detail) = match res {
                Ok(v) => ("done", v),
                Err(e) => ("failed", json!(e)),
            };
            println!("aired-bakeoff soak: put right after the earlier harness: {name} {station}: {result} {detail}");
            self.push_step(json!({
                "at_s": at.saturating_sub(play_ns) as f64 / 1e9, "wall_ns": at, "station": station, "step": name,
                "result": result, "detail": detail, "repair": true,
            }));
        }
    }

    /// Ends a disk-full fault the earlier harness never ended: its file removed, its verdict
    /// written (done if the library said its disk was full since; skipped otherwise: the
    /// harness was away when it should have been judged).
    fn end_disk_full_after_resume(&mut self, n: u64, station: &str, file: Option<&Path>, since_ns: u64) -> Result<Value, String> {
        if let Some(f) = file {
            if let Err(e) = std::fs::remove_file(f) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("{}: {e}", f.display()));
                }
            }
        }
        let dir = self.stations.iter().find(|s| s.id == station).map(|s| s.dir.clone()).ok_or_else(|| format!("no station {station}"))?;
        let alarms: Vec<Value> = aired_bakeoff::procs::read_events(dir.join("state").join("alarms.jsonl")).into_iter().filter(|l| alarm_line_ns(l) >= since_ns).collect();
        let (result, detail) = if disk_full_reported(None, &alarms) {
            ("done", json!({ "library_reported_disk_full": true }))
        } else {
            ("skipped", json!("the harness was stopped before the fault ended, and the library had not reported a full disk"))
        };
        if let Some(step) = self.steps.iter_mut().find(|s| s["n"].as_u64() == Some(n)) {
            step["result"] = json!(result);
            step["started"] = step["detail"].take();
            step["detail"] = detail.clone();
        }
        if let Some(j) = &self.journal {
            if let Err(e) = j.append("verdict", json!({ "n": n, "result": result, "detail": detail })) {
                self.journal_error.get_or_insert(e);
            }
        }
        Ok(json!({ "file": file, "verdict": result, "detail": detail }))
    }

    /// Puts the machine's clock back as it was at the start; recorded as a step.
    pub fn put_clock_back(&mut self, play_ns: u64) {
        if self.clock.offset_ms != 0 {
            let was = self.clock.offset_ms;
            let real = self.clock.real.is_some();
            let res = self.clock.restore().map(|()| json!({ "was_ms": was, "real_clock": real }));
            self.record("put-clock-back", "", wall_ns(), play_ns, res);
        }
    }
}

impl Drop for Soak {
    /// A run that ends early (an error, Ctrl-C) leaves no ballast, no load and no clock off
    /// behind (the rig thaws and kills).
    fn drop(&mut self) {
        if let Err(e) = self.clock.restore() {
            eprintln!("aired-bakeoff soak: COULD NOT PUT THE CLOCK BACK ({} ms off): {e}", self.clock.offset_ms);
        }
        for (_, what) in std::mem::take(&mut self.later) {
            if let Later::EndDiskFull(_, Some(p)) = what {
                let _ = std::fs::remove_file(p);
            }
        }
        self.cpu = None;
        self.disk = None;
    }
}

/// What a harness killed in the middle of its faults left undone, found in its steps: put
/// right by `--resume` before it carries on.
#[derive(Debug, Clone, PartialEq)]
pub enum Repair {
    /// A process it froze and never thawed: continued, if it is still this run's (pid,
    /// program).
    Thaw(u32, &'static str),
    /// A station it stopped and never resumed.
    Resume(String),
    /// An invalid log it dropped in and never deleted.
    DeleteInvalidLog(PathBuf),
    /// A disk-full fault it never ended: its file removed, and judged (the step's number, the
    /// station, the file, when it began).
    EndDiskFull { n: u64, station: String, file: Option<PathBuf>, since_ns: u64 },
}

/// The repairs `steps` call for, in this order: processes to thaw, stations to resume,
/// invalid logs to delete, disk-full faults to end.
pub fn repairs(steps: &[Value]) -> Vec<Repair> {
    let done = |s: &&Value| s["result"] == "done";
    let pid = |s: &Value| s["detail"]["pid"].as_u64().map(|p| p as u32);
    let mut out = Vec::new();
    // A freeze with no thaw of that pid after it.
    for (i, s) in steps.iter().enumerate().filter(|(_, s)| done(s)) {
        let program = match s["step"].as_str() {
            Some("freeze-engine") => "aired-engine",
            Some("freeze-output") => "aired-output",
            Some("freeze-supervisor") => "aired-station",
            _ => continue,
        };
        let Some(p) = pid(s) else { continue };
        if !steps[i + 1..].iter().any(|t| t["step"] == "thaw" && pid(t) == Some(p)) {
            out.push(Repair::Thaw(p, program));
        }
    }
    // A station whose last stop or resume was a stop, or a resume that failed.
    let mut stations: Vec<&str> = Vec::new();
    for s in steps.iter().filter(|s| s["step"] == "stop-and-resume" && s["result"] == "done") {
        let id = s["station"].as_str().unwrap_or("");
        if !stations.contains(&id) {
            stations.push(id);
        }
    }
    for id in stations {
        let last = steps.iter().rev().find(|s| s["station"] == id && ((s["step"] == "stop-and-resume" && s["result"] == "done") || (s["step"] == "resume" && s["result"] == "done")));
        if last.is_some_and(|s| s["step"] == "stop-and-resume") {
            out.push(Repair::Resume(id.to_owned()));
        }
    }
    // An invalid log never deleted.
    for s in steps.iter().filter(|s| s["step"] == "invalid-log-dropped").filter(done) {
        let Some(f) = s["detail"]["file"].as_str() else { continue };
        if !steps.iter().any(|t| t["step"] == "delete-invalid-log" && t["result"] == "done" && t["detail"]["file"] == f) {
            out.push(Repair::DeleteInvalidLog(PathBuf::from(f)));
        }
    }
    // A disk-full fault still pending.
    for s in steps.iter().filter(|s| s["step"] == "disk-full" && s["result"] == "pending") {
        let d = &s["detail"];
        let file = d["file"].as_str().or_else(|| d["ballast"].as_str()).map(PathBuf::from);
        out.push(Repair::EndDiskFull {
            n: s["n"].as_u64().unwrap_or(0),
            station: s["station"].as_str().unwrap_or("").to_owned(),
            file,
            since_ns: s["wall_ns"].as_u64().unwrap_or(0),
        });
    }
    out
}

/// Writes the clock file: a temporary file beside it, synced, renamed over it.
fn write_clock(file: &Path, ns: i64) -> Result<(), String> {
    use std::io::Write;
    let tmp = file.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(ns.to_string().as_bytes()).and_then(|()| f.sync_all()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, file).map_err(|e| format!("{}: {e}", file.display()))
}

/// Writes the ballast file `path` of `bytes`.
fn fill(path: &Path, bytes: u64) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Err(e) = allocate(&file, bytes) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(format!("filling {}: {e}", path.display()));
    }
    Ok(())
}

/// Takes `bytes` of real disk space for `file` (not a sparse file).
#[cfg(target_os = "linux")]
fn allocate(file: &std::fs::File, bytes: u64) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let len = libc::off_t::try_from(bytes).map_err(std::io::Error::other)?;
    match unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, len) } {
        0 => Ok(()),
        e => Err(std::io::Error::from_raw_os_error(e)),
    }
}

/// NTFS gives a file the space its new length needs (it is not sparse unless asked).
#[cfg(windows)]
fn allocate(file: &std::fs::File, bytes: u64) -> std::io::Result<()> {
    file.set_len(bytes)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn allocate(file: &std::fs::File, bytes: u64) -> std::io::Result<()> {
    use std::io::Write;
    let chunk = vec![0u8; 8 << 20];
    let mut w = std::io::BufWriter::new(file);
    let mut left = bytes;
    while left > 0 {
        let n = left.min(chunk.len() as u64) as usize;
        w.write_all(&chunk[..n])?;
        left -= n as u64;
    }
    w.flush()?;
    file.sync_all()
}

/// Steps this computer's clock by `ms` (administrator rights needed).
#[cfg(unix)]
fn step_system_clock(ms: i64) -> Result<(), String> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) } != 0 {
        return Err(format!("reading the clock: {}", std::io::Error::last_os_error()));
    }
    let ns = i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec) + i128::from(ms) * 1_000_000;
    ts.tv_sec = ns.div_euclid(1_000_000_000) as libc::time_t;
    ts.tv_nsec = ns.rem_euclid(1_000_000_000) as _;
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(format!("setting the clock (administrator rights needed): {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(windows)]
fn step_system_clock(ms: i64) -> Result<(), String> {
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &format!("Set-Date -Adjust ([TimeSpan]::FromMilliseconds({ms})) | Out-Null")])
        .output()
        .map_err(|e| format!("powershell: {e}"))?;
    if !out.status.success() {
        return Err(format!("setting the clock (administrator rights needed): {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

// --- the rules that keep the soak off the live services (pure, tested) ----------------------

/// Whether `host` is rvc-125, the build server that runs LRN's live services.
pub fn is_build_server(host: &str) -> bool {
    host.to_ascii_lowercase().starts_with("rvc-125")
}

/// Ballast bytes a disk-full fault writes, with `free` bytes free: at most `cap`, and never
/// so much that less than [`KEEP_FREE_BYTES`] is left.
pub fn disk_fill_bytes(free: u64, cap: u64) -> u64 {
    cap.min(free.saturating_sub(KEEP_FREE_BYTES))
}

/// The load faults' size: busy threads and disk-load MB. Defaults [`CPU_THREADS_DEFAULT`] and
/// [`DISK_MB_DEFAULT`]; `AIRED_LOAD_CPU_THREADS` / `AIRED_LOAD_DISK_MB` (`cpu_env`, `disk_env`)
/// may set them, but never higher on the build server.
pub fn load_caps(cpu_env: Option<&str>, disk_env: Option<&str>, build_server: bool) -> Result<(usize, u64), String> {
    let number = |name: &str, v: Option<&str>, default: u64| -> Result<u64, String> {
        match v {
            None => Ok(default),
            Some(t) => t.trim().parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(|| format!("{name} must be a whole number above 0, not {t:?}")),
        }
    };
    let cpu = number(load::CPU_THREADS_ENV, cpu_env, CPU_THREADS_DEFAULT as u64)?;
    let disk = number(load::DISK_MB_ENV, disk_env, DISK_MB_DEFAULT)?;
    if build_server && (cpu > CPU_THREADS_DEFAULT as u64 || disk > DISK_MB_DEFAULT) {
        return Err(format!(
            "this is the build server, which runs live services: the soak's loads stay at most {CPU_THREADS_DEFAULT} threads and {DISK_MB_DEFAULT} MB here ({} is {cpu}, {} is {disk})",
            load::CPU_THREADS_ENV,
            load::DISK_MB_ENV
        ));
    }
    Ok((usize::try_from(cpu).unwrap_or(usize::MAX), disk))
}

/// Checks `--allow-disk-fill <folder>`: refused on the build server, and the folder must be
/// on the same filesystem as `results` (where the run folder, which gets the ballast, is).
pub fn check_disk_fill(folder: &Path, results: &Path, build_server: bool) -> Result<(), String> {
    if build_server {
        return Err("--allow-disk-fill fills a disk: never on the build server, which runs live services".into());
    }
    if !folder.is_dir() {
        return Err(format!("--allow-disk-fill: {} is not a folder", folder.display()));
    }
    if !same_filesystem(folder, results)? {
        return Err(format!(
            "--allow-disk-fill: {} is not on the same disk as the results folder {} (the ballast is written in the run folder there)",
            folder.display(),
            results.display()
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn same_filesystem(a: &Path, b: &Path) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).map_err(|e| format!("{}: {e}", p.display()));
    Ok(dev(a)? == dev(b)?)
}

/// Windows: the same drive (or share) at the start of both full paths.
#[cfg(windows)]
fn same_filesystem(a: &Path, b: &Path) -> Result<bool, String> {
    use std::path::Component;
    let root = |p: &Path| -> Result<String, String> {
        let full = std::fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(match full.components().next() {
            Some(Component::Prefix(x)) => x.as_os_str().to_string_lossy().to_ascii_lowercase(),
            _ => String::new(),
        })
    };
    Ok(root(a)? == root(b)?)
}

/// Removes ballast files a killed run left in `results/run-*/`; the ones removed.
/// Refuses when Aired programs are `running` (another soak may be using its ballast);
/// otherwise removes the ballast earlier runs left. Returns the files removed.
pub fn clear_leftovers(results: &Path, running: &[(u32, String)]) -> Result<Vec<PathBuf>, String> {
    if !running.is_empty() {
        let list: Vec<String> = running.iter().map(|(p, n)| format!("{n} (pid {p})")).collect();
        return Err(format!("refusing to run: Aired programs are already running: {}", list.join(", ")));
    }
    Ok(remove_leftover_ballast(results))
}

pub fn remove_leftover_ballast(results: &Path) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for e in std::fs::read_dir(results).into_iter().flatten().flatten() {
        let run = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("run-") || name.starts_with("soak-")) || !run.is_dir() {
            continue;
        }
        let ballast = run.join(BALLAST);
        if ballast.is_file() && std::fs::remove_file(&ballast).is_ok() {
            removed.push(ballast);
        }
    }
    removed.sort();
    removed
}

/// The flag a test build of `aired-library watch` takes: while the named file exists, the
/// library behaves as if its disk were below its floor.
pub const PRETEND_DISK_FULL_FLAG: &str = "--test-pretend-disk-full-file";

/// Whether `aired-library watch --help` printed `help` lists [`PRETEND_DISK_FULL_FLAG`].
pub fn help_has_pretend_flag(help: &str) -> bool {
    help.split(|c: char| c.is_whitespace() || c == ',' || c == '=').any(|w| w == PRETEND_DISK_FULL_FLAG)
}

/// The settings field (per station) that hands test-only arguments to `aired-library watch`.
/// It must be in the supervisor too: the soak checks the settings with `aired-station --check`
/// before it uses it.
pub const LIBRARY_TEST_ARGS_FIELD: &str = "library_test_args";

/// The file whose being there tells station `id`'s library to pretend its disk is full.
pub fn pretend_file(root: &Path, id: &str) -> PathBuf {
    root.join(format!("{id}.pretend-disk-full"))
}

/// Whether `library` (the `aired-library` program) takes [`PRETEND_DISK_FULL_FLAG`]: its
/// `watch --help` lists it.
pub fn library_has_pretend_flag(library: &Path) -> bool {
    std::process::Command::new(library)
        .args(["watch", "--help"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| help_has_pretend_flag(&String::from_utf8_lossy(&o.stdout)))
}

/// An alarm history line's time, Unix ns (0 if it has none).
fn alarm_line_ns(l: &Value) -> u64 {
    use time::format_description::well_known::Rfc3339;
    l["time"]
        .as_str()
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .and_then(|t| u64::try_from(t.unix_timestamp_nanos()).ok())
        .unwrap_or(0)
}

/// Whether a station's library reported a full disk: its status (`library-status.json`'s
/// text, if any) counts files refused for it, or a `disk-low` alarm was raised in
/// `new_alarm_lines` (the alarm history written since the fault began).
pub fn disk_full_reported(status: Option<&str>, new_alarm_lines: &[Value]) -> bool {
    let by_status = status
        .and_then(|t| serde_json::from_str::<aired_library::LibraryStatus>(t).ok())
        .is_some_and(|s| s.disk_full > 0);
    by_status || new_alarm_lines.iter().any(|l| l["event"] == "raised" && l["key"] == "disk-low")
}

/// What to tell the tester when an earlier soak left [`CLOCK_RECORD`] in `results`: it was
/// stopped hard while it had moved this computer's clock. None when there is no such file.
pub fn leftover_clock_note(results: &Path) -> Option<String> {
    let f = results.join(CLOCK_RECORD);
    let text = std::fs::read_to_string(&f).ok()?;
    let ms = text.trim();
    Some(format!(
        "an earlier soak was stopped while it had moved this computer's clock by {ms} ms, and could not put it back. \
         Set the clock right (let the computer get the time from the internet again, or set it by hand), then delete {}.",
        f.display()
    ))
}

/// Writes `offset_ms` to `file` (synced, renamed over it), or removes the file at 0.
fn write_clock_record(file: &Path, offset_ms: i64) -> Result<(), String> {
    if offset_ms == 0 {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", file.display())),
            _ => Ok(()),
        };
    }
    write_clock(file, offset_ms)
}

/// The one clock of the computer the soak runs on, as the soak has moved it: through the
/// outputs' test clock files (every station's, so they move together), or the real clock.
pub struct MachineClock {
    /// The sum of the steps so far.
    pub offset_ms: i64,
    pub files: Vec<PathBuf>,
    /// Steps the real clock (None: the files are written instead).
    pub real: Option<fn(i64) -> Result<(), String>>,
    /// With the real clock: a file in the results folder that holds the offset while it is
    /// not zero, so a run killed hard leaves word of it ([`CLOCK_RECORD`]).
    pub record: Option<PathBuf>,
}

/// The file in the results folder saying how far a soak has moved this computer's clock.
pub const CLOCK_RECORD: &str = "soak-clock-offset.txt";

impl MachineClock {
    /// Moves the clock by `ms`.
    pub fn step(&mut self, ms: i64) -> Result<(), String> {
        match self.real {
            Some(step) => step(ms)?,
            None => {
                for f in &self.files {
                    write_clock(f, (self.offset_ms + ms) * 1_000_000)?;
                }
            }
        }
        self.offset_ms += ms;
        if let Some(f) = &self.record {
            if let Err(e) = write_clock_record(f, self.offset_ms) {
                eprintln!("aired-bakeoff soak: cannot note the clock offset ({} ms) in {e}", self.offset_ms);
            }
        }
        Ok(())
    }

    /// Puts the clock back where it was at the start (nothing to do if it is there).
    pub fn restore(&mut self) -> Result<(), String> {
        if self.offset_ms != 0 {
            self.step(-self.offset_ms)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_puts_right_what_a_killed_harness_left() {
        let step = |n: u64, step: &str, station: &str, result: &str, detail: Value| {
            json!({ "n": n, "step": step, "station": station, "result": result, "wall_ns": 1_000 + n, "detail": detail, "planned": true })
        };
        let file = PathBuf::from("/run/soak-1/logs/2027-01-01.json");
        let pretend = PathBuf::from("/run/pretend-disk-full-soak-2");
        let steps = vec![
            step(0, "freeze-engine", "soak-1", "done", json!({ "pid": 11 })),
            step(1, "freeze-output", "soak-1", "done", json!({ "pid": 12 })),
            step(2, "thaw", "", "done", json!({ "pid": 12 })),
            step(3, "freeze-supervisor", "soak-2", "done", json!({ "pid": 13 })),
            step(4, "stop-and-resume", "soak-1", "done", json!({})),
            step(5, "stop-and-resume", "soak-2", "done", json!({})),
            step(6, "resume", "soak-2", "done", json!({})),
            step(7, "stop-and-resume", "soak-3", "done", json!({})),
            step(8, "resume", "soak-3", "failed", json!("answered 500")),
            step(9, "invalid-log-dropped", "soak-1", "done", json!({ "file": file })),
            step(10, "invalid-log-dropped", "soak-2", "done", json!({ "file": "/run/soak-2/logs/x.json" })),
            step(11, "delete-invalid-log", "", "done", json!({ "file": "/run/soak-2/logs/x.json" })),
            step(12, "disk-full", "soak-2", "pending", json!({ "by": "library test flag", "file": pretend })),
            step(13, "disk-full", "soak-1", "done", json!({ "library_reported_disk_full": true })),
            step(14, "freeze-engine", "soak-1", "failed", json!("no pid")),
        ];
        assert_eq!(
            repairs(&steps),
            [
                Repair::Thaw(11, "aired-engine"),
                Repair::Thaw(13, "aired-station"),
                Repair::Resume("soak-1".into()),
                Repair::Resume("soak-3".into()),
                Repair::DeleteInvalidLog(file),
                Repair::EndDiskFull { n: 12, station: "soak-2".into(), file: Some(pretend), since_ns: 1_012 },
            ]
        );
        assert!(repairs(&steps[..3]).iter().all(|r| *r == Repair::Thaw(11, "aired-engine")));
    }

    #[test]
    fn the_build_server_is_recognised() {
        assert!(is_build_server("rvc-125"));
        assert!(is_build_server("RVC-125.local"));
        assert!(!is_build_server("studio-pc"));
        // A prefix rule: a name that only starts like it is taken for it too (errs safe).
        assert!(is_build_server("rvc-1250x"));
        assert!(!is_build_server("my-rvc-125"));
    }

    #[test]
    fn disk_fill_is_capped_and_keeps_20_gib_free() {
        const GIB: u64 = 1 << 30;
        assert_eq!(disk_fill_bytes(500 * GIB, DISK_FILL_DEFAULT_GIB * GIB), 2 * GIB);
        assert_eq!(disk_fill_bytes(21 * GIB, 10 * GIB), GIB, "never past free - 20 GiB");
        assert_eq!(disk_fill_bytes(19 * GIB, 10 * GIB), 0, "less than 20 GiB free: nothing");
        assert_eq!(KEEP_FREE_BYTES, 20 * GIB);
    }

    #[test]
    fn loads_are_small_by_default_and_capped_on_the_build_server() {
        assert_eq!(load_caps(None, None, false), Ok((4, 64)));
        assert_eq!(load_caps(None, None, true), Ok((4, 64)));
        assert_eq!(load_caps(Some("2"), Some("32"), true), Ok((2, 32)));
        assert_eq!(load_caps(Some("16"), Some("1024"), false), Ok((16, 1024)), "a test PC may ask for more");
        assert!(load_caps(Some("8"), None, true).is_err());
        assert!(load_caps(None, Some("65"), true).is_err());
        assert!(load_caps(Some("lots"), None, false).is_err());
    }

    #[test]
    fn disk_fill_is_refused_on_the_build_server_and_off_the_run_disk() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("fill");
        std::fs::create_dir(&folder).unwrap();
        assert!(check_disk_fill(&folder, d.path(), false).is_ok());
        assert!(check_disk_fill(&folder, d.path(), true).is_err(), "never on the build server");
        assert!(check_disk_fill(&d.path().join("not-there"), d.path(), false).is_err());
    }

    #[test]
    fn leftover_ballast_is_removed_at_the_next_start() {
        let d = tempfile::tempdir().unwrap();
        let run = d.path().join("run-20261211T000000Z-1");
        std::fs::create_dir(&run).unwrap();
        std::fs::write(run.join(BALLAST), b"x").unwrap();
        std::fs::write(run.join("other.bin"), b"x").unwrap();
        assert_eq!(remove_leftover_ballast(d.path()), vec![run.join(BALLAST)]);
        assert!(!run.join(BALLAST).exists());
        assert!(run.join("other.bin").exists());
    }

    #[test]
    fn leftover_ballast_is_kept_while_aired_runs() {
        let d = tempfile::tempdir().unwrap();
        let run = d.path().join("run-x");
        std::fs::create_dir_all(&run).unwrap();
        let b = run.join(BALLAST);
        std::fs::write(&b, b"x").unwrap();
        let busy = vec![(42u32, "aired-station".to_owned())];
        assert!(clear_leftovers(d.path(), &busy).is_err());
        assert!(b.exists(), "another run's ballast is left alone");
        assert_eq!(clear_leftovers(d.path(), &[]).unwrap(), vec![b.clone()]);
        assert!(!b.exists());
    }

    #[test]
    fn a_clock_left_off_by_a_killed_run_is_reported() {
        let d = tempfile::tempdir().unwrap();
        assert!(leftover_clock_note(d.path()).is_none());
        std::fs::write(d.path().join(CLOCK_RECORD), "-7500").unwrap();
        let note = leftover_clock_note(d.path()).unwrap();
        assert!(note.contains("-7500 ms") && note.contains("delete"), "{note}");
    }

    #[test]
    fn the_library_flag_is_found_in_its_help() {
        assert!(help_has_pretend_flag("Options:\n      --test-pretend-disk-full-file <PATH>\n"));
        assert!(!help_has_pretend_flag("Options:\n      --interval-seconds <N>\n"));
        assert!(!help_has_pretend_flag(""));
    }

    #[test]
    fn disk_full_counts_only_when_the_library_said_so() {
        let raised = |key: &str| serde_json::json!({ "event": "raised", "key": key, "severity": "critical" });
        assert!(!disk_full_reported(None, &[]));
        assert!(!disk_full_reported(Some(r#"{"held_removals":0,"disk_full":0,"last_pass_wall_ms":5}"#), &[raised("on-fallback")]));
        assert!(disk_full_reported(Some(r#"{"held_removals":0,"disk_full":1,"last_pass_wall_ms":5}"#), &[]));
        assert!(disk_full_reported(None, &[raised("disk-low")]));
        assert!(!disk_full_reported(Some("not json"), &[serde_json::json!({ "event": "cleared", "key": "disk-low" })]));
    }

    #[test]
    fn the_clock_is_one_and_is_put_back() {
        let d = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = (0..3).map(|i| d.path().join(format!("s{i}.clock"))).collect();
        let mut c = MachineClock { offset_ms: 0, files: files.clone(), real: None, record: None };
        c.step(500).unwrap();
        c.step(-8_000).unwrap();
        assert_eq!(c.offset_ms, -7_500);
        for f in &files {
            assert_eq!(std::fs::read_to_string(f).unwrap(), "-7500000000", "every station's output moves together");
        }
        c.restore().unwrap();
        assert_eq!(c.offset_ms, 0);
        for f in &files {
            assert_eq!(std::fs::read_to_string(f).unwrap(), "0");
        }
        // The real clock: stepped back by the sum.
        static STEPS: std::sync::Mutex<Vec<i64>> = std::sync::Mutex::new(Vec::new());
        fn record(ms: i64) -> Result<(), String> {
            STEPS.lock().unwrap().push(ms);
            Ok(())
        }
        let note = d.path().join(CLOCK_RECORD);
        let mut r = MachineClock { offset_ms: 0, files: Vec::new(), real: Some(record), record: Some(note.clone()) };
        r.step(8_000).unwrap();
        r.step(-500).unwrap();
        assert_eq!(std::fs::read_to_string(&note).unwrap().trim(), "7500", "how far the clock is off is on disk");
        r.restore().unwrap();
        assert!(!note.exists(), "the clock is right again: no record");
        r.restore().unwrap();
        assert_eq!(*STEPS.lock().unwrap(), vec![8_000, -500, -7_500], "put back once");
    }
}
