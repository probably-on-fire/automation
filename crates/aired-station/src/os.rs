//! Everything the supervisor does to a process by pid, per operating system: is it alive, is it
//! the program it should be, ask it to stop, kill it; how a child is detached so it outlives
//! the supervisor; and the single-instance lock.
//!
//! Unix: `kill(pid, 0)` for alive, SIGTERM for a polite stop (every Aired program stops
//! cleanly on it), SIGKILL for a hard kill, `setsid` for a child of its own session (a Ctrl-C
//! or a hang-up at the supervisor's terminal never reaches it), `flock` for the lock.
//! Windows: `OpenProcess` + `GetExitCodeProcess`, CTRL_BREAK to the child's own process group
//! (`CREATE_NEW_PROCESS_GROUP`; the programs' stop handlers take it as a clean stop, as the
//! test harness relies on), `TerminateProcess`, an exclusive share mode for the lock. No job
//! object is used, so nothing kills the children when the supervisor's handles close.

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::Path;
use std::process::Command;

/// Whether process `pid` exists (and, on Linux, has not already exited as a zombie).
pub fn alive(pid: u32) -> bool {
    pid != 0 && imp::alive(pid)
}

/// Whether process `pid` runs `program` (e.g. `aired-engine`), so a pid a dead process left in
/// a file and the system gave to another is never adopted or killed. Linux checks the process
/// name (`/proc/<pid>/comm`, else the name of `/proc/<pid>/exe`); elsewhere a live pid is
/// taken as enough.
pub fn is_program(pid: u32, program: &str) -> bool {
    imp::is_program(pid, program)
}

/// Kills `pid` at once (SIGKILL / TerminateProcess). Refuses pid 0.
pub fn kill_hard(pid: u32) -> io::Result<()> {
    if pid == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing to signal pid 0"));
    }
    imp::kill_hard(pid)
}

/// Asks `pid` to stop the way Ctrl-C would (SIGTERM / CTRL_BREAK to its process group). False
/// when that could not be sent (on Windows: a process in another console, or none).
pub fn ask_to_stop(pid: u32) -> bool {
    pid != 0 && imp::ask_to_stop(pid)
}

/// Starts the child in a session (Unix) or process group (Windows) of its own, so it is not
/// stopped by what stops the supervisor.
pub fn detach(cmd: &mut Command) {
    imp::detach(cmd);
}

/// The supervisor's single-instance lock, held for as long as this lives. The operating system
/// drops the lock when the process ends, however it ends.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// Why the lock could not be taken.
#[derive(Debug)]
pub enum LockError {
    /// Another supervisor holds it; its pid, when the file could be read.
    Held(Option<u32>),
    Io(io::Error),
}

/// Takes the lock at `path` (making its folder) and writes this process's pid into it.
pub fn lock(path: &Path) -> Result<InstanceLock, LockError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(LockError::Io)?;
    }
    let mut file = imp::lock_file(path)?;
    let write = |f: &mut File| -> io::Result<()> {
        f.set_len(0)?;
        f.rewind()?;
        f.write_all(format!("{}\n", std::process::id()).as_bytes())?;
        f.flush()
    };
    write(&mut file).map_err(LockError::Io)?;
    Ok(InstanceLock { _file: file })
}

#[cfg(unix)]
mod imp {
    use super::LockError;
    use std::fs::{File, OpenOptions};
    use std::io::{self, Read};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    fn signal(pid: u32, sig: libc::c_int) -> io::Result<()> {
        let pid = libc::pid_t::try_from(pid)
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "pid out of range"))?;
        // SAFETY: kill takes plain integers; a positive pid targets exactly one process, never
        // a process group.
        if unsafe { libc::kill(pid, sig) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn alive(pid: u32) -> bool {
        let exists = match signal(pid, 0) {
            Ok(()) => true,
            // It exists but belongs to someone else.
            Err(e) => e.raw_os_error() == Some(libc::EPERM),
        };
        exists && !zombie(pid)
    }

    /// Linux: the state letter in `/proc/<pid>/stat` is Z (exited, not yet reaped).
    #[cfg(target_os = "linux")]
    fn zombie(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| s.rsplit_once(')').and_then(|(_, rest)| rest.trim_start().chars().next()))
            == Some('Z')
    }

    #[cfg(not(target_os = "linux"))]
    fn zombie(_pid: u32) -> bool {
        false
    }

    #[cfg(target_os = "linux")]
    pub fn is_program(pid: u32, program: &str) -> bool {
        // comm is cut to 15 bytes; every Aired program name fits.
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok();
        if comm.as_deref().map(str::trim) == Some(program) {
            return true;
        }
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .is_some_and(|n| n == program || n.strip_suffix(" (deleted)") == Some(program))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn is_program(pid: u32, _program: &str) -> bool {
        alive(pid)
    }

    pub fn kill_hard(pid: u32) -> io::Result<()> {
        signal(pid, libc::SIGKILL)
    }

    pub fn ask_to_stop(pid: u32) -> bool {
        signal(pid, libc::SIGTERM).is_ok()
    }

    pub fn detach(cmd: &mut Command) {
        // SAFETY: setsid is async-signal-safe and touches no memory of ours. It fails only
        // when the child already leads a process group, which a freshly forked child does not.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    /// The pid written in a lock file, if it can be read.
    fn pid_in(path: &Path) -> Option<u32> {
        let mut text = String::new();
        File::open(path).ok()?.read_to_string(&mut text).ok()?;
        text.trim().parse().ok()
    }

    pub fn lock_file(path: &Path) -> Result<File, LockError> {
        // Not truncated here: the holder's pid stays readable until the lock is ours.
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(LockError::Io)?;
        // SAFETY: flock takes the descriptor of a file we own and plain flags.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
                LockError::Held(pid_in(path))
            } else {
                LockError::Io(e)
            });
        }
        Ok(file)
    }
}

