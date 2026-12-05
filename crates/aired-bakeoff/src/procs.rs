//! Locating, starting and watching the Aired binaries.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The directory holding the Aired binaries: `AIRED_BIN_DIR` if set, else the directory of the
/// current executable. Test executables do not sit next to the binaries in
/// `target/<profile>/`: older Cargo puts them in `target/<profile>/deps/`, newer Cargo in
/// `target/<profile>/build/<package>/<hash>/out/`. Both are mapped back to `target/<profile>/`.
pub fn bin_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("AIRED_BIN_DIR") {
        return PathBuf::from(dir);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let named = |p: Option<&Path>, name: &str| p.and_then(Path::file_name).is_some_and(|n| n == name);
    if named(Some(&dir), "deps") {
        if let Some(profile) = dir.parent() {
            return profile.to_path_buf();
        }
    }
    let build = dir.ancestors().nth(3);
    if named(Some(&dir), "out") && named(build, "build") {
        if let Some(profile) = build.and_then(Path::parent) {
            return profile.to_path_buf();
        }
    }
    dir
}

/// Every program the harness starts.
pub const BINARIES: [&str; 6] =
    ["aired-output", "aired-testsource", "aired-engine", "aired-fallback", "aired-library", "aired-render"];

/// What a person must run before the harness's process tests, which start these programs from
/// [`bin_dir`]: `cargo test -p aired-bakeoff` builds none of them, and a stale one hides
/// changes.
pub const BUILD_FIRST: &str = "cargo build --workspace";

/// Which of `bins` in [`bin_dir`] cannot be trusted, and why: missing, or older than a source
/// file it was built from. The sources are the ones listed in Cargo's dep-info file next to the
/// binary (`<bin>.d`, which Cargo writes on every build of it); a binary without one is only
/// checked for existence (an `AIRED_BIN_DIR` of copied programs, for example). Empty: all good.
pub fn stale_binaries(bins: &[&str]) -> Vec<String> {
    let dir = bin_dir();
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut out = Vec::new();
    for bin in bins {
        let path = dir.join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
        let Some(built) = mtime(&path) else {
            out.push(format!("{} is missing", path.display()));
            continue;
        };
        let Ok(depinfo) = std::fs::read_to_string(dir.join(format!("{bin}.d"))) else { continue };
        if let Some(newer) = depinfo_sources(&depinfo).into_iter().find(|src| mtime(src).is_some_and(|t| t > built)) {
            out.push(format!("{} is older than {}", path.display(), newer.display()));
        }
    }
    out
}

/// Panics with a message that says to run [`BUILD_FIRST`] when any of [`BINARIES`] is missing
/// or stale (see [`stale_binaries`]). For the process tests: `cargo test --workspace` builds
/// every binary first (each of those crates has integration tests, which make Cargo build its
/// binaries), but `cargo test -p aired-bakeoff` builds none.
pub fn require_fresh_binaries() {
    let stale = stale_binaries(&BINARIES);
    assert!(
        stale.is_empty(),
        "the programs this test starts are not up to date; run `{BUILD_FIRST}` first:\n  {}",
        stale.join("\n  ")
    );
}

/// The source files a Cargo dep-info file (`target: src src ...`, spaces in names written as
/// `\ `) lists.
fn depinfo_sources(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((_, deps)) = line.split_once(": ") else { continue };
        let mut cur = String::new();
        let mut chars = deps.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.peek() == Some(&' ') => {
                    cur.push(' ');
                    chars.next();
                }
                ' ' => {
                    if !cur.is_empty() {
                        out.push(PathBuf::from(std::mem::take(&mut cur)));
                    }
                }
                _ => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(PathBuf::from(cur));
        }
    }
    out
}

/// A command for `bin` (no extension; the platform's is added) from [`bin_dir`] with `args`
/// and stdin closed.
///
/// On Windows each child gets its own process group, so the harness can send it CTRL_BREAK
/// alone (see `station::Procs::stop_all`) and a Ctrl-C typed at the console reaches only the
/// harness, which then stops its children itself. On Unix a child writes no core dump: the
/// failover run makes real engines abort on purpose (`--test-abort-on-item`), and a core of
/// each would only fill the disk.
fn command(bin: &str, args: &[String]) -> Command {
    let path = bin_dir().join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// CREATE_NEW_PROCESS_GROUP.
        const NEW_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(NEW_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setrlimit is async-signal-safe and touches no memory of ours.
        unsafe {
            cmd.pre_exec(|| {
                let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                libc::setrlimit(libc::RLIMIT_CORE, &none);
                Ok(())
            });
        }
    }
    cmd.args(args).stdin(Stdio::null());
    cmd
}

/// Starts `bin` (see [`command`]). Stdout is closed; stderr is inherited so a child's
/// complaints stay visible.
pub fn spawn(bin: &str, args: &[String]) -> std::io::Result<Child> {
    command(bin, args).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn()
}

/// What a program run to its end with [`run`] said.
#[derive(Debug)]
pub struct Captured {
    pub success: bool,
    pub status: String,
    pub stdout: String,
    pub stderr: String,
}

impl Captured {
    /// The last `n` lines of stderr, for an error message.
    pub fn stderr_tail(&self, n: usize) -> String {
        let lines: Vec<&str> = self.stderr.lines().collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }
}

/// Kills its child on drop (an error, Ctrl-C or a panic part-way through [`run`]).
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// Runs `bin` (see [`command`]) to its end with stdout and stderr captured. The child is
/// killed when `stop` turns true (an Err) and on every other way out of this function.
pub fn run(bin: &str, args: &[String], stop: &dyn Fn() -> bool) -> Result<Captured, String> {
    use std::io::Read;
    let child = command(bin, args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("starting {bin}: {e}"))?;
    let mut running = Running(child);
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut text);
            }
            String::from_utf8_lossy(&text).into_owned()
        })
    };
    let out = drain(running.0.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(running.0.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let status = loop {
        if let Some(s) = running.0.try_wait().map_err(|e| format!("waiting for {bin}: {e}"))? {
            break s;
        }
        if stop() {
            drop(running);
            return Err(format!("{bin} stopped: interrupted"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok(Captured {
        success: status.success(),
        status: status.to_string(),
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// Every complete JSON line of an events file. A missing file gives no events; a line that
/// does not parse (for example one still being written) is skipped.
pub fn read_events(path: impl AsRef<Path>) -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Polls `pred` every 20 ms until it returns true (→ true) or `timeout` passes (→ false).
/// `pred` is always tried at least once.
pub fn wait_for(mut pred: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if pred() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depinfo_lists_sources_with_escaped_spaces() {
        let text = "/t/debug/aired-engine: /src/a.rs /src/my\\ dir/b.rs  /src/c.rs\n\n";
        assert_eq!(
            depinfo_sources(text),
            [PathBuf::from("/src/a.rs"), PathBuf::from("/src/my dir/b.rs"), PathBuf::from("/src/c.rs")]
        );
        // A Windows target: the drive letter's colon is not the separator.
        let text = r"C:\t\aired-engine.exe: C:\src\a.rs";
        assert_eq!(depinfo_sources(text), [PathBuf::from(r"C:\src\a.rs")]);
    }

    #[test]
    fn missing_binary_is_reported() {
        let v = stale_binaries(&["aired-no-such-program"]);
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("missing"), "{v:?}");
    }
}
