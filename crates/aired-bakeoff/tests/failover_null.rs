//! The failover run on the null backend: engine faults lose nothing, output faults lose at most
//! a second each. Takes about 50 s.
//!
//! Needs the other binaries built first: `cargo build --workspace`.

use aired_bakeoff::procs::wait_for;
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
    let reports = json["reports"].as_array().expect("reports array");
    assert!(reports.len() >= 8, "only {} faults injected: {json:#}", reports.len());

    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for r in reports {
        let kind = r["kind"].as_str().unwrap().to_owned();
        let n = |field: &str| r[field].as_u64().unwrap_or_else(|| panic!("{field} missing in {r}"));
        let (lost, fallback, mismatched) = (n("lost_blocks"), n("fallback_blocks"), n("mismatched_blocks"));
        let ctx = format!("{kind}: lost {lost}, fallback {fallback}, mismatched {mismatched}");
        println!("{ctx}");
        match kind.as_str() {
            "KillA" | "KillB" | "FreezeA" | "FreezeB" | "KillFallback" => {
                assert_eq!((lost, fallback, mismatched), (0, 0, 0), "{ctx}");
            }
            "KillBoth" => {
                assert_eq!(lost, 0, "{ctx}");
                assert!(fallback <= 50, "{ctx}");
                assert_eq!(mismatched, 0, "{ctx}");
            }
            "FreezeOutput" | "KillOutput" => {
                assert!(lost <= 100, "{ctx}");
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
}
