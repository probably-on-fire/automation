//! Everything the supervisor does to a process by pid, per operating system: is it alive, is it
//! the very process the supervisor started ([`is_ours`]), ask it to stop, kill it; how a child
//! is detached so it outlives the supervisor; and the single-instance lock.
//!
//! **No pid is ever signalled unless it is this supervisor's own unreaped `Child`, or
//! [`is_ours`] says, immediately before, that it is the process recorded at its start: the
//! right program and the same operating-system start time.** A pid a dead process left in a
//! file, given since to an unrelated process (or to another station's copy of the same
//! program), fails that check and is left alone.
//!
//! Unix: `kill(pid, 0)` for alive, SIGTERM for a polite stop (every Aired program stops
//! cleanly on it), SIGKILL for a hard kill, `setsid` for a child of its own session (a Ctrl-C
//! or a hang-up at the supervisor's terminal never reaches it), `flock` for the lock. Start
//! time: Linux `/proc/<pid>/stat` field 22; macOS `proc_pidinfo(PROC_PIDTBSDINFO)`.
//! Windows: `OpenProcess` + `GetExitCodeProcess`, `GetProcessTimes` and
//! `QueryFullProcessImageNameW` for [`is_ours`], CTRL_BREAK to an own child's process group
//! (`CREATE_NEW_PROCESS_GROUP`; the programs' stop handlers take it as a clean stop) and
//! `TerminateProcess`. A process adopted from an earlier supervisor is never sent a console
//! event on Windows (it may not be in this console, and a pid that is not a group leader
//! reaches the whole console): it is stopped hard. No job object is used, so nothing kills the
//! children when the supervisor's handles close.

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::Path;
use std::process::{Child, Command};
use std::time::SystemTime;

/// Whether a process exists, as far as this process can tell at this moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// It exists (on Linux: and has not already exited as a zombie).
    Alive,
    /// There is no such process: the system said so.
    Gone,
    /// The system could not say (Windows: the process could not be opened for a reason other
    /// than "no such process": access denied for a process of another account or elevation,
    /// no handles or memory left, held by a virus scanner; Unix: an error other than "no such
    /// process"). Never a reason to take it for gone, to start another copy, or to signal it.
    Unknown,
}

/// Whether process `pid` exists, in three values. Pid 0 is never a process of ours: `Gone`.
pub fn presence(pid: u32) -> Presence {
    if pid == 0 { Presence::Gone } else { imp::presence(pid) }
}

/// Whether process `pid` is known to exist ([`Presence::Alive`]). False is not "gone" (see
/// [`presence`]): use this only where a process must be shown to be there.
pub fn alive(pid: u32) -> bool {
    presence(pid) == Presence::Alive
}

/// Whether process `pid` runs `program` (e.g. `aired-engine`, no extension): Linux
/// `/proc/<pid>/comm` or the name of `/proc/<pid>/exe`; macOS the process's command name;
/// Windows the image file's name. False also when the name could not be read (see
/// [`name_check`]).
pub fn name_is(pid: u32, program: &str) -> bool {
    name_check(pid, program) == Some(true)
}

/// [`name_is`] in three values: None when the name could not be read at this moment and the
/// process is not known to be gone (so it may well be `program`).
pub fn name_check(pid: u32, program: &str) -> Option<bool> {
    if pid == 0 { Some(false) } else { imp::name_check(pid, program) }
}

/// What a failed or successful `OpenProcess` + `GetExitCodeProcess` on Windows says about a
/// process. `opened` is `Err(HRESULT)` when the process could not be opened, else the exit
/// code read from it (None when reading it failed). Only "no such process"
/// (`ERROR_INVALID_PARAMETER`, which is what Windows answers for a pid nobody has) and an
/// exit code other than "still running" say it is gone; every other failure is "cannot tell".
///
/// Kept apart from the Windows calls so the rule is tested on every system.
#[cfg(any(windows, test))]
fn windows_presence(opened: Result<Option<u32>, i32>) -> Presence {
    /// HRESULT_FROM_WIN32(ERROR_INVALID_PARAMETER): 0x80070057.
    const NO_SUCH_PROCESS: i32 = 0x8007_0057_u32 as i32;
    /// GetExitCodeProcess's answer for a process still running.
    const STILL_ACTIVE: u32 = 259;
    match opened {
        Err(NO_SUCH_PROCESS) => Presence::Gone,
        Err(_) | Ok(None) => Presence::Unknown,
        Ok(Some(STILL_ACTIVE)) => Presence::Alive,
        Ok(Some(_)) => Presence::Gone,
    }
}

