//! One non-blocking logger per process: stderr lines and events-file lines both go to a single
//! writer thread through a bounded channel.
//!
//! The on-air loops (engine, fallback, output) must never wait on a log. A write to stderr blocks
//! once a pipe whose reader has stopped reading is full (64 KiB on Linux, a few KiB for some
//! Windows pipes), and an append to an events file blocks on a hung or overloaded disk. So the
//! loops only hand a finished line to the channel ([`say`], [`EventFile::append`]); when the
//! channel is full (about [`CAPACITY`] lines behind) the line is dropped and counted, and the
//! writer thread reports the count later: `aired: N log lines dropped` on stderr, and an
//! `events_dropped` line in the events file concerned.
//!
//! An events file is rotated once, to `<name>.1`, when it would grow past its cap. A failed
//! rotation (on Windows, while a viewer holds the file open) is noted in the file
//! (`events_rotate_failed`), appending carries on, and rotation is tried again after a minute.
//! While the file cannot be written (its folder missing, a full disk) lines stay queued, up to
//! [`MAX_QUEUED_LINES`] per file (older ones are dropped and counted), and the writer tries
//! again every second. A file that ends in half a line (a writer that died mid-line) gets a
//! newline first, so the JSONL stays parseable.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Lines the channel holds before new ones are dropped.
pub const CAPACITY: usize = 1024;
/// Lines kept per events file while it cannot be written; older ones are dropped and counted.
pub const MAX_QUEUED_LINES: usize = 10_000;
/// How often the writer tries again to write queued lines.
const RETRY_EVERY: Duration = Duration::from_secs(1);
/// The default wait before a failed rotation is tried again.
pub const ROTATE_RETRY: Duration = Duration::from_secs(60);

/// Builds one JSON line for a note the writer adds to an events file itself:
/// `(kind, members)`, where `members` is already-formatted JSON object members
/// (`"count":3`). Each process passes the one that matches its own event format.
pub type NoteFormat = fn(&str, &str) -> String;

/// Nanoseconds since the Unix epoch (0 if the clock reads before 1970).
pub fn wall_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// `s` as a JSON string, quotes included.
pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

struct FileSpec {
    path: PathBuf,
    max_bytes: u64,
    rotate_retry: Duration,
    note: NoteFormat,
    /// Lines dropped because the channel was full.
    dropped: AtomicU64,
}

/// An events file written by the logger's thread. Cheap to clone.
#[derive(Clone)]
pub struct EventFile {
    spec: Arc<FileSpec>,
}

impl EventFile {
    /// An events file at `path`, rotated once past `max_bytes`.
    pub fn new(path: PathBuf, max_bytes: u64, note: NoteFormat) -> EventFile {
        EventFile::with_rotate_retry(path, max_bytes, note, ROTATE_RETRY)
    }

    /// As [`EventFile::new`], with another wait before a failed rotation is tried again.
    pub fn with_rotate_retry(path: PathBuf, max_bytes: u64, note: NoteFormat, rotate_retry: Duration) -> EventFile {
        EventFile { spec: Arc::new(FileSpec { path, max_bytes, rotate_retry, note, dropped: AtomicU64::new(0) }) }
    }

    pub fn path(&self) -> &Path {
        &self.spec.path
    }

