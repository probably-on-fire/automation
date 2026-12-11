//! The binary itself: `cargo test` builds it for this crate's tests (CARGO_BIN_EXE), and it
//! starts and prints its usage. aired-bakeoff's process tests start this binary from
//! `target/` and refuse to run when it is older than its sources (run `cargo build --workspace`).

use std::process::Command;

#[test]
fn binary_starts_and_prints_its_usage() {
    let out = Command::new(env!("CARGO_BIN_EXE_aired-output")).arg("--help").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("Usage"), "{out:?}");
}

/// Linux: crash dumps are off unless `--crash-dumps` is given (core-size limit 0 and not
/// dumpable, so its `/proc` files belong to root); with it, the limits it was started with stay.
#[cfg(target_os = "linux")]
#[test]
fn crash_dumps_are_off_unless_asked_for() {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    for (extra, off) in [(&[][..], true), (&["--crash-dumps"][..], false)] {
        let rt = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aired-output"));
        cmd.arg("--runtime-dir")
            .arg(rt.path())
            .args(["--station", "wtst", "--name", "main", "--backend", "null", "--device", "Null Output"])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: getrlimit and setrlimit are async-signal-safe and touch no memory of ours.
        unsafe {
            cmd.pre_exec(|| {
                let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                libc::getrlimit(libc::RLIMIT_CORE, &mut lim);
                lim.rlim_cur = lim.rlim_max.min(1 << 20);
                libc::setrlimit(libc::RLIMIT_CORE, &lim);
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        // The control file is made after the start-up calls.
        let ctl = aired_ring::ctl_path(rt.path(), "wtst", "main").unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !ctl.exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid = child.id();
        let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
        let owner = std::fs::metadata(format!("/proc/{pid}/status")).unwrap().uid();
        let _ = child.kill();
        let _ = child.wait();
        assert!(ctl.exists(), "{extra:?}: no control file");
        let core = limits.lines().find(|l| l.starts_with("Max core file size")).unwrap();
        let soft: Vec<&str> = core.split_whitespace().skip(4).take(2).collect();
        if off {
            assert_eq!(soft, ["0", "0"], "{core}");
            assert_eq!(owner, 0, "dumpable");
        } else {
            assert_ne!(soft[0], "0", "{core}");
            assert_eq!(owner, me, "not dumpable");
        }
    }
}
