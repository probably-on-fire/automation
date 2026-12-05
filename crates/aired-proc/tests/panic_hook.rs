//! The panic hook ([`aired_proc::install_panic_hook`]) in a child process: each test runs this
//! test binary again, as a child, with `AIRED_PANIC_CHILD` set, so the hook and the logger are
//! the child's own and its stderr is a pipe the test controls. Without the variable the child
//! functions do nothing.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MODE: &str = "AIRED_PANIC_CHILD";

/// Runs the child test `name` with `mode`, stderr piped and read only if `read_stderr`. Fails
/// if the child does not finish within 20 s. Gives (stdout, stderr).
fn run_child(name: &str, mode: &str, read_stderr: bool) -> (String, String) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env(MODE, mode)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    // The stderr pipe is held open, unread, until the child has ended.
    let mut stderr = child.stderr.take().unwrap();
    let err = if read_stderr {
        Some(std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        }))
    } else {
        None
    };
    let end = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the child ({mode}) did not finish within 20 s: blocked on its stderr?");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = out.join().unwrap();
    let stderr = err.map(|t| t.join().unwrap()).unwrap_or_default();
    assert!(status.success(), "child ({mode}) failed: {status}\nstdout:\n{stdout}\nstderr:\n{stderr}");
    (stdout, stderr)
}

/// A caught panic becomes one logger line on stderr: the message and where, no backtrace note.
#[test]
fn a_caught_panic_is_one_logger_line() {
    let (stdout, stderr) = run_child("child_panics_once", "once", true);
    assert!(stdout.contains("child: caught"), "{stdout}");
    let lines: Vec<&str> = stderr.lines().filter(|l| l.contains("panicked")).collect();
    assert_eq!(lines.len(), 1, "stderr:\n{stderr}");
    let line = lines[0];
    assert!(line.starts_with("aired: thread '"), "{line}");
    assert!(line.contains("panic_hook.rs:") && line.contains("boom | second line"), "{line}");
    assert!(!stderr.contains("RUST_BACKTRACE"), "the default hook ran:\n{stderr}");
}

#[test]
fn child_panics_once() {
    if std::env::var(MODE).as_deref() != Ok("once") {
        return;
    }
    aired_proc::install_panic_hook();
    let caught = std::panic::catch_unwind(|| panic!("boom\nsecond line"));
    assert!(caught.is_err());
    assert!(aired_proc::log::flush(Duration::from_secs(5)));
    println!("child: caught");
}

/// With stderr a full pipe nobody reads, the logger's writer thread is blocked; panics caught
/// after that still return at once, since the hook only hands a line to the channel.
#[test]
fn caught_panics_never_block_on_a_full_stderr_pipe() {
    let (stdout, _) = run_child("child_panics_with_stderr_full", "full", false);
    let worst: u64 = stdout
        .split("child: worst panic us=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("{stdout}"))
        .parse()
        .unwrap();
    // A blocked write would never return (the test would time out); this bound only checks
    // that nothing slow happens either.
    assert!(worst < 1_000_000, "a caught panic took {worst} us");
}

#[test]
fn child_panics_with_stderr_full() {
    if std::env::var(MODE).as_deref() != Ok("full") {
        return;
    }
    aired_proc::install_panic_hook();
    // Fill the pipe (64 KiB on Linux, less on Windows) through the logger, and let the writer
    // block on it.
    let filler = "x".repeat(200);
    for _ in 0..2_000 {
        aired_proc::say(&filler);
    }
    assert!(!aired_proc::log::flush(Duration::from_millis(500)), "stderr was read after all");
    let mut worst = Duration::ZERO;
    for i in 0..2_000 {
        let t = Instant::now();
        let caught = std::panic::catch_unwind(|| panic!("panic {i}"));
        worst = worst.max(t.elapsed());
        assert!(caught.is_err());
    }
    println!("child: worst panic us={}", worst.as_micros());
}
