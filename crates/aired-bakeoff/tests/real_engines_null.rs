//! The real engines (`aired-engine` A and B, `aired-fallback`) on the null backend, over content
//! the harness generates, judged block by block against a fault-free `aired-render` reference.
//!
//! Each run waits about 30 s for its generated log to start, so each test takes 45–60 s. The
//! fault-free run is in the default suite; the two fault runs are `#[ignore]`d: run them one
//! at a time with
//! `cargo test -p aired-bakeoff --test real_engines_null -- --ignored --test-threads 1`.
//!
//! Needs the other binaries built first: `cargo build --workspace`.

use aired_bakeoff::content;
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

/// The floor for `engine_blocks_matched`: 80 % of the run's blocks outside the deliberate hole
/// (`gap`) and outside the time the fallback player covered for dead engines (`fallback`).
/// Every one of those blocks should be an engine block that matches the reference; 80 % leaves
/// room for out-of-order records and the first blocks after start-up, and still fails a run
/// whose engines matched little or nothing.
fn matched_floor(records: u64, gap: u64, fallback: u64) -> u64 {
    records.saturating_sub(gap + fallback) * 8 / 10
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
        "fault-free: records {} analysed, engine blocks matched {}, lost {}, mismatched {}, stalled {}, off air {} ms, fallback {}, gap fallback {}, stand-ins {}, engine events {}",
        row["records_analysed"],
        row["engine_blocks_matched"],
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
    assert_eq!(row["crash_records"], serde_json::json!([]));
    // Records 1406, gap 501 in the reference run: floor about 724.
    let floor = matched_floor(u(&row["records_analysed"]), u(&row["gap_fallback_blocks"]), u(&row["fallback_blocks"]));
    assert!(u(&row["engine_blocks_matched"]) >= floor.max(1), "matched {} < floor {floor}: {row}", row["engine_blocks_matched"]);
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
        "kills: records {}, engine blocks matched {}, lost {}, mismatched {}, stalled {}, off air {} ms, fallback {}, gap fallback {}, restarts {}, skips {}, crash records {}",
        r["tap_records_analysed"],
        c["engine_blocks_matched"],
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
    assert_eq!(r["error"], Value::Null);
    // A kill can write a crash record: the engine keeps an in-flight record around every
    // decoder call, so one killed inside a call (here, likely while decoding a compressed
    // fixture ahead of air) is, to the engine that restarts after it, an engine that crashed
    // on that item. Two such records for one item (within 10 minutes) make a skip. So after
    // KillA, KillB and FreezeA either there is no skip, or every skipped item has at least two
    // crash records; and either way the run matches the reference rendered with the final
    // skip list (0 mismatched, above).
    let crashes: Vec<&str> = r["crash_records"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
    for skip in r["skips"].as_array().unwrap() {
        let item = skip["item_id"].as_str().unwrap();
        assert!(crashes.iter().filter(|c| **c == item).count() >= 2, "skip of {item} without two crash records: {crashes:?}");
    }
    // Records 1803, gap 501, fallback 1 in the reference run: floor about 1040.
    let floor = matched_floor(u(&r["tap_records_analysed"]), u(&c["gap_fallback_blocks"]), u(&c["fallback_blocks"]));
    assert!(u(&c["engine_blocks_matched"]) >= floor.max(1), "matched {} < floor {floor}: {c}", c["engine_blocks_matched"]);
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
        "crasher: records {}, engine blocks matched {}, lost {}, mismatched {}, stalled {}, off air {} ms, fallback {}, gap fallback {}, skips {}, crash records {}, processes {}",
        r["tap_records_analysed"],
        c["engine_blocks_matched"],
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
    assert_eq!(r["error"], Value::Null);
    // The crasher's down-time is the fallback count. Records 2400, gap 501, fallback 304 in
    // the reference run: floor about 1276.
    let floor = matched_floor(u(&r["tap_records_analysed"]), u(&c["gap_fallback_blocks"]), u(&c["fallback_blocks"]));
    assert!(u(&c["engine_blocks_matched"]) >= floor.max(1), "matched {} < floor {floor}: {c}", c["engine_blocks_matched"]);
}

/// The reference checksum file must hold exactly the blocks asked for: a render that exits
/// non-zero, writes nothing, or writes too few or too many entries is an error, never a
/// shorter reference (whose missing blocks would read as a hole).
#[test]
fn reference_render_must_write_exactly_the_blocks_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("sums.bin");
    let never = || false;
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
    // Exits non-zero.
    let e = content::read_render("aired-render", &s(&["--no-such-option"]), &out, 0, 100, &never).unwrap_err();
    assert!(e.contains("failed"), "{e}");
    // Exits 0 and writes nothing.
    let e = content::read_render("aired-render", &s(&["--help"]), &out, 0, 100, &never).unwrap_err();
    assert!(e.contains("wrote no checksums"), "{e}");
    // A real render of 2 s (200 blocks, none written: there is no log) read as 300, 100 and
    // 200 blocks.
    let st = dir.path().join("station");
    let args = s(&[
        "--station-dir",
        st.to_str().unwrap(),
        "--from",
        "2026-12-05T00:00:00Z",
        "--seconds",
        "2",
        "--checksums",
        out.to_str().unwrap(),
    ]);
    let first = 1_796_428_800 * 100;
    assert!(content::read_render("aired-render", &args, &out, first, 300, &never).unwrap_err().contains("1600 bytes"));
    assert!(content::read_render("aired-render", &args, &out, first, 100, &never).is_err());
    let r = content::read_render("aired-render", &args, &out, first, 200, &never).unwrap();
    assert_eq!(r.blocks(), first..first + 200);
}

/// `make-content` for 15 minutes: the whole station on disk (audio, fallback set, index,
/// logs) stays under 200 MB (10^6 bytes each).
#[test]
fn make_content_station_is_under_200_mb() {
    let dir = tempfile::tempdir().unwrap();
    let st = dir.path().join("station");
    let status = Command::new(env!("CARGO_BIN_EXE_aired-bakeoff"))
        .args(["make-content", "--start", "2026-12-05T12:00:00Z", "--minutes", "15", "--station-dir"])
        .arg(&st)
        .stdin(Stdio::null())
        .status()
        .expect("start aired-bakeoff");
    assert!(status.success(), "{status:?}");
    fn size(p: &Path) -> u64 {
        std::fs::read_dir(p)
            .unwrap()
            .flatten()
            .map(|e| if e.path().is_dir() { size(&e.path()) } else { e.metadata().unwrap().len() })
            .sum()
    }
    let (total, fallback) = (size(&st), size(&st.join("fallback")));
    println!("make-content 15 min: {total} bytes on disk, of which fallback {fallback}");
    assert!(fallback > 0);
    assert!(total < 200 * content::MB, "{total} bytes");
}
