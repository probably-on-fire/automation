//! The output's record of which source it played (null backend): the `source` events, read as
//! runs, say exactly what the per-block tap says; the control block carries the last block's
//! levels and source, and the force-fallback flag set through another mapping takes effect.
//! The test stands in for engines A and B and the fallback player: threads that write
//! constant blocks ahead of the output's playhead, A and B pausable.

use aired_output::{Source, TapRecord, read_taps};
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
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Kill(child)
}

/// A stand-in writer for one ring: `value` in every sample, 30 blocks ahead of the playhead,
/// nothing while `paused`. Stopped on drop.
struct Writer {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    fn start(rt: &Path, role: Role, value: f32) -> Writer {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let (s, p, rt) = (stop.clone(), paused.clone(), rt.to_path_buf());
        let thread = std::thread::spawn(move || {
            let g = Geometry::program(48_000);
            let ring: PathBuf = ring_path(&rt, STATION, role).unwrap();
            let ctl: PathBuf = ctl_path(&rt, STATION, "main").unwrap();
            let block = vec![value; g.block_samples()];
            let mut writer: Option<RingWriter> = None;
            let mut control: Option<ControlBlock> = None;
            let mut next = 0u64;
            while !s.load(Ordering::SeqCst) {
                if writer.is_none() {
                    writer = RingWriter::open(&ring, g).ok();
                }
                if control.is_none() {
                    control = ControlBlock::open_existing(&ctl).ok();
                }
                let playhead = control.as_ref().and_then(|c| c.snapshot()).map(|s| s.playhead_block);
                if let (Some(w), Some(p), false) = (writer.as_mut(), playhead, p.load(Ordering::SeqCst)) {
                    for k in p.max(next)..p + 30 {
                        w.write_block(k, &block);
                        next = k + 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        Writer { stop, paused, thread: Some(thread) }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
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

fn taps(rt: &Path) -> Vec<TapRecord> {
    read_taps(&std::fs::read(tap_path(rt, STATION, "main").unwrap()).unwrap_or_default())
}

fn events(rt: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(rt.join(STATION).join("output-main.events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The runs in the tap: (first block, source) wherever the source changes.
fn tap_runs(taps: &[TapRecord]) -> Vec<(u64, String)> {
    let mut runs: Vec<(u64, String)> = Vec::new();
    let mut last: Option<(u64, Source)> = None;
    for t in taps {
        if last.is_none_or(|(k, s)| s != t.source || t.block_index != k + 1) {
            runs.push((t.block_index, t.source.name().to_owned()));
        }
        last = Some((t.block_index, t.source));
    }
    runs
}

/// Whether the last `n` tap records all came from `source`.
fn recent(rt: &Path, n: usize, source: Source) -> bool {
    let t = taps(rt);
    t.len() >= n && t.iter().rev().take(n).all(|r| r.source == source)
}

#[test]
fn source_events_match_tap() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let _out = spawn_output(&rt);
    let a = Writer::start(&rt, Role::EngineA, 0.25);
    let b = Writer::start(&rt, Role::EngineB, 0.5);
    let _fallback = Writer::start(&rt, Role::Fallback, 0.125);
    assert!(wait_until(10, || recent(&rt, 100, Source::EngineA)), "engine A never played");
    let ctl = ControlBlock::open_existing(&ctl_path(&rt, STATION, "main").unwrap()).unwrap();
    assert_eq!(ctl.levels(), (0.25, 0.25, Source::EngineA as u8));

    // Both engines gone for 1 s: the fallback plays once their look-ahead runs out.
    a.paused.store(true, Ordering::SeqCst);
    b.paused.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(ctl.levels(), (0.125, 0.125, Source::Fallback as u8));
    a.paused.store(false, Ordering::SeqCst);
    b.paused.store(false, Ordering::SeqCst);
    assert!(wait_until(5, || recent(&rt, 100, Source::EngineA)), "engine A never came back");

    // The supervisor forces the fallback through its own mapping, then lets go.
    ctl.set_force_fallback(true);
    assert!(wait_until(5, || recent(&rt, 50, Source::Fallback)), "forced fallback never played");
    assert_eq!(ctl.levels().2, Source::Fallback as u8);
    ctl.set_force_fallback(false);
    assert!(wait_until(5, || recent(&rt, 50, Source::EngineA)), "engine A never came back after the force");
    // The clock figures are published with every observation (once a second).
    assert_ne!(ctl.clock().0, 0, "no clock offset published");

    // The tap first, then the events: every block in the tap was handed over (and its run
    // start written) in the same housekeeping pass or an earlier one.
    let taps = taps(&rt);
    std::thread::sleep(Duration::from_millis(300));
    let events = events(&rt);
    assert!(!events.iter().any(|e| e["kind"] == "source_unknown"), "hand-overs lost");
    let last_block = taps.last().unwrap().block_index;
    let from_events: Vec<(u64, String)> = events
        .iter()
        .filter(|e| e["kind"] == "source")
        .map(|e| (e["block"].as_u64().unwrap(), e["source"].as_str().unwrap().to_owned()))
        .filter(|(k, _)| *k <= last_block)
        .collect();
    let from_tap = tap_runs(&taps);
    eprintln!("runs: {from_tap:?}");
    assert_eq!(from_events, from_tap);
    // In order (with whatever else in between, such as silence before the writers start):
    // A; the fallback in the outage; A again; the forced fallback; A at the end.
    let mut want = ["a", "fallback", "a", "fallback", "a"].into_iter().peekable();
    for (_, s) in &from_tap {
        if want.peek() == Some(&s.as_str()) {
            want.next();
        }
    }
    assert_eq!(want.next(), None, "{from_tap:?}");
    assert_eq!(from_tap.last().map(|(_, s)| s.as_str()), Some("a"));
}
