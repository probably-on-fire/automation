//! The output as a process (null backend): it follows a runtime folder that is removed and made
//! again, and stops cleanly on the shared stop signals. The test stands in for engine A: it
//! reads the output's playhead and writes blocks ahead of it, opening its files again when
//! their paths change, as the engine does.

use aired_output::{Source, read_taps};
use aired_ring::{ControlBlock, Geometry, Role, RingWriter, ctl_path, ring_path, tap_path};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STATION: &str = "wtst";

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_output(rt: &Path) -> Kill {
    let child = Command::new(env!("CARGO_BIN_EXE_aired-output"))
        .arg("--runtime-dir")
        .arg(rt)
        .args(["--station", STATION, "--name", "main", "--backend", "null", "--device", "Null Output", "--tap"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Piped and never read: the output must not care.
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    Kill(child)
}

/// A stand-in engine A on a thread, stopped on drop.
struct Engine {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    fn start(rt: &Path) -> Engine {
        let stop = Arc::new(AtomicBool::new(false));
        let (s, rt) = (stop.clone(), rt.to_path_buf());
        let thread = std::thread::spawn(move || engine_loop(&rt, &s));
        Engine { stop, thread: Some(thread) }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn engine_loop(rt: &Path, stop: &AtomicBool) {
    let g = Geometry::program(48_000);
    let (ring, ctl): (PathBuf, PathBuf) = (ring_path(rt, STATION, Role::EngineA).unwrap(), ctl_path(rt, STATION, "main").unwrap());
    let block = vec![0.25f32; g.block_samples()];
    let mut writer: Option<RingWriter> = None;
    let mut control: Option<ControlBlock> = None;
    let mut next = 0u64;
    while !stop.load(Ordering::SeqCst) {
        if writer.as_ref().is_none_or(|w| !w.still_at(&ring)) {
            writer = RingWriter::open(&ring, g).ok();
            next = 0;
        }
        // Only an existing control file is read (the output makes it).
        if control.as_ref().is_none_or(|c| !c.still_at(&ctl)) {
            control = if ctl.exists() { ControlBlock::open(&ctl).ok() } else { None };
        }
        if let (Some(w), Some(p)) = (writer.as_mut(), control.as_ref().and_then(|c| c.snapshot())) {
            let p = p.playhead_block;
            for k in p.max(next)..p + 30 {
                w.write_block(k, &block);
                next = k + 1;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// How many of the last `n` tap records came from engine A.
fn recent_from_a(rt: &Path, n: usize) -> usize {
    let bytes = std::fs::read(tap_path(rt, STATION, "main").unwrap()).unwrap_or_default();
    let taps = read_taps(&bytes);
    taps.iter().rev().take(n).filter(|t| t.source == Source::EngineA).count()
}

#[test]
fn removed_runtime_folder_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let _out = spawn_output(&rt);
    let _engine = Engine::start(&rt);
    assert!(wait_until(10, || recent_from_a(&rt, 50) == 50), "engine A never played");
    std::fs::remove_dir_all(&rt).unwrap();
    let t0 = Instant::now();
    // Fresh files at the paths (control, rings, tap), and engine A on air again from them.
    assert!(wait_until(8, || recent_from_a(&rt, 50) == 50), "engine A never came back");
    assert!(t0.elapsed() < Duration::from_secs(4), "took {:?}", t0.elapsed());
    let events = std::fs::read_to_string(rt.join(STATION).join("output-main.events.jsonl")).unwrap_or_default();
    assert!(events.contains("mapping_reopened"), "{events}");
}

#[cfg(unix)]
#[test]
fn stop_signals_are_a_clean_stop() {
    for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        let dir = tempfile::tempdir().unwrap();
        let rt = dir.path().join("run");
        let mut out = spawn_output(&rt);
        let ctl = ctl_path(&rt, STATION, "main").unwrap();
        assert!(wait_until(10, || ctl.exists() && ControlBlock::open(&ctl).is_ok_and(|c| c.snapshot().is_some())));
        // SAFETY: sends a signal to our own child, which is still running (not yet reaped).
        assert_eq!(unsafe { libc::kill(out.0.id() as libc::pid_t, sig) }, 0);
        let mut status = None;
        assert!(wait_until(4, || {
            status = out.0.try_wait().unwrap();
            status.is_some()
        }));
        assert_eq!(status.unwrap().code(), Some(0), "signal {sig}");
        let events = std::fs::read_to_string(rt.join(STATION).join("output-main.events.jsonl")).unwrap();
        assert!(events.lines().last().is_some_and(|l| l.contains("\"stopped\"")), "{events}");
    }
}
