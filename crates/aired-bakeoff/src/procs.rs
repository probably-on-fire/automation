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
