//! The real engines (`aired-engine` A and B, `aired-fallback`) on the null backend, over content
//! the harness generates, judged block by block against a fault-free `aired-render` reference.
//!
//! Each run waits about 30 s for its generated log to start, so each test takes 45–60 s. The
//! fault-free run is in the default suite; the two fault runs are `#[ignore]`d: run them one
//! at a time with
//! `cargo test -p aired-bakeoff --test real_engines_null -- --ignored --test-threads 1`.
//!
//! Needs the other binaries built first: `cargo build --workspace` (the tests refuse to run
//! with missing or stale ones; see `aired_bakeoff::procs::require_fresh_binaries`).
//!
//! Each run must pass the harness's own proof rules (`aired_bakeoff::proof`: the command exits
//! 1 otherwise, which `run` asserts against), and the tests check the same conditions again
//! here from the result file, so a weakened rule in the harness does not go unnoticed: every
//! engine block equal to the reference; no fallback outside the planted hole except while both
//! engines were down, over the whole run; nothing lost and nothing off air for engine faults;
//! no skip, or with `--test-crash-item` exactly one, of the crash item, with both engines
//! running and writing ahead at the end.

use aired_bakeoff::content;
use aired_bakeoff::procs::{require_fresh_binaries, wait_for};
use aired_bakeoff::proof::{self, HOLE_BLOCKS, HOLE_TOLERANCE_BLOCKS};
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
    require_fresh_binaries();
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
    // The tap and the reference checksums are kept for a later look.
    let kept = results.join("artefacts");
    let kept: Vec<PathBuf> = std::fs::read_dir(&kept).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    assert_eq!(kept.len(), 1, "artefacts: {kept:?}");
    let names: Vec<String> = std::fs::read_dir(&kept[0]).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(names.iter().any(|n| n.starts_with("reference-")), "{names:?}");
    let results: Vec<&PathBuf> =
        files.iter().filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix)).collect();
    assert_eq!(results.len(), 1, "expected one {prefix}* file, found {files:?}");
    serde_json::from_str(&std::fs::read_to_string(results[0]).unwrap()).unwrap()
}

fn u(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("not a count: {v}"))
}

/// The 5 s hole is 500 blocks, give or take where the fade-out and the cart's AUDe fall on
/// block boundaries: the same tolerance the harness's proof rule allows above it.
const GAP_BLOCKS: std::ops::RangeInclusive<u64> = HOLE_BLOCKS - HOLE_TOLERANCE_BLOCKS..=HOLE_BLOCKS + HOLE_TOLERANCE_BLOCKS;

/// What the harness's proof rules require of every real-engine run, checked again from the
/// result: no failures listed, 0 mismatched, some engine blocks matched, gap fallback only the
/// hole, no skip but `allowed_skip`.
fn assert_proof(failures: &Value, counts: &Value, skips: &Value, allowed_skip: Option<&str>) {
    assert_eq!(failures, &serde_json::json!([]), "the harness failed the run");
    assert_eq!(u(&counts["mismatched_blocks"]), 0, "{counts}");
    assert!(u(&counts["engine_blocks_matched"]) > 0, "{counts}");
    assert!(GAP_BLOCKS.contains(&u(&counts["gap_fallback_blocks"])), "the 5 s hole came from fallback: {counts}");
    for s in skips.as_array().unwrap() {
        assert_eq!(s["item_id"].as_str(), allowed_skip, "unexpected skip: {skips}");
    }
}

