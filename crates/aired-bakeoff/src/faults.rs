//! Fault injection: kill, freeze and thaw child processes.

//!
//! A frozen process ignores everything but a hard kill, so whoever freezes a child must thaw it
//! before letting go of it; [`kill`] works on a frozen child either way.

use std::io;
use std::process::Child;

/// Kills `child` hard (SIGKILL / TerminateProcess) and reaps it. Best effort: a child that has
/// already exited is just reaped.
pub fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Stops every thread of process `pid` until [`thaw`]. Unix: SIGSTOP. Windows: suspends each
/// of the process's threads found in a ToolHelp snapshot, all or none (a thread created while
/// this runs may be missed). Refuses pid 0 (on Unix that would signal our own process group).
pub fn freeze(pid: u32) -> io::Result<()> {
    imp::freeze(checked(pid)?)
}

/// Lets a process stopped by [`freeze`] run again.
pub fn thaw(pid: u32) -> io::Result<()> {
    imp::thaw(checked(pid)?)
}

fn checked(pid: u32) -> io::Result<u32> {
    if pid == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing to signal pid 0"));
    }
    Ok(pid)
}

#[cfg(unix)]
mod imp {
    use std::io;

    fn signal(pid: u32, sig: libc::c_int) -> io::Result<()> {
        let pid = libc::pid_t::try_from(pid)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid out of range"))?;
        // `checked` excluded 0 and try_from excluded values that wrap negative, so this targets
        // exactly one process, never a process group.
        // SAFETY: kill takes plain integers and touches no memory of ours.
        if unsafe { libc::kill(pid, sig) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn freeze(pid: u32) -> io::Result<()> {
        signal(pid, libc::SIGSTOP)
    }

    pub(super) fn thaw(pid: u32) -> io::Result<()> {
        signal(pid, libc::SIGCONT)
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::Threading::{OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME};

    /// The ids of every thread of `pid` in a fresh ToolHelp snapshot.
    fn thread_ids(pid: u32) -> io::Result<Vec<u32>> {
        // SAFETY: plain Win32 call; the snapshot handle is closed below.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }.map_err(io::Error::other)?;
        let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut ids = Vec::new();
        // SAFETY: `entry` is a valid THREADENTRY32 with dwSize set, as the API requires.
        let mut more = unsafe { Thread32First(snap, &mut entry) }.is_ok();
        while more {
            if entry.th32OwnerProcessID == pid {
                ids.push(entry.th32ThreadID);
            }
            // SAFETY: as for Thread32First.
            more = unsafe { Thread32Next(snap, &mut entry) }.is_ok();
        }
        // SAFETY: `snap` is a handle we own and close once.
        let _ = unsafe { CloseHandle(snap) };
        if ids.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("no threads found for pid {pid}")));
        }
        Ok(ids)
    }

    /// Runs `f` on a suspend/resume handle of thread `tid`; false if it cannot be opened or
    /// `f` fails.
    fn with_thread(tid: u32, f: impl Fn(HANDLE) -> bool) -> bool {
        // SAFETY: OpenThread returns an owned handle (or an error); it is closed below.
        let Ok(h) = (unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, tid) }) else { return false };
        let ok = f(h);
        // SAFETY: `h` is a handle we own and close once.
        let _ = unsafe { CloseHandle(h) };
        ok
    }

    fn suspend(tid: u32) -> bool {
        // SAFETY: `h` is a valid thread handle with THREAD_SUSPEND_RESUME access.
        with_thread(tid, |h| unsafe { SuspendThread(h) } != u32::MAX)
    }

    fn resume(tid: u32) -> bool {
        // SAFETY: as for suspend.
        with_thread(tid, |h| unsafe { ResumeThread(h) } != u32::MAX)
    }

    /// Suspends every thread in the snapshot, or none: if any one fails, the ones already
    /// suspended are resumed and an error is returned.
    pub(super) fn freeze(pid: u32) -> io::Result<()> {
        let ids = thread_ids(pid)?;
        let mut done = Vec::with_capacity(ids.len());
        for &tid in &ids {
            if suspend(tid) {
                done.push(tid);
            } else {
                for &t in &done {
                    resume(t);
                }
                return Err(io::Error::other(format!(
                    "could not suspend thread {tid} of pid {pid} ({} of {} suspended, now resumed)",
                    done.len(),
                    ids.len()
                )));
            }
        }
        Ok(())
    }

    /// Resumes every thread it can reach; an error if any could not be resumed.
    pub(super) fn thaw(pid: u32) -> io::Result<()> {
        let ids = thread_ids(pid)?;
        let failed = ids.iter().filter(|&&tid| !resume(tid)).count();
        if failed > 0 {
            return Err(io::Error::other(format!("could not resume {failed} of {} threads of pid {pid}", ids.len())));
        }
        Ok(())
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::io;

    pub(super) fn freeze(_pid: u32) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "freeze is not supported on this platform"))
    }

    pub(super) fn thaw(_pid: u32) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "thaw is not supported on this platform"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const CHILD_ENV: &str = "AIRED_BAKEOFF_COUNTER_CHILD";

    /// Not a real test: when started by `freeze_and_thaw_a_child` (with the environment
    /// variable set) it is the child, printing a counter every 10 ms until killed. Run normally
    /// it returns at once.
    #[test]
    fn counter_child() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        for n in 0u64.. {
            println!("{n}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Kills the child on drop, thawing it first, so a failed assertion never leaks it.
    struct Guard(Child);

    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = thaw(self.0.id());
            kill(&mut self.0);
        }
    }

    #[test]
    fn freeze_and_thaw_a_child() {
        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args(["--exact", "faults::tests::counter_child", "--nocapture", "--test-threads", "1"])
            .env(CHILD_ENV, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut guard = Guard(child);
        let pid = guard.0.id();
        let seen: Arc<Mutex<Vec<u64>>> = Arc::default();
        let reader = {
            let seen = seen.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(n) = line.trim().parse::<u64>() {
                        seen.lock().unwrap().push(n);
                    }
                }
            })
        };
        let count = || seen.lock().unwrap().len();
        let wait = |pred: &dyn Fn() -> bool| crate::procs::wait_for(pred, Duration::from_secs(10));
        assert!(wait(&|| count() >= 5), "child never counted");

        freeze(pid).unwrap();
        let frozen_at = Instant::now();
        // Lines already in the pipe may still arrive just after the freeze.
        std::thread::sleep(Duration::from_millis(50));
        let before = count();
        std::thread::sleep(Duration::from_millis(300).saturating_sub(frozen_at.elapsed()));
        let during = count();
        assert_eq!(before, during, "the child kept counting while frozen");
        assert!(matches!(guard.0.try_wait(), Ok(None)), "the frozen child exited");

        thaw(pid).unwrap();
        assert!(wait(&|| count() >= during + 5), "the child did not resume after the thaw");
        let got = seen.lock().unwrap().clone();
        assert!(got.windows(2).all(|w| w[1] == w[0] + 1), "the counter restarted or skipped: {got:?}");

        kill(&mut guard.0);
        assert!(matches!(guard.0.try_wait(), Ok(Some(_))), "kill did not reap the child");
        reader.join().unwrap();
    }

    #[test]
    fn refuses_pid_zero() {
        assert!(freeze(0).is_err());
        assert!(thaw(0).is_err());
    }
}
