//! `aired-station --settings aired.json`: the supervisor. Runs until stopped (Ctrl-C, SIGTERM,
//! SIGHUP; on Windows Ctrl-C, Ctrl-Break, console close or shutdown), then stops every process
//! politely and exits 0. With `--leave-running` it exits without stopping them (a supervisor
//! started later adopts them). `--check` loads the settings, prints them in plain words (or
//! the error) and exits.
//!
//! Every event is one JSON line on standard output:
//! `{"wall_ms":…,"event":"started","station":"wxyz-fm","kind":"engine-a","pid":1234}`, with
//! `event` one of `supervisor_started`, `adopted` (with `pid`), `unknown` (with `pid`: a
//! process of that kind runs that cannot be verified as started by a supervisor but shows it
//! is this station's: left alone, nothing started while it does; repeated every minute),
//! `started` (with `pid`), `record_failed` (with `pid` and `error`: started, but its child
//! record could not be written), `died` (with `code`, null when not known, and `error` when
//! the program could not be started), `hang_killed`, `crash_loop`, `watch_gap` (with `ms`
//! and no `kind`: the supervisor was held up; at most one a minute per station),
//! `supervisor_stopped`, `log_loaded` (with `date` and `fixed_start`: a reload loaded a log),
//! `supervisor_error` (with `error`: a look at a station or a command failed inside the
//! supervisor and was given up) and `events_dropped` (with `count`: lines not written because
//! standard output was not being read; see [`aired_station::emit`]). The record of what aired (one thread per station, see
//! [`aired_station::aired`]) adds `aired_gap` (with `from_block`, `to_block`: the record was
//! too old and restarts 48 h back), `aired_error` (with `error`; once until it works again),
//! `aired_recovered` (it works again after an `aired_error`), `aired_missing` (with `item_id`
//! and `title`: an item written as dropped because its file was missing) and `aired_panic`
//! (with `error`; it starts again from its cursor 10 s later).
//!
//! Each station also has its watchers ([`aired_station::watch`]: alarms, the silence watch,
//! the log folder), on threads of their own. Alarms are not printed: they are kept per
//! station in `state/alarms.jsonl` ([`aired_station::alarms`]).
//!
//! The control API ([`aired_station::api`]) adds `api_started` (with `address` and `port`)
//! or `api_refused` (with `error`: it did not start, and the supervisor runs on without it).
//! Commands from it are carried out here, in the main loop, between ticks
//! ([`aired_station::commands`]); each station's status is made by a producer thread of its
//! own ([`aired_station::status`]). `restarted` (with `kind`) marks an engine killed and
//! started again for a command that came too late for what it had rendered, and
//! `late_command_gave_up` a restart of the engines that could not be done safely within 30 s
//! (the `late-command` alarm).
//!
//! With no station in the settings it runs the control API and nothing else, waiting for
//! setup (`waiting_for_setup`). When setup has written new settings
//! ([`aired_station::setup::request_restart`]) the main loop ends as with `--leave-running`
//! and the supervisor exits with [`EXIT_RESTART_ME`] (75), to be started again.
//! `aired-station service …` is handed to [`aired_station::service::run`] before anything
//! else.
//!
//! Exit codes: 0 after a stop (or `--check` of good settings), 1 when another supervisor
//! holds the runtime folder or the lock cannot be taken, 2 for bad arguments or settings, 75
//! to be started again.

use aired_station::aired::{RecorderEvent, Runner, run_recorder};
use aired_station::access::{self, AccessShared};
use aired_station::api::{self, AccessRoutes, Backend, LibraryRoutes, RouteSet, RunMode, SetupRoutes, StationApi, SupervisorBackend, SystemInfo};
use aired_station::commands::{self, CommandMsg, RecentIds};
use aired_station::emit::Emitter;
use aired_station::status::{StatusShared, StatusSource, start_producer};
use aired_station::os::{self, LockError};
use aired_station::service::{self, EXIT_RESTART_ME};
use aired_station::watch::{Watch, WatchMsg};
use aired_station::{LOCK_FILE, Settings, Station, StationEvent, settings, setup};
use clap::Parser;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often every station is looked at.
const TICK: Duration = Duration::from_millis(20);

