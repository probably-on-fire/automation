//! End-to-end tests of the output process on the null backend, fed by stand-in engines.
//!
//! Needs the binaries built first: `cargo build --workspace`.

use aired_bakeoff::procs::{read_events, require_fresh_binaries, spawn, wait_for};
use aired_output::{Source, TapRecord, checksum, read_taps};
use aired_ring::{Geometry, RingWriter, Role, ctl_path, events_path, ring_path, tap_path};
use aired_testsource::{Signal, render_block};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;

const STATION: &str = "e2e";
const OUTPUT: &str = "main";

/// Kills and reaps every child on drop, so a failing assertion never leaks a process.
struct Kids(Vec<Child>);

impl Kids {
    fn add(&mut self, c: Child) -> usize {
        self.0.push(c);
        self.0.len() - 1
    }

    fn running(&mut self, i: usize) -> bool {
        matches!(self.0[i].try_wait(), Ok(None))
    }
}

impl Drop for Kids {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

struct Run {
    dir: tempfile::TempDir,
    kids: Kids,
    output: usize,
}

impl Run {
    fn rt(&self) -> &Path {
        self.dir.path()
    }

    fn events_file(&self) -> PathBuf {
        events_path(self.rt(), STATION, OUTPUT).unwrap()
    }

    fn events(&self) -> Vec<serde_json::Value> {
        read_events(self.events_file())
    }

    fn kinds(&self) -> Vec<String> {
        self.events().iter().map(|e| e["kind"].as_str().unwrap_or("?").to_owned()).collect()
    }

    fn taps(&self) -> Vec<TapRecord> {
        read_taps(&std::fs::read(tap_path(self.rt(), STATION, OUTPUT).unwrap()).unwrap_or_default())
    }

    /// Waits until the tap holds a block from `src`; returns false on timeout.
    fn wait_for_source(&self, src: Source, timeout: Duration) -> bool {
        wait_for(|| self.taps().iter().any(|r| r.source == src), timeout)
    }
}

fn s(v: &str) -> String {
    v.to_owned()
}

fn output_args(rt: &Path, extra: &[&str]) -> Vec<String> {
    let mut a = vec![
        s("--runtime-dir"),
        rt.display().to_string(),
        s("--station"),
        s(STATION),
        s("--name"),
        s(OUTPUT),
        s("--backend"),
        s("null"),
        s("--device"),
        s("null"),
        s("--tap"),
    ];
    a.extend(extra.iter().map(|x| s(x)));
    a
}

fn testsource(rt: &Path, role: &str) -> Child {
    require_fresh_binaries();
    let args = [
        s("--runtime-dir"),
        rt.display().to_string(),
        s("--station"),
        s(STATION),
        s("--role"),
        s(role),
        s("--signal"),
        s("program"),
    ];
    spawn("aired-testsource", &args).expect("start aired-testsource (run `cargo build --workspace` first)")
}

/// Starts the output, waits (if `wait_playhead`) for its first published playhead so the
/// engines find its control file on their first look, then starts engines A and B.
fn start(extra: &[&str], wait_playhead: bool, prepare: impl FnOnce(&Path)) -> Run {
    require_fresh_binaries();
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path());
    let mut kids = Kids(Vec::new());
    let child = spawn("aired-output", &output_args(dir.path(), extra))
        .expect("start aired-output (run `cargo build --workspace` first)");
    let output = kids.add(child);
    let mut run = Run { dir, kids, output };
    let ctl = ctl_path(run.rt(), STATION, OUTPUT).unwrap();
    if wait_playhead {
        let published = wait_for(
            || ctl.exists() && aired_ring::ControlBlock::open(&ctl).ok().and_then(|c| c.snapshot()).is_some(),
            Duration::from_secs(5),
        );
        assert!(published, "output never published a playhead; events: {:?}", run.events());
    }
    for role in ["a", "b"] {
        let c = testsource(run.rt(), role);
        run.kids.add(c);
    }
    run
}

fn program(index: u64) -> u64 {
    let g = Geometry::program(48_000);
    let mut buf = vec![0.0f32; g.block_samples()];
    render_block(Signal::Program, index, g, &mut buf);
    checksum(&buf)
}

/// The records from the first one played from `src` onwards (start-up silence, before the
/// engines have seen the playhead, is dropped).
fn from_first(taps: &[TapRecord], src: Source) -> &[TapRecord] {
    let first = taps.iter().position(|r| r.source == src).unwrap_or(taps.len());
    &taps[first..]
}

