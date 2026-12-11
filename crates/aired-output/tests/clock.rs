//! The output keeps its playhead on the computer's clock (null backend): a card 500 ppm fast is
//! pulled back onto the clock, a card that keeps time is never resampled, and a clock stepped
//! by more than 5 s makes the output jump. A stand-in engine A writes test blocks ahead of the
//! output's playhead.

use aired_output::{Source, checksum, read_taps};
use aired_ring::{ControlBlock, Geometry, Role, RingWriter, ctl_path, ring_path, tap_path};
use aired_testsource::{Signal, render_block};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STATION: &str = "wclk";

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_output(rt: &Path, extra: &[&str]) -> Kill {
    let child = Command::new(env!("CARGO_BIN_EXE_aired-output"))
        .arg("--runtime-dir")
        .arg(rt)
        .args(["--station", STATION, "--name", "main", "--backend", "null", "--device", "Null Output", "--tap"])
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Kill(child)
}

/// A stand-in engine A writing the test programme ahead of the playhead, stopped on drop.
struct Engine {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    fn start(rt: &Path) -> Engine {
        Engine::start_following(rt, false)
    }

    /// An engine that writes ahead of the wall clock instead of this output's playhead: what
    /// the engines do when another output, on the clock, is the furthest playhead.
    fn start_on_clock(rt: &Path) -> Engine {
        Engine::start_following(rt, true)
    }

