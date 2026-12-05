//! The real engines (`aired-engine` A and B, `aired-fallback`) on the null backend, over content
//! the harness generates, judged block by block against a fault-free `aired-render` reference.
//!
//! Each run waits about 30 s for its generated log to start, so each test takes 45–60 s. The
//! fault-free run is in the default suite; the two fault runs are `#[ignore]`d: run them one
//! at a time with
//! `cargo test -p aired-bakeoff --test real_engines_null -- --ignored --test-threads 1`.
//!
//! Needs the other binaries built first: `cargo build --workspace`.

use aired_bakeoff::procs::wait_for;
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

/// Runs `aired-bakeoff <args> --results-dir <dir>` to its end (at most 120 s), asserts it
/// succeeded and left no run directory, and returns its one result file, parsed.
fn run(args: &[&str], results: &Path, prefix: &str) -> Value {
    let child = Command::new(env!("CARGO_BIN_EXE_aired-bakeoff"))
        .args(args)
        .arg("--results-dir")
        .arg(results)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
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
        Duration::from_secs(120),
    );
    assert!(done, "aired-bakeoff {args:?} did not finish within 120 s");
    assert!(status.is_some_and(|s| s.success()), "aired-bakeoff {args:?} failed: {status:?}");
    let files: Vec<PathBuf> = std::fs::read_dir(results).unwrap().flatten().map(|e| e.path()).collect();
    assert!(
        !files.iter().any(|p| p.file_name().unwrap().to_string_lossy().starts_with("run-")),
        "the run directory was left behind: {files:?}"
    );
    let results: Vec<&PathBuf> =
        files.iter().filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix)).collect();
    assert_eq!(results.len(), 1, "expected one {prefix}* file, found {files:?}");
    serde_json::from_str(&std::fs::read_to_string(results[0]).unwrap()).unwrap()
}

fn u(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("not a count: {v}"))
}

/// The 5 s hole is 500 blocks; a block either side for where the fade-out and the cart's
/// AUDe fall on block boundaries.
const GAP_BLOCKS: std::ops::RangeInclusive<u64> = 495..=506;

#[test]
fn real_engines_fault_free_run_matches_reference() {
    let results = tempfile::tempdir().unwrap();
    let r = run(
        &[
            "dropouts", "--backend", "null", "--device", "null", "--engines", "real", "--periods", "256", "--load",
            "none", "--seconds", "14", "--content-minutes", "1",
        ],
        results.path(),
        "dropouts-null-",
    );
    assert_eq!(r["settings"]["engines"], "real");
    let row = &r["rows"][0];
    println!(
        "fault-free: records {} analysed, lost {}, mismatched {}, stalled {}, off air {} ms, fallback {}, gap fallback {}, stand-ins {}, engine events {}",
        row["records_analysed"],
        row["lost_blocks"],
        row["mismatched_blocks"],
        row["stalled_blocks"],
        row["off_air_ms"],
        row["fallback_blocks"],
        row["gap_fallback_blocks"],
        row["stand_ins"],
        row["engine_events"]
    );
    assert_eq!(row["error"], Value::Null, "{row}");
    assert_eq!(row["engines"], "real");
    assert!(u(&row["records_analysed"]) >= 1_300, "{row}");
    assert_eq!(u(&row["mismatched_blocks"]), 0, "{row}");
    assert_eq!(u(&row["lost_blocks"]), 0, "{row}");
    assert_eq!(u(&row["stalled_blocks"]), 0, "{row}");
    assert_eq!(u(&row["fallback_blocks"]), 0, "{row}");
    assert!(GAP_BLOCKS.contains(&u(&row["gap_fallback_blocks"])), "the 5 s hole came from fallback: {row}");
    assert_eq!(row["stand_ins"], serde_json::json!(["missing"]), "{row}");
    for role in ["a", "b"] {
        assert_eq!(row["engine_events"][role]["stand_in"], 1, "{role}: {row}");
        assert_eq!(row["engine_events"][role]["started"], 1, "{role}: {row}");
    }
    assert_eq!(row["skips"], serde_json::json!([]));
}