fn assert_consecutive(recs: &[TapRecord]) {
    for w in recs.windows(2) {
        assert_eq!(w[1].block_index, w[0].block_index + 1, "gap or repeat in tap: {:?} -> {:?}", w[0], w[1]);
    }
}

fn assert_all_program_from(recs: &[TapRecord], src: Source) {
    for r in recs {
        assert_eq!(r.source, src, "block {} came from {:?}", r.block_index, r.source);
        assert_eq!(r.checksum, program(r.block_index), "block {} has the wrong samples", r.block_index);
    }
}

#[test]
fn plays_program_continuously() {
    let mut run = start(&[], true, |_| {});
    assert!(run.wait_for_source(Source::EngineA, Duration::from_secs(5)), "never played engine A");
    std::thread::sleep(Duration::from_secs(5));
    assert!(run.kids.running(run.output), "output exited");
    let taps = run.taps();
    let recs = from_first(&taps, Source::EngineA);
    assert!(recs.len() >= 450, "only {} records in 5 s", recs.len());
    assert_consecutive(recs);
    assert_all_program_from(recs, Source::EngineA);
    let kinds = run.kinds();
    // The output says how its priority went before anything else (since the engine
    // groundwork); the first event after that is the device opening.
    assert_eq!(kinds.first().map(String::as_str), Some("priority"), "events: {kinds:?}");
    assert_eq!(kinds.get(1).map(String::as_str), Some("opened"), "events: {kinds:?}");
    assert!(!kinds.iter().any(|k| k == "source_unavailable" || k == "device_lost"), "events: {kinds:?}");
    // The start block is chosen in the first callback, and is the first block played.
    let first = run.events().into_iter().find(|e| e["kind"] == "first_callback").expect("first_callback event");
    let detail: serde_json::Value = serde_json::from_str(first["detail"].as_str().unwrap()).unwrap();
    assert_eq!(detail["start_block"].as_u64(), taps.first().map(|r| r.block_index), "{detail}");
}

/// A device that refuses the stereo pair's channel count is opened with all of its channels
/// instead, and the pair still plays.
#[test]
fn refused_channel_count_retries_with_all_channels() {
    let mut run = start(&["--null-only-channels", "8", "--first-channel", "3"], true, |_| {});
    assert!(run.wait_for_source(Source::EngineA, Duration::from_secs(5)), "never played engine A");
    std::thread::sleep(Duration::from_secs(1));
    assert!(run.kids.running(run.output), "output exited");
    let opened = run.events().into_iter().find(|e| e["kind"] == "opened").expect("opened event");
    let detail: serde_json::Value = serde_json::from_str(opened["detail"].as_str().unwrap()).unwrap();
    assert_eq!((detail["channels"].as_u64(), detail["channels_asked"].as_u64()), (Some(8), Some(4)), "{detail}");
    assert!(!run.kinds().iter().any(|k| k == "open_failed"), "events: {:?}", run.events());
    let taps = run.taps();
    let recs = from_first(&taps, Source::EngineA);
    assert!(recs.len() >= 50, "only {} records", recs.len());
    assert_consecutive(recs);
    assert_all_program_from(recs, Source::EngineA);
}

#[test]
fn device_lost_reopens_and_stays_on_clock() {
    let mut run = start(&["--null-lose-device-after-ms", "2000", "--null-lose-device-for-ms", "1500"], true, |_| {});
    // Wait (up to 8 s, normally about 4 s) until the output has reopened after the loss and
    // played a little more.
    let reopened = wait_for(
        || {
            let kinds = run.kinds();
            let lost = kinds.iter().position(|k| k == "device_lost");
            let reopened = lost.is_some_and(|l| kinds[l..].iter().any(|k| k == "opened"));
            let taps = run.taps();
            let gap = taps.windows(2).position(|w| w[1].block_index != w[0].block_index + 1);
            reopened && gap.is_some_and(|g| taps.len() - g > 20)
        },
        Duration::from_secs(8),
    );
    assert!(reopened, "no reopen after the loss; events: {:?}", run.events());
    std::thread::sleep(Duration::from_millis(500));
    assert!(run.kids.running(run.output), "output exited");
    let taps = run.taps();
    let gaps: Vec<_> = taps
        .windows(2)
        .filter(|w| w[1].block_index != w[0].block_index + 1)
        .map(|w| (w[0], w[1]))
        .collect();
    assert_eq!(gaps.len(), 1, "expected exactly one gap, got {gaps:?}");
    let (before, after) = gaps[0];
    let (b, a) = (before.block_index, after.block_index);
    assert!(a > b, "playhead went backwards: {b} -> {a}");
    assert!((150..=300).contains(&(a - b)), "gap of {} blocks does not match the outage", a - b);
    // On the wall clock: the index gap equals the time between the records either side.
    let wall_blocks = (after.wall_ns.saturating_sub(before.wall_ns) / 10_000_000) as i64;
    let index_blocks = (a - b) as i64;
    assert!(
        (index_blocks - wall_blocks).abs() <= 5,
        "index gap {index_blocks} blocks vs wall-clock gap {wall_blocks} blocks"
    );
}

