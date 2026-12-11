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
    ALIVE_EVERY_MS, Folders, Index, LibraryStatus, LockError, Progress, Row, ScanReport, Status, WatchMemory,
    lock_station, missing_store_files, read_status, run_pass, store_is_away, sweep, wall_clock_ns, write_status,
};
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
        /// The station's runtime folder, while it is on air: the log then takes over from just
        /// past what the station is playing, read from its sound outputs, instead of from the
        /// PC clock (which can be a few seconds off the programme while a clock step is being
        /// caught up).
        #[arg(long)]
        runtime_dir: Option<PathBuf>,
    },
}

/// Exit status when another library program holds the station's lock.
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
        Command::Watch { interval_seconds, runtime_dir, station } => {
            cmd_watch(&folders, interval_seconds, runtime_dir.as_deref().zip(station.as_deref()))
        }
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

/// Scans every `interval_seconds` until a stop signal. Long-running, so it writes through the
/// shared logger (stderr, never blocking, never panicking on a closed pipe), not print macros.
fn cmd_watch(folders: &Folders, interval_seconds: u64, pid_at: Option<(&Path, &str)>) -> Result<(), Failure> {
    // Panics (caught ones too) become one non-blocking log line, never a stderr write.
    aired_proc::install_panic_hook();
    let stop = aired_proc::install_stop_handlers();
    if let Some((_, station)) = pid_at.filter(|(_, s)| !aired_log::valid_station_id(s)) {
        return Err(format!("bad station id {station:?} (must match ^[a-z0-9-]{{1,32}}$)").into());
    }
    // Before the pid file: a second watch must not take the first one's place there.
    let _lock = lock_station(&folders.station)?;
    let _pid_file = match pid_at {
        None => None,
        Some((runtime_dir, station)) => {
            let path = aired_proc::pid_file_path(runtime_dir, station, "library");
            Some(aired_proc::PidFile::write(&path).map_err(|e| format!("cannot write {}: {e}", path.display()))?)
        }
    };
    let stopping = || stop.load(Ordering::SeqCst);
    let result = watch_loop(folders, interval_seconds, &stopping).map_err(Failure::from);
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
}

