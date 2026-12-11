//! First-run setup: the draft a person fills in on the setup page, checked and written as the
//! settings (track D). A stub until then; what is here already is the flag that asks the
//! supervisor to start again with the new settings.

use std::sync::atomic::{AtomicBool, Ordering};

static RESTART: AtomicBool = AtomicBool::new(false);

/// Asks the supervisor to end its main loop, leave the stations running, and exit with
/// [`crate::service::EXIT_RESTART_ME`] so that it is started again with the new settings
/// (track D's `apply` calls it once the settings are written).
pub fn request_restart() {
    RESTART.store(true, Ordering::SeqCst);
}

/// Whether [`request_restart`] was called.
pub fn restart_requested() -> bool {
    RESTART.load(Ordering::SeqCst)
}
