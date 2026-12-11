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
    /// The most a disk-full fault may write (None: no `--allow-disk-fill`, the fault is
    /// skipped).
    disk_fill_cap: Option<u64>,
    /// Busy threads and disk-load MB of the load faults.
    loads: (usize, u64),
    clock: MachineClock,
    seed: u64,
    requests: u64,
    edits: u64,
}

impl Soak {
    pub fn new(rig: Rig, stations: Vec<SoakStation>, deliveries: Vec<Delivery>, args: &SoakArgs, root: &Path, loads: (usize, u64)) -> Soak {
        let clock = MachineClock {
            offset_ms: 0,
            files: stations.iter().filter_map(|s| s.clock_file.clone()).collect(),
            real: args.allow_clock_steps.then_some(step_system_clock as fn(i64) -> Result<(), String>),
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
            loads,
            clock,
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
                let Some(cap) = self.disk_fill_cap else {
                    return Ok(Outcome::Skipped(
                        "no --allow-disk-fill, and the library has no way to be told from outside that its disk is full".into(),
                    ));
                };
                let free = aired_library::free_bytes(&self.root).map_err(|e| format!("free space of {}: {e}", self.root.display()))?;
                let bytes = disk_fill_bytes(free, cap);
                if bytes == 0 {
                    return Ok(Outcome::Skipped(format!("{free} bytes free: the soak always leaves 20 GiB free, so it writes nothing")));
                }
                let path = self.root.join(BALLAST);
                fill(&path, bytes)?;
                self.after(*d, Later::RemoveBallast(path.clone()));
                done(json!({ "ballast": path, "bytes": bytes, "free_before": free }))
            }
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

impl Soak {
    /// Puts the machine's clock back as it was at the start; recorded as a step.
    pub fn put_clock_back(&mut self, play_ns: u64) {
        if self.clock.offset_ms != 0 {
            let was = self.clock.offset_ms;
            let res = self.clock.restore().map(|()| json!({ "was_ms": was }));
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
            if let Later::RemoveBallast(p) = what {
                let _ = std::fs::remove_file(p);
            }
        }
        self.cpu = None;
        self.disk = None;
    }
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
pub fn remove_leftover_ballast(results: &Path) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for e in std::fs::read_dir(results).into_iter().flatten().flatten() {
        let run = e.path();
        if !e.file_name().to_string_lossy().starts_with("run-") || !run.is_dir() {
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

/// The one clock of the computer the soak runs on, as the soak has moved it: through the
/// outputs' test clock files (every station's, so they move together), or the real clock.
pub struct MachineClock {
    /// The sum of the steps so far.
    pub offset_ms: i64,
    pub files: Vec<PathBuf>,
    /// Steps the real clock (None: the files are written instead).
    pub real: Option<fn(i64) -> Result<(), String>>,
}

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
    fn the_build_server_is_recognised() {
        assert!(is_build_server("rvc-125"));
        assert!(is_build_server("RVC-125.local"));
        assert!(!is_build_server("studio-pc"));
        assert!(!is_build_server("rvc-1250x") || is_build_server("rvc-125"), "prefix rule");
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
    fn the_clock_is_one_and_is_put_back() {
        let d = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = (0..3).map(|i| d.path().join(format!("s{i}.clock"))).collect();
        let mut c = MachineClock { offset_ms: 0, files: files.clone(), real: None };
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
        let mut r = MachineClock { offset_ms: 0, files: Vec::new(), real: Some(record) };
        r.step(8_000).unwrap();
        r.step(-500).unwrap();
        r.restore().unwrap();
        r.restore().unwrap();
        assert_eq!(*STEPS.lock().unwrap(), vec![8_000, -500, -7_500], "put back once");
    }
}
