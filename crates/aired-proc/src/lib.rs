//! Process-level helpers shared by the Aired executables: priority, a non-blocking logger
//! ([`log`]), clean-stop handlers and Windows error dialogs ([`install_stop_handlers`]), crash
//! dumps off ([`disable_crash_dumps`]), pid files ([`PidFile`]).

mod dumps;
pub mod log;
mod pid_file;
mod stop;

pub use dumps::disable_crash_dumps;
pub use log::{install_panic_hook, say};
pub use pid_file::{PidFile, PidRecord, pid_file_path, read_pid_file};
pub use stop::{install_stop_handlers, stop_finished, suppress_crash_dialogs};

/// What `raise_priority` managed to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PriorityOutcome {
    /// The process now runs at a raised priority; the text names it.
    Raised(&'static str),
    /// The priority was left as it was; the text says why.
    Unchanged(String),
}

impl PriorityOutcome {
    /// One line for logs and event files.
    pub fn describe(&self) -> String {
        match self {
            PriorityOutcome::Raised(what) => format!("raised: {what}"),
            PriorityOutcome::Unchanged(why) => format!("unchanged: {why}"),
        }
    }
}

/// Raises this process's priority as far as an ordinary user may, never to a real-time class.
///
/// Windows: HIGH_PRIORITY_CLASS, else ABOVE_NORMAL_PRIORITY_CLASS. Unix: nice -10. Lacking the
/// privilege is not an error; it comes back as `Unchanged`.
pub fn raise_priority() -> PriorityOutcome {
    imp::raise_priority()
}

#[cfg(unix)]
mod imp {
    use super::PriorityOutcome;

    pub fn raise_priority() -> PriorityOutcome {
        // SAFETY: setpriority takes plain integers and touches no memory of ours.
        let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -10) };
        if rc == 0 {
            PriorityOutcome::Raised("nice -10")
        } else {
            let e = std::io::Error::last_os_error();
            PriorityOutcome::Unchanged(format!("setpriority(-10) refused: {e}"))
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::PriorityOutcome;
    use windows::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, HIGH_PRIORITY_CLASS, SetPriorityClass,
    };

    pub fn raise_priority() -> PriorityOutcome {
        // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing;
        // SetPriorityClass only changes this process's scheduling class.
        unsafe {
            if SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS).is_ok() {
                return PriorityOutcome::Raised("HIGH_PRIORITY_CLASS");
            }
            match SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) {
                Ok(()) => PriorityOutcome::Raised("ABOVE_NORMAL_PRIORITY_CLASS"),
                Err(e) => PriorityOutcome::Unchanged(format!("SetPriorityClass refused: {e}")),
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::PriorityOutcome;

    pub fn raise_priority() -> PriorityOutcome {
        PriorityOutcome::Unchanged("not supported on this system".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raise_priority_never_panics_and_reports() {
        match raise_priority() {
            PriorityOutcome::Raised(what) => assert!(!what.is_empty()),
            PriorityOutcome::Unchanged(why) => assert!(!why.is_empty()),
        }
    }

    #[cfg(windows)]
    #[test]
    fn raised_class_is_high_or_above_normal() {
        use windows::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, HIGH_PRIORITY_CLASS,
        };
        assert!(matches!(raise_priority(), PriorityOutcome::Raised(_)));
        // SAFETY: reads this process's own class through the pseudo-handle.
        let class = unsafe { GetPriorityClass(GetCurrentProcess()) };
        assert!(class == HIGH_PRIORITY_CLASS.0 || class == ABOVE_NORMAL_PRIORITY_CLASS.0);
    }
}