/// What `kill(pid, 0)` on Unix says about a process: `errno` None when it succeeded. It
/// exists when the call succeeds or is refused (`EPERM`: someone else's process); only
/// `ESRCH` says there is none.
#[cfg(any(unix, test))]
fn unix_presence(errno: Option<i32>, eperm: i32, esrch: i32) -> Presence {
    match errno {
        None => Presence::Alive,
        Some(e) if e == eperm => Presence::Alive,
        Some(e) if e == esrch => Presence::Gone,
        Some(_) => Presence::Unknown,
    }
}

/// The process's start time in the system's own units (Linux: clock ticks since boot;
/// macOS: microseconds since 1970; Windows: 100 ns since 1601). Only for comparing with a
/// value read the same way. None when the process is gone or cannot be read.
pub fn start_time(pid: u32) -> Option<u64> {
    if pid == 0 { None } else { imp::start_time(pid) }
}

/// When the process started, on the wall clock (to about a second on Linux).
pub fn start_wall(pid: u32) -> Option<SystemTime> {
    if pid == 0 { None } else { imp::start_wall(pid) }
}

/// Whether `pid` is alive, runs `program`, and started at `recorded_start` (its
/// [`start_time`] as read when it was started): the same process, not a pid reused since.
pub fn is_ours(pid: u32, program: &str, recorded_start: u64) -> bool {
    alive(pid) && name_is(pid, program) && start_time(pid) == Some(recorded_start)
}

/// What can be said of `pid` against the process recorded at its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// Alive, the right program, the recorded start time.
    Ours,
    /// Gone, or another process (another start time).
    NotOurs,
    /// The pid exists but its start time or its name could not be read at this moment (out
    /// of file handles or memory, a process table that cannot be read). Not a reason to
    /// signal it, and not a reason to take it for gone either.
    Unknown,
}

/// [`is_ours`] in three values, for a caller that would start a second copy on "not ours":
/// a process that could not be looked at ([`Presence::Unknown`]) or a failed read of the
/// process table is [`Identity::Unknown`], never "gone". The same on every system.
pub fn identity(pid: u32, program: &str, recorded_start: u64) -> Identity {
    judge(presence(pid), || start_time(pid), || name_is(pid, program), recorded_start, || presence(pid))
}

/// The rule of [`identity`], on what was read.
fn judge(
    presence: Presence,
    start: impl FnOnce() -> Option<u64>,
    name_matches: impl FnOnce() -> bool,
    recorded_start: u64,
    presence_after: impl FnOnce() -> Presence,
) -> Identity {
    if presence == Presence::Gone {
        return Identity::NotOurs;
    }
    match start() {
        Some(s) if s != recorded_start => Identity::NotOurs,
        // The same start time: the same process. A name that does not match then is a name
        // that could not be read.
        Some(_) => {
            if name_matches() {
                Identity::Ours
            } else {
                Identity::Unknown
            }
        }
        // No start time: it ended since the first look (only if the system now says so), or
        // it could not be read.
        None => {
            if presence_after() == Presence::Gone {
                Identity::NotOurs
            } else {
                Identity::Unknown
            }
        }
    }
}

/// Kills `pid` at once (SIGKILL / TerminateProcess), only if [`is_ours`] says it is the
/// recorded process. On Windows the check and the kill use one process handle, so the pid
/// cannot be reused in between. Returns whether the kill was sent.
pub fn kill_if_ours(pid: u32, program: &str, recorded_start: u64) -> bool {
    pid != 0 && imp::kill_if_ours(pid, program, recorded_start)
}

/// The process's command line (program first), where it can be read cheaply: Linux only
/// (`/proc/<pid>/cmdline`). None elsewhere, or when it cannot be read.
pub fn command_line(pid: u32) -> Option<Vec<String>> {
    if pid == 0 { None } else { imp::command_line(pid) }
}

