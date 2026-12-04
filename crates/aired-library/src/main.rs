//! `aired-library`: keeps a station's library index up to date, lists it, imports playlists as
//! logs and prepares the fallback player's files.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aired_library::{Index, Row, ScanReport, Status, scan_until, wall_clock_ns};
use aired_log::{Item, Kind, Log, Segue, Timing};
use aired_media::PROGRAM_RATE;
use clap::{Parser, Subcommand};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};

#[derive(Parser)]
#[command(name = "aired-library", about = "Aired library: index, playlists, fallback files")]
struct Cli {
    /// The station's root folder (holds audio/, logs/, fallback/, library.sqlite).
    #[arg(long)]
    station_dir: PathBuf,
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
    },
    /// Scan in a loop until stopped (Ctrl-C or SIGTERM).
    Watch {
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
        interval_seconds: u64,
    },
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
    /// Turn an M3U or CSV playlist into logs, one per local day touched.
    ImportPlaylist {
        playlist: PathBuf,
        /// When the first item starts: RFC 3339 with a UTC offset.
        #[arg(long)]
        start: String,
        /// Station id; defaults to the station folder's name.
        #[arg(long)]
        station: Option<String>,
        /// Overwrite logs that already exist.
        #[arg(long)]
        replace: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let dir = &cli.station_dir;
    let result = match cli.command {
        Command::Scan { effective_ns } => cmd_scan(dir, effective_ns),
        Command::Watch { interval_seconds } => cmd_watch(dir, interval_seconds),
        Command::List { rejected } => cmd_list(dir, rejected),
        Command::PrepareFallback { target_lufs, items } => {
            cmd_prepare_fallback(dir, target_lufs, &items)
        }
        Command::ImportPlaylist { playlist, start, station, replace } => {
            cmd_import(dir, &playlist, &start, station, replace)
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("aired-library: {e}");
            ExitCode::FAILURE
        }
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ---- scan, watch, list ----

fn print_report(r: &ScanReport) {
    println!(
        "added {}, updated {}, unchanged {}, removed {}, rejected {}, errors {}",
        r.added,
        r.updated,
        r.unchanged,
        r.removed,
        r.rejected.len(),
        r.errors.len()
    );
    for (path, why) in &r.rejected {
        println!("rejected\t{path}\t{why}");
    }
    for e in &r.errors {
        println!("error\t{e}");
    }
}

/// Exit 0 even when files were rejected; non-zero when something kept the scan from
/// recording a file (an unreadable folder, an index error).
fn cmd_scan(dir: &Path, effective_ns: Option<u64>) -> Result<(), String> {
    let mut ix = Index::open_rw(dir).map_err(err)?;
    let r = scan_until(dir, &mut ix, effective_ns, &mut aired_media::analyze, &|| false);
    print_report(&r);
    match r.errors.len() {
        0 => Ok(()),
        n => Err(format!("{n} error(s) during the scan; see above")),
    }
}

/// Set by Ctrl-C / SIGTERM.
static STOP: AtomicBool = AtomicBool::new(false);

fn stopping() -> bool {
    STOP.load(Ordering::SeqCst)
}

fn cmd_watch(dir: &Path, interval_seconds: u64) -> Result<(), String> {
    install_stop_handlers();
    let mut ix = Index::open_rw(dir).map_err(err)?;
    let interval = Duration::from_secs(interval_seconds);
    let mut first = true;
    while !stopping() {
        let started = Instant::now();
        let r = scan_until(dir, &mut ix, None, &mut aired_media::analyze, &stopping);
        let news = r.added + r.updated + r.removed > 0;
        if first || news || !r.rejected.is_empty() || !r.errors.is_empty() {
            print_report(&r);
        }
        first = false;
        while !stopping() && started.elapsed() < interval {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    println!("stopped");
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
            format!("{head}\tok\t{secs:.3} s\t{:.1} LUFS\t{title}", a.loudness_lufs)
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

fn cmd_prepare_fallback(dir: &Path, target_lufs: f64, items: &[String]) -> Result<(), String> {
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
    let swapped = write_fallback_set(dir, &fresh, &chosen, target_lufs)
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

fn write_fallback_set(dir: &Path, out: &Path, rows: &[Row], target_lufs: f64) -> Result<(), String> {
    for (n, row) in rows.iter().enumerate() {
        let a = row.analysis.as_ref().ok_or_else(|| format!("{}: no analysis", row.path))?;
        let source = dir.join("audio").join(&row.path);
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
        aired_media::write_wav_i16(&name, PROGRAM_RATE, 2, &samples)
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

fn cmd_import(
    dir: &Path,
    playlist: &Path,
    start: &str,
    station: Option<String>,
    replace: bool,
) -> Result<(), String> {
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
    let now = wall_clock_ns();
    let playlist_dir = playlist.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let audio = dir.join("audio").canonicalize().ok();
    let mut logs: BTreeMap<Date, Vec<Item>> = BTreeMap::new();
    let mut frames_before = 0u64;
    for (n, entry) in entries.iter().enumerate() {
        let at = format!("line {}: {}", entry.line, entry.path);
        let path = resolve(&entry.path, &playlist_dir, audio.as_deref())
            .map_err(|why| format!("{at}: {why}"))?;
        let row = ix.lookup(&path, now).map_err(err)?;
        let analysis = match row {
            Some(Row { status: Status::Ok, analysis: Some(a), .. }) => a,
            Some(r) if r.is_removed() => return Err(format!("{at}: not in the library (removed)")),
            Some(Row { status: Status::Rejected(why), .. }) => {
                return Err(format!("{at}: rejected by the library: {why}"));
            }
            _ => return Err(format!("{at}: not in the library")),
        };
        // Whole-playlist frame count, so rounding never adds up along the list.
        let offset_ns = i128::from(frames_before) * 1_000_000_000 / i128::from(PROGRAM_RATE);
        let offset_ns = i64::try_from(offset_ns).map_err(|_| "the playlist is too long".to_string())?;
        let time = start + time::Duration::nanoseconds(offset_ns);
        frames_before += analysis.segue_at.saturating_sub(analysis.cue_in);
        logs.entry(time.date()).or_default().push(Item {
            id: format!("item-{:05}", n + 1),
            kind: entry.kind,
            audio: Some(path),
            time,
            timing: if n == 0 { Timing::Hard } else { Timing::None },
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
        out.push((target, json, log.items.len()));
    }
    for (target, json, count) in out {
        let logs_dir = target.parent().expect("a log path has a folder");
        fs::create_dir_all(logs_dir).map_err(|e| format!("{}: {e}", logs_dir.display()))?;
        let tmp = target.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        fs::rename(&tmp, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        println!("wrote {} ({count} items)", target.display());
    }
    Ok(())
}

// ---- stop signals (as in aired-output) ----

#[cfg(unix)]
fn install_stop_handlers() {
    extern "C" fn on_signal(_sig: libc::c_int) {
        // Async-signal-safe: a single atomic store.
        STOP.store(true, Ordering::SeqCst);
    }
    for sig in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: an all-zero sigaction is a valid value (no flags, default mask) that we then
        // fill in; sigemptyset initialises the mask it is given; the handler only stores to a
        // static atomic and lives for the whole program.
        let rc = unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESTART;
            libc::sigaction(sig, &sa, std::ptr::null_mut())
        };
        if rc != 0 {
            eprintln!("aired-library: cannot install handler for signal {sig}");
        }
    }
}

#[cfg(windows)]
fn install_stop_handlers() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::core::BOOL;
    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> BOOL {
        STOP.store(true, Ordering::SeqCst);
        BOOL(1)
    }
    // SAFETY: registers a handler that only stores to a static atomic and lives for the whole
    // program.
    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) } {
        eprintln!("aired-library: cannot install the Ctrl-C handler: {e}");
    }
}

#[cfg(not(any(unix, windows)))]
fn install_stop_handlers() {}