/// What the proof rules require of a failover run besides [`assert_proof`]: no fallback block
/// outside the hole except while both engines were down (over the whole run), and nothing lost,
/// out of order or off air that an output fault does not own.
fn assert_failover_proof(r: &Value) {
    let c = &r["run_counts"];
    assert_eq!(
        u(&c["fallback_outside_engines_down"]),
        0,
        "fallback while an engine was up: {}",
        r["fallback_outside_engines_down_records"]
    );
    assert_eq!(r["fallback_outside_engines_down_records"], serde_json::json!([]));
    let l = &r["engine_fault_loss"];
    assert_eq!((u(&l["lost_blocks"]), u(&l["out_of_order_blocks"])), (0, 0), "{l}");
    assert_eq!(l["off_air_ms"].as_f64(), Some(0.0), "{l}");
}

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
    assert_proof(&row["failures"], row, &row["skips"], None);
    assert!(u(&row["records_analysed"]) >= 1_300, "{row}");
    assert_eq!(u(&row["lost_blocks"]), 0, "{row}");
    assert_eq!(u(&row["stalled_blocks"]), 0, "{row}");
    assert_eq!(u(&row["fallback_blocks"]), 0, "{row}");
    assert_eq!(row["stand_ins"], serde_json::json!(["missing"]), "{row}");
    for role in ["a", "b"] {
        assert_eq!(row["engine_events"][role]["stand_in"], 1, "{role}: {row}");
        assert_eq!(row["engine_events"][role]["started"], 1, "{role}: {row}");
    }
    assert_eq!(row["skips"], serde_json::json!([]));
    assert_eq!(row["crash_records"], serde_json::json!([]));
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
    assert_proof(&r["failures"], c, &r["skips"], None);
    assert_failover_proof(&r);
    assert_eq!(c["off_air_ms"].as_f64(), Some(0.0), "{c}");
    assert_eq!(u(&c["lost_blocks"]), 0, "{c}");
    // One engine was always running: the fallback player had no business on air outside the
    // hole, in any fault's window or outside one.
    assert_eq!(u(&c["fallback_blocks"]), 0, "fallback outside the hole: {c}; {}", r["fallback_records"]);
    for f in r["reports"].as_array().unwrap() {
        assert_eq!(u(&f["fallback_blocks"]), 0, "{f}");
    }
    assert_eq!(u(&r["engines_down"]["blocks"]), 0, "both engines were never down at once: {}", r["engines_down"]);
    assert!(u(&r["restarts"]["engine-a"]) >= 1 && u(&r["restarts"]["engine-b"]) >= 1, "{}", r["restarts"]);
    assert_eq!(r["engines_running_at_end"], serde_json::json!({ "a": true, "b": true }));
    assert_eq!(r["error"], Value::Null);
    // A kill can write a crash record: the engine keeps an in-flight record around every
    // decoder call, so one killed inside a call (here, likely while decoding a compressed
    // fixture ahead of air) is, to the engine that restarts after it, an engine that crashed
    // on that item. A skip needs two crash episodes of one item; one engine killed at a time
    // never makes two, so there is no skip (`assert_proof` above).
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
    println!("crasher: crash item {}, lead at end {}, engines down {}", r["crash_item"], r["engine_lead_blocks_at_end"], r["engines_down"]);
    let crasher = r["settings"]["content"]["crasher_item"].as_str().unwrap();
    assert_eq!(crasher, "mp3");
    assert_eq!(r["reference_error"], Value::Null);
    assert_proof(&r["failures"], c, &r["skips"], Some(crasher));
    assert_failover_proof(&r);
    // Exactly one effective skip, of the crasher.
    let skips = r["skips"].as_array().unwrap();
    assert_eq!(skips.len(), 1, "{skips:?}");
    assert_eq!(skips[0]["item_id"], crasher);
    assert!(r["crash_records"].as_array().unwrap().iter().all(|c| c == crasher));
    // Air went on: what the engines could not play came from the fallback player, and only
    // while both engines were down (from when both had died until one was back on air with a
    // block it wrote after its restart; `aired_bakeoff::proof::DownTime`; checked in
    // `assert_failover_proof`).
    assert_eq!(u(&c["lost_blocks"]), 0, "{c}");
    assert_eq!(c["off_air_ms"].as_f64(), Some(0.0), "{c}");
    let (fallback, down) = (u(&c["fallback_blocks"]), u(&r["engines_down"]["blocks"]));
    assert!(fallback > 0, "the fallback player covered the dead engines: {c}");
    assert!(fallback <= down, "fallback {fallback} blocks > both engines down {down} blocks: {}", r["engines_down"]);
    // Each engine crashed on the item at least once, and the report says how long both were
    // down.
    let ci = &r["crash_item"];
    assert_eq!(ci["item"], crasher, "{ci}");
    assert!(u(&ci["crash_cycles"]["a"]) >= 1 && u(&ci["crash_cycles"]["b"]) >= 1, "{ci}");
    assert_eq!(u(&ci["both_engines_down_blocks"]), down, "{ci}");
    // Both engines were writing ahead of the playhead at the end.
    for role in ["a", "b"] {
        assert!(u(&r["engine_lead_blocks_at_end"][role]) >= proof::WRITING_AHEAD_BLOCKS, "{}", r["engine_lead_blocks_at_end"]);
    }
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
}

/// The reference checksum file must hold exactly the blocks asked for: a render that exits
/// non-zero, writes nothing, or writes too few or too many entries is an error, never a
/// shorter reference (whose missing blocks would read as a hole).
#[test]
fn reference_render_must_write_exactly_the_blocks_asked_for() {
    require_fresh_binaries();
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
/// logs) stays under 200 MB (10^6 bytes each). The library's `store/` (a converted copy of the
/// audio, made by the scan) is not counted: it is derived and can be deleted and rebuilt.
#[test]
fn make_content_station_is_under_200_mb() {
    require_fresh_binaries();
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
        // A missing folder (no store yet) counts as empty.
        std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| if e.path().is_dir() { size(&e.path()) } else { e.metadata().unwrap().len() })
            .sum()
    }
    let (total, fallback) = (size(&st) - size(&st.join("store")), size(&st.join("fallback")));
    println!("make-content 15 min: {total} bytes on disk, of which fallback {fallback}");
    assert!(fallback > 0);
    assert!(total < 200 * content::MB, "{total} bytes");
}
