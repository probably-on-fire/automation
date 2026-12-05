//! Clean-stop signals and console events, the same for every Aired process; and Windows error
//! dialogs switched off.
//!
//! Unix: SIGINT, SIGTERM and SIGHUP (the terminal it was started from closed) ask for a clean
//! stop. Windows: Ctrl-C, Ctrl-Break, console close and system shutdown ask for a clean stop; a
//! user logging off is ignored, because a process a service host started must keep playing. For
//! close and shutdown Windows ends the process as soon as the handler returns, so the handler
//! waits (up to 3 s, on its own thread) until the process calls [`stop_finished`].

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicBool = AtomicBool::new(false);
static INSTALL: Once = Once::new();

/// Installs the stop handlers (once per process) and returns the flag they set.
pub fn install_stop_handlers() -> &'static AtomicBool {
    INSTALL.call_once(imp::install);
    &STOP
}

/// Tells a waiting Windows close/shutdown handler that the clean stop's work is done. Call it
/// last, after the final events have been flushed.
pub fn stop_finished() {
    FINISHED.store(true, Ordering::SeqCst);
}

/// Windows: no "this program has stopped working" box that would keep a crashed process alive,
/// and no modal box for a removed drive that would block the thread that touched it. Call at
/// start-up. Does nothing elsewhere.
pub fn suppress_crash_dialogs() {
    imp::suppress_crash_dialogs();
}

#[cfg(unix)]
mod imp {
    use super::STOP;
    use std::sync::atomic::Ordering;

    extern "C" fn on_signal(_sig: libc::c_int) {
        // Async-signal-safe: a single atomic store.
        STOP.store(true, Ordering::SeqCst);
    }

    pub fn install() {
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: an all-zero sigaction is a valid value (no flags, default mask) that we
            // then fill in; sigemptyset initialises the mask it is given; the handler only
            // stores to a static atomic and lives for the whole program.
            let rc = unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
                libc::sigemptyset(&mut sa.sa_mask);
                sa.sa_flags = libc::SA_RESTART;
                libc::sigaction(sig, &sa, std::ptr::null_mut())
            };
            if rc != 0 {
                crate::say(format_args!("aired: cannot install a handler for signal {sig}"));
            }
        }
    }

    pub fn suppress_crash_dialogs() {}
}

#[cfg(windows)]
mod imp {
    use super::{FINISHED, STOP};
    use std::sync::atomic::Ordering;
    use windows::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
        SetConsoleCtrlHandler,
    };
    use windows::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn on_ctrl(ctrl_type: u32) -> BOOL {
        // A user logging off must not stop a process a service host started: handled, ignored.
        if ctrl_type == CTRL_LOGOFF_EVENT {
            return BOOL(1);
        }
        if ![CTRL_C_EVENT, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_SHUTDOWN_EVENT].contains(&ctrl_type) {
            return BOOL(0);
        }
        STOP.store(true, Ordering::SeqCst);
        // Close and shutdown end the process as soon as this returns, so wait (on this
        // handler's own thread) for the main loop to finish its clean stop.
        if ctrl_type == CTRL_CLOSE_EVENT || ctrl_type == CTRL_SHUTDOWN_EVENT {
            for _ in 0..150 {
                if FINISHED.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        BOOL(1)
    }

    pub fn install() {
        // SAFETY: registers a handler that only touches static atomics and sleeps, and lives
        // for the whole program.
        if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) } {
            crate::say(format_args!("aired: cannot install the console control handler: {e}"));
        }
    }

    pub fn suppress_crash_dialogs() {
        // SAFETY: only changes this process's error mode flags.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    pub fn install() {}
    pub fn suppress_crash_dialogs() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn sighup_sets_the_stop_flag() {
        let stop = install_stop_handlers();
        // Installing twice is harmless and returns the same flag.
        assert!(std::ptr::eq(stop, install_stop_handlers()));
        // SAFETY: raises a signal at this process, whose handler only stores to an atomic.
        assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
        assert!(stop.load(Ordering::SeqCst));
        stop.store(false, Ordering::SeqCst);
    }

    #[test]
    fn crash_dialog_suppression_never_panics() {
        suppress_crash_dialogs();
    }
}