#[derive(Parser)]
#[command(about = "Aired supervisor: starts and watches every process of each station")]
struct Args {
    /// The settings file (aired.json).
    #[arg(long)]
    settings: PathBuf,
    /// Load and check the settings, say what they mean, and exit.
    #[arg(long)]
    check: bool,
    /// On stop, exit without stopping the stations' processes.
    #[arg(long)]
    leave_running: bool,
}

fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The writer of the event lines (a thread of its own, see [`aired_station::emit`]).
static EVENTS: OnceLock<Emitter> = OnceLock::new();

/// One event line on stdout. Never waits for it: a stdout that blocks (a click in a Windows
/// console window, a pipe nobody reads) or is closed must not hold up or stop the supervisor.
fn emit(mut line: Value) {
    line["wall_ms"] = json!(wall_ms());
    EVENTS.get_or_init(|| Emitter::start(Box::new(std::io::stdout()))).emit(line.to_string());
}

/// At exit: gives the last lines 200 ms to be written, no longer.
fn drain_events() {
    if let Some(e) = EVENTS.get() {
        e.drain(Duration::from_millis(200));
    }
}

fn say(text: &str) {
    let _ = writeln!(std::io::stderr(), "aired-station: {text}");
}

fn report(station: &Station, ev: &StationEvent) {
    let kind = ev.kind();
    let proc = kind.and_then(|k| station.procs().iter().find(|p| p.kind() == k));
    let mut line = json!({"station": station.settings().id});
    if let Some(k) = kind {
        line["kind"] = json!(k.label());
    }
    let event = match ev {
        StationEvent::Started { pid, .. } => {
            line["pid"] = json!(pid);
            "started"
        }
        StationEvent::Adopted { pid, .. } => {
            line["pid"] = json!(pid);
            "adopted"
        }
        StationEvent::Unknown { pid, .. } => {
            line["pid"] = json!(pid);
            "unknown"
        }
        StationEvent::Died { code, .. } => {
            line["code"] = json!(code);
            if let Some(e) = proc.and_then(|p| p.last_error()) {
                line["error"] = json!(e);
            }
            "died"
        }
        StationEvent::RecordFailed { pid, error, .. } => {
            line["pid"] = json!(pid);
            line["error"] = json!(error);
            "record_failed"
        }
        StationEvent::WatchGap { ms, gaps } => {
            line["ms"] = json!(ms);
            line["gaps_in_last_minute"] = json!(gaps);
            "watch_gap"
        }
        StationEvent::HangKilled(_) => "hang_killed",
        StationEvent::CrashLoop(_) => "crash_loop",
        StationEvent::Restarted(_) => "restarted",
        StationEvent::LateCommandGaveUp => "late_command_gave_up",
        StationEvent::ClockMovedBack => "clock_moved_back",
        StationEvent::LogStart { date, fixed } => {
            line["date"] = json!(date);
            line["fixed_start"] = json!(fixed);
            "log_loaded"
        }
        StationEvent::SupervisorError(what) => {
            line["error"] = json!(what);
            "supervisor_error"
        }
        StationEvent::HangKillWithheld(_) => "hang_kill_withheld",
        StationEvent::StatusUnreadable { secs, .. } => {
            line["seconds"] = json!(secs);
            "status_unreadable"
        }
    };
    line["event"] = json!(event);
    emit(line);
}

/// Starts `station`'s record of what aired on a thread of its own; it ends soon after `stop`.
/// Its events also go to the station's watch (`watch`), for the alarms.
fn start_recorder(
    station: &Station,
    watch: std::sync::mpsc::Sender<WatchMsg>,
    stop: &'static AtomicBool,
) -> Option<std::thread::JoinHandle<()>> {
    let id = station.settings().id.clone();
    let runner = match Runner::for_station(station.settings(), station.runtime_dir()) {
        Ok(r) => r,
        Err(e) => {
            emit(json!({"event": "aired_error", "station": id, "error": format!("cannot start the record: {e}")}));
            return None;
        }
    };
    let spawned = std::thread::Builder::new().name(format!("aired-{id}")).spawn(move || {
        let report = |ev: RecorderEvent| {
            let _ = watch.send(WatchMsg::Recorder(ev.clone()));
            let line = match ev {
                RecorderEvent::Gap { from_block, to_block } => {
                    json!({"event": "aired_gap", "station": id, "from_block": from_block, "to_block": to_block})
                }
                RecorderEvent::Error(e) => json!({"event": "aired_error", "station": id, "error": e}),
                RecorderEvent::Panicked(e) => json!({"event": "aired_panic", "station": id, "error": e}),
                RecorderEvent::Recovered => json!({"event": "aired_recovered", "station": id}),
                RecorderEvent::MissingDropped { item_id, title } => {
                    json!({"event": "aired_missing", "station": id, "item_id": item_id, "title": title})
                }
            };
            emit(line);
        };
        run_recorder(&runner, stop, &report);
    });
    match spawned {
        Ok(h) => Some(h),
        Err(e) => {
            emit(json!({"event": "aired_error", "station": station.settings().id, "error": format!("cannot start the record: {e}")}));
            None
        }
    }
}

