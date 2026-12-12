//! `aired-library`: keeps a station's library index up to date, lists it, imports playlists as
//! logs and prepares the fallback player's files.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use aired_library::{
    ALIVE_EVERY_MS, Folders, Index, LibraryStatus, TestMode, LockError, Progress, Row, ScanReport, Status, WatchMemory,
    lock_station, missing_store_files_with, read_status, run_pass, store_is_away_with, sweep_with, wall_clock_ns,
    write_status,
};
use aired_library::takeover::{EngineSeen, OutputSeen, Watching, take_over};
use aired_log::{Item, Kind, Log, Segue, Timing};
use aired_media::PROGRAM_RATE;
use clap::{Parser, Subcommand};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};

#[derive(Parser)]
#[command(name = "aired-library", about = "Aired library: index, playlists, fallback files")]
struct Cli {
    /// The station's root folder (holds logs/, fallback/, store/, state/, library.sqlite and,
    /// unless --audio-dir says otherwise, audio/).
    #[arg(long)]
    station_dir: PathBuf,
    /// The station's audio folder, if it is not `<station-dir>/audio`. It may be anywhere (another
    /// disk, a share); the library names files by their path inside it.
    #[arg(long, global = true)]
    audio_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scan audio/ once and print what changed.
    Scan {
        /// Give appended rows this effective time (Unix ns) instead of the wall clock.
        #[arg(long, hide = true)]
        effective_ns: Option<u64>,
        /// Mark files removed even when more than half of the library (and more than 10 files)
        /// vanished at once, which is otherwise held back as a missing or unmounted folder.
        #[arg(long)]
        apply_removals: bool,
    },
    /// Scan in a loop until stopped (Ctrl-C or SIGTERM). A new or changed file is analysed once
    /// two passes in a row find it the same size and modification time; the report goes to
    /// stderr.
    Watch {
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
        interval_seconds: u64,
        /// With --station: write `<runtime-dir>/<station>/library.pid` while running (removed
        /// on a clean stop), so a restarted supervisor finds this process and adopts it.
        #[arg(long, requires = "station")]
        runtime_dir: Option<PathBuf>,
        /// The station id, for the pid file (see --runtime-dir).
        #[arg(long, requires = "runtime_dir")]
        station: Option<String>,
        /// For tests only: while this file exists, the watch behaves exactly as if the disk
        /// of converted audio had less free space than it must keep (nothing is converted,
        /// "disk full" in the status and the report).
        #[arg(long, hide = true)]
        test_pretend_disk_full_file: Option<PathBuf>,
    },
    /// Delete the store files of rows superseded or removed more than 8 days ago, and files
    /// no row names that are older than that (`watch` does this once an hour).
    Sweep,
    /// One line per file: its newest row.
    List {
        /// Only files that are rejected (not those removed).
        #[arg(long)]
        rejected: bool,
    },
    /// Write fallback/0001.wav, 0002.wav… (48 kHz stereo 16-bit) from files or categories.
    PrepareFallback {
        #[arg(long, default_value_t = -18.0, allow_negative_numbers = true)]
        target_lufs: f64,
        /// Paths relative to audio/, or category names.
        #[arg(required = true)]
        items: Vec<String>,
    },
    /// Turn an M3U or CSV playlist into logs, one per local day touched: written to logs/ and
    /// published for the engines (a log for a day on air takes over at its next timed event).
    ImportPlaylist {
        playlist: PathBuf,
        /// When the first item starts: RFC 3339 with a UTC offset.
        #[arg(long)]
        start: String,
        /// Station id; defaults to the station folder's name.
        #[arg(long)]
        station: Option<String>,
        /// Overwrite logs that already exist in logs/.
        #[arg(long)]
        replace: bool,
        /// The station's runtime folder. Not needed when the station's watch has run: the
        /// runtime folder it was started with is used. While the station is on air the log
        /// takes over 2.5 s after what it is playing; when no sound output is found playing,
        /// 8 s from now by the station computer's clock; only when nothing of the station
        /// is found running, 8 s from now by this computer's clock.
        #[arg(long)]
        runtime_dir: Option<PathBuf>,
    },
}

/// Exit status of a scan (or other one-off command) when another library program holds the
/// station's lock. A watch never exits with it: it waits for the lock.
const EXIT_BUSY: u8 = 3;

/// Why a command failed, and the exit status to give.
struct Failure {
    code: u8,
    message: String,
}

impl From<String> for Failure {
    fn from(message: String) -> Failure {
        Failure { code: 1, message }
    }
}

