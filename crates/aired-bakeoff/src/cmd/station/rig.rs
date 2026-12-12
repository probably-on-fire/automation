//! The station run's hold on the processes it starts: supervisors (and, through their event
//! lines, every process they started or adopted), fault injection by pid, the control API, and
//! the clean-up that leaves nothing running however the run ends.
//!
//! This runs on machines that do other work: a process is signalled only when it runs the
//! expected Aired program **and** started after this run began (checked, by its start time,
//! immediately before), the discipline of the supervisor's own process tests.

use aired_bakeoff::faults;
use aired_bakeoff::procs::bin_dir;
use aired_station::os;
use serde_json::Value;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

pub fn wall_ns() -> u64 {
    aired_ring::wall_ns()
}

/// The program a supervisor kind label runs (`output-main`, `engine-a`, `fallback`,
/// `library`).
pub fn program_of(kind: &str) -> &'static str {
    if kind.starts_with("output-") {
        "aired-output"
    } else if kind.starts_with("engine-") {
        "aired-engine"
    } else if kind == "fallback" {
        "aired-fallback"
    } else {
        "aired-library"
    }
}

/// Aired programs running on this computer now, other than this process: (pid, name).
/// Linux reads `/proc`; Windows asks `tasklist`; elsewhere this cannot look and says so.
pub fn aired_running() -> Result<Vec<(u32, String)>, String> {
    let me = std::process::id();
    #[cfg(target_os = "linux")]
    {
        let mut out = Vec::new();
        for e in fs::read_dir("/proc").map_err(|e| format!("/proc: {e}"))?.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            if pid == me || !os::alive(pid) {
                continue;
            }
            let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            let comm = comm.trim();
            if comm.starts_with("aired-") {
                out.push((pid, comm.to_owned()));
            }
        }
        Ok(out)
    }
    #[cfg(windows)]
    {
        let out = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .output()
            .map_err(|e| format!("tasklist: {e}"))?;
        // A tasklist that failed, or printed nothing (every Windows has processes), did not
        // list the processes: that is an error, never "no Aired program is running".
        if !out.status.success() {
            return Err(format!("tasklist failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim()));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        if !text.lines().any(|l| l.split("\",\"").nth(1).is_some_and(|p| p.trim_matches('"').parse::<u32>().is_ok())) {
            return Err("tasklist listed no process at all".to_owned());
        }
        Ok(text
            .lines()
            .filter_map(|l| {
                let mut f = l.split("\",\"").map(|s| s.trim_matches('"'));
                let name = f.next()?.to_owned();
                let pid: u32 = f.next()?.parse().ok()?;
                (pid != me && name.to_ascii_lowercase().starts_with("aired-")).then_some((pid, name))
            })
            .collect())
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = me;
        Err("this system's processes cannot be listed here".to_owned())
    }
}

/// One `aired-station` this run started; its standard output (the event lines) goes to a file.
pub struct Sup {
    pub child: Child,
    pub out: PathBuf,
    pub killed_ns: Option<u64>,
    /// How far [`Rig::learn`] has read `out` (bytes of whole lines).
    pub learned_to: u64,
}