/// Starts the control API (see [`api::start`]); the commands it sends come out of the
/// receiver. None (and `api_refused`) when it does not start.
fn start_api(
    settings: &Settings,
    system: SystemInfo,
    stations: &[Station],
    watches: &[Watch],
    shared: &[Arc<StatusShared>],
    access: &[Arc<AccessShared>],
    stop: &'static AtomicBool,
) -> Option<Receiver<CommandMsg>> {
    let (tx, rx) = channel();
    let backend = SupervisorBackend {
        stations: stations
            .iter()
            .zip(watches)
            .zip(shared)
            .zip(access)
            .map(|(((st, w), sh), ac)| StationApi {
                settings: st.settings().clone(),
                status: sh.clone(),
                alarms: w.alarms.clone(),
                access: ac.clone(),
            })
            .collect(),
        commands: Mutex::new(tx),
        system,
    };
    let backend: Arc<dyn Backend> = Arc::new(backend);
    let extra: Vec<Box<dyn RouteSet>> = vec![Box::new(AccessRoutes), Box::new(SetupRoutes), Box::new(LibraryRoutes)];
    match api::start(settings, backend, extra, stop) {
        Ok(addr) => {
            emit(json!({"event": "api_started", "address": addr.ip().to_string(), "port": addr.port()}));
            Some(rx)
        }
        Err(e) => {
            emit(json!({"event": "api_refused", "error": e}));
            None
        }
    }
}

fn join_recorders(recorders: Vec<Option<std::thread::JoinHandle<()>>>) {
    for h in recorders.into_iter().flatten() {
        let _ = h.join();
    }
}