impl From<LockError> for Failure {
    fn from(e: LockError) -> Failure {
        let code = if matches!(e, LockError::Held(_)) { EXIT_BUSY } else { 1 };
        Failure { code, message: e.to_string() }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let dir = &cli.station_dir;
    let folders = Folders::with_audio(dir, cli.audio_dir.as_deref());
    let result: Result<(), Failure> = match cli.command {
        Command::Scan { effective_ns, apply_removals } => cmd_scan(&folders, effective_ns, apply_removals),
        Command::Watch { interval_seconds, runtime_dir, station, test_pretend_disk_full_file } => cmd_watch(
            &folders,
            interval_seconds,
            runtime_dir.as_deref().zip(station.as_deref()),
            test_pretend_disk_full_file.as_deref(),
        ),
        Command::Sweep => cmd_sweep(dir).map_err(Failure::from),
        Command::List { rejected } => cmd_list(dir, rejected).map_err(Failure::from),
        Command::PrepareFallback { target_lufs, items } => {
            cmd_prepare_fallback(&folders, target_lufs, &items).map_err(Failure::from)
        }
        Command::ImportPlaylist { playlist, start, station, replace, runtime_dir } => {
            cmd_import(&folders, &playlist, &start, station, replace, runtime_dir.as_deref()).map_err(Failure::from)
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure { code, message }) => {
            // Not eprintln!: a closed stderr must not turn an error exit into a panic.
            let _ = writeln!(std::io::stderr(), "aired-library: {message}");
            ExitCode::from(code)
        }
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ---- scan, watch, list ----

fn report_lines(r: &ScanReport) -> Vec<String> {
    let mut lines = vec![format!(
        "added {}, updated {}, unchanged {}, removed {}, rejected {}, waiting {}, converted {}, disk full {}, \
         errors {}",
        r.added,
        r.updated,
        r.unchanged,
        r.removed,
        r.rejected.len(),
        r.waiting,
        r.converted,
        r.disk_full,
        r.errors.len()
    )];
    lines.extend(r.rejected.iter().map(|(path, why)| format!("rejected\t{path}\t{why}")));
    lines.extend(r.errors.iter().map(|e| format!("error\t{e}")));
    lines
}

/// Exit 0 even when files were rejected; 3 when another library program is working on the
/// station (nothing is done); 1 when something kept the scan from recording a file (an
/// unreadable folder, an index error).
fn cmd_scan(folders: &Folders, effective_ns: Option<u64>, apply_removals: bool) -> Result<(), Failure> {
    let _lock = lock_station(&folders.station)?;
    let mut ix = Index::open_rw(&folders.station).map_err(err)?;
    let r = run_pass(
        folders,
        &mut ix,
        effective_ns,
        None,
        &mut aired_media::write_store_file,
        &|| false,
        apply_removals,
        &mut |_| {},
    );
    for line in report_lines(&r) {
        println!("{line}");
    }
    match r.errors.len() {
        0 => Ok(()),
        n => Err(format!("{n} error(s) during the scan; see above").into()),
    }
}

/// How often a watch waiting for the station's lock tries it again.
const LOCK_RETRY: Duration = Duration::from_millis(500);

/// Scans every `interval_seconds` until a stop signal. Long-running, so it writes through the
/// shared logger (stderr, never blocking, never panicking on a closed pipe), not print macros.
///
/// When another library program holds the station's lock (a scan run by hand), the watch
/// waits for it instead of stopping: the supervisor takes any stop for a crash. Meanwhile it
/// does nothing but say in its status that it is waiting, with its sign of life, and it takes
/// over as soon as the lock is free. (A second watch beside a running one, which the
/// supervisor never starts, waits the same way; meanwhile both write the status file, so it
/// says "waiting" at times though the running watch is working.)
fn cmd_watch(
    folders: &Folders,
    interval_seconds: u64,
    pid_at: Option<(&Path, &str)>,
    pretend_full: Option<&Path>,
) -> Result<(), Failure> {
    // Panics (caught ones too) become one non-blocking log line, never a stderr write.
    aired_proc::install_panic_hook();
    let stop = aired_proc::install_stop_handlers();
    if let Some((_, station)) = pid_at.filter(|(_, s)| !aired_log::valid_station_id(s)) {
        return Err(format!("bad station id {station:?} (must match ^[a-z0-9-]{{1,32}}$)").into());
    }
    let stopping = || stop.load(Ordering::SeqCst);
    let dir = folders.station.as_path();
    // What the last watch found stands until this one has looked (the supervisor's alarms
    // read it); how far its pass had got does not.
    let mut start = read_status(dir).ok().flatten().unwrap_or_default();
    start.pass_files_done = 0;
    start.pass_files_total = 0;
    start.waiting_for_lock = false;
    start.lock_holder_pid = None;
    start.test_mode = None;
    let pulse = Pulse::new(dir, start);
    let pid_path = pid_at.map(|(runtime_dir, station)| aired_proc::pid_file_path(runtime_dir, station, "library"));
    let write_pid = |path: &Path| {
        aired_proc::PidFile::write(path).map_err(|e| Failure::from(format!("cannot write {}: {e}", path.display())))
    };
    let mut pid_file = None;
    let mut waiting = false;
    let mut pid_decided = false;
    let _lock = loop {
        match lock_station(dir) {
            Ok(lock) => break lock,
            Err(LockError::Held(holder)) => {
                if !waiting {
                    waiting = true;
                    let who = holder.map_or_else(String::new, |p| format!(" (process {p})"));
                    aired_proc::say(format!(
                        "waiting\tanother library program{who} is working on this station; this watch starts when it has finished"
                    ));
                    {
                        let mut st = pulse.status.borrow_mut();
                        st.waiting_for_lock = true;
                        st.lock_holder_pid = holder;
                    }
                    pulse.write();
                } else {
                    pulse.alive();
                }
                // The supervisor finds its watch by the pid file, so a watch waiting for a scan
                // by hand writes it now. It is left alone when it names the program holding
                // the lock (that is a watch already, and keeps its place), and while the
                // holder is not known yet (it has the lock but has not written its pid):
                // looked at again on the next turn.
                if let (Some(path), Some(holder), false) = (&pid_path, holder, pid_decided) {
                    pid_decided = true;
                    if aired_proc::read_pid_file(path).map(|r| r.pid) != Some(holder) {
                        pid_file = Some(write_pid(path)?);
                    }
                }
                let until = Instant::now() + LOCK_RETRY;
                while Instant::now() < until {
                    if stopping() {
                        aired_proc::say("stopped");
                        aired_proc::log::flush(Duration::from_secs(2));
                        aired_proc::stop_finished();
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Err(e) => return Err(e.into()),
        }
    };
    if waiting {
        aired_proc::say("the other library program has finished; this watch takes over");
        let mut st = pulse.status.borrow_mut();
        st.waiting_for_lock = false;
        st.lock_holder_pid = None;
    }
    if let Some(path) = &pid_path
        && pid_file.is_none()
    {
        pid_file = Some(write_pid(path)?);
    }
    let _pid_file = pid_file;
    // Temporary status files left by a library program that stopped half-way: 10 minutes
    // old, so that a write held up by a very slow disk never has its file taken from under it.
    aired_library::remove_stale_temporary_files(dir, Duration::from_secs(600));
    // For import-playlist, which finds the station's sound outputs from it.
    if let Some((runtime_dir, _)) = pid_at
        && let Err(e) = aired_library::write_runtime_dir(dir, &std::path::absolute(runtime_dir).unwrap_or(runtime_dir.to_path_buf()))
    {
        aired_proc::say(format!("error\tcannot record the runtime folder in {}: {e}", dir.join("state").display()));
    }
    let result = watch_loop(folders, interval_seconds, &stopping, &pulse, pretend_full).map_err(Failure::from);
    if result.is_ok() {
        aired_proc::say("stopped");
    }
    aired_proc::log::flush(Duration::from_secs(2));
    aired_proc::stop_finished();
    result
}

/// How often a watch sweeps old store files.
const SWEEP_EVERY: Duration = Duration::from_secs(3600);

/// The watch's status file, kept up to date: after each pass, and during one at least every
/// [`ALIVE_EVERY_MS`] while it gets on with files, so a pass that runs for hours (a first
/// import) still shows it is alive. Shared by the pass's progress calls and the converter's,
/// hence the cells.
struct Pulse<'a> {
    dir: &'a Path,
    status: RefCell<LibraryStatus>,
    written: Cell<Option<Instant>>,
    failing: Cell<bool>,
    /// The monotonic clock (a test's own in tests).
    clock: Box<dyn Fn() -> Instant + 'a>,
}

impl<'a> Pulse<'a> {
    fn new(dir: &'a Path, status: LibraryStatus) -> Pulse<'a> {
        Pulse::with_clock(dir, status, Box::new(Instant::now))
    }

    fn with_clock(dir: &'a Path, status: LibraryStatus, clock: Box<dyn Fn() -> Instant + 'a>) -> Pulse<'a> {
        Pulse { dir, status: RefCell::new(status), written: Cell::new(None), failing: Cell::new(false), clock }
    }

    /// Writes the status now, with `alive_wall_ms` set to now.
    fn write(&self) {
        let mut st = self.status.borrow_mut();
        st.alive_wall_ms = wall_clock_ns() / 1_000_000;
        self.written.set(Some((self.clock)()));
        match write_status(self.dir, &st) {
            Ok(()) => self.failing.set(false),
            // Said once, not at every try, until it works again.
            Err(e) if !self.failing.replace(true) => {
                aired_proc::say(format!("error\tcannot write {}: {e}", aired_library::status_path(self.dir).display()));
            }
            Err(_) => {}
        }
    }

    /// Writes the status if it was last written half of [`ALIVE_EVERY_MS`] ago or more.
    fn alive(&self) {
        let due = Duration::from_millis(ALIVE_EVERY_MS / 2);
        let now = (self.clock)();
        if self.written.get().is_none_or(|t| now.saturating_duration_since(t) >= due) {
            self.write();
        }
    }

    /// The pass under way has got this far.
    fn progress(&self, p: Progress) {
        {
            let mut st = self.status.borrow_mut();
            st.pass_files_done = p.done;
            st.pass_files_total = p.total;
        }
        self.alive();
    }
}

fn watch_loop(
    folders: &Folders,
    interval_seconds: u64,
    stopping: &dyn Fn() -> bool,
    pulse: &Pulse,
    pretend_full: Option<&Path>,
) -> Result<(), String> {
    // The free space of the store's disk; none while the test file exists (see
    // `--test-pretend-disk-full-file`): the pass then takes the same path as on a full disk.
    let pretending = || pretend_full.is_some_and(Path::exists);
    let free = |store: &Path| if pretending() { Ok(0) } else { aired_library::free_bytes(store) };
    // Never quietly: said at the start, on every pass while it lasts, and in the status.
    if let Some(file) = pretend_full {
        aired_proc::say(format!(
            "TEST MODE: this watch was started with --test-pretend-disk-full-file; while {} exists it pretends the disk \
             is full and converts nothing. This is for tests only: take the option out of the command that starts the \
             library.",
            file.display()
        ));
        pulse.status.borrow_mut().test_mode = pretending().then_some(TestMode::PretendingDiskFull);
    }
    let dir = folders.station.as_path();
    let mut ix = Index::open_rw(dir).map_err(err)?;
    let interval = Duration::from_secs(interval_seconds);
    let mut memory = WatchMemory::default();
    let mut first = true;
    let mut last_sweep: Option<Instant> = None;
    let mut last_full: Option<Instant> = None;
    let mut last_away: Option<Instant> = None;
    // Written at once: alive, and whether the store is away (looked at now).
    pulse.write();
    let away = store_is_away_with(dir, &ix, &mut || pulse.alive());
    {
        let mut st = pulse.status.borrow_mut();
        st.store_is_away = away.unwrap_or(st.store_is_away);
    }
    pulse.write();
    while !stopping() {
        let started = Instant::now();
        if last_sweep.is_none_or(|t| t.elapsed() >= SWEEP_EVERY) {
            last_sweep = Some(started);
            match sweep_with(dir, &ix, wall_clock_ns(), &mut || pulse.alive()) {
                Ok(0) => {}
                Ok(n) => aired_proc::say(format!("sweep: deleted {n} old store file(s)")),
                Err(e) => aired_proc::say(format!("error\tsweep: {e}")),
            }
            // With the hourly sweep: ok rows whose converted copy is gone are converted again.
            match missing_store_files_with(dir, &ix, &mut || pulse.alive()) {
                Ok(missing) if missing.is_empty() => {}
                Ok(missing) => {
                    aired_proc::say(format!("store: {} converted file(s) missing; converting again", missing.len()));
                    memory.convert_again(missing);
                }
                Err(e) => aired_proc::say(format!("error\tstore check: {e}")),
            }
        }
        // Looked at once per pass for the words; the pass itself looks before each file.
        let test_mode = pretending();
        if test_mode {
            aired_proc::say(format!("{} (this is not a real full disk)", TestMode::PretendingDiskFull.words()));
        }
        pulse.status.borrow_mut().test_mode = test_mode.then_some(TestMode::PretendingDiskFull);
        let mut convert = |s: &Path, d: &Path| aired_media::write_store_file_with(s, d, &mut || pulse.alive());
        let r = aired_library::run_pass_with_space(
            folders,
            &mut ix,
            None,
            Some(&mut memory),
            &mut convert,
            &free,
            stopping,
            false,
            &mut |p| pulse.progress(p),
        );
        // For the supervisor's alarms: what the index does not record.
        // Looked at every pass, so the alarm is up while the store is away even when no file
        // is waiting for it (cheap: see `store_is_away`). When the index cannot be read it is
        // not known: the last answer stands.
        let was_away = pulse.status.borrow().store_is_away;
        let away_now = r.store_away > 0 || store_is_away_with(dir, &ix, &mut || pulse.alive()).unwrap_or(was_away);
        {
            let mut st = pulse.status.borrow_mut();
            *st = LibraryStatus {
                held_removals: u64::from(r.held),
                disk_full: r.disk_full,
                store_away: u64::from(r.store_away),
                store_is_away: away_now,
                last_pass_wall_ms: wall_clock_ns() / 1_000_000,
                alive_wall_ms: 0,
                pass_files_done: 0,
                pass_files_total: 0,
                waiting_for_lock: false,
                lock_holder_pid: None,
                test_mode: (test_mode || pretending()).then_some(TestMode::PretendingDiskFull),
            };
        }
        pulse.write();
        let news = r.added + r.updated + r.removed > 0;
        // A file still failing with "disk full" is reported again, at most once a minute.
        let full_due = r.disk_full > 0 && last_full.is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
        if full_due {
            last_full = Some(Instant::now());
        }
        // So is a store folder that is away (it is said on every pass that has a file waiting).
        let away_due = r.store_away > 0 && last_away.is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
        if away_due {
            last_away = Some(Instant::now());
        }
        let other_errors = r.errors.len() > usize::from(r.store_away > 0);
        if first || news || full_due || away_due || !r.rejected.is_empty() || other_errors {
            for line in report_lines(&r) {
                aired_proc::say(line);
            }
        }
        first = false;
        while !stopping() && started.elapsed() < interval {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

fn describe(row: &Row) -> String {
    let head = format!("{}\tv{}", row.path, row.version);
    match (&row.status, &row.analysis) {
        (Status::Ok, Some(a)) => {
            let secs = a.frames as f64 / f64::from(PROGRAM_RATE);
            let title = match (&a.tags.artist, &a.tags.title) {
                (Some(ar), Some(t)) => format!("{ar} - {t}"),
                (None, Some(t)) => t.clone(),
                (Some(ar), None) => ar.clone(),
                (None, None) => String::new(),
            };
            let store = row.store_file.as_deref().map_or("-".to_string(), |f| format!("store/{f}"));
            format!("{head}\tok\t{secs:.3} s\t{:.1} LUFS\t{title}\t{store}", a.loudness_lufs)
        }
        (Status::Rejected(why), _) if row.is_removed() => format!("{head}\t{why}"),
        (Status::Rejected(why), _) => format!("{head}\trejected\t{why}"),
        (Status::Ok, None) => format!("{head}\tok"),
    }
}

fn cmd_list(dir: &Path, rejected_only: bool) -> Result<(), String> {
    let ix = Index::open_ro(dir).map_err(err)?;
    for row in ix.rows(u64::MAX).map_err(err)? {
        let rejected = matches!(row.status, Status::Rejected(_)) && !row.is_removed();
        if !rejected_only || rejected {
            println!("{}", describe(&row));
        }
    }
    Ok(())
}

fn cmd_sweep(dir: &Path) -> Result<(), String> {
    let ix = Index::open_ro(dir).map_err(err)?;
    let n = aired_library::sweep(dir, &ix, wall_clock_ns()).map_err(err)?;
    println!("deleted {n} old store file(s)");
    Ok(())
}

// ---- prepare-fallback ----

const NOT_RELATIVE: &str = "must be a relative path (no leading / or \\, no drive letter)";

/// Not absolute, no backslash (callers turn separators into `/` first), no drive letter.
fn plain_relative(s: &str) -> bool {
    let b = s.as_bytes();
    !(s.starts_with('/') || s.contains('\\') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'))
}

/// Why `s` cannot be a path or category relative to `audio/`, if it cannot: the same rule a
/// log's audio paths follow.
fn outside_audio(s: &str) -> Option<&'static str> {
    if s.is_empty() {
        Some("is empty")
    } else if !plain_relative(s) {
        Some(NOT_RELATIVE)
    } else if s.split('/').any(|seg| seg == "..") {
        Some("must not contain `..`")
    } else {
        None
    }
}

fn cmd_prepare_fallback(folders: &Folders, target_lufs: f64, items: &[String]) -> Result<(), String> {
    let dir = folders.station.as_path();
    let fallback = dir.join("fallback");
    let fresh = dir.join(".fallback-new");
    let old = dir.join(".fallback-old");
    // An earlier run that stopped between its two renames left the last good set aside: put
    // it back before anything else, so it is never lost.
    if !fallback.exists() && old.exists() {
        fs::rename(&old, &fallback).map_err(|e| format!("cannot restore {}: {e}", old.display()))?;
        let _ = writeln!(std::io::stderr(), "aired-library: restored the fallback set an earlier run left aside");
    }

    // Backslashes are read as separators (Windows habit), then the same checks apply.
    let mut normalised = Vec::with_capacity(items.len());
    for item in items {
        let path = item.replace('\\', "/");
        if let Some(why) = outside_audio(&path) {
            return Err(format!("argument {item:?} {why}"));
        }
        normalised.push(path);
    }
    let ix = Index::open_ro(dir).map_err(err)?;
    let now = wall_clock_ns();
    let mut chosen = Vec::new();
    for item in &normalised {
        match ix.lookup(item, now).map_err(err)? {
            Some(row) if !row.is_removed() => match row.status {
                Status::Ok => chosen.push(row),
                Status::Rejected(why) => return Err(format!("{item}: rejected: {why}")),
            },
            _ => {
                let members = ix.category(item, now).map_err(err)?;
                if members.is_empty() {
                    return Err(format!("{item}: no such file or category in the library"));
                }
                chosen.extend(members);
            }
        }
    }
    if chosen.len() > 9999 {
        return Err(format!("{} files; at most 9999 fit the fallback folder", chosen.len()));
    }

    if fresh.exists() {
        fs::remove_dir_all(&fresh).map_err(|e| format!("{}: {e}", fresh.display()))?;
    }
    fs::create_dir(&fresh).map_err(|e| format!("{}: {e}", fresh.display()))?;
    let swapped = write_fallback_set(&folders.audio, &fresh, &chosen, target_lufs)
        .and_then(|()| swap_in(&fresh, &fallback, &old));
    if let Err(e) = swapped {
        let _ = fs::remove_dir_all(&fresh);
        return Err(e);
    }
    println!("wrote {} files to {}", chosen.len(), fallback.display());
    Ok(())
}

/// Puts the finished set `fresh` in place of `fallback`. A reader sees the old set, then
/// (briefly) none, then the new set: never a partial one. The old set is deleted only once
/// the new one is in place; if the process dies between the renames, the next run puts the
/// old set back.
fn swap_in(fresh: &Path, fallback: &Path, old: &Path) -> Result<(), String> {
    let had_old = fallback.exists();
    if had_old {
        // Left over from a run that swapped but could not delete it; `fallback` is good.
        if old.exists() {
            fs::remove_dir_all(old).map_err(|e| format!("{}: {e}", old.display()))?;
        }
        fs::rename(fallback, old).map_err(|e| format!("cannot move the old set aside: {e}"))?;
    }
    if let Err(e) = fs::rename(fresh, fallback) {
        if had_old {
            let _ = fs::rename(old, fallback);
        }
        return Err(format!("cannot put the new set in place: {e}"));
    }
    if had_old {
        if let Err(e) = fs::remove_dir_all(old) {
            let _ = writeln!(std::io::stderr(), "aired-library: warning: cannot remove {}: {e}", old.display());
        }
    }
    Ok(())
}

fn write_fallback_set(audio: &Path, out: &Path, rows: &[Row], target_lufs: f64) -> Result<(), String> {
    for (n, row) in rows.iter().enumerate() {
        let a = row.analysis.as_ref().ok_or_else(|| format!("{}: no analysis", row.path))?;
        let source = audio.join(&row.path);
        // The gain belongs to the scanned file; refuse a file changed since then.
        let meta = fs::metadata(&source).map_err(|e| format!("{}: {e}", row.path))?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        if meta.len() != row.size || mtime_ns != row.mtime_ns {
            return Err(format!("{}: changed since it was scanned; run scan first", row.path));
        }
        let mut samples =
            aired_media::decode_all(&source).map_err(|e| format!("{}: {e}", row.path))?;
        let gain = aired_media::play_gain(a.loudness_lufs, a.peak, target_lufs);
        for s in &mut samples {
            *s *= gain;
        }
        let name = out.join(format!("{:04}.wav", n + 1));
        // Aired's standard file: WAV with a cart chunk. Its title is the file's own, or its
        // name; its timers say where the audio starts and ends, in samples at 48 kHz.
        let title = a.tags.title.clone().unwrap_or_else(|| {
            Path::new(&row.path).file_stem().map_or_else(|| row.path.clone(), |s| s.to_string_lossy().into_owned())
        });
        let frames = u32::try_from(samples.len() / 2).map_err(|_| format!("{}: too long for a WAV file", row.path))?;
        let timers = [(*b"AUDs", 0), (*b"AUDe", frames), (*b"EOD ", frames)];
        aired_media::write_wav_with_cart_title(&name, PROGRAM_RATE, 2, &samples, &title, &timers)
            .map_err(|e| format!("{}: {e}", name.display()))?;
    }
    Ok(())
}

// ---- import-playlist ----

/// One playlist entry: the line it starts on and what it names.
struct Entry {
    line: usize,
    path: String,
    title: Option<String>,
    artist: Option<String>,
    kind: Kind,
}

const IMPORT_KINDS: [(&str, Kind); 8] = [
    ("song", Kind::Song),
    ("voice_track", Kind::VoiceTrack),
    ("spot", Kind::Spot),
    ("imaging", Kind::Imaging),
    ("liner", Kind::Liner),
    ("id", Kind::Id),
    ("sweeper", Kind::Sweeper),
    ("bed", Kind::Bed),
];

fn valid_station(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn read_m3u(text: &str) -> Vec<Entry> {
    text.lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim_start_matches('\u{feff}').trim()))
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
        .map(|(line, l)| Entry { line, path: l.to_string(), title: None, artist: None, kind: Kind::Song })
        .collect()
}

/// RFC 4180 records with the line each starts on; blank lines are skipped.
fn csv_records(text: &str) -> Result<Vec<(usize, Vec<String>)>, String> {
    let mut records = Vec::new();
    let (mut record, mut field) = (Vec::new(), String::new());
    let (mut line, mut start_line) = (1, 1);
    let mut quoted = false;
    // CRLF and lone CR line endings both become LF.
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            (true, '"') => quoted = false,
            (true, c) => {
                if c == '\n' {
                    line += 1;
                }
                field.push(c);
            }
            (false, '"') if field.trim().is_empty() => {
                field.clear();
                quoted = true;
            }
            (false, ',') => record.push(std::mem::take(&mut field)),
            (false, '\n') => {
                record.push(std::mem::take(&mut field));
                if record.iter().any(|f| !f.trim().is_empty()) {
                    records.push((start_line, std::mem::take(&mut record)));
                }
                record.clear();
                line += 1;
                start_line = line;
            }
            (false, c) => field.push(c),
        }
    }
    if quoted {
        return Err(format!("line {start_line}: a quoted field is not closed"));
    }
    record.push(field);
    if record.iter().any(|f| !f.trim().is_empty()) {
        records.push((start_line, record));
    }
    Ok(records)
}

fn read_csv(text: &str) -> Result<Vec<Entry>, String> {
    let mut records = csv_records(text)?.into_iter();
    let Some((_, header)) = records.next() else {
        return Err("the CSV is empty".into());
    };
    let col = |name: &str| header.iter().position(|h| h.trim().eq_ignore_ascii_case(name));
    let path_col = col("path").ok_or("the CSV has no path column")?;
    let (title_col, artist_col, kind_col) = (col("title"), col("artist"), col("kind"));
    let cell = |rec: &[String], c: Option<usize>| {
        c.and_then(|c| rec.get(c)).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    };
    records
        .map(|(line, rec)| {
            let path = cell(&rec, Some(path_col)).ok_or_else(|| format!("line {line}: no path"))?;
            let kind = match cell(&rec, kind_col) {
                None => Kind::Song,
                Some(k) => IMPORT_KINDS
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&k))
                    .map(|(_, kind)| *kind)
                    .ok_or_else(|| format!("line {line}: kind {k:?} cannot be imported"))?,
            };
            Ok(Entry { line, path, title: cell(&rec, title_col), artist: cell(&rec, artist_col), kind })
        })
        .collect()
}

/// `full` relative to `base` with forward slashes, if it lies under it and every part is UTF-8.
fn relative_utf8(full: &Path, base: &Path) -> Option<String> {
    let rest = full.strip_prefix(base).ok()?;
    let parts: Option<Vec<&str>> = rest
        .components()
        .map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    parts.filter(|p| !p.is_empty()).map(|p| p.join("/"))
}

/// The audio path an entry names (backslashes read as `/`): a relative path that, taken from
/// the playlist's folder, lands under `audio/`; otherwise the entry itself taken relative to
/// `audio/`. An absolute entry (including `\\server\share`), a drive letter, or a `..` that
/// leaves `audio/` is refused, so nothing outside `audio/` can be named. The result always
/// uses forward slashes.
fn resolve(entry: &str, playlist_dir: &Path, audio: Option<&Path>) -> Result<String, &'static str> {
    // Playlists made on Windows use backslashes: read them as separators, then check.
    let entry = &entry.replace('\\', "/");
    if !plain_relative(entry) {
        return Err(NOT_RELATIVE);
    }
    if let (Some(audio), Ok(found)) = (audio, playlist_dir.join(entry).canonicalize()) {
        if let Some(rel) = relative_utf8(&found, audio) {
            return Ok(rel);
        }
    }
    let rel = entry.split('/').filter(|seg| *seg != ".").collect::<Vec<_>>().join("/");
    if rel.split('/').any(|seg| seg == "..") {
        return Err("is outside audio/");
    }
    outside_audio(&rel).map_or(Ok(rel), Err)
}

/// How long before a segment's anchor the engines look its files up (the renderer's as-of
/// rule): a file must be in the library this long before the log that names it starts.
const AS_OF_LEAD_NS: u64 = 60_000_000_000;

fn unix_ns(t: OffsetDateTime) -> u64 {
    u64::try_from(t.unix_timestamp_nanos()).unwrap_or(0)
}

fn rfc3339(ns: u64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ns))
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_else(|| format!("{ns} ns"))
}

