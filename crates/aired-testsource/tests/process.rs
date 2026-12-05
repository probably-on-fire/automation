//! The stand-in as a process: it writes ahead of the playhead, follows a runtime folder that is
//! removed and made again, and stops cleanly on the shared stop signals.

use aired_ring::{BlockSource, ControlBlock, Geometry, RingReader, Role, ctl_path, ring_path, wall_ns};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const STATION: &str = "wtst";

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(rt: &Path) -> Kill {
    let child = Command::new(env!("CARGO_BIN_EXE_aired-testsource"))
        .arg("--runtime-dir")
        .arg(rt)
        .args(["--station", STATION, "--role", "a", "--signal", "program"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Piped and never read: the stand-in must not care.
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    Kill(child)
}

fn has_block(rt: &Path, k: u64) -> bool {
    let g = Geometry::program(48_000);
    let Ok(r) = RingReader::open(&ring_path(rt, STATION, Role::EngineA).unwrap(), g) else { return false };
    let mut out = vec![0.0f32; g.block_samples()];
    r.read_block(k, &mut out)
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

#[test]
fn follows_a_removed_runtime_folder() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let ctl = ControlBlock::open(&ctl_path(&rt, STATION, "main").unwrap()).unwrap();
    ctl.publish(1_000, wall_ns());
    let _child = spawn(&rt);
    assert!(wait_until(10, || has_block(&rt, 1_029)), "never wrote ahead");
    std::fs::remove_dir_all(&rt).unwrap();
    let fresh = ControlBlock::open(&ctl_path(&rt, STATION, "main").unwrap()).unwrap();
    fresh.publish(3_000, wall_ns());
    let t0 = Instant::now();
    assert!(wait_until(8, || has_block(&rt, 3_029)), "never wrote into the new ring");
    assert!(t0.elapsed() < Duration::from_secs(4), "took {:?}", t0.elapsed());
}

#[test]
fn bad_lookahead_is_exit_2() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["9", "51"] {
        let st = Command::new(env!("CARGO_BIN_EXE_aired-testsource"))
            .arg("--runtime-dir")
            .arg(dir.path())
            .args(["--station", STATION, "--role", "a", "--signal", "program", "--lookahead-blocks", bad])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(2), "--lookahead-blocks {bad}");
    }
}

#[cfg(unix)]
#[test]
fn stop_signals_are_a_clean_stop() {
    for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        let dir = tempfile::tempdir().unwrap();
        let rt = dir.path().join("run");
        let ctl = ControlBlock::open(&ctl_path(&rt, STATION, "main").unwrap()).unwrap();
        ctl.publish(1_000, wall_ns());
        let mut child = spawn(&rt);
        assert!(wait_until(10, || has_block(&rt, 1_029)));
        // SAFETY: sends a signal to our own child, which is still running (not yet reaped).
        assert_eq!(unsafe { libc::kill(child.0.id() as libc::pid_t, sig) }, 0);
        let mut status = None;
        assert!(wait_until(4, || {
            status = child.0.try_wait().unwrap();
            status.is_some()
        }));
        assert_eq!(status.unwrap().code(), Some(0), "signal {sig}");
    }
}