    fn start_following(rt: &Path, on_clock: bool) -> Engine {
        let stop = Arc::new(AtomicBool::new(false));
        let (s, rt) = (stop.clone(), rt.to_path_buf());
        let thread = std::thread::spawn(move || {
            let g = Geometry::program(48_000);
            let ring: PathBuf = ring_path(&rt, STATION, Role::EngineA).unwrap();
            let ctl: PathBuf = ctl_path(&rt, STATION, "main").unwrap();
            let mut block = vec![0.0f32; g.block_samples()];
            let mut writer: Option<RingWriter> = None;
            let mut control: Option<ControlBlock> = None;
            let mut next = 0u64;
            while !s.load(Ordering::SeqCst) {
                if writer.is_none() {
                    writer = RingWriter::open(&ring, g).ok();
                }
                if control.is_none() && ctl.exists() {
                    control = ControlBlock::open(&ctl).ok();
                }
                if let (Some(w), Some(p)) = (writer.as_mut(), control.as_ref().and_then(|c| c.snapshot())) {
                    let p = if on_clock { aired_ring::wall_ns() / 10_000_000 } else { p.playhead_block };
                    if next < p || next > p + 1_000 {
                        next = p; // started, or jumped
                    }
                    for k in next..p + 30 {
                        render_block(Signal::Program, k, g, &mut block);
                        w.write_block(k, &block);
                        next = k + 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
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

fn events(rt: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(rt.join(STATION).join("output-main.events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The details of every event of `kind`, parsed as JSON.
fn details(rt: &Path, kind: &str) -> Vec<serde_json::Value> {
    events(rt)
        .iter()
        .filter(|e| e["kind"] == kind)
        .filter_map(|e| serde_json::from_str(e["detail"].as_str()?).ok())
        .collect()
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn output_tracks_a_fast_card() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let _out = spawn_output(&rt, &["--test-rate-ppm", "500"]);
    let _engine = Engine::start(&rt);
    assert!(wait_until(100, || !details(&rt, "clock").is_empty()), "no clock event: {:?}", events(&rt));
    let clock = details(&rt, "clock");
    let last = clock.last().unwrap();
    eprintln!("500 ppm card, clock events: {clock:?}");
    let offset = last["offset_ms"].as_f64().unwrap();
    assert!(offset.abs() <= 20.0, "offset {offset} ms");
    let ppm = last["ppm"].as_f64().unwrap();
    assert!((300.0..700.0).contains(&ppm), "correcting at {ppm} ppm");
    assert!(details(&rt, "clock_jump").is_empty());
}

/// A card that keeps time: every once-a-minute `clock` event reports a correction of exactly
/// 0 ppm (this samples those events, not every instant), and the tap holds the engine's
/// blocks untouched.
#[test]
fn a_card_that_keeps_time_is_never_resampled() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let _out = spawn_output(&rt, &[]);
    let _engine = Engine::start(&rt);
    assert!(wait_until(100, || !details(&rt, "clock").is_empty()), "no clock event: {:?}", events(&rt));
    let clock = details(&rt, "clock");
    eprintln!("0 ppm card, clock events: {clock:?}");
    for c in &clock {
        assert_eq!(c["ppm"].as_f64(), Some(0.0), "{c}");
    }
    // The tap holds the engine's blocks, untouched.
    let g = Geometry::program(48_000);
    let mut block = vec![0.0f32; g.block_samples()];
    let taps = read_taps(&std::fs::read(tap_path(&rt, STATION, "main").unwrap()).unwrap());
    let from_a: Vec<_> = taps.iter().filter(|t| t.source == Source::EngineA).collect();
    assert!(from_a.len() > 5_000, "only {} blocks from engine A", from_a.len());
    for t in from_a {
        render_block(Signal::Program, t.block_index, g, &mut block);
        assert_eq!(t.checksum, checksum(&block), "block {}", t.block_index);
    }
    assert!(details(&rt, "clock_jump").is_empty());
}

#[test]
fn a_clock_stepped_six_seconds_makes_the_output_jump() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let clock_file = dir.path().join("clock-offset");
    std::fs::write(&clock_file, "0").unwrap();
    let _out = spawn_output(&rt, &["--test-clock-file", clock_file.to_str().unwrap()]);
    let _engine = Engine::start(&rt);
    assert!(wait_until(10, || events(&rt).iter().any(|e| e["kind"] == "first_callback")));
    std::thread::sleep(Duration::from_secs(3));
    std::fs::write(&clock_file, "6000000000\n").unwrap();
    let stepped_at = aired_ring::wall_ns() + 6_000_000_000;
    assert!(wait_until(10, || !details(&rt, "clock_jump").is_empty()), "no clock_jump: {:?}", events(&rt));
    let jumps = details(&rt, "clock_jump");
    eprintln!("clock_jump events: {jumps:?}");
    let j = &jumps[0];
    let (from, to) = (j["from_block"].as_u64().unwrap(), j["to_block"].as_u64().unwrap());
    assert!((590..=610).contains(&(to - from)), "jumped {} blocks", to - from);
    let want = stepped_at / 10_000_000;
    assert!(to.abs_diff(want) <= 250, "to_block {to}, the stepped clock says {want}");
    // The blocks fetched follow: the tap shows the jump.
    assert!(wait_until(5, || {
        let taps = read_taps(&std::fs::read(tap_path(&rt, STATION, "main").unwrap()).unwrap_or_default());
        taps.iter().any(|t| t.block_index >= to)
    }));
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(details(&rt, "clock_jump").len(), 1, "one jump only");
}

/// With a second output on the clock, the engines write ahead of that one, and a ring holds
/// 0.64 s. An output that falls a second behind (an underrun: the card played on while the
/// process was held up) finds nothing but overwritten blocks: silence. Slewing back at 0.5 %
/// would take over two minutes of dead air; it must jump to the clock instead, within a few
/// seconds, and be back on the engine.
#[test]
fn an_output_left_behind_and_silent_jumps_to_the_clock() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let _out = spawn_output(&rt, &["--test-underrun-after-ms", "6000", "--test-underrun-ms", "1000"]);
    let _engine = Engine::start_on_clock(&rt);
    assert!(wait_until(10, || events(&rt).iter().any(|e| e["kind"] == "first_callback")));
    let taps = || read_taps(&std::fs::read(tap_path(&rt, STATION, "main").unwrap()).unwrap_or_default());
    // On the engine before the underrun.
    assert!(wait_until(5, || taps().iter().filter(|t| t.source == Source::EngineA).count() > 200));
    let jumped = |rt: &Path| details(rt, "clock_jump").into_iter().find(|j| j["reason"] == "silent_behind");
    assert!(wait_until(15, || jumped(&rt).is_some()), "no jump: {:?}", events(&rt));
    let j = jumped(&rt).unwrap();
    eprintln!("clock_jump: {j}");
    let (from, to) = (j["from_block"].as_u64().unwrap(), j["to_block"].as_u64().unwrap());
    assert!((80..=120).contains(&(to - from)), "jumped {} blocks for a 1 s underrun", to - from);
    // Back on the engine, and it stays there.
    assert!(wait_until(3, || taps().iter().any(|t| t.block_index > to + 50 && t.source == Source::EngineA)), "not back on the engine");
    std::thread::sleep(Duration::from_secs(3));
    let all = taps();
    let silent = all.iter().filter(|t| t.source == Source::Silence).count();
    eprintln!("{silent} silent blocks of {}", all.len());
    assert!(silent < 500, "{silent} blocks of silence: it should be back within 3 s or so");
    assert!(all.iter().rev().take(200).all(|t| t.source == Source::EngineA), "silence again after the jump");
    assert_eq!(details(&rt, "clock_jump").len(), 1, "one jump only");
}