/// The engines' roles, as their status records are named (`state/status-<role>.bin`).
const ENGINE_ROLES: [&str; 2] = ["a", "b"];
/// How often the station's records are looked at while they are watched for a sign of life.
const LOOK_EVERY: Duration = Duration::from_millis(20);
/// Evidence older than this is read again before a log is published with it.
const EVIDENCE_KEEPS: Duration = Duration::from_secs(1);

/// Something of the station that says it is alive: a sound output's control file or an
/// engine's status record.
enum Alive {
    Output(aired_ring::ControlView),
    Engine(&'static str),
}

/// Every record of the station's sound outputs and engines that can be found, for
/// [`take_over`], and this computer's clock (Unix ms) when they were read. Only reads.
///
/// The sound outputs are the control files `output-*.ctl` in `<runtime>/<station>/`, read
/// through [`aired_ring::ControlView`], which maps a control file read-only, rather than
/// [`aired_ring::PlayheadWatcher`] or [`aired_ring::ControlBlock`]: those open the file for
/// writing and create it when it is missing, and this command must never create, change or
/// take over a file of a running output. The engines are the status records in `state`.
///
/// How old a record's sign of life is cannot be told from the time written in it: that is
/// the station computer's clock, and this may be another computer, or a clock that is wrong.
/// So the records are watched instead ([`Watching`], which holds the rule and is tested
/// without a clock): a sound output writes its sign of life every 50 ms and an engine every
/// 100 ms, and a record seen to change is alive, as old as its last change. A record that
/// has not changed after 2 s is stale (what a stopped program leaves behind). With the
/// station on air this takes about a tenth of a second; with nothing found, no time at all;
/// 2 s when a record is left over from a program that has stopped, which costs the live
/// records nothing.
fn station_evidence(runtime: Option<&Path>, station: &str, state: &Path) -> (u64, Vec<OutputSeen>, Vec<EngineSeen>) {
    let engine = |role: &str| aired_ring::engine_status::read_status(state, role);
    let mut found: Vec<Alive> = runtime
        .and_then(|rt| aired_ring::station_dir(rt, station).ok())
        .and_then(|dir| fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("output-") && n.ends_with(".ctl")))
        .filter_map(|e| aired_ring::ControlView::open(&e.path()))
        .map(Alive::Output)
        .collect();
    found.extend(ENGINE_ROLES.iter().filter(|role| engine(role).is_some()).map(|role| Alive::Engine(role)));
    // A record that cannot be read at a look (it is being replaced) is no sign of life.
    let beats = || -> Vec<Option<u64>> {
        found
            .iter()
            .map(|a| match a {
                Alive::Output(c) => Some(c.heartbeat_ms()),
                Alive::Engine(role) => engine(role).map(|s| s.heartbeat_ms),
            })
            .collect()
    };
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let started = Instant::now();
    let mut watching = Watching::begin(&beats());
    while !watching.done() {
        std::thread::sleep(LOOK_EVERY);
        // The time is taken before the look: a record is never called fresher than it is.
        let at = ms(started.elapsed());
        watching.look(at, &beats());
    }
    let (mut outputs, mut engines) = (Vec::new(), Vec::new());
    for (a, heartbeat_age_ms) in found.iter().zip(watching.ages_ms()) {
        match a {
            Alive::Output(c) => outputs.push(OutputSeen {
                playhead: c.playhead_block().unwrap_or(0),
                heartbeat_ms: c.heartbeat_ms(),
                heartbeat_age_ms,
            }),
            Alive::Engine(role) => {
                if let Some(s) = engine(role) {
                    engines.push(EngineSeen { next_unrendered: s.next_unrendered, heartbeat_ms: s.heartbeat_ms, heartbeat_age_ms });
                }
            }
        }
    }
    (wall_clock_ns() / 1_000_000, outputs, engines)
}

