//! Crash dumps off. The programs on air call [`disable_crash_dumps`] at start unless they are
//! given `--crash-dumps`: a crashed process must be gone at once, so its supervisor sees the
//! death and starts it again. Where the kernel hands core dumps to a helper (Ubuntu's apport),
//! a dumping process stays a zombie, its exit unseen, for a second or two whatever the core-size
//! limit says; and dumps would fill the disk of a station that crashes on one file repeatedly.

/// Linux: the core-size limit 0 (soft and hard) and the process marked not dumpable
/// (`PR_SET_DUMPABLE` 0, which also keeps the kernel's dump helper away). Other Unix: the
/// core-size limit 0. Windows: nothing (the error dialogs are already off, see
/// [`crate::suppress_crash_dialogs`]). Failures are ignored: there is nothing better to do.
pub fn disable_crash_dumps() {
    #[cfg(target_os = "linux")]
    // SAFETY: only clears this process's dumpable flag.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
    #[cfg(unix)]
    // SAFETY: only lowers this process's own core-size limit.
    unsafe {
        let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::setrlimit(libc::RLIMIT_CORE, &none);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dumps_are_off_after_the_call() {
        disable_crash_dumps();
        #[cfg(unix)]
        {
            let mut lim = libc::rlimit { rlim_cur: 1, rlim_max: 1 };
            // SAFETY: getrlimit writes into the struct it is given.
            assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut lim) }, 0);
            assert_eq!((lim.rlim_cur, lim.rlim_max), (0, 0));
        }
        #[cfg(target_os = "linux")]
        {
            // SAFETY: reads this process's dumpable flag.
            assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) }, 0);
        }
    }
}