#[test]
fn unsupported_rate_keeps_retrying_and_reports() {
    let mut run = start(&["--null-rates", "44100", "--sample-rate", "48000"], false, |_| {});
    let unsupported = |run: &Run| {
        run.events()
            .iter()
            .filter(|e| e["kind"] == "open_failed" && e["detail"].as_str().is_some_and(|d| d.contains("unsupported")))
            .count()
    };
    assert!(
        wait_for(|| unsupported(&run) >= 3, Duration::from_secs(4)),
        "fewer than 3 unsupported open_failed events; events: {:?}",
        run.events()
    );
    assert!(run.kids.running(run.output), "output exited");
    assert!(!run.kinds().iter().any(|k| k == "opened"), "opened at an unsupported rate");
    assert!(run.taps().is_empty(), "played at an unsupported rate");
}

#[test]
fn stale_ring_is_skipped_not_fatal() {
    let mut run = start(&[], true, |rt| {
        let path = ring_path(rt, STATION, Role::EngineA).unwrap();
        drop(RingWriter::open(&path, Geometry::program(44_100)).unwrap());
    });
    assert!(run.wait_for_source(Source::EngineB, Duration::from_secs(5)), "never played engine B");
    std::thread::sleep(Duration::from_secs(2));
    let unavailable: Vec<_> = run.events().into_iter().filter(|e| e["kind"] == "source_unavailable").collect();
    assert_eq!(unavailable.len(), 1, "{unavailable:?}");
    assert!(unavailable[0]["detail"].as_str().unwrap_or("").contains("engine-a"), "{unavailable:?}");
    let taps = run.taps();
    let recs = from_first(&taps, Source::EngineB);
    assert!(recs.len() >= 150, "only {} records", recs.len());
    assert_consecutive(recs);
    assert_all_program_from(recs, Source::EngineB);
    assert!(run.kids.running(run.output), "output exited");
}

#[test]
fn stale_control_file_is_replaced_not_fatal() {
    // Right size with garbage magic, then a wrong size.
    for (case, bytes) in [("garbage magic", vec![0xa5u8; 128]), ("wrong size", vec![0xa5u8; 100])] {
        let mut run = start(&[], true, |rt| {
            let ctl = ctl_path(rt, STATION, OUTPUT).unwrap();
            std::fs::create_dir_all(ctl.parent().unwrap()).unwrap();
            std::fs::write(&ctl, &bytes).unwrap();
        });
        assert!(run.wait_for_source(Source::EngineA, Duration::from_secs(5)), "{case}: never played engine A");
        std::thread::sleep(Duration::from_secs(2));
        assert!(run.kids.running(run.output), "{case}: output exited");
        let taps = run.taps();
        let recs = from_first(&taps, Source::EngineA);
        assert!(recs.len() >= 150, "{case}: only {} records", recs.len());
        assert_consecutive(recs);
        assert_all_program_from(recs, Source::EngineA);
        let stale = std::fs::read_dir(run.rt().join(STATION))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("output-{OUTPUT}.ctl.stale-")))
            .count();
        assert_eq!(stale, 1, "{case}: stale control file not moved aside");
        let reported = run.events().iter().any(|e| {
            e["kind"] == "open_failed" && e["detail"].as_str().is_some_and(|d| d.starts_with("control block:"))
        });
        assert!(reported, "{case}: no control block open_failed event; events: {:?}", run.events());
    }
}

#[test]
fn bad_arguments_exit_2() {
    require_fresh_binaries();
    let dir = tempfile::tempdir().unwrap();
    let mut args = output_args(dir.path(), &[]);
    args[3] = s("Bad Id");
    let mut kids = Kids(Vec::new());
    let i = kids.add(spawn("aired-output", &args).expect("start aired-output"));
    let mut code = None;
    let exited = wait_for(
        || match kids.0[i].try_wait() {
            Ok(Some(st)) => {
                code = st.code();
                true
            }
            _ => false,
        },
        Duration::from_secs(10),
    );
    assert!(exited, "aired-output kept running with a bad station id");
    assert_eq!(code, Some(2));
}
