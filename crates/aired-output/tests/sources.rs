//! The output's record of which source it played (null backend): the `source` events, read as
//! runs, say exactly what the per-block tap says; the control block carries the last block's
//! levels and source, and the force-fallback flag set through another mapping takes effect.
//! The test stands in for engines A and B and the fallback player: threads that write
//! constant blocks ahead of the output's playhead, A and B pausable. The tests that stop the
//! output politely (SIGTERM, so its last run is closed exactly) are Unix only; the others stop
//! it with `Child::kill`, where the last run ends at its last checkpoint.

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
#[cfg(unix)]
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

/// The same sequence for every run: A; both engines gone for 1 s (the fallback plays); A
/// again; a 1.5 s force-fallback lease through the test's own mapping that nobody renews or
/// clears; A again by itself. Checks the levels and clock read through that mapping too.
fn play_the_sequence(rt: &Path) {
    let a = Writer::start(rt, Role::EngineA, 0.25);
    let b = Writer::start(rt, Role::EngineB, 0.5);
    let _fallback = Writer::start(rt, Role::Fallback, 0.125);
    assert!(wait_until(10, || recent(rt, 100, Source::EngineA)), "engine A never played");
    let ctl = ControlBlock::open_existing(&ctl_path(rt, STATION, "main").unwrap()).unwrap();
    assert_eq!(ctl.levels(), (0.25, 0.25, Source::EngineA as u8));

    // Both engines gone for 1 s: the fallback plays once their look-ahead runs out.
    a.paused.store(true, Ordering::SeqCst);
    b.paused.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(ctl.levels(), (0.125, 0.125, Source::Fallback as u8));
    a.paused.store(false, Ordering::SeqCst);
    b.paused.store(false, Ordering::SeqCst);
    assert!(wait_until(5, || recent(rt, 100, Source::EngineA)), "engine A never came back");

    // The supervisor forces the fallback through its own mapping with a 1.5 s lease, and is
    // then gone: nobody renews or clears it, and the engines come back by themselves.
    let until = wall_ms() + 1_500;
    ctl.set_force_fallback_until(until);
    assert!(wait_until(2, || recent(rt, 30, Source::Fallback)), "forced fallback never played");
    assert_eq!(ctl.levels().2, Source::Fallback as u8);
    assert!(wait_until(5, || recent(rt, 50, Source::EngineA)), "engine A never came back after the lease");
    // Still in the file (a moment before its end it is in force): it ran out, nobody cleared it.
    assert!(ctl.force_fallback(until - 1), "the lease was cleared, not run out");
    // The clock figures are published with every observation (once a second).
    assert_ne!(ctl.clock().0, 0, "no clock offset published");
}

/// The source sequence every run of `play_the_sequence` shows.
fn assert_sequence(runs: &[SourceRun]) {
    use Source::*;
    assert!(in_order(runs, &[EngineA, Fallback, EngineA, Fallback, EngineA]), "{runs:?}");
    assert_eq!(runs.last().map(|r| r.source), Some(EngineA));
}

/// The last block a `source` or `source_at` line names.
fn last_named(rt: &Path) -> u64 {
    events(rt)
        .iter()
        .filter(|e| e["kind"] == "source" || e["kind"] == "source_at")
        .filter_map(|e| e["block"].as_u64())
        .last()
        .unwrap()
}

/// The tap is written by the output's main thread, a 50 ms tick behind the audio: a record
/// may end this many blocks past the tap's end (fetched, not yet written to the tap when the
/// output was killed), no more.
const TAP_LAG_BLOCKS: u64 = 10;

/// `from_events` equals `from_tap` run for run, except the runs at `cut`, which a kill ended:
/// same start and source, ending right after `last_named[i]`, at most `max_short` blocks
/// before the tap's end (what played after the last checkpoint) and at most
/// [`TAP_LAG_BLOCKS`] past it. A record further past the tap is a failure, never passed as
/// the tap's lag: the message says the tap may have been late (a loaded machine), and the
/// test is to be run again.
fn assert_runs(from_events: &[SourceRun], from_tap: &[SourceRun], cut: &[(usize, u64)], max_short: u64) {
    eprintln!("events: {from_events:?}");
    eprintln!("tap:    {from_tap:?}");
    assert_eq!(from_events.len(), from_tap.len());
    for (i, (e, t)) in from_events.iter().zip(from_tap).enumerate() {
        match cut.iter().find(|(c, _)| *c == i) {
            Some((_, named)) => {
                assert_eq!((e.from_block, e.source, e.to_block), (t.from_block, t.source, named + 1), "run {i}");
                assert!(
                    e.to_block <= t.to_block + TAP_LAG_BLOCKS,
                    "run {i}: the record ends {} blocks past the tap's end ({e:?} vs {t:?}). Either the record credits audio that never played, or the killed output's tap was written late (a loaded machine): the tap cannot tell which, so this fails; run the test again",
                    e.to_block - t.to_block
                );
                assert!(t.to_block.saturating_sub(e.to_block) <= max_short, "run {i}: {e:?} vs {t:?}");
            }
            None => assert_eq!(e, t, "run {i}"),
        }
    }
}