    /// Hands one line (without its newline) to the writer. Never blocks; drops and counts the
    /// line if the channel is full.
    pub fn append(&self, line: String) {
        if !logger().send(Msg::Event(self.spec.clone(), line)) {
            self.spec.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Writes one line to stderr through the writer thread. Never blocks and never panics (unlike
/// the std print macros, which panic on a closed pipe); drops and counts the line if the
/// channel is full.
pub fn say(line: impl std::fmt::Display) {
    let l = logger();
    if !l.send(Msg::Stderr(line.to_string())) {
        l.stderr_dropped.fetch_add(1, Ordering::Relaxed);
    }
}

/// The most bytes of a panic's message the hook passes on; the rest is cut (at a character
/// boundary) and marked with "...".
pub const MAX_PANIC_MESSAGE: usize = 1024;

/// Replaces the default panic hook with one that hands a single line to [`say`]:
/// `aired: thread '<name>' panicked at <file>:<line>:<column>: <message>`. The default hook
/// writes to stderr synchronously from the panicking thread, so a panic that is caught (a
/// codec's, turned into a decode error by aired-media) would block an audio or render loop on
/// a full stderr pipe; this one never blocks, never captures a backtrace, cuts the message to
/// [`MAX_PANIC_MESSAGE`] bytes and puts it on one line. Call it first thing in `main`. The
/// logger's writer thread is started here, so the hook itself never has to start it.
pub fn install_panic_hook() {
    let _ = logger();
    std::panic::set_hook(Box::new(|info| say(panic_line(info))));
}

/// The one line the panic hook logs.
fn panic_line(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("Box<dyn Any>");
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("<unnamed>");
    let at = info.location().map_or_else(|| "an unknown place".to_string(), |l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
    format!("aired: thread '{name}' panicked at {at}: {}", one_line(message, MAX_PANIC_MESSAGE))
}

/// `text` on one line (line breaks as " | "), at most `max` bytes of it, cut at a character
/// boundary.
fn one_line(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out: String = text[..end].replace("\r\n", " | ").replace(['\n', '\r'], " | ");
    if end < text.len() {
        out.push_str("...");
    }
    out
}

/// Waits (at most `timeout`) until everything handed to the logger before this call has been
/// written, or tried. For a clean stop, so the last events are on disk before the process ends.
/// True if the writer confirmed in time.
pub fn flush(timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    let (tx, rx) = mpsc::channel();
    let mut msg = Msg::Flush(tx);
    loop {
        match logger().try_send(msg) {
            Ok(()) => break,
            Err(back) => msg = back,
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    rx.recv_timeout(end.saturating_duration_since(Instant::now())).is_ok()
}

enum Msg {
    Stderr(String),
    Event(Arc<FileSpec>, String),
    Flush(mpsc::Sender<()>),
}

struct Logger {
    /// None when the writer thread could not be started: everything is then dropped.
    tx: Option<SyncSender<Msg>>,
    stderr_dropped: Arc<AtomicU64>,
}

impl Logger {
    fn try_send(&self, msg: Msg) -> Result<(), Msg> {
        let Some(tx) = &self.tx else { return Err(msg) };
        match tx.try_send(msg) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(m) | TrySendError::Disconnected(m)) => Err(m),
        }
    }

    fn send(&self, msg: Msg) -> bool {
        self.try_send(msg).is_ok()
    }
}

fn logger() -> &'static Logger {
    static LOGGER: OnceLock<Logger> = OnceLock::new();
    LOGGER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(CAPACITY);
        let stderr_dropped = Arc::new(AtomicU64::new(0));
        let dropped = stderr_dropped.clone();
        let spawned = std::thread::Builder::new().name("aired-log".into()).spawn(move || writer(rx, &dropped));
        Logger { tx: spawned.ok().map(|_| tx), stderr_dropped }
    })
}

/// The writer thread: the only place that writes to stderr or to events files.
fn writer(rx: Receiver<Msg>, stderr_dropped: &AtomicU64) {
    let mut files: HashMap<PathBuf, FileState> = HashMap::new();
    let mut acks: Vec<mpsc::Sender<()>> = Vec::new();
    loop {
        let first = match rx.recv_timeout(RETRY_EVERY) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // Take what is already waiting too, so a burst becomes one append per file.
        for msg in first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok()).take(CAPACITY)) {
            match msg {
                Msg::Stderr(line) => write_stderr(&line),
                Msg::Event(spec, line) => {
                    files.entry(spec.path.clone()).or_insert_with(|| FileState::new(spec.clone())).queue(line);
                }
                Msg::Flush(ack) => acks.push(ack),
            }
        }
        let lost = stderr_dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            write_stderr(&format!("aired: {lost} log lines dropped (the log channel was full)"));
        }
        for f in files.values_mut() {
            if let Err(e) = f.write() {
                if !f.failing {
                    f.failing = true;
                    write_stderr(&format!(
                        "aired: cannot write events to {}: {e}; keeping them queued",
                        f.spec.path.display()
                    ));
                }
            } else {
                f.failing = false;
            }
        }
        for ack in acks.drain(..) {
            let _ = ack.send(());
        }
    }
}

