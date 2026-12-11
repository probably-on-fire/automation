//! One library program at a time per station: `watch` and `scan` hold
//! `<station-dir>/library.lock` for as long as they run. Two at once (a scan run by hand beside
//! the supervisor's watch) could each convert the same new file under the same store name and
//! rename it over a file a row already names, while an engine has it open.
//! A scan that finds the lock held stops at once (exit 3); a watch waits for it (see
//! `aired-library watch`).
//!
//! The lock is the operating system's, on the open file: `flock` on Linux and macOS,
//! `LockFileEx` on one byte far past the file's text on Windows. The system drops it when the
//! process ends, however it ends, so a crash never leaves a station locked. The holder writes
//! its pid into the file so the refusal can name it.
//!
//! The supervisor has its own copy of this pattern (`aired-station`'s `os.rs`); the plan moves
//! both into `aired-proc` (Plan 4, Task J2).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::Path;

/// The lock file's name, in the station folder.
pub const LOCK_FILE: &str = "library.lock";

/// The station's library lock, held for as long as this lives.
#[derive(Debug)]
pub struct StationLock {
    _file: File,
}

/// Why the lock could not be taken.
#[derive(Debug)]
pub enum LockError {
    /// Another library program holds it; its pid, when the file could be read.
    Held(Option<u32>),
    Io(io::Error),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockError::Held(pid) => {
                let who = pid.map_or_else(String::new, |p| format!(" (process {p})"));
                write!(
                    f,
                    "another library program is working on this station{who}, so this one stops without changing \
                     anything. Wait for it to finish, or stop the station before scanning by hand"
                )
            }
            LockError::Io(e) => write!(f, "cannot take the station's library lock ({LOCK_FILE}): {e}"),
        }
    }
}

/// Takes `<station_dir>/library.lock` and writes this process's pid into it. The station
/// folder must exist.
pub fn lock_station(station_dir: &Path) -> Result<StationLock, LockError> {
    let path = station_dir.join(LOCK_FILE);
    let mut file = imp::lock_file(&path)?;
    let write = |f: &mut File| -> io::Result<()> {
        f.set_len(0)?;
        f.rewind()?;
        f.write_all(format!("{}\n", std::process::id()).as_bytes())?;
        f.flush()
    };
    write(&mut file).map_err(LockError::Io)?;
    Ok(StationLock { _file: file })
}

/// The pid written in a lock file, if it can be read.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
fn pid_in(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn options() -> OpenOptions {
    let mut o = OpenOptions::new();
    // Not truncated here: the holder's pid stays readable until the lock is ours.
    o.read(true).write(true).create(true).truncate(false);
    o
}

#[cfg(unix)]
mod imp {
    use super::{LockError, options, pid_in};
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;
    use std::path::Path;

    pub fn lock_file(path: &Path) -> Result<File, LockError> {
        let file = options().open(path).map_err(LockError::Io)?;
        // SAFETY: flock takes the descriptor of a file we own and plain flags.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(libc::EWOULDBLOCK) { LockError::Held(pid_in(path)) } else { LockError::Io(e) });
        }
        Ok(file)
    }
}

#[cfg(windows)]
mod imp {
    use super::{LockError, options, pid_in};
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
    use windows::Win32::System::IO::OVERLAPPED;

    /// ERROR_LOCK_VIOLATION.
    const LOCK_VIOLATION: i32 = 33;

    pub fn lock_file(path: &Path) -> Result<File, LockError> {
        let file = options().open(path).map_err(LockError::Io)?;
        // One byte at 4 GiB, far past the pid text: Windows locks are mandatory, so locking
        // the pid itself would stop a second program reading whose lock it is. The system
        // frees the lock when the handle is closed, as it is when the process ends.
        let mut at = OVERLAPPED::default();
        at.Anonymous.Anonymous.OffsetHigh = 1;
        // SAFETY: the handle is the open file's own and stays open for the call; `at` lives
        // for the call, and with no event and a file not opened for overlapped I/O the call
        // completes before it returns.
        let locked = unsafe {
            LockFileEx(
                HANDLE(file.as_raw_handle()),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                None,
                1,
                0,
                &mut at,
            )
        };
        match locked.map_err(io::Error::from) {
            Ok(()) => Ok(file),
            Err(e) if e.raw_os_error() == Some(LOCK_VIOLATION) => Err(LockError::Held(pid_in(path))),
            Err(e) => Err(LockError::Io(e)),
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::{LockError, options};
    use std::fs::File;
    use std::path::Path;

    // No lock here: one program at a time is up to the person.
    pub fn lock_file(path: &Path) -> Result<File, LockError> {
        options().open(path).map_err(LockError::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_lock_is_refused_until_the_first_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock_station(dir.path()).unwrap();
        match lock_station(dir.path()) {
            Err(LockError::Held(pid)) => {
                if cfg!(any(unix, windows)) {
                    assert_eq!(pid, Some(std::process::id()));
                }
            }
            other => panic!("expected Held, got {other:?}"),
        }
        drop(first);
        let again = lock_station(dir.path()).unwrap();
        drop(again);
        // A station folder that does not exist is an error, not "held".
        assert!(matches!(lock_station(&dir.path().join("none")), Err(LockError::Io(_))));
    }
}
