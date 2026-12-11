//! Carrying out the soak's timetable: each [`Fault`] on the running stations, what it sets
//! going for later (a thaw, a resume, a new supervisor, the end of a load), and the handing in
//! of each day's log.
//!
//! Processes are killed and frozen through the station run's [`Rig`], which signals only Aired
//! programs this run started. Commands go through the control API as a person's would.

use super::schedule::{Fault, Planned};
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
/// Under this much free space counts as a full disk.
const FULL_BELOW_BYTES: u64 = 900 * 1024 * 1024;
/// How long an invalid log stays in the log folder.
const INVALID_LOG_FOR: Duration = Duration::from_secs(15);
/// How long the supervisor is down after it is killed.
const SUPERVISOR_DOWN: Duration = Duration::from_secs(2);

/// One station of the soak.
pub struct SoakStation {
    pub id: String,
    pub dir: PathBuf,
    pub plan: SoakPlan,
    /// The output's test clock file (None: the real clock is stepped).
    pub clock_file: Option<PathBuf>,
    /// The sum of the clock steps so far.
    pub clock_ms: i64,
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
}

/// Something a fault set going, to be done later.
enum Later {
    Thaw(u32),
    StartSupervisor,
    Resume(usize),
    DeleteInvalidLog(PathBuf),
    EndCpuLoad,
    EndDiskLoad,
    RemoveBallast(PathBuf),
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
            Later::RemoveBallast(_) => "remove-disk-ballast",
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
    disk_fill: Option<PathBuf>,
    real_clock: bool,
    seed: u64,
    requests: u64,
    edits: u64,
}

impl Soak {
    pub fn new(rig: Rig, stations: Vec<SoakStation>, deliveries: Vec<Delivery>, args: &SoakArgs, root: &Path) -> Soak {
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
            disk_fill: args.allow_disk_fill.clone(),
            real_clock: args.allow_clock_steps,
            seed: args.seed,
            requests: 0,
            edits: 0,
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
            Fault::DiskFull(d) => {
                let Some(folder) = self.disk_fill.clone() else {
                    return Ok(Outcome::Skipped(
                        "no --allow-disk-fill folder, and the library has no way to be told from outside that its disk is full".into(),
                    ));
                };
                let (path, bytes) = fill_disk(&folder)?;
                self.after(*d, Later::RemoveBallast(path.clone()));
                done(json!({ "ballast": path, "bytes": bytes }))
            }
            Fault::ClockStep(ms) => {
                if self.real_clock {
                    step_system_clock(*ms)?;
                    return done(json!({ "system_clock_step_ms": ms }));
                }
                let st = &mut self.stations[i];
                let file = st.clock_file.clone().ok_or("no test clock file")?;
                let total = st.clock_ms + ms;
                write_clock(&file, total * 1_000_000)?;
                st.clock_ms = total;
                done(json!({ "offset_ms": total }))
            }
            Fault::CpuLoad(d) => {
                let l = load::cpu();
                let threads = l.threads();
                self.cpu = Some(l);
                self.after(*d, Later::EndCpuLoad);
                done(json!({ "threads": threads }))
            }
            Fault::DiskLoad(d) => {
                let dir = self.root.join("disk-load");
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let l = load::disk(&dir).map_err(|e| format!("disk load: {e}"))?;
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
        let detail = json!({ "date": d.log.date.to_string(), "item_id": item.id, "time": item.time.to_string(), "was": was, "now": rel });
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
        d.log.items.retain(|it| it.hour != Some(hour));
        Outcome::Done(json!({ "date": d.log.date.to_string(), "handed_in_wall_ns": d.due_ns, "missing_hour": hour, "items_left_out": before - d.log.items.len() }))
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
            Later::RemoveBallast(p) => (String::new(), std::fs::remove_file(&p).map(|()| json!({ "ballast": p })).map_err(|e| format!("{}: {e}", p.display()))),
        }
    }

    fn record(&mut self, what: &str, station: &str, at_ns: u64, play_ns: u64, res: Result<Value, String>) {
        let (result, detail) = match res {
            Ok(v) => ("done", v),
            Err(e) => ("failed", json!(e)),
        };
        println!("aired-bakeoff soak: +{:.0} s {what} {station}: {result} {detail}", at_ns.saturating_sub(play_ns) as f64 / 1e9);
        self.steps.push(json!({ "at_s": at_ns.saturating_sub(play_ns) as f64 / 1e9, "wall_ns": at_ns, "station": station, "step": what, "result": result, "detail": detail }));
    }
}

impl Drop for Soak {
    /// A run that ends early leaves no ballast and no load behind (the rig thaws and kills).
    fn drop(&mut self) {
        for (_, what) in std::mem::take(&mut self.later) {
            if let Later::RemoveBallast(p) = what {
                let _ = std::fs::remove_file(p);
            }
        }
        self.cpu = None;
        self.disk = None;
    }
}

fn write_clock(file: &Path, ns: i64) -> Result<(), String> {
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, ns.to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, file).map_err(|e| e.to_string())
}

/// Fills `folder`'s disk to under 1 GB free with one ballast file; the file and its bytes.
fn fill_disk(folder: &Path) -> Result<(PathBuf, u64), String> {
    let path = folder.join("aired-soak-ballast.bin");
    let free = aired_library::free_bytes(folder).map_err(|e| format!("free space of {}: {e}", folder.display()))?;
    let bytes = free.saturating_sub(FULL_BELOW_BYTES);
    let file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Err(e) = allocate(&file, bytes) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(format!("filling {}: {e}", path.display()));
    }
    Ok((path, bytes))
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
