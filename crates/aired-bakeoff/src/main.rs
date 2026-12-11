//! `aired-bakeoff`: the bake-off harness. Each subcommand lives in `cmd/`.
//!
//! Every measuring subcommand takes `--results-dir` (default `bakeoff-results/<hostname>`) and
//! writes one JSON file there named `<subcommand>-<backend>-<host-api>-<timestamp>.json`
//! (`devices` uses `all` for both; `probe` writes to `--out` instead). Children run under a
//! guard that kills them on every way out (error, Ctrl-C, panic); only a hard kill of the
//! harness itself can leave them behind. Ctrl-C ends a run early with partial results marked
//! `"interrupted": true` and exit code 1.

mod cmd;

use clap::{Parser, Subcommand};
use std::process::ExitCode;

#[derive(Parser)]
#[command(about = "Aired bake-off harness")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Kill and freeze the engines, the fallback and the output on a schedule, and measure
    /// what each fault cost on air.
    Failover(cmd::failover::FailoverArgs),
    /// The whole station runtime under the supervisor: two generated stations, a timetable of
    /// faults and commands through the API, and every claim checked against the tap. Exits 1
    /// on any failed check (the result file is still written).
    StationRun(cmd::station::StationRunArgs),
    /// The long run: generated stations under the supervisor for hours (72 by default), with
    /// a fault or a command every 3 to 7 minutes drawn from --seed. Exits 1 if any step
    /// failed (the result file is still written).
    Soak(cmd::soak::SoakArgs),
    /// List every device of every compiled backend.
    Devices(cmd::devices::DevicesArgs),
    /// Time from starting the output to its first block played, over several runs. Exits 1 if
    /// no run opened the device (the result file is still written).
    OpenTime(cmd::measure::OpenTimeArgs),
    /// Xruns, lost blocks and latency per period size and background load. Exits 1 if no row
    /// opened the device (the result file is still written).
    Dropouts(cmd::measure::DropoutsArgs),
    /// Play the program tone on each stereo pair in turn and ask whether it was heard. Exits 1
    /// if no pair opened (the result file is still written).
    Channels(cmd::interactive::ChannelsArgs),
    /// Two stations on one card: does the second open, and what do both lose. Exits 1 if
    /// neither station opened (the result file is still written).
    SharedCard(cmd::measure::SharedCardArgs),
    /// Unplug and replug the card: seconds from losing it to reopening it and to audio again.
    /// Needs a terminal.
    Unplug(cmd::interactive::UnplugArgs),
    /// A short run with engines A and B, written to --out (for the background-context scripts).
    /// Exits 1 if the device never opened (--out is still written).
    Probe(cmd::measure::ProbeArgs),
    /// Write summary.md from every result file in the results directory.
    Report(cmd::ResultsArg),
    /// Generate a station folder for the real engines: tone songs, the four compressed
    /// fixtures, fill, a log, the library index and the fallback files.
    MakeContent(cmd::MakeContentArgs),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    cmd::install_stop_handlers();
    let (name, res) = match &cli.cmd {
        Cmd::Failover(a) => ("failover", cmd::failover::failover(a)),
        Cmd::StationRun(a) => ("station-run", cmd::station::station_run(a)),
        Cmd::Soak(a) => ("soak", cmd::soak::soak(a)),
        Cmd::Devices(a) => ("devices", cmd::devices::devices(a)),
        Cmd::OpenTime(a) => ("open-time", cmd::measure::open_time(a)),
        Cmd::Dropouts(a) => ("dropouts", cmd::measure::dropouts(a)),
        Cmd::Channels(a) => ("channels", cmd::interactive::channels(a)),
        Cmd::SharedCard(a) => ("shared-card", cmd::measure::shared_card(a)),
        Cmd::Unplug(a) => ("unplug", cmd::interactive::unplug(a)),
        Cmd::Probe(a) => ("probe", cmd::measure::probe(a)),
        Cmd::Report(a) => ("report", report(a)),
        Cmd::MakeContent(a) => ("make-content", cmd::make_content(a)),
    };
    match res {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("aired-bakeoff {name}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn report(a: &cmd::ResultsArg) -> Result<bool, String> {
    let dir = aired_bakeoff::results::results_dir(a.results_dir.as_deref());
    let (path, warnings) =
        aired_bakeoff::report::write_summary(&dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    println!("aired-bakeoff report: {} ({} file(s) skipped)", path.display(), warnings.len());
    Ok(true)
}