fn main() -> ExitCode {
    // Read as OS strings: an argument that is not text (a file name in another encoding) is
    // clap's plain error below, never a crash here.
    if std::env::args_os().nth(1).is_some_and(|a| a == "service") {
        let rest: Vec<String> = std::env::args_os().skip(2).map(|a| a.to_string_lossy().into_owned()).collect();
        return service::run(&rest);
    }
    let args = Args::parse();
    let settings: Settings = match settings::load(&args.settings) {
        Ok(s) => s,
        Err(e) => {
            say(&format!("{}: {e}", args.settings.display()));
            return ExitCode::from(2);
        }
    };
    if args.check {
        let mut text = settings.summary();
        let port_warning = api::port_file_warning(&settings.runtime_dir);
        for warning in access::key_warnings(&settings).into_iter().chain(port_warning) {
            text.push_str(&warning);
            text.push('\n');
        }
        let _ = write!(std::io::stdout(), "{text}");
        return ExitCode::SUCCESS;
    }
    // A fault inside the supervisor (a panic on any of its threads) is caught where it
    // happens and the work goes on; its message must not go to stderr, where a clicked
    // Windows console window would hold the thread up. It goes out as an event line instead,
    // through the writer that never waits.
    std::panic::set_hook(Box::new(|info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_owned());
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line()));
        emit(json!({"event": "panic", "thread": std::thread::current().name(), "message": message, "at": at}));
    }));
    let lock_path = settings.runtime_dir.join(LOCK_FILE);
    // A client checking that Aired is running holds the lock shared for a moment
    // (`aired-client`): a start that meets it tries again for up to 2 seconds.
    let lock_tries = Instant::now() + Duration::from_secs(2);
    let _lock = match std::iter::repeat_with(|| os::lock(&lock_path))
        .find(|r| {
            let again = matches!(r, Err(LockError::Held(_))) && Instant::now() < lock_tries;
            if again {
                std::thread::sleep(Duration::from_millis(50));
            }
            !again
        })
        .expect("repeat_with never ends")
    {
        Ok(l) => l,
        Err(LockError::Held(pid)) => {
            // The pid in the file is named only when that process is alive now: it may be an
            // earlier supervisor's, and the lock held by something else.
            match pid.filter(|p| os::alive(*p)) {
                Some(p) => say(&format!(
                    "another aired-station (pid {p}) is already running for {}; only one may run at a time",
                    settings.runtime_dir.display()
                )),
                None => say(&format!(
                    "another program holds Aired's lock file ({}), so Aired has not started: only one aired-station may run \
                     for {}. If none is running, find what holds that file, or restart the computer.",
                    lock_path.display(),
                    settings.runtime_dir.display()
                )),
            }
            return ExitCode::from(1);
        }
        Err(LockError::Io(e)) => {
            say(&format!("cannot take the lock {}: {e}", lock_path.display()));
            return ExitCode::from(1);
        }
    };
    let stop = aired_proc::install_stop_handlers();
    aired_proc::suppress_crash_dialogs();
    let exe_dir = match std::env::current_exe() {
        Ok(p) => p.parent().map(PathBuf::from).unwrap_or_default(),
        Err(e) => {
            say(&format!("cannot find its own program folder: {e}"));
            return ExitCode::from(1);
        }
    };
    emit(json!({"event": "supervisor_started", "pid": std::process::id(), "stations": settings.stations.len()}));
    let mut stations: Vec<Station> =
        settings.stations.iter().map(|s| Station::start(s, &settings, &exe_dir)).collect();
    let watches: Vec<Watch> = stations.iter().map(|st| Watch::start(st.settings(), st.runtime_dir(), stop)).collect();
    let recorders: Vec<_> = stations.iter().zip(&watches).map(|(st, w)| start_recorder(st, w.sender(), stop)).collect();
    let shared: Vec<Arc<StatusShared>> = stations.iter().map(|_| Arc::new(StatusShared::default())).collect();
    let access: Vec<Arc<AccessShared>> = stations.iter().map(|st| Arc::new(AccessShared::new(st.state_dir()))).collect();
    let producers: Vec<_> = stations
        .iter()
        .zip(&watches)
        .zip(&shared)
        .zip(&access)
        .map(|(((st, w), sh), ac)| {
            let src = StatusSource::new(st.settings(), st.runtime_dir(), sh.clone(), w.alarms.clone(), w.disk_free.clone())
                .with_access(ac.clone());
            start_producer(src, stop)
                .map_err(|e| emit(json!({"event": "status_error", "station": st.settings().id, "error": e.to_string()})))
                .ok()
        })
        .collect();
    if settings.setup_needed() {
        emit(json!({"event": "waiting_for_setup"}));
    }
    // The folder of the settings file: where setup keeps Aired's own files.
    let data_dir = std::path::absolute(&args.settings).ok().and_then(|p| p.parent().map(PathBuf::from));
    let system = SystemInfo { data_dir, run_mode: RunMode::ByHand };
    let commands = start_api(&settings, system, &stations, &watches, &shared, &access, stop);
    // The key files exist now. One the person's key that others can read is an alarm on every
    // station (and an event, for a supervisor with none); the file itself is left as it is.
    let key_alarm = access::operator_key_alarm(&settings);
    if let Some(text) = &key_alarm {
        emit(json!({"event": "key_readable", "error": text.one_line()}));
    }
    for w in &watches {
        let mut alarms = w.alarms.lock().unwrap_or_else(|e| e.into_inner());
        match &key_alarm {
            Some(text) => alarms.raise_text(access::OPERATOR_KEY_ALARM, aired_station::alarms::Severity::Warning, text),
            None => alarms.clear(access::OPERATOR_KEY_ALARM),
        }
    }
    // The request ids of the commands done in the last 10 minutes, read back from each
    // station's audit: a retry sent after this supervisor was started again is not carried out
    // a second time.
    let mut recent: Vec<RecentIds> = stations
        .iter()
        .map(|st| RecentIds::from_audit(st.state_dir(), time::OffsetDateTime::now_utc(), Instant::now()))
        .collect();
    // After a look at a station panicked: when it is next looked at (a second later, so a
    // fault that repeats does not spin), and when the fault was last reported.
    let mut look_after: Vec<Option<Instant>> = stations.iter().map(|_| None).collect();
    let mut fault_reported: Vec<Option<Instant>> = stations.iter().map(|_| None).collect();
    // Reports a fault inside the supervisor at once (event line and alarm), at most every 10 s
    // per station: not through the station's next look, which may fail the same way.
    let fault = |st: &Station, w: &Watch, reported: &mut Option<Instant>, what: &str| {
        let now = Instant::now();
        if reported.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(10)) {
            return;
        }
        *reported = Some(now);
        let ev = StationEvent::SupervisorError(what.to_owned());
        report(st, &ev);
        w.station_events(&[ev]);
    };
    while !stop.load(Ordering::SeqCst) && !setup::restart_requested() {
        let now = Instant::now();
        for (i, ((st, w), sh)) in stations.iter_mut().zip(&watches).zip(&shared).enumerate() {
            if look_after[i].is_some_and(|t| now < t) {
                continue;
            }
            // A panic in one look must not end the supervisor (the processes on air would
            // play on unwatched): it is reported and the station is looked at again a second
            // later.
            let events = match catch_unwind(AssertUnwindSafe(|| st.tick(now))) {
                Ok(events) => {
                    look_after[i] = None;
                    events
                }
                Err(_) => {
                    look_after[i] = Some(now + Duration::from_secs(1));
                    fault(st, w, &mut fault_reported[i], "watching the station's processes");
                    Vec::new()
                }
            };
            for ev in &events {
                report(st, ev);
            }
            w.station_events(&events);
            sh.share_procs(st);
        }
        let Some(rx) = &commands else {
            std::thread::sleep(TICK);
            continue;
        };
        // The wait between looks ends at once when a command arrives: it is taken without
        // waiting out the tick. Each command is answered at once (an engine restart it starts
        // goes on in the ticks).
        let mut next = match rx.recv_timeout(TICK) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(TICK);
                None
            }
        };
        while let Some(msg) = next.take().or_else(|| rx.try_recv().ok()) {
            let i = msg.station;
            let (Some(st), Some(ids)) = (stations.get_mut(i), recent.get_mut(i)) else { continue };
            let (id, principal) = (msg.request.request_id.clone(), msg.request.principal);
            // A panic while carrying a command out must not end the supervisor. Its answer
            // is dropped with it (the API then says it may or may not have been done), and
            // the same request id sent again gets that answer, not a second go.
            if catch_unwind(AssertUnwindSafe(|| commands::handle(st, ids, msg))).is_err() {
                if let Some(id) = id {
                    ids.insert(principal, &id, Instant::now(), Err(commands::failed_part_way()));
                }
                *st.command_planner() = None;
                if let Some(w) = watches.get(i) {
                    fault(st, w, &mut fault_reported[i], "carrying out a command");
                }
            }
        }
    }
    // Asked to start again with new settings: the stations are left running (the next
    // supervisor adopts them) and the threads are told to end.
    let restart = setup::restart_requested();
    if restart {
        stop.store(true, Ordering::SeqCst);
    }
    for h in producers.into_iter().flatten() {
        let _ = h.join();
    }
    if args.leave_running || restart {
        join_recorders(recorders);
        watches.into_iter().for_each(Watch::join);
        emit(json!({"event": "supervisor_stopped", "left_running": true}));
        drain_events();
    } else {
        // Every station at once: each takes up to about 4 s.
        std::thread::scope(|s| {
            for st in &mut stations {
                s.spawn(|| st.stop());
            }
        });
        join_recorders(recorders);
        watches.into_iter().for_each(Watch::join);
        emit(json!({"event": "supervisor_stopped", "left_running": false}));
        drain_events();
    }
    // The API is gone with this process: the port file must not name a port that is now
    // anyone's.
    api::remove_port_file(&settings.runtime_dir);
    aired_proc::stop_finished();
    if restart { ExitCode::from(EXIT_RESTART_ME) } else { ExitCode::SUCCESS }
}
