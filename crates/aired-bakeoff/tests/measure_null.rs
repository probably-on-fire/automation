//! The measurement subcommands on the null backend, with short durations.
//!
//! Needs the other binaries built first: `cargo build --workspace` (the tests refuse to run
//! with missing or stale ones; see `aired_bakeoff::procs::require_fresh_binaries`).

use aired_bakeoff::procs::{require_fresh_binaries, wait_for};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Stops the harness on drop if it is still running: a polite stop first (so it can kill its
/// own children), a hard kill only if that does not work.
struct Harness(Child);

impl Drop for Harness {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(None)) {
            return;
        }
        #[cfg(unix)]
        {
            if let Ok(pid) = libc::pid_t::try_from(self.0.id()) {
                // SAFETY: kill takes plain integers; the pid is our own unreaped child, so it
                // cannot have been reused by another process.
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
            if wait_for(|| !matches!(self.0.try_wait(), Ok(None)), Duration::from_secs(10)) {
                return;
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs `aired-bakeoff <args> --results-dir <dir>` to completion (at most `limit`) and asserts
/// it succeeded.
fn run(args: &[&str], dir: &Path, limit: Duration) {
    require_fresh_binaries();
    let child = Command::new(env!("CARGO_BIN_EXE_aired-bakeoff"))
        .args(args)
        .arg("--results-dir")
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start aired-bakeoff");
    let mut harness = Harness(child);
    let mut status = None;
    let done = wait_for(
        || match harness.0.try_wait() {
            Ok(Some(s)) => {
                status = Some(s);
                true
            }
            _ => false,
        },
        limit,
    );
    assert!(done, "{args:?} did not finish within {limit:?}");
    assert!(status.is_some_and(|s| s.success()), "{args:?} failed: {status:?}");
    let leftovers: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("run-"))
        .map(|e| e.path())
        .collect();
    assert!(leftovers.is_empty(), "runtime directory left behind: {leftovers:?}");
}

/// The one result file whose name starts with `prefix`, parsed.
fn result(dir: &Path, prefix: &str) -> Value {
    let files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix)))
        .collect();
    assert_eq!(files.len(), 1, "expected one {prefix}* file in {}, found {files:?}", dir.display());
    serde_json::from_str(&std::fs::read_to_string(&files[0]).unwrap()).unwrap()
}

#[test]
fn dropouts_on_null_reports_zero_xruns() {
    let dir = tempfile::tempdir().unwrap();
    run(
        &["dropouts", "--backend", "null", "--device", "null", "--periods", "256", "--seconds", "3", "--load", "none"],
        dir.path(),
        Duration::from_secs(60),
    );
    let json = result(dir.path(), "dropouts-null-default-");
    assert_eq!(json["test"], "dropouts");
    let rows = json["rows"].as_array().expect("rows array");
    assert_eq!(rows.len(), 1, "{json:#}");
    let row = &rows[0];
    assert_eq!(row["period_frames"], 256, "{row}");
    assert_eq!(row["load"], "none", "{row}");
    assert_eq!(row["opened"], true, "{row}");
    assert_eq!(row["xruns"], 0, "{row}");
    assert_eq!(row["lost_blocks"], 0, "{row}");
    assert_eq!(row["out_of_order_blocks"], 0, "{row}");
    assert!(row["latency_ms"].is_number() || row["latency_ms"].is_null(), "{row}");
    assert!(row["records"].as_u64().unwrap() >= 200, "{row}");
}

#[test]
fn shared_card_on_null_reports_both_opened() {
    let dir = tempfile::tempdir().unwrap();
    run(
        &["shared-card", "--backend", "null", "--device", "null", "--seconds", "3"],
        dir.path(),
        Duration::from_secs(60),
    );
    let json = result(dir.path(), "shared-card-null-default-");
    assert_eq!(json["test"], "shared-card");
    assert_eq!(json["second_opened"], "yes", "{json:#}");
    let stations = json["stations"].as_array().expect("stations array");
    assert_eq!(stations.len(), 2, "{json:#}");
    // The null device has 8 channels: s1 on 1-2, s2 on 3-4.
    assert_eq!(stations[0]["first_channel"], 1);
    assert_eq!(stations[1]["first_channel"], 3);
    for s in stations {
        assert_eq!(s["opened"], true, "{s}");
        assert_eq!(s["xruns"], 0, "{s}");
        assert_eq!(s["lost_blocks"], 0, "{s}");
    }
}
