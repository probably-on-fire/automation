//! `aired-station service …`: installing, starting and stopping Aired as a program that runs
//! in the background (track F). A stub until then.

use std::io::Write;
use std::process::ExitCode;

/// The exit code with which the supervisor asks to be started again (the settings changed).
pub const EXIT_RESTART_ME: u8 = 75;

/// Runs `aired-station service <args…>` (`args` without `service`).
pub fn run(args: &[String]) -> ExitCode {
    let _ = args;
    let _ = writeln!(
        std::io::stderr(),
        "aired-station: running Aired in the background is not built yet. Start it with aired-station --settings <file>."
    );
    ExitCode::from(2)
}