fn write_stderr(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

/// The writer's state for one events file.
struct FileState {
    spec: Arc<FileSpec>,
    pending: VecDeque<String>,
    /// Lines dropped from `pending` because it was full.
    overflowed: u64,
    /// After a failed rotation: no new try before this.
    rotate_after: Option<Instant>,
    /// The last write failed (reported once per outage).
    failing: bool,
}

impl FileState {
    fn new(spec: Arc<FileSpec>) -> FileState {
        FileState { spec, pending: VecDeque::new(), overflowed: 0, rotate_after: None, failing: false }
    }

    fn queue(&mut self, line: String) {
        if self.pending.len() >= MAX_QUEUED_LINES {
            self.pending.pop_front();
            self.overflowed += 1;
        }
        self.pending.push_back(line);
    }

    /// Writes every queued line, rotating first when the file would pass its cap. On an error
    /// the lines stay queued for the next try.
    fn write(&mut self) -> io::Result<()> {
        let dropped = self.overflowed + self.spec.dropped.swap(0, Ordering::Relaxed);
        self.overflowed = 0;
        if dropped > 0 {
            self.pending.push_front((self.spec.note)("events_dropped", &format!("\"count\":{dropped}")));
        }
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut bytes = Vec::new();
        for line in &self.pending {
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        let path = &self.spec.path;
        let len = fs::metadata(path).map_or(0, |m| m.len());
        let rotate_now = self.rotate_after.is_none_or(|t| Instant::now() >= t);
        if len > 0 && len.saturating_add(bytes.len() as u64) > self.spec.max_bytes && rotate_now {
            let mut old = path.clone().into_os_string();
            old.push(".1");
            let old = PathBuf::from(old);
            // `rename` replaces an existing `.1` on Unix; Windows needs it removed first.
            match fs::remove_file(&old).or_else(ignore_missing).and_then(|()| fs::rename(path, &old)) {
                Ok(()) => self.rotate_after = None,
                Err(e) => {
                    self.rotate_after = Some(Instant::now() + self.spec.rotate_retry);
                    let note = (self.spec.note)("events_rotate_failed", &format!("\"error\":{}", json_str(&e.to_string())));
                    let mut line = note.into_bytes();
                    line.push(b'\n');
                    bytes.splice(0..0, line);
                }
            }
        }
        let mut file = OpenOptions::new().create(true).append(true).read(true).open(path)?;
        if ends_unfinished(&mut file)? {
            bytes.insert(0, b'\n');
        }
        file.write_all(&bytes)?;
        self.pending.clear();
        Ok(())
    }
}

fn ignore_missing(e: io::Error) -> io::Result<()> {
    if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }
}

/// True when the file is not empty and its last byte is not a newline.
fn ends_unfinished(file: &mut fs::File) -> io::Result<bool> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

#[cfg(test)]
mod tests {
    #[test]
    fn one_line_cuts_at_a_character_boundary_and_joins_lines() {
        assert_eq!(one_line("a\nb\r\nc", 100), "a | b | c");
        assert_eq!(one_line("ééé", 3), "é...");
        assert_eq!(one_line("abc", 3), "abc");
    }

    use super::*;

    fn note(kind: &str, members: &str) -> String {
        format!("{{\"kind\":{},{members}}}", json_str(kind))
    }

    fn state(path: PathBuf, max_bytes: u64, rotate_retry: Duration) -> FileState {
        FileState::new(Arc::new(FileSpec { path, max_bytes, rotate_retry, note, dropped: AtomicU64::new(0) }))
    }

    fn lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path).unwrap_or_default().lines().map(str::to_string).collect()
    }

    fn batch(f: &mut FileState, round: u64) {
        for i in 0..8 {
            f.queue(format!("{{\"n\":{},\"pad\":\"{}\"}}", round * 100 + i, "x".repeat(80)));
        }
        f.write().unwrap();
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(json_str("a\"b\\c\nd\u{1}"), "\"a\\\"b\\\\c\\nd\\u0001\"");
    }

    #[test]
    fn rotates_once_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.events.jsonl");
        let old = dir.path().join("x.events.jsonl.1");
        let mut f = state(path.clone(), 1_000, ROTATE_RETRY);
        for round in 0..3 {
            batch(&mut f, round);
            assert!(fs::metadata(&path).unwrap().len() <= 1_000);
        }
        assert!(lines(&path)[0].starts_with("{\"n\":200"));
        assert!(lines(&old)[0].starts_with("{\"n\":100"));
        assert!(!dir.path().join("x.events.jsonl.1.1").exists());
    }

    #[test]
    fn failed_rotation_keeps_writing_and_retries_later() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.events.jsonl");
        let old = dir.path().join("x.events.jsonl.1");
        // A non-empty directory where `.1` should go: the rotation cannot happen.
        fs::create_dir_all(old.join("x")).unwrap();
        let mut f = state(path.clone(), 1_000, Duration::from_millis(200));
        for round in 0..3 {
            batch(&mut f, round);
        }
        let all = lines(&path);
        assert_eq!(all.iter().filter(|l| l.starts_with("{\"n\"")).count(), 24);
        assert_eq!(all.iter().filter(|l| l.contains("events_rotate_failed")).count(), 1);
        fs::remove_dir_all(&old).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        batch(&mut f, 3);
        assert!(lines(&path)[0].starts_with("{\"n\":300"));
        assert!(old.is_file());
    }

    #[test]
    fn unwritable_lines_stay_queued_and_overflow_is_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("x.events.jsonl");
        let mut f = state(path.clone(), 10 * 1024 * 1024, ROTATE_RETRY);
        f.queue("{\"n\":1}".into());
        assert!(f.write().is_err());
        for _ in 0..MAX_QUEUED_LINES {
            f.queue("{\"n\":2}".into());
        }
        f.spec.dropped.fetch_add(5, Ordering::Relaxed);
        fs::create_dir(dir.path().join("missing")).unwrap();
        f.write().unwrap();
        let all = lines(&path);
        assert_eq!(all[0], "{\"kind\":\"events_dropped\",\"count\":6}");
        assert_eq!(all.len(), 1 + MAX_QUEUED_LINES);
        assert!(all[1..].iter().all(|l| l == "{\"n\":2}"));
    }

    #[test]
    fn half_line_left_by_a_dead_writer_is_ended_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.events.jsonl");
        fs::write(&path, "{\"n\":1}\n{\"n\":").unwrap();
        let mut f = state(path.clone(), 1_000_000, ROTATE_RETRY);
        f.queue("{\"n\":3}".into());
        f.write().unwrap();
        assert_eq!(lines(&path), ["{\"n\":1}", "{\"n\":", "{\"n\":3}"]);
    }

    #[test]
    fn appended_lines_reach_the_file_through_the_thread() {
        let dir = tempfile::tempdir().unwrap();
        let ev = EventFile::new(dir.path().join("t.events.jsonl"), 1_000_000, note);
        for i in 0..50 {
            ev.append(format!("{{\"n\":{i}}}"));
        }
        assert!(flush(Duration::from_secs(5)));
        let all = lines(ev.path());
        assert_eq!(all.len(), 50);
        assert_eq!(all[49], "{\"n\":49}");
    }

    /// Child half of `say_never_blocks_on_a_full_pipe`: run only when the parent asks.
    #[test]
    fn child_floods_stderr() {
        let Some(done) = std::env::var_os("AIRED_PROC_FLOOD_CHILD") else { return };
        let line = "y".repeat(1_000);
        let t0 = Instant::now();
        for _ in 0..20_000 {
            say(&line);
        }
        // 20 MB handed over without anyone reading the pipe: had `say` written itself, it
        // would have blocked after the first 64 KiB.
        assert!(t0.elapsed() < Duration::from_secs(5), "say blocked: {:?}", t0.elapsed());
        fs::write(done, b"done").unwrap();
        std::process::exit(0);
    }

    #[test]
    fn say_never_blocks_on_a_full_pipe() {
        use std::process::{Command, Stdio};
        let dir = tempfile::tempdir().unwrap();
        let done = dir.path().join("done");
        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args(["--exact", "log::tests::child_floods_stderr", "--nocapture", "--test-threads", "1"])
            .env("AIRED_PROC_FLOOD_CHILD", &done)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // Piped and never read: the pipe fills and stays full.
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        struct Reap<'a>(&'a mut std::process::Child);
        impl Drop for Reap<'_> {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let reap = Reap(&mut child);
        let end = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(s) = reap.0.try_wait().unwrap() {
                break Some(s);
            }
            if Instant::now() >= end {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.and_then(|s| s.code()), Some(0), "the flooding child did not finish");
        assert!(done.is_file(), "the flooding child did not run");
    }
}
