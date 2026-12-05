//! The failover run on the null backend: engine faults lose nothing, output faults are off air
//! for at most a second each, and a frozen output shows up as stalled and off-air time, counted
//! once. Takes about 50 s.
//!
//! Needs the other binaries built first: `cargo build --workspace` (the test refuses to run
//! with missing or stale ones; see `aired_bakeoff::procs::require_fresh_binaries`).

use aired_bakeoff::procs::{require_fresh_binaries, wait_for};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Stops the harness on drop if it is still running: a polite stop first (so it can thaw and
/// kill its own children), a hard kill only if that does not work.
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

fn result_file(dir: &std::path::Path) -> PathBuf {
    let files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("failover-null-")))
        .collect();
    assert_eq!(files.len(), 1, "expected one result file in {}, found {files:?}", dir.display());
    files[0].clone()
}

#[test]
fn engine_faults_lose_nothing_on_null_backend() {
    require_fresh_binaries();
    let results = tempfile::tempdir().unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_aired-bakeoff"))
        .args(["failover", "--backend", "null", "--device", "null", "--minutes", "0.75", "--interval-s", "5"])
        .arg("--results-dir")
        .arg(results.path())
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
        Duration::from_secs(120),
    );
    assert!(done, "the failover run did not finish within 120 s");
    assert!(status.is_some_and(|s| s.success()), "the failover run failed: {status:?}");

    let leftovers: Vec<_> = std::fs::read_dir(results.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("run-"))
        .map(|e| e.path())
        .collect();
    assert!(leftovers.is_empty(), "runtime directory left behind: {leftovers:?}");

    let path = result_file(results.path());
    let json: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    println!(
        "tail_lost_blocks {}, unattributed {}, restarts {}, records analysed {}",
        json["tail_lost_blocks"], json["unattributed_blocks"], json["restarts"], json["tap_records_analysed"]
    );
    let failures = json["injection_failures"].as_array().expect("injection_failures array");
    assert!(failures.is_empty(), "injections failed: {failures:?}");
    assert_eq!(json["output_running_at_end"], Value::Bool(true), "the output was not running at the end");
    let analysed = json["tap_records_analysed"].as_u64().expect("tap_records_analysed");
    let minutes = 0.75;
    assert!(analysed as f64 >= 0.9 * minutes * 6000.0, "only {analysed} records analysed");
    assert_eq!(json["tap_records"], json["tap_records_in_file"], "the tap has a corrupt record");
    assert!(json["tail_lost_blocks"].is_u64(), "tail_lost_blocks missing");
    let reports = json["reports"].as_array().expect("reports array");
    assert!(reports.len() >= 8, "only {} faults injected: {json:#}", reports.len());

    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for r in reports {
        let kind = r["kind"].as_str().unwrap().to_owned();
        let n = |field: &str| r[field].as_u64().unwrap_or_else(|| panic!("{field} missing in {r}"));
        let (lost, fallback, mismatched) = (n("lost_blocks"), n("fallback_blocks"), n("mismatched_blocks"));
        let out_of_order = n("out_of_order_blocks");
        let stalled = n("stalled_blocks");
        let off_air = r["off_air_ms"].as_f64().unwrap_or_else(|| panic!("off_air_ms missing in {r}"));
        let gap = r["max_callback_gap_ms"].as_f64().unwrap_or_else(|| panic!("max_callback_gap_ms missing in {r}"));
        let ctx = format!(
            "{kind}: lost {lost}, stalled {stalled}, off air {off_air:.1} ms, fallback {fallback}, \
             mismatched {mismatched}, out of order {out_of_order}, max gap {gap:.1} ms"
        );
        println!("{ctx}");
        // The output never rewinds: a block played twice or out of order is a fault anywhere.
        assert_eq!(out_of_order, 0, "{ctx}");
        match kind.as_str() {
            "KillA" | "KillB" | "FreezeA" | "FreezeB" | "KillFallback" => {
                assert_eq!((lost, fallback, mismatched, stalled), (0, 0, 0, 0), "{ctx}");
                assert_eq!(off_air, 0.0, "{ctx}");
            }
            "KillBoth" => {
                assert_eq!(lost, 0, "{ctx}");
                assert!(fallback <= 50, "{ctx}");
                assert_eq!(mismatched, 0, "{ctx}");
            }
            "FreezeOutput" => {
                // Frozen 300 ms: no callbacks for the freeze (the gap), then the null device
                // fetches the blocks it missed in one burst. The burst can hold no more blocks
                // than the gap covers, and those the engines had not rendered yet (they render
                // 10 ahead of a playhead that stood still) are silent, so lost is bounded by the
                // gap, not by how fast the build is; a few more allow for the engines catching
                // up after the burst.
                assert!(gap >= 280.0, "{ctx}");
                assert!(lost as f64 * 10.0 <= gap + 100.0, "{ctx}");
                // Stalled: the gap less the forgiven slack and one block (40.7 ms at 256 frames).
                assert!(stalled as f64 * 10.0 >= gap - 41.0 - 5.0, "{ctx}");
                // Off air is the freeze once, not lost + stalled: at least the stall, at most
                // the gap plus a little for the catch-up (and any lateness after it).
                assert!(off_air >= gap - 41.0, "{ctx}");
                assert!(off_air <= gap + 100.0, "{ctx}");
                assert_eq!(mismatched, 0, "{ctx}");
            }
            "KillOutput" => {
                // At least the harness's fixed 100 ms restart delay less the 40.7 ms queue; at
                // most a second.
                assert!((50.0..=1000.0).contains(&off_air), "{ctx}");
                assert_eq!(mismatched, 0, "{ctx}");
            }
            other => panic!("unknown fault kind {other}"),
        }
        *seen.entry(kind).or_default() += 1;
    }
    for kind in ["KillA", "KillB", "KillBoth", "FreezeA", "FreezeB", "FreezeOutput", "KillOutput", "KillFallback"] {
        assert!(seen.contains_key(kind), "no {kind} fault injected: {seen:?}");
    }
    assert_eq!(json["unattributed_blocks"].as_u64(), Some(0), "{json:#}");
    let rate = json["played_blocks_per_second"].as_f64().expect("played_blocks_per_second");
    assert!((90.0..=101.0).contains(&rate), "played {rate} blocks per second");
    assert!(json["xruns"].is_u64(), "xruns missing");

    // Every kill really happened: each one shows up as a restart of that child.
    let restarts = |name: &str| json["restarts"][name].as_u64().unwrap_or_else(|| panic!("no restarts for {name}"));
    let ran = |k: &str| seen.get(k).copied().unwrap_or(0) as u64;
    assert!(restarts("engine-a") >= ran("KillA") + ran("KillBoth"), "{}", json["restarts"]);
    assert!(restarts("engine-b") >= ran("KillB") + ran("KillBoth"), "{}", json["restarts"]);
    assert!(restarts("fallback") >= ran("KillFallback"), "{}", json["restarts"]);
    assert!(restarts("output") >= ran("KillOutput"), "{}", json["restarts"]);
    assert!(restarts("engine-a") >= 2 && restarts("engine-b") >= 2, "{}", json["restarts"]);
    assert!(restarts("fallback") >= 1 && restarts("output") >= 1, "{}", json["restarts"]);
}