/// The whole JSON lines of `path` past byte `from`, which is moved past them (a line still
/// being written is left for the next call). Each line is read once, so a caller that calls
/// this every second costs no more in the 72nd hour than in the first.
pub fn new_lines(path: &Path, from: &mut u64) -> Vec<Value> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = File::open(path) else { return Vec::new() };
    if f.seek(SeekFrom::Start(*from)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if f.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let Some(end) = bytes.iter().rposition(|b| *b == b'\n') else { return Vec::new() };
    *from += end as u64 + 1;
    String::from_utf8_lossy(&bytes[..end]).lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

impl Sup {
    pub fn events(&self) -> Vec<Value> {
        let text = fs::read_to_string(&self.out).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

/// A process stopped with SIGSTOP (or its threads suspended), continued when thawed or when
/// the rig is dropped, if it is still that very process.
struct Frozen {
    pid: u32,
    program: &'static str,
    start: u64,
}

/// Everything this run started. Dropped (the run ending however it ends), it thaws what it
/// froze, kills every supervisor, every process any of them reported (checked), and every
/// Aired process whose command line names the run's folder (checked the same way).
pub struct Rig {
    pub began: SystemTime,
    /// The run folder (processes are found by it on Linux).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub root: PathBuf,
    pub settings: PathBuf,
    pub rt: PathBuf,
    /// The folder of the programs the supervisors are started from.
    pub programs: PathBuf,
    pub sups: Vec<Sup>,
    /// How far back the wall clock may have been stepped during the run (the soak's
    /// `--allow-clock-steps`): a process is taken as started during the run if it seems to have
    /// started up to this much before it began. Zero otherwise.
    pub clock_slack: Duration,
    frozen: Vec<Frozen>,
    /// Every process of the run already proven ours: pid, program, start time (in the system's
    /// own units, which a clock step does not move). Checked first.
    known: Vec<(u32, &'static str, u64)>,
    events_dir: PathBuf,
    /// The first supervisor's number in the file names (a resumed run carries on after the
    /// ones its earlier harness started).
    pub numbering_from: usize,
    /// Events whose process could not be proven ours yet, with the tries left: tried again
    /// by the next calls of [`Rig::learn`] (a read of its details can fail for a moment).
    pending: Vec<(Value, u32)>,
}

/// How many calls of [`Rig::learn`] a process not proven ours is tried again in.
pub const LEARN_TRIES: u32 = 10;

/// Whether a process that started at `start_wall` (as the system reports it now) started
/// during a run that began at `began`, give or take a second and a clock stepped back by up to
/// `slack`.
pub fn started_during(start_wall: SystemTime, began: SystemTime, slack: Duration) -> bool {
    start_wall + Duration::from_secs(2) + slack >= began
}

impl Rig {
    pub fn new(root: &Path, settings: PathBuf, rt: PathBuf, programs: PathBuf) -> Result<Rig, String> {
        let events_dir = root.join("supervisor-events");
        fs::create_dir_all(&events_dir).map_err(|e| format!("{}: {e}", events_dir.display()))?;
        Ok(Rig {
            began: SystemTime::now() - Duration::from_secs(1),
            root: root.to_path_buf(),
            settings,
            rt,
            programs,
            sups: Vec::new(),
            clock_slack: Duration::ZERO,
            frozen: Vec::new(),
            known: Vec::new(),
            events_dir,
            numbering_from: 0,
            pending: Vec::new(),
        })
    }

    /// Starts `aired-station --settings <settings>`, in a session of its own.
    pub fn start_supervisor(&mut self) -> Result<usize, String> {
        let n = self.sups.len();
        let file = n + self.numbering_from;
        let out = self.events_dir.join(format!("supervisor-{file}.out"));
        let err = self.events_dir.join(format!("supervisor-{file}.err"));
        let exe = self.programs.join(format!("aired-station{}", std::env::consts::EXE_SUFFIX));
        let mut cmd = Command::new(&exe);
        cmd.arg("--settings")
            .arg(&self.settings)
            .stdin(Stdio::null())
            .stdout(File::create(&out).map_err(|e| e.to_string())?)
            .stderr(File::create(&err).map_err(|e| e.to_string())?);
        os::detach(&mut cmd);
        let child = cmd.spawn().map_err(|e| format!("starting {}: {e}", exe.display()))?;
        self.sups.push(Sup { child, out, killed_ns: None, learned_to: 0 });
        Ok(n)
    }

    /// The newest supervisor.
    pub fn current(&self) -> usize {
        self.sups.len().saturating_sub(1)
    }

    /// Kills supervisor `n` hard (its stations play on).
    pub fn kill_supervisor(&mut self, n: usize) -> Result<u64, String> {
        let s = &mut self.sups[n];
        if !matches!(s.child.try_wait(), Ok(None)) {
            return Err(format!("supervisor {n} is not running"));
        }
        let at = wall_ns();
        s.child.kill().map_err(|e| format!("killing supervisor {n}: {e}"))?;
        let _ = s.child.wait();
        s.killed_ns = Some(at);
        Ok(at)
    }

    /// Asks supervisor `n` to stop everything politely and waits up to `grace` for it to exit;
    /// whether it did.
    pub fn stop_supervisor(&mut self, n: usize, grace: Duration) -> bool {
        let s = &mut self.sups[n];
        if !os::ask_child_to_stop(&mut s.child) {
            return false;
        }
        let end = Instant::now() + grace;
        while Instant::now() < end {
            if !matches!(s.child.try_wait(), Ok(None)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Every event line of every supervisor, in supervisor order.
    pub fn all_events(&self) -> Vec<Value> {
        self.sups.iter().flat_map(Sup::events).collect()
    }

    /// The pid of the newest start or adoption of `station`'s `kind` that any supervisor
    /// reported (the newest supervisor first).
    pub fn pid(&self, station: &str, kind: &str) -> Option<u32> {
        self.sups.iter().rev().find_map(|s| {
            s.events()
                .iter()
                .filter(|e| (e["event"] == "started" || e["event"] == "adopted") && e["station"] == station && e["kind"] == kind)
                .filter_map(|e| e["pid"].as_u64())
                .last()
                .map(|p| p as u32)
        })
    }

    /// `pid`'s start time when it runs `program` and started during this run. A process
    /// already proven ours is known by its start time alone (a clock step cannot change that);
    /// another one must also have started after the run began.
    fn ours(&self, pid: u32, program: &str) -> Option<u64> {
        if let Some(&(_, _, start)) = self.known.iter().find(|k| k.0 == pid && k.1 == program) {
            return os::is_ours(pid, program, start).then_some(start);
        }
        let recent = os::start_wall(pid).is_some_and(|t| started_during(t, self.began, self.clock_slack));
        let start = os::start_time(pid)?;
        (recent && os::is_ours(pid, program, start)).then_some(start)
    }

    /// Proves and remembers every process our supervisors reported that is not known yet, so
    /// that a later clock step cannot make it look like a stranger. Call it often.
    pub fn learn(&mut self) {
        let mut fresh = Vec::new();
        for s in &mut self.sups {
            fresh.extend(new_lines(&s.out, &mut s.learned_to));
        }
        self.take_in(fresh);
    }

    /// Proves and remembers the processes `fresh` events name.
    fn take_in(&mut self, fresh: Vec<Value>) {
        let again: Vec<(Value, u32)> = std::mem::take(&mut self.pending).into_iter().map(|(e, n)| (e, n - 1)).collect();
        let lines = again.into_iter().chain(fresh.into_iter().map(|e| (e, LEARN_TRIES)));
        for (e, tries) in lines {
            let (Some(pid), Some(kind)) = (e["pid"].as_u64(), e["kind"].as_str()) else { continue };
            let (pid, program) = (pid as u32, program_of(kind));
            if self.known.iter().any(|k| k.0 == pid && k.1 == program) {
                continue;
            }
            match self.ours(pid, program) {
                Some(start) => self.known.push((pid, program, start)),
                None if tries > 0 => self.pending.push((e, tries)),
                None => {}
            }
        }
    }

    /// Continues `pid` if it runs `program` and is this run's (a process a killed harness
    /// froze); whether it did.
    pub fn thaw_if_ours(&mut self, pid: u32, program: &'static str) -> bool {
        self.ours(pid, program).is_some() && faults::thaw(pid).is_ok()
    }

    /// Kills `station`'s `kind` hard; its pid.
    pub fn kill(&mut self, station: &str, kind: &str) -> Result<u32, String> {
        let pid = self.pid(station, kind).ok_or_else(|| format!("no pid known for {station} {kind}"))?;
        let program = program_of(kind);
        self.thaw(pid);
        let start = self.ours(pid, program).ok_or_else(|| format!("{station} {kind} (pid {pid}) is not running"))?;
        if os::kill_if_ours(pid, program, start) { Ok(pid) } else { Err(format!("{station} {kind} (pid {pid}) was not killed")) }
    }

    /// Freezes `station`'s `kind` (SIGSTOP / every thread suspended) until [`Rig::thaw`]; its pid.
    pub fn freeze(&mut self, station: &str, kind: &str) -> Result<u32, String> {
        let pid = self.pid(station, kind).ok_or_else(|| format!("no pid known for {station} {kind}"))?;
        let program = program_of(kind);
        let start = self.ours(pid, program).ok_or_else(|| format!("{station} {kind} (pid {pid}) is not running"))?;
        faults::freeze(pid).map_err(|e| format!("freezing {station} {kind}: {e}"))?;
        self.frozen.push(Frozen { pid, program, start });
        Ok(pid)
    }

    /// Freezes supervisor `n` (its stations play on) until [`Rig::thaw`]; its pid.
    pub fn freeze_supervisor(&mut self, n: usize) -> Result<u32, String> {
        let s = &mut self.sups[n];
        if !matches!(s.child.try_wait(), Ok(None)) {
            return Err(format!("supervisor {n} is not running"));
        }
        let pid = s.child.id();
        let start = os::start_time(pid).ok_or_else(|| format!("supervisor {n} (pid {pid}): no start time"))?;
        faults::freeze(pid).map_err(|e| format!("freezing supervisor {n}: {e}"))?;
        self.frozen.push(Frozen { pid, program: "aired-station", start });
        Ok(pid)
    }

    /// Continues `pid` if this rig froze it and it is still that process.
    pub fn thaw(&mut self, pid: u32) {
        let (thaw, keep): (Vec<Frozen>, Vec<Frozen>) = self.frozen.drain(..).partition(|f| f.pid == pid);
        self.frozen = keep;
        for f in thaw {
            if os::is_ours(f.pid, f.program, f.start) {
                if let Err(e) = faults::thaw(f.pid) {
                    eprintln!("aired-bakeoff station-run: thawing pid {}: {e}", f.pid);
                }
            }
        }
    }

    /// The Aired processes of this run, as (pid, program, station, kind).
    ///
    /// Linux: every Aired program whose command line names this run's folder, its station and
    /// kind read from its command line. Windows: every Aired program `tasklist` shows (the run
    /// refused to start while any was running, so they are this run's), its station and kind
    /// from the supervisors' `started`/`adopted` events by pid, or `("?", "unknown")` when no
    /// supervisor reported it (a stray, which the checks count as a fault). Elsewhere: None
    /// (the processes cannot be listed).
    pub fn processes(&self) -> Option<Vec<(u32, String, String, String)>> {
        #[cfg(target_os = "linux")]
        {
            let root = self.root.to_string_lossy().into_owned();
            let mut out = Vec::new();
            for e in fs::read_dir("/proc").ok()?.flatten() {
                let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
                if !os::alive(pid) {
                    continue;
                }
                let Some(args) = os::command_line(pid) else { continue };
                let Some(program) = ["aired-output", "aired-engine", "aired-fallback", "aired-library", "aired-station"]
                    .into_iter()
                    .find(|p| os::name_is(pid, p))
                else {
                    continue;
                };
                if !args.iter().any(|a| a.contains(&root)) {
                    continue;
                }
                let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
                let station = after("--station").unwrap_or_default();
                let kind = match program {
                    "aired-output" => format!("output-{}", after("--name").unwrap_or_default()),
                    "aired-engine" => format!("engine-{}", after("--role").unwrap_or_default()),
                    "aired-fallback" => "fallback".to_owned(),
                    "aired-library" => "library".to_owned(),
                    _ => "supervisor".to_owned(),
                };
                out.push((pid, program.to_owned(), station, kind));
            }
            out.sort();
            Some(out)
        }
        #[cfg(windows)]
        {
            let running = aired_running().ok()?;
            let events = self.all_events();
            let sups: Vec<u32> = self.sups.iter().map(|s| s.child.id()).collect();
            let mut out: Vec<(u32, String, String, String)> = running
                .into_iter()
                .map(|(pid, name)| {
                    let program = name.to_ascii_lowercase().trim_end_matches(".exe").to_owned();
                    let (station, kind) = if sups.contains(&pid) {
                        (String::new(), "supervisor".to_owned())
                    } else {
                        events
                            .iter()
                            .rev()
                            .filter(|e| (e["event"] == "started" || e["event"] == "adopted") && e["pid"].as_u64() == Some(u64::from(pid)))
                            .find_map(|e| Some((e["station"].as_str()?.to_owned(), e["kind"].as_str()?.to_owned())))
                            .unwrap_or_else(|| ("?".to_owned(), "unknown".to_owned()))
                    };
                    (pid, program, station, kind)
                })
                .collect();
            out.sort();
            Some(out)
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            None
        }
    }

    /// Kills everything (see the type's docs). Safe to call more than once.
    pub fn kill_everything(&mut self) {
        let pids: Vec<u32> = self.frozen.iter().map(|f| f.pid).collect();
        for pid in pids {
            self.thaw(pid);
        }
        // The supervisors by their handles first (so none starts anything again), then every
        // process proven ours, by its start time alone, whatever the clock did since.
        for s in &mut self.sups {
            if matches!(s.child.try_wait(), Ok(None)) {
                let _ = s.child.kill();
            }
            let _ = s.child.wait();
        }
        self.learn();
        for &(pid, program, start) in &self.known {
            os::kill_if_ours(pid, program, start);
        }
        for e in self.all_events() {
            let (Some(pid), Some(kind)) = (e["pid"].as_u64(), e["kind"].as_str()) else { continue };
            let program = program_of(kind);
            if let Some(start) = self.ours(pid as u32, program) {
                os::kill_if_ours(pid as u32, program, start);
            }
        }
        for (pid, program, _, _) in self.processes().unwrap_or_default() {
            if let Some(start) = self.ours(pid, &program) {
                os::kill_if_ours(pid, &program, start);
            }
        }
    }
}

impl Rig {
    /// Stops the supervisor an earlier harness of this very run left running (it was killed
    /// hard; its stations play on, and a new supervisor adopts them). Only an `aired-station`
    /// whose command line names this run's folder and that started after the run began.
    /// How many were stopped.
    pub fn stop_leftover_supervisors(&mut self) -> usize {
        let mut n = 0;
        for (pid, program, _, _) in self.processes().unwrap_or_default() {
            if program != "aired-station" {
                continue;
            }
            if let Some(start) = self.ours(pid, "aired-station") {
                if os::kill_if_ours(pid, "aired-station", start) {
                    n += 1;
                }
            }
        }
        n
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.kill_everything();
    }
}

/// The control API of the running supervisor: its port (from `<runtime>/api-port`) and token.
pub struct Api {
    pub port: u16,
    token: String,
}

/// One answer: status, body, and when the request was sent and the answer was in (wall ns).
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub body: Value,
    pub sent_ns: u64,
    pub answered_ns: u64,
}

impl Api {
    /// Waits up to `timeout` for `<rt>/api-port` and reads the token.
    pub fn of(rt: &Path, timeout: Duration) -> Result<Api, String> {
        let port_file = rt.join("api-port");
        let end = Instant::now() + timeout;
        loop {
            if let Some(port) = fs::read_to_string(&port_file).ok().and_then(|t| t.trim().parse::<u16>().ok()) {
                let token = fs::read_to_string(rt.join("api-token")).map_err(|e| format!("api-token: {e}"))?;
                return Ok(Api { port, token: token.trim().to_owned() });
            }
            if Instant::now() >= end {
                return Err(format!("{} was not written", port_file.display()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn call(&self, method: &str, path: &str, body: &str) -> Result<Answer, String> {
        use std::io::{Read, Write};
        let sent_ns = wall_ns();
        let mut s = std::net::TcpStream::connect(("127.0.0.1", self.port)).map_err(|e| format!("connecting: {e}"))?;
        s.set_read_timeout(Some(Duration::from_secs(15))).map_err(|e| e.to_string())?;
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.token,
            body.len()
        );
        s.write_all(req.as_bytes()).map_err(|e| format!("sending: {e}"))?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).map_err(|e| format!("reading the answer: {e}"))?;
        let answered_ns = wall_ns();
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text.split_once("\r\n\r\n").ok_or("no header end in the answer")?;
        let status = head.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or("no status in the answer")?;
        Ok(Answer { status, body: serde_json::from_str(body).unwrap_or(Value::Null), sent_ns, answered_ns })
    }

    pub fn command(&self, station: &str, body: &Value) -> Result<Answer, String> {
        self.call("POST", &format!("/api/v1/stations/{station}/commands"), &body.to_string())
    }
}

/// The folder of the Aired programs (`aired-station` and the programs it starts).
pub fn programs_dir() -> PathBuf {
    bin_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_not_proven_yet_is_tried_again() {
        let d = tempfile::tempdir().unwrap();
        let mut rig = Rig::new(d.path(), d.path().join("aired.json"), d.path().join("run"), d.path().to_path_buf()).unwrap();
        // A pid no process has: it cannot be proven ours now; it is kept to try again.
        rig.take_in(vec![serde_json::json!({ "event": "started", "pid": 4_194_303, "kind": "engine-a" })]);
        assert_eq!(rig.pending.len(), 1);
        for _ in 0..LEARN_TRIES {
            rig.take_in(Vec::new());
        }
        assert!(rig.pending.is_empty(), "given up after {LEARN_TRIES} tries");
        assert!(rig.known.is_empty());
    }

    #[test]
    fn events_are_read_once_each() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("supervisor-0.out");
        let mut at = 0;
        assert!(new_lines(&p, &mut at).is_empty(), "no file yet");
        std::fs::write(&p, "{\"pid\":1}\n{\"pid\":2}\n{\"pi").unwrap();
        assert_eq!(new_lines(&p, &mut at).len(), 2);
        assert!(new_lines(&p, &mut at).is_empty(), "nothing new: nothing read again");
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        std::io::Write::write_all(&mut f, b"d\":3}\n").unwrap();
        let v = new_lines(&p, &mut at);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0]["pid"], 3, "the line written in two parts is read whole, once");
    }

    #[test]
    fn a_clock_stepped_back_needs_its_slack() {
        let began = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        // Started 1 s after the run began, then the clock went back 8 s: it now seems to have
        // started 7 s before.
        let seen = began - Duration::from_secs(7);
        assert!(!started_during(seen, began, Duration::ZERO));
        assert!(started_during(seen, began, Duration::from_secs(10)));
        assert!(started_during(began, began, Duration::ZERO));
        assert!(!started_during(began - Duration::from_secs(60), began, Duration::from_secs(10)), "an old process is never ours");
    }
}
