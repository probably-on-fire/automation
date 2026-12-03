//! A writer in another process and two reader threads in this one.

use aired_ring::{
    BlockSource, ControlBlock, Geometry, RingReader, RingWriter, Role, ctl_path, ring_path,
};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const TEST_NAME: &str = "concurrent_writer_and_two_readers_never_see_torn_blocks";
const CHILD_ENV: &str = "AIRED_RING_CHILD";
const RUNTIME_ENV: &str = "AIRED_RING_RUNTIME";
const STATION: &str = "s1";
const BLOCKS: u64 = 20_000;

fn geometry() -> Geometry {
    Geometry::program(48_000)
}

/// Every sample depends on the block index, so a block mixing two writes never matches.
/// The top two bits are cleared so no value is an infinity or NaN.
fn test_pattern(index: u64, out: &mut [f32]) {
    let seed = (index as u32).wrapping_mul(2_654_435_761);
    for (i, s) in out.iter_mut().enumerate() {
        *s = f32::from_bits((seed ^ (i as u32).wrapping_mul(40_503)) & 0x3fff_ffff);
    }
}

/// The writer child: writes blocks 0..BLOCKS as fast as it can and publishes how far it got
/// in a control block so the readers know which indexes are recent.
fn run_writer(runtime: &Path) {
    let g = geometry();
    let mut writer = RingWriter::open(&ring_path(runtime, STATION, Role::EngineA).unwrap(), g)
        .expect("writer open");
    let progress = ControlBlock::open(&ctl_path(runtime, STATION, "progress").unwrap())
        .expect("progress open");
    let mut block = vec![0.0f32; g.block_samples()];
    for index in 0..BLOCKS {
        test_pattern(index, &mut block);
        writer.write_block(index, &block);
        progress.publish(index, 0);
        if index % 1_000 == 0 {
            writer.heartbeat();
        }
    }
}

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn concurrent_writer_and_two_readers_never_see_torn_blocks() {
    if let Some(runtime) = std::env::var_os(CHILD_ENV).and(std::env::var_os(RUNTIME_ENV)) {
        run_writer(Path::new(&runtime));
        return;
    }

    // Declared first so it is dropped last, after every mapping is closed.
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("run dir with spaces");
    let g = geometry();
    let ring = ring_path(&runtime, STATION, Role::EngineA).unwrap();
    let ctl = ctl_path(&runtime, STATION, "progress").unwrap();

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--test-threads=1"])
        .env(CHILD_ENV, "1")
        .env(RUNTIME_ENV, &runtime)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn writer child");

    let stop = Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = (0..2u64)
        .map(|n| {
            let (ring, ctl, stop) = (ring.clone(), ctl.clone(), stop.clone());
            std::thread::spawn(move || {
                let reader = RingReader::open(&ring, g).expect("reader open");
                let progress = ControlBlock::open(&ctl).expect("progress open");
                let mut rng = 0x9e37_79b9_7f4a_7c15u64 ^ (n + 1);
                let mut got = vec![0.0f32; g.block_samples()];
                let mut want = vec![0.0f32; g.block_samples()];
                let (mut ok, mut torn) = (0u64, 0u64);
                while !stop.load(Ordering::Relaxed) {
                    let Some(snap) = progress.snapshot() else { continue };
                    let back = xorshift(&mut rng) % u64::from(g.slots);
                    let index = snap.playhead_block.saturating_sub(back);
                    if reader.read_block(index, &mut got) {
                        test_pattern(index, &mut want);
                        if got.iter().zip(&want).all(|(a, b)| a.to_bits() == b.to_bits()) {
                            ok += 1;
                        } else {
                            torn += 1;
                        }
                    }
                }
                (ok, torn)
            })
        })
        .collect();

    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            break child.wait().unwrap();
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    stop.store(true, Ordering::Relaxed);
    let (mut ok, mut torn) = (0, 0);
    for r in readers {
        let (o, t) = r.join().unwrap();
        ok += o;
        torn += t;
    }

    assert!(status.success(), "writer child failed: {status}");
    assert_eq!(torn, 0, "{torn} torn blocks read ({ok} good)");
    assert!(ok >= 1_000, "only {ok} reads succeeded");
}