/// Asks a process adopted from an earlier supervisor to stop, only if [`is_ours`]: SIGTERM on
/// Unix. On Windows it is not sent (see the module docs) and this returns false, so the
/// caller stops it hard. Returns whether the request was sent.
pub fn ask_to_stop_if_ours(pid: u32, program: &str, recorded_start: u64) -> bool {
    is_ours(pid, program, recorded_start) && imp::ask_adopted_to_stop(pid)
}

/// Asks this process's own unreaped child (started with [`detach`]) to stop the way Ctrl-C
/// would: SIGTERM, or CTRL_BREAK to its own process group. Returns whether it was sent.
pub fn ask_child_to_stop(child: &mut Child) -> bool {
    matches!(child.try_wait(), Ok(None)) && imp::ask_child_to_stop(child.id())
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

/// The mode of the single-instance lock file on Unix: read and write for Aired's account, read
/// for its group (a client running as another account in that group, such as the assistant's,
/// must open it to tell that Aired runs), nothing for other users.
pub const LOCK_FILE_MODE: u32 = 0o640;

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

/// Opens (creating) a file for appending: the children's standard streams.
pub fn append(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

#[cfg(unix)]
mod imp {
    use super::{LockError, Presence};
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

    pub fn presence(pid: u32) -> Presence {
        let errno = match signal(pid, 0) {
            Ok(()) => None,
            // A pid no process can have.
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Presence::Gone,
            Err(e) => Some(e.raw_os_error().unwrap_or(0)),
        };
        match super::unix_presence(errno, libc::EPERM, libc::ESRCH) {
            Presence::Alive if sys::zombie(pid) => Presence::Gone,
            p => p,
        }
    }

    /// The name is read apart from the process's existence: a failed read is "cannot tell"
    /// unless the process is gone.
    pub fn name_check(pid: u32, program: &str) -> Option<bool> {
        match sys::name_is(pid, program) {
            Some(named) => Some(named),
            None if presence(pid) == Presence::Gone => Some(false),
            None => None,
        }
    }

    pub fn kill_hard(pid: u32) -> io::Result<()> {
        signal(pid, libc::SIGKILL)
    }

    pub fn kill_if_ours(pid: u32, program: &str, recorded_start: u64) -> bool {
        super::is_ours(pid, program, recorded_start) && kill_hard(pid).is_ok()
    }

    pub fn ask_adopted_to_stop(pid: u32) -> bool {
        signal(pid, libc::SIGTERM).is_ok()
    }

    pub fn ask_child_to_stop(pid: u32) -> bool {
        signal(pid, libc::SIGTERM).is_ok()
    }

    // `sys`: this system's way of naming a process and reading its start time.
    #[cfg(target_os = "linux")]
    use linux as sys;
    #[cfg(target_os = "macos")]
    use macos as sys;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    use other as sys;
    pub use sys::{command_line, start_time, start_wall};

    #[cfg(target_os = "linux")]
    mod linux {
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        /// The fields of `/proc/<pid>/stat` after the command name, from field 3 (state).
        fn stat_fields(pid: u32) -> Option<Vec<String>> {
            let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let (_, rest) = s.rsplit_once(')')?;
            Some(rest.split_whitespace().map(str::to_owned).collect())
        }

        pub fn zombie(pid: u32) -> bool {
            stat_fields(pid).and_then(|f| f.first().cloned()).as_deref() == Some("Z")
        }

        /// None when neither the name nor the program file's link could be read.
        pub fn name_is(pid: u32, program: &str) -> Option<bool> {
            // comm is cut to 15 bytes; every Aired program name fits.
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok();
            if comm.as_deref().map(str::trim) == Some(program) {
                return Some(true);
            }
            let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            match (comm, exe) {
                (_, Some(n)) => Some(n == program || n.strip_suffix(" (deleted)") == Some(program)),
                // Another name, and the link not readable (another user's process).
                (Some(_), None) => Some(false),
                (None, None) => None,
            }
        }

        pub fn command_line(pid: u32) -> Option<Vec<String>> {
            let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
            let args: Vec<String> = raw
                .split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            (!args.is_empty()).then_some(args)
        }

        /// Field 22, starttime: clock ticks after boot.
        pub fn start_time(pid: u32) -> Option<u64> {
            stat_fields(pid)?.get(19)?.parse().ok()
        }

        pub fn start_wall(pid: u32) -> Option<SystemTime> {
            let ticks = start_time(pid)?;
            let stat = std::fs::read_to_string("/proc/stat").ok()?;
            let btime: u64 = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
            // SAFETY: sysconf takes a plain integer.
            let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|h| *h > 0)?;
            Some(UNIX_EPOCH + Duration::from_secs(btime) + Duration::from_millis(ticks * 1000 / hz))
        }
    }

    #[cfg(target_os = "macos")]
    mod macos {
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        pub fn zombie(_pid: u32) -> bool {
            false
        }

        fn info(pid: u32) -> Option<libc::proc_bsdinfo> {
            let pid = libc::c_int::try_from(pid).ok()?;
            let size = std::mem::size_of::<libc::proc_bsdinfo>();
            // SAFETY: an all-zero proc_bsdinfo is a valid value (plain integers and arrays).
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            // SAFETY: the buffer is a proc_bsdinfo of exactly the size passed.
            let n = unsafe {
                libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size as libc::c_int)
            };
            (usize::try_from(n).ok() == Some(size)).then_some(info)
        }

        pub fn command_line(_pid: u32) -> Option<Vec<String>> {
            None
        }

        fn text(chars: &[libc::c_char]) -> String {
            let bytes: Vec<u8> = chars.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
            String::from_utf8_lossy(&bytes).into_owned()
        }

        pub fn name_is(pid: u32, program: &str) -> Option<bool> {
            info(pid).map(|i| text(&i.pbi_comm) == program || text(&i.pbi_name) == program)
        }

        pub fn start_time(pid: u32) -> Option<u64> {
            let i = info(pid)?;
            Some(i.pbi_start_tvsec * 1_000_000 + i.pbi_start_tvusec)
        }

        pub fn start_wall(pid: u32) -> Option<SystemTime> {
            Some(UNIX_EPOCH + Duration::from_micros(start_time(pid)?))
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    mod other {
        use std::time::SystemTime;

        pub fn zombie(_pid: u32) -> bool {
            false
        }
        // Without a start time nothing can be verified, so nothing is ever adopted or
        // signalled by pid here.
        pub fn name_is(_pid: u32, _program: &str) -> Option<bool> {
            Some(false)
        }
        pub fn start_time(_pid: u32) -> Option<u64> {
            None
        }
        pub fn start_wall(_pid: u32) -> Option<SystemTime> {
            None
        }
        pub fn command_line(_pid: u32) -> Option<Vec<String>> {
            None
        }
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
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // Not truncated here: the holder's pid stays readable until the lock is ours. Made
        // readable by Aired's account and its group only ([`LOCK_FILE_MODE`]): an account that
        // can open it could take the lock, keep Aired from starting and look like Aired to a
        // client checking that it runs.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(super::LOCK_FILE_MODE)
            .open(path)
            .map_err(LockError::Io)?;
        // SAFETY: flock takes the descriptor of a file we own and plain flags.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
                LockError::Held(pid_in(path))
            } else {
                LockError::Io(e)
            });
        }
        // One made by an older Aired with a wider mode is narrowed (only its owner can).
        let _ = file.set_permissions(std::fs::Permissions::from_mode(super::LOCK_FILE_MODE));
        Ok(file)
    }
}

