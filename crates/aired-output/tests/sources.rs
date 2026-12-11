//! The output's record of which source it played (null backend): the `source` events, read as
//! runs, say exactly what the per-block tap says; the control block carries the last block's
//! levels and source, and the force-fallback flag set through another mapping takes effect.
//! The test stands in for engines A and B and the fallback player: threads that write
//! constant blocks ahead of the output's playhead, A and B pausable. Unix only: the output is
//! stopped politely with SIGTERM, so its last run is closed exactly.
#![cfg(unix)]

use aired_output::{Source, SourceRun, TapRecord, read_taps, source_runs};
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

fn event_lines(rt: &Path) -> Vec<String> {
    std::fs::read_to_string(rt.join(STATION).join("output-main.events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn events(rt: &Path) -> Vec<serde_json::Value> {
    event_lines(rt).iter().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// The runs in the tap, with their ends: a new run wherever the source changes or a block
/// does not follow the one before.
fn tap_runs(taps: &[TapRecord]) -> Vec<SourceRun> {
    let mut runs: Vec<SourceRun> = Vec::new();
    for t in taps {
        match runs.last_mut() {
            Some(r) if r.source == t.source && r.to_block == t.block_index => r.to_block += 1,
            _ => runs.push(SourceRun { from_block: t.block_index, to_block: t.block_index + 1, source: t.source }),
        }
    }
    runs
}

/// Whether the last `n` tap records all came from `source`.
fn recent(rt: &Path, n: usize, source: Source) -> bool {
    let t = taps(rt);
    t.len() >= n && t.iter().rev().take(n).all(|r| r.source == source)
}

/// Stops the output with SIGTERM and waits for it to exit cleanly.
fn stop_politely(out: &mut Kill) {
    // SAFETY: sends a signal to our own child, which is still running (not yet reaped).
    assert_eq!(unsafe { libc::kill(out.0.id() as libc::pid_t, libc::SIGTERM) }, 0);
    let mut status = None;
    assert!(wait_until(5, || {
        status = out.0.try_wait().unwrap();
        status.is_some()
    }));
    assert_eq!(status.unwrap().code(), Some(0));
}

/// Whether `want` appears in `runs`' sources in this order (other runs may come between).
fn in_order(runs: &[SourceRun], want: &[Source]) -> bool {
    let mut want = want.iter().peekable();
    for r in runs {
        if want.peek() == Some(&&r.source) {
            want.next();
        }
    }
    want.next().is_none()
}

fn wall_ms() -> u64 {
    aired_ring::wall_ns() / 1_000_000
}

#[test]
fn source_events_match_tap() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let mut out = spawn_output(&rt);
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

    // The supervisor forces the fallback through its own mapping with a 1.5 s lease, and is
    // then gone: nobody renews or clears it, and the engines come back by themselves.
    ctl.set_force_fallback_until(wall_ms() + 1_500);
    assert!(wait_until(2, || recent(&rt, 30, Source::Fallback)), "forced fallback never played");
    assert_eq!(ctl.levels().2, Source::Fallback as u8);
    assert!(wait_until(5, || recent(&rt, 50, Source::EngineA)), "engine A never came back after the lease");
    assert!(ctl.force_fallback(0), "the lease was cleared, not run out");
    // The clock figures are published with every observation (once a second).
    assert_ne!(ctl.clock().0, 0, "no clock offset published");

    // Stopped politely: the last run is closed at its last block.
    stop_politely(&mut out);
    assert!(!event_lines(&rt).iter().any(|l| l.contains("source_unknown")), "hand-overs lost");
    let from_events = source_runs(event_lines(&rt).into_iter());
    let from_tap = tap_runs(&taps(&rt));
    eprintln!("runs: {from_tap:?}");
    assert_eq!(from_events, from_tap);
    use Source::*;
    // A; the fallback in the outage; A again; the forced fallback; A at the end.
    assert!(in_order(&from_tap, &[EngineA, Fallback, EngineA, Fallback, EngineA]), "{from_tap:?}");
    assert_eq!(from_tap.last().map(|r| r.source), Some(EngineA));
}

#[test]
fn source_runs_survive_a_kill_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let mut out = spawn_output(&rt);
    let a = Writer::start(&rt, Role::EngineA, 0.25);
    let _fallback = Writer::start(&rt, Role::Fallback, 0.125);
    assert!(wait_until(10, || recent(&rt, 100, Source::EngineA)), "engine A never played");
    a.paused.store(true, Ordering::SeqCst);
    assert!(wait_until(5, || recent(&rt, 30, Source::Fallback)), "the fallback never played");
    a.paused.store(false, Ordering::SeqCst);
    assert!(wait_until(5, || recent(&rt, 30, Source::EngineA)), "engine A never came back");
    // A checkpoint inside A's current run, then kill -9 a little later.
    let checkpoint_in_last_run = |rt: &Path| {
        let ev = events(rt);
        let last_start = ev.iter().rposition(|e| e["kind"] == "source");
        last_start.is_some_and(|i| ev[i + 1..].iter().any(|e| e["kind"] == "source_at"))
    };
    assert!(wait_until(8, || checkpoint_in_last_run(&rt)), "no checkpoint");
    std::thread::sleep(Duration::from_millis(1_500));
    let _ = out.0.kill();
    let _ = out.0.wait();
    let killed_record = event_lines(&rt);
    let last_named = killed_record
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|e| e["kind"] == "source" || e["kind"] == "source_at")
        .filter_map(|e| e["block"].as_u64())
        .last()
        .unwrap();

    // Restarted on the same runtime folder: its own record, starting with a `start` event.
    out = spawn_output(&rt);
    assert!(wait_until(10, || events(&rt).iter().filter(|e| e["start"] == true).count() == 2), "no second start");
    std::thread::sleep(Duration::from_millis(1_500));
    stop_politely(&mut out);

    let from_events = source_runs(event_lines(&rt).into_iter());
    let from_tap = tap_runs(&taps(&rt));
    eprintln!("events: {from_events:?}");
    eprintln!("tap:    {from_tap:?}");
    assert_eq!(from_events.len(), from_tap.len());
    // The run the kill cut short ends at the last block the record named before the kill.
    let cut = from_events.iter().position(|r| r.to_block == last_named + 1).expect("no run ends at the last word");
    for (i, (e, t)) in from_events.iter().zip(&from_tap).enumerate() {
        assert_eq!((e.from_block, e.source), (t.from_block, t.source), "run {i}");
        if i == cut {
            // Up to a few blocks the tap had not yet written, and at most about 1.5 s of
            // playing (the time since the checkpoint) not credited.
            assert!(e.to_block <= t.to_block + 10 && t.to_block - e.to_block <= 300, "run {i}: {e:?} vs {t:?}");
        } else {
            assert_eq!(e, t, "run {i}");
        }
    }
}