#[cfg(windows)]
mod imp {
    use super::LockError;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        TerminateProcess,
    };

    /// GetExitCodeProcess's answer for a process still running.
    const STILL_ACTIVE: u32 = 259;
    /// CREATE_NEW_PROCESS_GROUP.
    const NEW_GROUP: u32 = 0x0000_0200;
    /// ERROR_SHARING_VIOLATION.
    const SHARING_VIOLATION: i32 = 32;

    /// Runs `f` on a handle of `pid` opened with `access`; None if it cannot be opened.
    fn with_process<T>(pid: u32, access: PROCESS_ACCESS_RIGHTS, f: impl FnOnce(HANDLE) -> T) -> Option<T> {
        // SAFETY: OpenProcess returns an owned handle (or an error); it is closed below.
        let h = unsafe { OpenProcess(access, false, pid) }.ok()?;
        let out = f(h);
        // SAFETY: `h` is a handle we own and close once.
        let _ = unsafe { CloseHandle(h) };
        Some(out)
    }

    pub fn alive(pid: u32) -> bool {
        with_process(pid, PROCESS_QUERY_LIMITED_INFORMATION, |h| {
            let mut code = 0u32;
            // SAFETY: `h` is a valid process handle with query access; `code` is ours.
            unsafe { GetExitCodeProcess(h, &mut code) }.is_ok() && code == STILL_ACTIVE
        })
        .unwrap_or(false)
    }

    pub fn is_program(pid: u32, _program: &str) -> bool {
        alive(pid)
    }

    pub fn kill_hard(pid: u32) -> io::Result<()> {
        with_process(pid, PROCESS_TERMINATE, |h| {
            // SAFETY: `h` is a valid process handle with terminate access.
            unsafe { TerminateProcess(h, 1) }.map_err(io::Error::other)
        })
        .unwrap_or_else(|| Err(io::Error::last_os_error()))
    }

    pub fn ask_to_stop(pid: u32) -> bool {
        // SAFETY: plain integers. The children are started in a process group of their own
        // (CREATE_NEW_PROCESS_GROUP), whose id is the child's pid.
        unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) }.is_ok()
    }

    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(NEW_GROUP);
    }

    pub fn lock_file(path: &Path) -> Result<File, LockError> {
        // Share mode 0: nobody else can open the file while we hold it; the system closes
        // the handle (and so frees the lock) when the process ends.
        match OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(0).open(path) {
            Ok(f) => Ok(f),
            Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => Err(LockError::Held(None)),
            Err(e) => Err(LockError::Io(e)),
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::LockError;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::path::Path;
    use std::process::Command;

    pub fn alive(_pid: u32) -> bool {
        false
    }
    pub fn is_program(_pid: u32, _program: &str) -> bool {
        false
    }
    pub fn kill_hard(_pid: u32) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "not supported on this system"))
    }
    pub fn ask_to_stop(_pid: u32) -> bool {
        false
    }
    pub fn detach(_cmd: &mut Command) {}
    pub fn lock_file(path: &Path) -> Result<File, LockError> {
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(LockError::Io)
    }
}

/// Opens (creating) a file for appending: the children's standard streams.
pub fn append(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive_and_pid_zero_is_not() {
        assert!(alive(std::process::id()));
        assert!(!alive(0));
        assert!(kill_hard(0).is_err());
        assert!(!ask_to_stop(0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn program_names_are_checked_on_linux() {
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().into_owned();
        assert!(is_program(std::process::id(), &name));
        assert!(!is_program(std::process::id(), "aired-engine"));
    }

    #[test]
    fn a_second_lock_is_refused_and_names_the_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aired-station.lock");
        let held = lock(&path).unwrap();
        match lock(&path) {
            Err(LockError::Held(pid)) => {
                if cfg!(unix) {
                    assert_eq!(pid, Some(std::process::id()));
                }
            }
            other => panic!("{other:?}"),
        }
        drop(held);
        lock(&path).unwrap();
    }
}