#[cfg(windows)]
mod imp {
    use super::{LockError, Presence};
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
    };
    use windows::core::PWSTR;

    /// CREATE_NEW_PROCESS_GROUP.
    const NEW_GROUP: u32 = 0x0000_0200;
    /// ERROR_SHARING_VIOLATION.
    const SHARING_VIOLATION: i32 = 32;
    /// 100 ns intervals from 1601-01-01 to 1970-01-01.
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

    /// Runs `f` on a handle of `pid` opened with `access`; the HRESULT of the failure if it
    /// cannot be opened.
    fn try_process<T>(pid: u32, access: PROCESS_ACCESS_RIGHTS, f: impl FnOnce(HANDLE) -> T) -> Result<T, i32> {
        // SAFETY: OpenProcess returns an owned handle (or an error); it is closed below.
        let h = unsafe { OpenProcess(access, false, pid) }.map_err(|e| e.code().0)?;
        let out = f(h);
        // SAFETY: `h` is a handle we own and close once.
        let _ = unsafe { CloseHandle(h) };
        Ok(out)
    }

    /// Runs `f` on a handle of `pid` opened with `access`; None if it cannot be opened.
    fn with_process<T>(pid: u32, access: PROCESS_ACCESS_RIGHTS, f: impl FnOnce(HANDLE) -> T) -> Option<T> {
        try_process(pid, access, f).ok()
    }

    /// `h`'s (query access) exit code; None when it cannot be read.
    fn exit_code_h(h: HANDLE) -> Option<u32> {
        let mut code = 0u32;
        // SAFETY: `h` is a valid process handle with query access; `code` is ours.
        unsafe { GetExitCodeProcess(h, &mut code) }.is_ok().then_some(code)
    }

    /// `h` (query access) has not exited.
    fn alive_h(h: HANDLE) -> bool {
        super::windows_presence(Ok(exit_code_h(h))) == Presence::Alive
    }

    /// The name of the program `h` (query access) runs, without `.exe`; None when it cannot
    /// be read.
    fn name_of_h(h: HANDLE) -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` u16s; the call writes at most that many and sets `len`.
        unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file = path.rsplit(['\\', '/']).next().unwrap_or("");
        let stem = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file);
        Some(stem.to_owned())
    }

    /// `h` (query access) runs `program`.exe.
    fn name_is_h(h: HANDLE, program: &str) -> bool {
        name_of_h(h).is_some_and(|n| n.eq_ignore_ascii_case(program))
    }

    /// `h`'s (query access) creation time.
    fn start_time_h(h: HANDLE) -> Option<u64> {
        let (mut created, mut exited, mut kernel, mut user) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: `h` has query access; the four FILETIMEs are ours.
        unsafe { GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    /// The whole of the Windows-only part of "alive, gone or cannot tell": the two calls,
    /// handed to [`super::windows_presence`].
    pub fn presence(pid: u32) -> Presence {
        super::windows_presence(try_process(pid, PROCESS_QUERY_LIMITED_INFORMATION, exit_code_h))
    }

    pub fn name_check(pid: u32, program: &str) -> Option<bool> {
        match try_process(pid, PROCESS_QUERY_LIMITED_INFORMATION, |h| name_of_h(h).map(|n| n.eq_ignore_ascii_case(program))) {
            Ok(named) => named,
            // Not opened: no such process, or cannot tell.
            Err(e) => (super::windows_presence(Err(e)) == Presence::Gone).then_some(false),
        }
    }

    pub fn start_time(pid: u32) -> Option<u64> {
        with_process(pid, PROCESS_QUERY_LIMITED_INFORMATION, start_time_h).flatten()
    }

    pub fn command_line(_pid: u32) -> Option<Vec<String>> {
        // Reading another process's command line needs its memory (PEB); not done here.
        None
    }

    /// One handle, opened for query and terminate, for both the check and the kill: while it
    /// is open the process object (and so its pid) cannot be given to another process.
    pub fn kill_if_ours(pid: u32, program: &str, recorded_start: u64) -> bool {
        with_process(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, |h| {
            let ours = alive_h(h) && name_is_h(h, program) && start_time_h(h) == Some(recorded_start);
            // SAFETY: `h` is a valid process handle with terminate access.
            ours && unsafe { TerminateProcess(h, 1) }.is_ok()
        })
        .unwrap_or(false)
    }

    pub fn start_wall(pid: u32) -> Option<SystemTime> {
        let t = start_time(pid)?.checked_sub(EPOCH_DIFF_100NS)?;
        Some(UNIX_EPOCH + Duration::from_nanos(t.saturating_mul(100)))
    }

    pub fn ask_adopted_to_stop(_pid: u32) -> bool {
        false
    }

    pub fn ask_child_to_stop(pid: u32) -> bool {
        // SAFETY: plain integers. Our own children are started in a process group of their
        // own (CREATE_NEW_PROCESS_GROUP), whose id is the child's pid.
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
    use super::{LockError, Presence};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::path::Path;
    use std::process::Command;
    use std::time::SystemTime;

    // Nothing can be looked at here: never "gone", so nothing is started beside it.
    pub fn presence(_pid: u32) -> Presence {
        Presence::Unknown
    }
    pub fn name_check(_pid: u32, _program: &str) -> Option<bool> {
        None
    }
    pub fn start_time(_pid: u32) -> Option<u64> {
        None
    }
    pub fn start_wall(_pid: u32) -> Option<SystemTime> {
        None
    }
    pub fn command_line(_pid: u32) -> Option<Vec<String>> {
        None
    }
    pub fn kill_if_ours(_pid: u32, _program: &str, _recorded_start: u64) -> bool {
        false
    }
    pub fn ask_adopted_to_stop(_pid: u32) -> bool {
        false
    }
    pub fn ask_child_to_stop(_pid: u32) -> bool {
        false
    }
    pub fn detach(_cmd: &mut Command) {}
    pub fn lock_file(path: &Path) -> Result<File, LockError> {
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(LockError::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process table that cannot be read is "unknown", never "gone": only a different
    /// start time, or a pid the system says no longer exists, says the process is not ours.
    #[test]
    fn identity_tells_cannot_tell_from_gone() {
        use Identity::{NotOurs, Ours, Unknown};
        use Presence::{Alive, Gone};
        assert_eq!(judge(Alive, || Some(7), || true, 7, || Alive), Ours);
        assert_eq!(judge(Gone, || Some(7), || true, 7, || Gone), NotOurs);
        // Another start time: a pid reused.
        assert_eq!(judge(Alive, || Some(8), || true, 7, || Alive), NotOurs);
        // The start time could not be read, the pid still exists: cannot tell.
        assert_eq!(judge(Alive, || None, || true, 7, || Alive), Unknown);
        // It ended between the two looks.
        assert_eq!(judge(Alive, || None, || true, 7, || Gone), NotOurs);
        // The same start time but the name could not be read: cannot tell.
        assert_eq!(judge(Alive, || Some(7), || false, 7, || Alive), Unknown);
        // The real thing: this process, and a pid that is not.
        let me = std::process::id();
        let start = start_time(me).unwrap();
        let name = std::env::current_exe().unwrap().file_stem().unwrap().to_string_lossy().into_owned();
        // (Linux cuts the name it keeps to 15 bytes; the link to the program file is whole.)
        assert_eq!(identity(me, &name, start), Ours);
        assert_eq!(identity(me, &name, start + 1), NotOurs);
        assert_eq!(identity(0, &name, start), NotOurs);
    }

    /// A process that could not even be looked at (Windows: OpenProcess refused or failed;
    /// anywhere: no handles left) is "cannot tell" all the way through: never "not ours",
    /// which would start a second copy beside it or count a hung one dead without a kill.
    #[test]
    fn a_process_that_cannot_be_looked_at_is_never_taken_for_gone() {
        use Identity::{NotOurs, Unknown};
        use Presence::{Gone, Unknown as CannotTell};
        // Nothing can be read of it: cannot tell, at the first look and at the second.
        assert_eq!(judge(CannotTell, || None, || false, 7, || CannotTell), Unknown);
        // Its start time can be read after all and is the recorded one, the name not: still
        // cannot tell (never "another program").
        assert_eq!(judge(CannotTell, || Some(7), || false, 7, || CannotTell), Unknown);
        // Only the system saying so makes it gone...
        assert_eq!(judge(CannotTell, || None, || false, 7, || Gone), NotOurs);
        // ...or another start time (the pid was given to another process).
        assert_eq!(judge(CannotTell, || Some(8), || false, 7, || CannotTell), NotOurs);
    }

    /// The Windows mapping, checked on every system: of all the ways OpenProcess can fail,
    /// only "no such process" is gone.
    #[test]
    fn on_windows_only_no_such_process_is_gone() {
        use Presence::{Alive, Gone, Unknown};
        let hresult = |win32: u32| (0x8007_0000 | win32) as i32;
        // ERROR_INVALID_PARAMETER: what OpenProcess answers for a pid no process has.
        assert_eq!(windows_presence(Err(hresult(87))), Gone);
        // ERROR_ACCESS_DENIED (another account, elevation, a protected process).
        assert_eq!(windows_presence(Err(hresult(5))), Unknown);
        // Out of handles, memory or quota; a transient failure.
        for win32 in [4, 8, 14, 1450, 1455, 1816, 31, 6, 299] {
            assert_eq!(windows_presence(Err(hresult(win32))), Unknown, "win32 error {win32}");
        }
        // An HRESULT that is not a Win32 code at all, and 0.
        assert_eq!(windows_presence(Err(0x8000_4005_u32 as i32)), Unknown);
        assert_eq!(windows_presence(Err(0)), Unknown);
        // Opened: running, exited (any code), or the exit code could not be read.
        assert_eq!(windows_presence(Ok(Some(259))), Alive);
        assert_eq!(windows_presence(Ok(Some(0))), Gone);
        assert_eq!(windows_presence(Ok(Some(1))), Gone);
        assert_eq!(windows_presence(Ok(None)), Unknown);
        // And through the rule: an engine whose OpenProcess is refused is never "not ours".
        let refused = || windows_presence(Err(hresult(5)));
        assert_eq!(judge(refused(), || None, || false, 7, refused), Identity::Unknown);
        let no_such = || windows_presence(Err(hresult(87)));
        assert_eq!(judge(no_such(), || None, || false, 7, no_such), Identity::NotOurs);
    }

    #[test]
    fn on_unix_only_no_such_process_is_gone() {
        use Presence::{Alive, Gone, Unknown};
        let (eperm, esrch) = (1, 3);
        assert_eq!(unix_presence(None, eperm, esrch), Alive);
        // Someone else's process: it exists.
        assert_eq!(unix_presence(Some(eperm), eperm, esrch), Alive);
        assert_eq!(unix_presence(Some(esrch), eperm, esrch), Gone);
        assert_eq!(unix_presence(Some(22), eperm, esrch), Unknown);
    }

    #[test]
    fn this_process_is_alive_and_pid_zero_is_not() {
        assert!(alive(std::process::id()));
        assert_eq!(presence(std::process::id()), Presence::Alive);
        assert!(!alive(0));
        assert_eq!(presence(0), Presence::Gone);
        assert!(!name_is(0, "x"));
        assert_eq!(name_check(0, "x"), Some(false));
        assert_eq!(start_time(0), None);
        assert!(!kill_if_ours(0, "x", 0));
        assert!(!ask_to_stop_if_ours(0, "x", 0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn is_ours_needs_the_name_and_the_start_time() {
        let me = std::process::id();
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        let started = start_time(me).expect("own start time");
        assert!(is_ours(me, &name, started));
        assert!(!is_ours(me, &name, started + 1), "another start time");
        assert!(!is_ours(me, "aired-engine", started), "another program");
        // Never signalled when not ours (this would kill the test otherwise).
        assert!(!kill_if_ours(me, &name, started + 1));
        assert!(!ask_to_stop_if_ours(me, "aired-engine", started));
        let args = command_line(me).expect("own command line");
        assert_eq!(args.first().map(|a| a.ends_with(&name)), Some(true), "{args:?}");
        let wall = start_wall(me).unwrap();
        let age = SystemTime::now().duration_since(wall).unwrap();
        assert!(age < std::time::Duration::from_secs(600), "{age:?}");
    }

    /// The lock file can be opened by Aired's account and its group only: another account
    /// could take the lock, keep Aired from starting and look like Aired to a client.
    #[cfg(unix)]
    #[test]
    fn the_lock_file_is_for_aireds_account_and_group() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.lock");
        let lock_and_mode = |path: &Path| {
            let l = lock(path).unwrap();
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            drop(l);
            mode
        };
        assert_eq!(lock_and_mode(&path), 0o640);
        // One left by an older Aired, readable by everyone, is narrowed.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(lock_and_mode(&path), 0o640);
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