#[test]
#[ignore = "about 50 s; run with --ignored, one test at a time"]
fn real_engines_survive_engine_kills() {
    let results = tempfile::tempdir().unwrap();
    let r = run(
        &[
            "failover", "--backend", "null", "--device", "null", "--engines", "real", "--faults",
            "kill-a,kill-b,freeze-a", "--interval-s", "5", "--minutes", "0.3", "--content-minutes", "1",
        ],
        results.path(),
        "failover-null-",
    );
    let c = &r["run_counts"];
    println!(
        "kills: records {}, lost {}, mismatched {}, stalled {}, off air {} ms, fallback {}, gap fallback {}, restarts {}, skips {}, crash records {}",
        r["tap_records_analysed"],
        c["lost_blocks"],
        c["mismatched_blocks"],
        c["stalled_blocks"],
        c["off_air_ms"],
        c["fallback_blocks"],
        c["gap_fallback_blocks"],
        r["restarts"],
        r["skips"],
        r["crash_records"]
    );
    assert_eq!(r["reference_error"], Value::Null);
    let kinds: Vec<&str> = r["reports"].as_array().unwrap().iter().map(|f| f["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["KillA", "KillB", "FreezeA"]);
    assert_eq!(r["injection_failures"], serde_json::json!([]));
    assert_eq!(c["off_air_ms"].as_f64(), Some(0.0), "{c}");
    assert_eq!(u(&c["mismatched_blocks"]), 0, "{c}");
    assert_eq!(u(&c["lost_blocks"]), 0, "{c}");
    assert!(GAP_BLOCKS.contains(&u(&c["gap_fallback_blocks"])), "{c}");
    assert!(u(&r["restarts"]["engine-a"]) >= 1 && u(&r["restarts"]["engine-b"]) >= 1, "{}", r["restarts"]);
    assert_eq!(r["engines_running_at_end"], serde_json::json!({ "a": true, "b": true }));
}

#[test]
#[ignore = "about 55 s; run with --ignored, one test at a time"]
fn item_that_crashes_both_engines_is_skipped_and_air_continues() {
    let results = tempfile::tempdir().unwrap();
    let r = run(
        &[
            "failover", "--backend", "null", "--device", "null", "--engines", "real", "--test-crash-item", "--interval-s",
            "1000", "--minutes", "0.4", "--content-minutes", "1",
        ],
        results.path(),
        "failover-null-",
    );
    let c = &r["run_counts"];
    println!(
        "crasher: records {}, lost {}, mismatched {}, stalled {}, off air {} ms, fallback {}, gap fallback {}, skips {}, crash records {}, processes {}",
        r["tap_records_analysed"],
        c["lost_blocks"],
        c["mismatched_blocks"],
        c["stalled_blocks"],
        c["off_air_ms"],
        c["fallback_blocks"],
        c["gap_fallback_blocks"],
        r["skips"],
        r["crash_records"],
        r["processes"]
    );
    let crasher = r["settings"]["content"]["crasher_item"].as_str().unwrap();
    assert_eq!(crasher, "mp3");
    assert_eq!(r["reference_error"], Value::Null);
    // Exactly one effective skip, of the crasher.
    let skips = r["skips"].as_array().unwrap();
    assert_eq!(skips.len(), 1, "{skips:?}");
    assert_eq!(skips[0]["item_id"], crasher);
    assert!(r["crash_records"].as_array().unwrap().iter().all(|c| c == crasher));
    // Air went on: what the engines could not play came from the fallback player.
    assert_eq!(u(&c["mismatched_blocks"]), 0, "{c}");
    assert_eq!(u(&c["lost_blocks"]), 0, "{c}");
    assert_eq!(c["off_air_ms"].as_f64(), Some(0.0), "{c}");
    assert!(u(&c["fallback_blocks"]) > 0, "the fallback player covered the dead engines: {c}");
    assert!(GAP_BLOCKS.contains(&u(&c["gap_fallback_blocks"])), "{c}");
    // Both engines died on the crasher; no engine process started after the skip took effect
    // died, and the last of each ran to the end. (One started before it may still be catching
    // up on the crasher's last blocks and abort once more after it.)
    let skip_wall = u(&skips[0]["from_block"]) * 10_000_000;
    for name in ["engine-a", "engine-b"] {
        let lives = r["processes"][name].as_array().unwrap();
        assert!(lives.iter().any(|l| !l["exited_wall_ns"].is_null() && u(&l["exited_wall_ns"]) < skip_wall), "{name}: {lives:?}");
        let after: Vec<&Value> = lives.iter().filter(|l| u(&l["started_wall_ns"]) > skip_wall).collect();
        assert!(after.iter().all(|l| l["exited_wall_ns"].is_null()), "{name} died after the skip: {lives:?}");
        assert!(lives.last().unwrap()["exited_wall_ns"].is_null(), "{name}: {lives:?}");
    }
    assert_eq!(r["engines_running_at_end"], serde_json::json!({ "a": true, "b": true }));
}
