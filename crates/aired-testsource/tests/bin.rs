//! The binary itself: `cargo test` builds it for this crate's tests (CARGO_BIN_EXE), and it
//! starts and prints its usage. aired-bakeoff's process tests start this binary from
//! `target/` and refuse to run when it is older than its sources (run `cargo build --workspace`).

use std::process::Command;

#[test]
fn binary_starts_and_prints_its_usage() {
    let out = Command::new(env!("CARGO_BIN_EXE_aired-testsource")).arg("--help").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("Usage"), "{out:?}");
}