/// The comparison itself: a record up to 10 blocks past the killed output's tap is what a
/// kill leaves (no arithmetic panic); one further past it fails with a message that names
/// the cause, and one too short of it fails too.
#[test]
fn a_record_past_the_tap_is_never_passed_as_tap_lag() {
    let run = |to_block: u64| SourceRun { from_block: 1_000, to_block, source: Source::EngineA };
    assert_runs(&[run(2_000)], &[run(2_000)], &[], 0);
    assert_runs(&[run(2_000)], &[run(1_990)], &[(0, 1_999)], 12);
    assert_runs(&[run(2_000)], &[run(2_012)], &[(0, 1_999)], 12);
    let fails = |events: u64, tap: u64| {
        let r = std::panic::catch_unwind(|| assert_runs(&[run(events)], &[run(tap)], &[(0, events - 1)], 12));
        r.err().map(|e| e.downcast_ref::<String>().cloned().unwrap_or_default())
    };
    let past = fails(2_000, 1_989).expect("a record 11 blocks past the tap passed");
    assert!(past.contains("11 blocks past the tap") && past.contains("run the test again"), "{past}");
    assert!(fails(2_000, 2_013).is_some(), "a record 13 blocks short passed");
}

/// On every platform: the output is killed at the end, so its last run ends at its last
/// checkpoint (at most 5 s, here up to 6 s with the kill's timing, before the tap's end).
#[test]
fn source_events_match_tap() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let mut out = spawn_output(&rt);
    play_the_sequence(&rt);
    let _ = out.0.kill();
    let _ = out.0.wait();
    assert!(!event_lines(&rt).iter().any(|l| l.contains("source_unknown")), "hand-overs lost");
    let from_events = source_runs(event_lines(&rt).into_iter());
    let from_tap = tap_runs(&taps(&rt));
    let last = from_events.len().saturating_sub(1);
    assert_runs(&from_events, &from_tap, &[(last, last_named(&rt))], 600);
    assert_sequence(&from_tap);
}

/// Stopped politely: the last run is closed at its last block, so every run is exact.
#[cfg(unix)]
#[test]
fn source_events_match_tap_exactly_after_a_polite_stop() {
    let dir = tempfile::tempdir().unwrap();
    let rt = dir.path().join("run");
    let mut out = spawn_output(&rt);
    play_the_sequence(&rt);
    stop_politely(&mut out);
    assert!(!event_lines(&rt).iter().any(|l| l.contains("source_unknown")), "hand-overs lost");
    let from_events = source_runs(event_lines(&rt).into_iter());
    let from_tap = tap_runs(&taps(&rt));
    assert_runs(&from_events, &from_tap, &[], 0);
    assert_sequence(&from_tap);
}

#[cfg(unix)]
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
    let killed_at = last_named(&rt);

    // Restarted on the same runtime folder: its own record, starting with a `start` event.
    out = spawn_output(&rt);
    assert!(wait_until(10, || events(&rt).iter().filter(|e| e["start"] == true).count() == 2), "no second start");
    std::thread::sleep(Duration::from_millis(1_500));
    stop_politely(&mut out);

    // The new output wrote the killed one's last checkpoint from its control file, ahead of
    // its own first `source` line: about 1.5 s past the last block the killed one named.
    let ev = events(&rt);
    let recovered: Vec<usize> = ev.iter().enumerate().filter(|(_, e)| e["recovered"] == true).map(|(i, _)| i).collect();
    assert_eq!(recovered.len(), 1, "{ev:?}");
    let line = &ev[recovered[0]];
    let second_start = ev.iter().rposition(|e| e["start"] == true).unwrap();
    assert!(recovered[0] < second_start);
    let named = line["block"].as_u64().unwrap();
    assert_eq!((line["kind"].as_str(), line["source"].as_str()), (Some("source_at"), Some("a")));
    assert!(named > killed_at + 100, "recovered {named}, the killed output's own last word {killed_at}");

    let from_events = source_runs(event_lines(&rt).into_iter());
    let from_tap = tap_runs(&taps(&rt));
    // The run the kill cut short ends at the recovered block: never past what was fetched
    // (the tap can be a few blocks behind that), and at most 0.12 s short of the tap's end
    // (it was up to 5 s before the new output wrote this line).
    let cut = from_events.iter().position(|r| r.to_block == named + 1).expect("no run ends at the recovered block");
    assert_eq!(line["since"].as_u64(), Some(from_events[cut].from_block));
    assert_runs(&from_events, &from_tap, &[(cut, named)], 12);
}
