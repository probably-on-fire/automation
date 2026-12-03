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

/// Starts `bin` (no extension; the platform's is added) from [`bin_dir`] with `args`.
/// Stdin and stdout are closed; stderr is inherited so a child's complaints stay visible.
///
/// On Windows each child gets its own process group, so the harness can send it CTRL_BREAK
/// alone (see `station::Procs::stop_all`) and a Ctrl-C typed at the console reaches only the
/// harness, which then stops its children itself.
pub fn spawn(bin: &str, args: &[String]) -> std::io::Result<Child> {
    let path = bin_dir().join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// CREATE_NEW_PROCESS_GROUP.
        const NEW_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(NEW_GROUP);
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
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