fn cmd_import(
    folders: &Folders,
    playlist: &Path,
    start: &str,
    station: Option<String>,
    replace: bool,
    runtime_dir: Option<&Path>,
) -> Result<(), String> {
    let dir = folders.station.as_path();
    let station = match station {
        Some(s) => s,
        None => dir
            .canonicalize()
            .ok()
            .and_then(|d| d.file_name().and_then(|n| n.to_str()).map(str::to_string))
            .ok_or("cannot tell the station id from the folder name; pass --station")?,
    };
    if !valid_station(&station) {
        return Err(format!("station id {station:?} must match ^[a-z0-9-]{{1,32}}$; pass --station"));
    }
    let start = OffsetDateTime::parse(start, &Rfc3339)
        .map_err(|e| format!("--start {start:?} is not an RFC 3339 time with an offset: {e}"))?;
    let text = fs::read_to_string(playlist).map_err(|e| format!("{}: {e}", playlist.display()))?;
    let ext = playlist.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let entries = match ext.as_str() {
        "m3u" | "m3u8" => read_m3u(&text),
        "csv" => read_csv(&text)?,
        _ => return Err(format!("{}: expected a .m3u, .m3u8 or .csv file", playlist.display())),
    };
    if entries.is_empty() {
        return Err(format!("{}: no entries", playlist.display()));
    }

    let ix = Index::open_ro(dir).map_err(err)?;
    let playlist_dir = playlist.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let audio = folders.audio.canonicalize().ok();
    let mut logs: BTreeMap<Date, Vec<Item>> = BTreeMap::new();
    let mut frames_before = 0u64;
    for (n, entry) in entries.iter().enumerate() {
        let at = format!("line {}: {}", entry.line, entry.path);
        let path = resolve(&entry.path, &playlist_dir, audio.as_deref())
            .map_err(|why| format!("{at}: {why}"))?;
        // Whole-playlist frame count, so rounding never adds up along the list.
        let offset_ns = i128::from(frames_before) * 1_000_000_000 / i128::from(PROGRAM_RATE);
        let offset_ns = i64::try_from(offset_ns).map_err(|_| "the playlist is too long".to_string())?;
        let time = start + time::Duration::nanoseconds(offset_ns);
        // Each local day's log starts with a hard item, so it is its own segment, and the
        // engines look its files up 60 s before that item: so does the import.
        let items = logs.entry(time.date()).or_default();
        let first_of_log = items.is_empty();
        let as_of = match items.first() {
            Some(first) => unix_ns(first.time),
            None => unix_ns(time),
        }
        .saturating_sub(AS_OF_LEAD_NS);
        let analysis = match ix.lookup(&path, as_of).map_err(err)? {
            Some(Row { status: Status::Ok, analysis: Some(a), .. }) => a,
            Some(r) if r.is_removed() => return Err(format!("{at}: not in the library (removed)")),
            Some(Row { status: Status::Rejected(why), .. }) => {
                return Err(format!("{at}: rejected by the library: {why}"));
            }
            _ => {
                let since = ix.lookup(&path, u64::MAX).map_err(err)?.filter(|r| !r.is_removed());
                return Err(match since {
                    Some(r) => format!(
                        "{at}: in the library only since {}, but the engines look the log for {} up as of {} \
                         (60 s before its first item); start the playlist later",
                        rfc3339(r.effective_ns),
                        time.date(),
                        rfc3339(as_of)
                    ),
                    None => format!("{at}: not in the library; scan it first"),
                });
            }
        };
        frames_before += analysis.segue_at.saturating_sub(analysis.cue_in);
        items.push(Item {
            id: format!("item-{:05}", n + 1),
            kind: entry.kind,
            audio: Some(path),
            time,
            timing: if first_of_log { Timing::Hard } else { Timing::None },
            segue: Segue::Cue,
            droppable: false,
            hour: Some(time.hour()),
            break_id: None,
            title: entry.title.clone().or(analysis.tags.title),
            artist: entry.artist.clone().or(analysis.tags.artist),
            command: None,
        });
    }

    let mut out = Vec::new();
    for (date, items) in logs {
        let target = aired_log::log_path(dir, date);
        if target.exists() && !replace {
            return Err(format!("{} already exists; pass --replace to overwrite it", target.display()));
        }
        let log = Log { station: station.clone(), date, items };
        let json = aired_log::to_json(&log);
        aired_log::parse(&json).map_err(|e| format!("log for {date}: {e}"))?;
        out.push((target, json, log));
    }
    // The file in logs/ is what people look at; engines play only what is published. A new
    // version for a day on air is safe: it takes over when the stretch on air ends.
    let state = dir.join("state");
    // Every item's time above comes from --start alone; where the station is, and the clocks,
    // only say from when the published version is in force (see `aired_library::takeover`).
    let runtime_dir = runtime_dir.map(Path::to_path_buf).or_else(|| aired_library::read_runtime_dir(dir));
    let look = || {
        let (clock_ms, outputs, engines) = station_evidence(runtime_dir.as_deref(), &station, &state);
        (take_over(clock_ms, &outputs, &engines), Instant::now())
    };
    let (mut rule, mut looked_at) = look();
    let mut warned: Vec<String> = Vec::new();
    for (target, json, log) in out {
        let logs_dir = target.parent().expect("a log path has a folder");
        fs::create_dir_all(logs_dir).map_err(|e| format!("{}: {e}", logs_dir.display()))?;
        let tmp = target.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        fs::rename(&tmp, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        println!("wrote {} ({} items)", target.display(), log.items.len());
        // What was seen of the station must be new when it is used: the margins leave 2 s
        // for the publishing, not for whatever came before it.
        if looked_at.elapsed() > EVIDENCE_KEEPS {
            (rule, looked_at) = look();
        }
        let (p, wrote) = aired_log::publish_checked(&state, &log, rule.block, rule.floor)
            .map_err(|e| format!("publishing the log for {}: {e}", log.date))?;
        if wrote {
            println!("published {} as version {}; {}", log.date, p.version, rule.words());
            for w in rule.warnings() {
                if !warned.contains(&w) {
                    // Not eprintln!: a closed stderr must not turn a warning into a panic.
                    let _ = writeln!(std::io::stderr(), "{w}");
                    warned.push(w);
                }
            }
        } else {
            println!("{} is unchanged: already published as version {}", log.date, p.version);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// During a pass the status is written as the pass gets on, at most every half of
    /// ALIVE_EVERY_MS, so it moves at least every ALIVE_EVERY_MS while files are handled. The
    /// pulse runs on a clock of the test's own, so a slow PC cannot change what it sees.
    #[test]
    fn a_pass_under_way_shows_life_in_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = Instant::now();
        let at = Cell::new(t0);
        let p = Pulse::with_clock(dir.path(), LibraryStatus::default(), Box::new(|| at.get()));
        let half = Duration::from_millis(ALIVE_EVERY_MS / 2);
        p.progress(Progress { done: 0, total: 40 });
        let first = read_status(dir.path()).unwrap().unwrap();
        assert!(first.alive_wall_ms > 0);
        assert_eq!((first.pass_files_done, first.pass_files_total, first.last_pass_wall_ms), (0, 40, 0));
        // Just under half the interval later: not written again (a pass over a big library
        // calls this per file).
        at.set(t0 + half - Duration::from_millis(1));
        p.progress(Progress { done: 1, total: 40 });
        assert_eq!(read_status(dir.path()).unwrap().unwrap().pass_files_done, 0);
        // Half the interval later: written, with how far the pass has got.
        at.set(t0 + half);
        p.progress(Progress { done: 7, total: 40 });
        let later = read_status(dir.path()).unwrap().unwrap();
        assert_eq!((later.pass_files_done, later.pass_files_total), (7, 40));
        assert!(later.alive_wall_ms >= first.alive_wall_ms);
        // The converter's calls (one long file) count as life too.
        at.set(t0 + half * 2);
        std::fs::remove_file(aired_library::status_path(dir.path())).unwrap();
        p.alive();
        assert!(read_status(dir.path()).unwrap().is_some());
    }
}