impl Pulse<'_> {
    /// Writes the status now, with `alive_wall_ms` set to now.
    fn write(&self) {
        let mut st = self.status.borrow_mut();
        st.alive_wall_ms = wall_clock_ns() / 1_000_000;
        self.written.set(Some(Instant::now()));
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
        if self.written.get().is_none_or(|t| t.elapsed() >= due) {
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

fn watch_loop(folders: &Folders, interval_seconds: u64, stopping: &dyn Fn() -> bool) -> Result<(), String> {
    let dir = folders.station.as_path();
    let mut ix = Index::open_rw(dir).map_err(err)?;
    let interval = Duration::from_secs(interval_seconds);
    let mut memory = WatchMemory::default();
    let mut first = true;
    let mut last_sweep: Option<Instant> = None;
    let mut last_full: Option<Instant> = None;
    let mut last_away: Option<Instant> = None;
    // What the last watch found stands until this one has looked (the supervisor's alarms
    // read it), except what can be looked at now. Then it is written at once: alive.
    let mut start = read_status(dir).ok().flatten().unwrap_or_default();
    start.store_is_away = store_is_away(dir, &ix).unwrap_or(start.store_is_away);
    let pulse = Pulse { dir, status: RefCell::new(start), written: Cell::new(None), failing: Cell::new(false) };
    pulse.write();
    while !stopping() {
        let started = Instant::now();
        if last_sweep.is_none_or(|t| t.elapsed() >= SWEEP_EVERY) {
            last_sweep = Some(started);
            match sweep(dir, &ix, wall_clock_ns()) {
                Ok(0) => {}
                Ok(n) => aired_proc::say(format!("sweep: deleted {n} old store file(s)")),
                Err(e) => aired_proc::say(format!("error\tsweep: {e}")),
            }
            // With the hourly sweep: ok rows whose converted copy is gone are converted again.
            match missing_store_files(dir, &ix) {
                Ok(missing) if missing.is_empty() => {}
                Ok(missing) => {
                    aired_proc::say(format!("store: {} converted file(s) missing; converting again", missing.len()));
                    memory.convert_again(missing);
                }
                Err(e) => aired_proc::say(format!("error\tstore check: {e}")),
            }
        }
        let mut convert = |s: &Path, d: &Path| aired_media::write_store_file_with(s, d, &mut || pulse.alive());
        let r = run_pass(folders, &mut ix, None, Some(&mut memory), &mut convert, stopping, false, &mut |p| pulse.progress(p));
        // For the supervisor's alarms: what the index does not record.
        {
            let mut st = pulse.status.borrow_mut();
            let was_away = st.store_is_away;
            *st = LibraryStatus {
                held_removals: u64::from(r.held),
                disk_full: r.disk_full,
                store_away: u64::from(r.store_away),
                // Looked at every pass, so the alarm is up while the store is away even when no
                // file is waiting for it (cheap: see `store_is_away`). When the index cannot be
                // read it is not known: the last answer stands.
                store_is_away: r.store_away > 0 || store_is_away(dir, &ix).unwrap_or(was_away),
                last_pass_wall_ms: wall_clock_ns() / 1_000_000,
                alive_wall_ms: 0,
                pass_files_done: 0,
                pass_files_total: 0,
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
    let n = sweep(dir, &ix, wall_clock_ns()).map_err(err)?;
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
        eprintln!("aired-library: restored the fallback set an earlier run left aside");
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
            eprintln!("aired-library: warning: cannot remove {}: {e}", old.display());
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

/// How far past the station's furthest playhead a published log comes into force, in 10 ms
/// blocks: past any block an engine can have rendered (the playhead plus the largest
/// look-ahead a station may have, [`aired_ring::MAX_LOOKAHEAD_BLOCKS`]), plus the 2 s the
/// supervisor leaves for a log dropped in `logs/`.
const PUBLISH_PAST_PLAYHEAD_BLOCKS: u64 = aired_ring::MAX_LOOKAHEAD_BLOCKS + 200;
/// How far past the PC clock's block a published log comes into force when no playhead can
/// be read (no runtime folder given, or no sound output playing): 8 s. While an output is
/// catching up a clock step its playhead can be up to about 5 s ahead of the PC clock; this
/// stays past what it can have rendered then too.
const PUBLISH_PAST_CLOCK_BLOCKS: u64 = 800;
/// A sound output whose heartbeat is older than this is not taken to be playing.
const PLAYING_HEARTBEAT_MS: u64 = 2_000;

/// The furthest playhead of the station's sound outputs that are playing (a control file
/// `output-*.ctl` in `<runtime>/<station>/` whose heartbeat is under 2 s old), if any. Only
/// reads: never creates or changes a file.
fn furthest_playhead(runtime: &Path, station: &str) -> Option<u64> {
    let dir = aired_ring::station_dir(runtime, station).ok()?;
    let now_ms = wall_clock_ns() / 1_000_000;
    let mut best: Option<u64> = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !(name.starts_with("output-") && name.ends_with(".ctl")) {
            continue;
        }
        let Some(c) = aired_ring::ControlView::open(&entry.path()) else { continue };
        let beat = c.heartbeat_ms();
        if beat == 0 || now_ms.abs_diff(beat) > PLAYING_HEARTBEAT_MS {
            continue;
        }
        if let Some(p) = c.playhead_block() {
            best = Some(best.map_or(p, |b| b.max(p)));
        }
    }
    best
}

/// The block a log imported now comes into force from: past the furthest playhead of the
/// station's sound outputs when they can be read, and never earlier than 8 s past the PC
/// clock. The PC clock only ever moves it later.
fn publish_from_block(now_block: u64, playhead: Option<u64>) -> u64 {
    let by_clock = now_block.saturating_add(PUBLISH_PAST_CLOCK_BLOCKS);
    playhead.map_or(by_clock, |p| p.saturating_add(PUBLISH_PAST_PLAYHEAD_BLOCKS).max(by_clock))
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
    // Every item's time above comes from --start alone; the PC clock and the station's
    // playhead only say from which block the published version is in force.
    let now_block = unix_ns(OffsetDateTime::now_utc()) / 10_000_000;
    let playhead = runtime_dir.and_then(|rt| furthest_playhead(rt, &station));
    let from_block = publish_from_block(now_block, playhead);
    for (target, json, log) in out {
        let logs_dir = target.parent().expect("a log path has a folder");
        fs::create_dir_all(logs_dir).map_err(|e| format!("{}: {e}", logs_dir.display()))?;
        let tmp = target.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        fs::rename(&tmp, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        println!("wrote {} ({} items)", target.display(), log.items.len());
        let (p, wrote) = aired_log::publish_reporting(&state, &log, from_block)
            .map_err(|e| format!("publishing the log for {}: {e}", log.date))?;
        if wrote {
            println!("published {} as version {} (in force from block {})", log.date, p.version, p.from_block);
        } else {
            println!("{} is unchanged: already published as version {}", log.date, p.version);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pulse(dir: &Path) -> Pulse<'_> {
        Pulse { dir, status: RefCell::new(LibraryStatus::default()), written: Cell::new(None), failing: Cell::new(false) }
    }

    /// During a pass the status is written as the pass gets on, at most every half of
    /// ALIVE_EVERY_MS, so it moves at least every ALIVE_EVERY_MS while files are handled.
    #[test]
    fn a_pass_under_way_shows_life_in_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let p = pulse(dir.path());
        p.progress(Progress { done: 0, total: 40 });
        let first = read_status(dir.path()).unwrap().unwrap();
        assert!(first.alive_wall_ms > 0);
        assert_eq!((first.pass_files_done, first.pass_files_total, first.last_pass_wall_ms), (0, 40, 0));
        // Soon after: not written again (a pass over a big library calls this per file).
        p.progress(Progress { done: 1, total: 40 });
        assert_eq!(read_status(dir.path()).unwrap().unwrap().pass_files_done, 0);
        // Half the interval later: written, with how far the pass has got.
        let back = Instant::now().checked_sub(Duration::from_millis(ALIVE_EVERY_MS / 2)).unwrap();
        p.written.set(Some(back));
        p.progress(Progress { done: 7, total: 40 });
        let later = read_status(dir.path()).unwrap().unwrap();
        assert_eq!((later.pass_files_done, later.pass_files_total), (7, 40));
        assert!(later.alive_wall_ms >= first.alive_wall_ms);
        // The converter's calls (one long file) count as life too.
        p.written.set(Some(back));
        std::fs::remove_file(aired_library::status_path(dir.path())).unwrap();
        p.alive();
        assert!(read_status(dir.path()).unwrap().is_some());
    }
}
