//! Tests for the fallback player: the loop (library) and the real binary against temp dirs.

use aired_fallback::{Loop, parse_wav_header};
use aired_ring::{BlockSource, ControlBlock, Geometry, RingReader, Role, ctl_path, ring_path, station_dir, wall_ns};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BLOCK_SAMPLES: usize = 960;

// --- a tiny WAV writer, independent of any production code ------------------------------------

fn fmt_chunk(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
    let align = channels * bits / 8;
    let mut c = Vec::new();
    c.extend(b"fmt ");
    c.extend(16u32.to_le_bytes());
    c.extend(tag.to_le_bytes());
    c.extend(channels.to_le_bytes());
    c.extend(rate.to_le_bytes());
    c.extend((rate * u32::from(align)).to_le_bytes());
    c.extend(align.to_le_bytes());
    c.extend(bits.to_le_bytes());
    c
}

fn wav_with(fmt: Vec<u8>, extra: Vec<u8>, data: &[u8], declared: Option<u32>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend(b"WAVE");
    body.extend(fmt);
    body.extend(extra);
    body.extend(b"data");
    body.extend(declared.unwrap_or(data.len() as u32).to_le_bytes());
    body.extend(data);
    let mut f = Vec::new();
    f.extend(b"RIFF");
    f.extend((body.len() as u32).to_le_bytes());
    f.extend(body);
    f
}

fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

fn good_wav(samples: &[i16]) -> Vec<u8> {
    wav_with(fmt_chunk(1, 2, 48_000, 16), vec![], &pcm_bytes(samples), None)
}

/// `blocks` whole blocks of a recognisable ramp; `seed` tells files apart.
fn ramp(blocks: usize, seed: i32) -> Vec<i16> {
    (0..blocks * BLOCK_SAMPLES).map(|i| (((i as i32) * 31 + seed * 977) % 30_000 - 15_000) as i16).collect()
}

fn constant(blocks: usize, v: i16) -> Vec<i16> {
    vec![v; blocks * BLOCK_SAMPLES]
}

fn as_f32(v: &[i16]) -> Vec<f32> {
    v.iter().map(|&s| f32::from(s) / 32768.0).collect()
}

fn write(dir: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(dir.join(name), bytes).unwrap();
}

fn block_of(l: &Loop, index: u64) -> Vec<f32> {
    let mut out = vec![0.0f32; BLOCK_SAMPLES];
    assert!(l.block(index, &mut out), "block {index} should exist");
    out
}

// --- the loop ----------------------------------------------------------------------------------

#[test]
fn loops_files_in_name_order() {
    let d = tempfile::tempdir().unwrap();
    // Written out of order on purpose.
    write(d.path(), "0002.wav", &good_wav(&constant(1, 2000)));
    write(d.path(), "0001.wav", &good_wav(&constant(2, 1000)));
    let l = Loop::open(d.path());
    assert_eq!(l.total_blocks(), 3);
    assert!(l.skipped().is_empty());
    let a = as_f32(&constant(1, 1000));
    let b = as_f32(&constant(1, 2000));
    assert_eq!(block_of(&l, 0), a);
    assert_eq!(block_of(&l, 1), a);
    assert_eq!(block_of(&l, 2), b);
    assert_eq!(block_of(&l, 3), a);
}

#[test]
fn position_is_index_mod_total() {
    let d = tempfile::tempdir().unwrap();
    let s1 = ramp(3, 1);
    // 2.5 blocks: the ragged half block is dropped.
    let mut s2 = ramp(2, 2);
    s2.extend(ramp(1, 9)[..BLOCK_SAMPLES / 2].iter());
    write(d.path(), "0001.wav", &good_wav(&s1));
    write(d.path(), "0002.wav", &good_wav(&s2));
    let l = Loop::open(d.path());
    assert_eq!(l.total_blocks(), 5);
    let t = l.total_blocks();
    assert_eq!(block_of(&l, 4), as_f32(&s2[BLOCK_SAMPLES..2 * BLOCK_SAMPLES]));
    for i in [0u64, 1, 3, 4] {
        assert_eq!(block_of(&l, i), block_of(&l, i + 7 * t));
    }
    assert_eq!(block_of(&l, u64::MAX), block_of(&l, u64::MAX % t));
    // A block never straddles files: block 2 is the last of file 1, block 3 the first of file 2.
    assert_eq!(block_of(&l, 2), as_f32(&s1[2 * BLOCK_SAMPLES..]));
    assert_eq!(block_of(&l, 3), as_f32(&s2[..BLOCK_SAMPLES]));
    // A wrong-sized buffer is refused rather than panicking.
    assert!(!l.block(0, &mut [0.0; 10]));
}

#[test]
fn mapped_fallback_matches_copied() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "0001.wav", &good_wav(&ramp(3, 4)));
    write(d.path(), "0002.wav", &good_wav(&ramp(2, 5)));
    let copied = Loop::open(d.path());
    let mapped = Loop::open_with_copy_limit(d.path(), 0);
    assert_eq!(copied.total_blocks(), mapped.total_blocks());
    for i in 0..12 {
        assert_eq!(block_of(&copied, i), block_of(&mapped, i));
    }
}

#[test]
fn wrong_format_files_are_skipped_and_listed() {
    let d = tempfile::tempdir().unwrap();
    let data = pcm_bytes(&ramp(2, 3));
    write(d.path(), "a_mono.wav", &wav_with(fmt_chunk(1, 1, 48_000, 16), vec![], &data, None));
    write(d.path(), "b_44k.wav", &wav_with(fmt_chunk(1, 2, 44_100, 16), vec![], &data, None));
    write(d.path(), "c_24bit.wav", &wav_with(fmt_chunk(1, 2, 48_000, 24), vec![], &data, None));
    write(d.path(), "d_float.wav", &wav_with(fmt_chunk(3, 2, 48_000, 16), vec![], &data, None));
    write(d.path(), "e_trunc.wav", &good_wav(&ramp(1, 1))[..10]);
    write(d.path(), "f_zero.wav", &wav_with(fmt_chunk(1, 2, 48_000, 16), vec![], &[], None));
    write(d.path(), "g_short.wav", &good_wav(&ramp(1, 1)[..100]));
    write(d.path(), "h_nofmt.wav", &{
        let mut f = good_wav(&ramp(1, 1));
        f[12..16].copy_from_slice(b"junk");
        f
    });
    write(d.path(), "notes.txt", b"not audio");
    write(d.path(), "z_good.wav", &good_wav(&ramp(2, 6)));
    let l = Loop::open(d.path());
    assert_eq!(l.total_blocks(), 2);
    let names: Vec<&str> = l.skipped().iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        ["a_mono.wav", "b_44k.wav", "c_24bit.wav", "d_float.wav", "e_trunc.wav", "f_zero.wav", "g_short.wav", "h_nofmt.wav"]
    );
    assert!(l.skipped().iter().all(|(_, why)| !why.is_empty()));
}

#[test]
fn header_variants_are_accepted() {
    let d = tempfile::tempdir().unwrap();
    let samples = ramp(2, 8);
    let data = pcm_bytes(&samples);
    // Extra chunks (one with an odd size, so padded, and a cart chunk) before `data`.
    let mut extra = Vec::new();
    extra.extend(b"LIST");
    extra.extend(3u32.to_le_bytes());
    extra.extend([1, 2, 3, 0]);
    extra.extend(b"bext");
    extra.extend(4u32.to_le_bytes());
    extra.extend([9, 9, 9, 9]);
    // An AES46 cart chunk (2 048 bytes: version, title, post timers), as aired-library's
    // prepare-fallback writes: Aired's standard file.
    let mut cart = vec![0u8; 2048];
    cart[..4].copy_from_slice(b"0101");
    cart[4..12].copy_from_slice(b"Some ID\0");
    cart[684..688].copy_from_slice(b"AUDs");
    cart[692..696].copy_from_slice(b"AUDe");
    cart[696..700].copy_from_slice(&(BLOCK_SAMPLES as u32).to_le_bytes());
    extra.extend(b"cart");
    extra.extend((cart.len() as u32).to_le_bytes());
    extra.extend(cart);
    write(d.path(), "0001.wav", &wav_with(fmt_chunk(1, 2, 48_000, 16), extra, &data, None));
    // `data` size larger than the file means "to end of file".
    write(d.path(), "0002.wav", &wav_with(fmt_chunk(1, 2, 48_000, 16), vec![], &data, Some(u32::MAX)));
    // WAVE_FORMAT_EXTENSIBLE with a PCM sub-format and 16 valid bits.
    let ext = |valid: u16, sub: u16| {
        let mut c = Vec::new();
        c.extend(b"fmt ");
        c.extend(40u32.to_le_bytes());
        c.extend(0xFFFEu16.to_le_bytes());
        c.extend(2u16.to_le_bytes());
        c.extend(48_000u32.to_le_bytes());
        c.extend(192_000u32.to_le_bytes());
        c.extend(4u16.to_le_bytes());
        c.extend(16u16.to_le_bytes());
        c.extend(22u16.to_le_bytes());
        c.extend(valid.to_le_bytes());
        c.extend(3u32.to_le_bytes());
        c.extend(sub.to_le_bytes());
        c.extend([0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
        c
    };
    write(d.path(), "0003.wav", &wav_with(ext(16, 1), vec![], &data, None));
    write(d.path(), "0004.wav", &wav_with(ext(16, 3), vec![], &data, None));
    write(d.path(), "0005.wav", &wav_with(ext(12, 1), vec![], &data, None));
    let l = Loop::open(d.path());
    assert_eq!(l.total_blocks(), 6);
    let names: Vec<&str> = l.skipped().iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["0004.wav", "0005.wav"]);
    assert_eq!(block_of(&l, 5), as_f32(&samples[BLOCK_SAMPLES..]));
    // The file with the cart chunk plays its own audio, whole.
    assert_eq!(block_of(&l, 0), as_f32(&samples[..BLOCK_SAMPLES]));
    assert_eq!(block_of(&l, 1), as_f32(&samples[BLOCK_SAMPLES..]));
}

#[test]
fn empty_dir_yields_no_blocks() {
    let d = tempfile::tempdir().unwrap();
    let l = Loop::open(d.path());
    assert_eq!(l.total_blocks(), 0);
    assert!(!l.block(0, &mut [0.0; BLOCK_SAMPLES]));
    // A folder that does not exist is the same as an empty one.
    let l = Loop::open(&d.path().join("missing"));
    assert_eq!(l.total_blocks(), 0);
    assert!(!l.block(5, &mut [0.0; BLOCK_SAMPLES]));
}

#[test]
fn header_reader_never_panics() {
    let valid = good_wav(&ramp(1, 1));
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) as u32
    };
    for n in 0..200 {
        let bytes: Vec<u8> = match n % 4 {
            0 => (0..(next() % 120)).map(|_| next() as u8).collect(),
            1 => valid[..(next() as usize % valid.len())].to_vec(),
            2 => {
                // A valid file with a few random bytes flipped in the header.
                let mut v = valid[..80].to_vec();
                for _ in 0..4 {
                    let i = next() as usize % v.len();
                    v[i] = next() as u8;
                }
                v
            }
            _ => {
                // Chunk sizes at the extremes.
                let mut v = valid[..80].to_vec();
                let i = [16usize, 40, 4][next() as usize % 3];
                v[i..i + 4].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF - (next() % 3) as u8]);
                v
            }
        };
        let _ = parse_wav_header(&bytes);
    }
}

#[test]
fn shares_no_code_with_engines() {
    let cargo = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    for banned in ["aired-media", "aired-render", "aired-library", "aired-log", "symphonia", "rusqlite"] {
        assert!(!cargo.contains(banned), "Cargo.toml must not mention {banned}");
    }
}

// --- the process -------------------------------------------------------------------------------

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    runtime: std::path::PathBuf,
    audio: std::path::PathBuf,
    ctl: ControlBlock,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    let audio = dir.path().join("audio");
    std::fs::create_dir_all(&audio).unwrap();
    std::fs::create_dir_all(station_dir(&runtime, "wtst").unwrap()).unwrap();
    let ctl = ControlBlock::open(&ctl_path(&runtime, "wtst", "main").unwrap()).unwrap();
    Rig { _dir: dir, runtime, audio, ctl }
}

fn spawn(r: &Rig, extra: &[&str]) -> Kill {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aired-fallback"));
    cmd.arg("--runtime-dir").arg(&r.runtime).args(["--station", "wtst"]).arg("--audio-dir").arg(&r.audio);
    cmd.args(extra).stdout(Stdio::null()).stderr(Stdio::null());
    Kill(cmd.spawn().unwrap())
}

fn read_ring(r: &Rig, index: u64) -> Option<Vec<f32>> {
    let path = ring_path(&r.runtime, "wtst", Role::Fallback).unwrap();
    let reader = RingReader::open(&path, Geometry::program(48_000)).ok()?;
    let mut out = vec![0.0f32; BLOCK_SAMPLES];
    reader.read_block(index, &mut out).then_some(out)
}

fn wait_for<T>(secs: u64, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Some(v) = f() {
            return Some(v);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[test]
fn process_writes_ahead_of_playhead() {
    let r = rig();
    write(&r.audio, "0001.wav", &good_wav(&ramp(7, 1)));
    write(&r.audio, "0002.wav", &good_wav(&ramp(5, 2)));
    let expect = Loop::open(&r.audio);
    let mut child = spawn(&r, &[]);
    r.ctl.publish(1_000, wall_ns());
    // Default look-ahead is 30: blocks 1000..1030 appear, with the loop's content.
    let last = wait_for(10, || read_ring(&r, 1_029)).expect("block 1029 was never written");
    assert_eq!(last, block_of(&expect, 1_029));
    for i in 1_000..1_030 {
        assert_eq!(read_ring(&r, i), Some(block_of(&expect, i)), "block {i}");
    }
    // ...and nothing beyond the look-ahead, nothing before the playhead.
    std::thread::sleep(Duration::from_millis(200));
    assert!(read_ring(&r, 1_030).is_none());
    assert!(read_ring(&r, 999).is_none());
    // The playhead moves on: more blocks follow, and the loop keeps going from the block number.
    r.ctl.publish(2_000, wall_ns());
    let moved = wait_for(10, || read_ring(&r, 2_029)).expect("block 2029 was never written");
    assert_eq!(moved, block_of(&expect, 2_029));
    assert!(child.0.try_wait().unwrap().is_none(), "still running");
}

#[test]
fn process_picks_up_files_added_later() {
    let r = rig();
    let mut child = spawn(&r, &["--rescan-seconds", "1"]);
    r.ctl.publish(500, wall_ns());
    std::thread::sleep(Duration::from_millis(400));
    assert!(read_ring(&r, 500).is_none(), "no audio, no blocks");
    write(&r.audio, "0001.wav", &good_wav(&constant(4, 1234)));
    let got = wait_for(10, || read_ring(&r, 505)).expect("file was never picked up");
    assert_eq!(got, as_f32(&constant(1, 1234)));
    assert!(child.0.try_wait().unwrap().is_none());
}

#[test]
fn process_rejects_bad_lookahead() {
    let r = rig();
    for bad in ["9", "51", "0"] {
        let st = spawn(&r, &["--lookahead-blocks", bad]).0.wait().unwrap();
        assert_eq!(st.code(), Some(2), "lookahead {bad}");
    }
}

#[test]
fn process_writes_events_when_state_folder_exists() {
    let r = rig();
    let state = r.audio.parent().unwrap().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let _child = spawn(&r, &[]);
    let text = wait_for(10, || {
        let t = std::fs::read_to_string(state.join("fallback.events.jsonl")).ok()?;
        t.contains("no_audio").then_some(t)
    })
    .expect("no events file");
    assert!(text.lines().all(|l| l.starts_with('{') && l.ends_with('}')));
}

// --- fix round 1 ---------------------------------------------------------------------------------

#[test]
fn no_panicking_calls_in_production_code() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let banned = ["eprintln!", "println!", "print!", "eprint!", "dbg!", ".unwrap()", ".expect(", "panic!", "unreachable!", "todo!"];
    for entry in std::fs::read_dir(src).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let production = text.split("#[cfg(test)]").next().unwrap();
        for b in banned {
            assert!(!production.contains(b), "{} contains {b}", path.display());
        }
    }
}

#[test]
fn rescan_waits_for_a_file_to_settle() {
    use aired_fallback::StabilityGate;
    let d = tempfile::tempdir().unwrap();
    let t0 = Instant::now();
    let mut gate = StabilityGate::default();
    write(d.path(), "0001.wav", &good_wav(&ramp(2, 1)));
    // First look: fresh file, not yet trusted.
    let l = Loop::open_gated(d.path(), &mut gate, t0);
    assert_eq!(l.total_blocks(), 0);
    assert_eq!(l.skipped(), [("0001.wav".to_string(), "still being written".to_string())]);
    // Less than a second later: still not.
    assert_eq!(Loop::open_gated(d.path(), &mut gate, t0 + Duration::from_millis(500)).total_blocks(), 0);
    // The file grows between looks: the clock restarts.
    write(d.path(), "0001.wav", &good_wav(&ramp(3, 1)));
    assert_eq!(Loop::open_gated(d.path(), &mut gate, t0 + Duration::from_secs(2)).total_blocks(), 0);
    // Unchanged for over a second since that look: accepted.
    assert_eq!(Loop::open_gated(d.path(), &mut gate, t0 + Duration::from_secs(4)).total_blocks(), 3);
    // An old file is accepted at once.
    let old = std::fs::File::options().write(true).open(d.path().join("0001.wav")).unwrap();
    old.set_modified(std::time::SystemTime::now() - Duration::from_secs(60)).unwrap();
    let mut fresh_gate = StabilityGate::default();
    assert_eq!(Loop::open_gated(d.path(), &mut fresh_gate, t0).total_blocks(), 3);
}

#[cfg(unix)]
#[test]
fn symlinked_wav_is_listed_as_skipped() {
    let d = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    write(other.path(), "real.wav", &good_wav(&ramp(2, 1)));
    std::os::unix::fs::symlink(other.path().join("real.wav"), d.path().join("0001.wav")).unwrap();
    let l = Loop::open(d.path());
    assert_eq!(l.total_blocks(), 0);
    assert_eq!(l.skipped(), [("0001.wav".to_string(), "symlink".to_string())]);
}

#[test]
fn non_wav_big_file_is_rejected_from_its_first_bytes() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "0001.wav", &vec![7u8; 300_000]);
    let l = Loop::open(d.path());
    assert_eq!(l.skipped().len(), 1);
    assert!(l.skipped()[0].1.contains("RIFF"));
    // A valid file whose header sits past the 64 KiB probe (huge LIST chunk) still loads.
    let mut extra = Vec::new();
    extra.extend(b"LIST");
    extra.extend(100_000u32.to_le_bytes());
    extra.extend(vec![0u8; 100_000]);
    write(d.path(), "0002.wav", &wav_with(fmt_chunk(1, 2, 48_000, 16), extra, &pcm_bytes(&ramp(2, 3)), None));
    assert_eq!(Loop::open(d.path()).total_blocks(), 2);
}

fn events_text(r: &Rig) -> String {
    std::fs::read_to_string(r.audio.parent().unwrap().join("state/fallback.events.jsonl")).unwrap_or_default()
}

#[test]
fn process_reports_stall_and_resets_when_playhead_is_behind_the_ring() {
    let r = rig();
    std::fs::create_dir_all(r.audio.parent().unwrap().join("state")).unwrap();
    write(&r.audio, "0001.wav", &good_wav(&ramp(9, 1)));
    let expect = Loop::open(&r.audio);
    let _child = spawn(&r, &[]);
    r.ctl.publish(1_000, wall_ns());
    wait_for(10, || read_ring(&r, 1_029)).expect("first window");
    // Jump ahead (a stall): written from the playhead, with an event.
    r.ctl.publish(3_000, wall_ns());
    wait_for(10, || read_ring(&r, 3_029)).expect("after jump");
    assert_eq!(read_ring(&r, 3_000), Some(block_of(&expect, 3_000)));
    assert!(wait_for(10, || events_text(&r).contains("\"stall\"").then_some(())).is_some());
    // The playhead goes far behind (output restart): the ring is rewritten from there.
    r.ctl.publish(100, wall_ns());
    wait_for(10, || read_ring(&r, 129)).expect("after reset");
    for i in 100..130 {
        assert_eq!(read_ring(&r, i), Some(block_of(&expect, i)), "block {i}");
    }
    assert!(wait_for(10, || events_text(&r).contains("\"playhead_reset\"").then_some(())).is_some());
}

// --- fix round 1b, reworked in the fix wave: the shared playhead reader ----------------------

/// The writer heartbeat (ms since the epoch) as stored in the ring file header (offset 32).
fn ring_heartbeat_ms(path: &Path) -> u64 {
    let bytes = std::fs::read(path).unwrap_or_default();
    bytes.get(32..40).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()))
}

use aired_ring::ControlOpener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Runs the player in-process (control files opened with `open`) until `body` returns; the
/// state folder exists, so events can be read back.
fn run_in_process(r: &Rig, open: ControlOpener, timing: aired_fallback::Timing, body: impl FnOnce()) {
    std::fs::create_dir_all(r.audio.parent().unwrap().join("state")).unwrap();
    let cfg = aired_fallback::Config {
        runtime_dir: r.runtime.clone(),
        station: "wtst".into(),
        audio_dir: r.audio.clone(),
        lookahead_blocks: 30,
        rescan: Duration::from_secs(30),
        timing,
    };
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| aired_fallback::run_with_opener(&cfg, &stop, open));
        // Stops the player even if `body` panics.
        struct StopOnDrop<'a>(&'a AtomicBool);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _stop = StopOnDrop(&stop);
        body();
    });
}

fn plain_opener() -> ControlOpener {
    Arc::new(|p: &Path| ControlBlock::open(p).ok())
}

/// Opening one output's control file takes 1.5 s (as when another process is still setting it
/// up); the loop keeps heartbeating and writing ahead of the other output all the while.
#[test]
fn keeps_writing_ahead_while_a_control_file_is_slow_to_open() {
    let r = rig();
    write(&r.audio, "0001.wav", &good_wav(&ramp(9, 1)));
    let expect = Loop::open(&r.audio);
    let opener: ControlOpener = Arc::new(|p: &Path| {
        if p.file_name().is_some_and(|n| n == "output-slow.ctl") {
            std::thread::sleep(Duration::from_millis(1_500));
        }
        ControlBlock::open(p).ok()
    });
    r.ctl.publish(1_000, wall_ns());
    run_in_process(&r, opener, aired_fallback::Timing::default(), || {
        wait_for(5, || read_ring(&r, 1_029)).expect("ring was not filled ahead of the playhead");
        let slow = ControlBlock::open(&ctl_path(&r.runtime, "wtst", "slow").unwrap()).unwrap();
        slow.publish(900, wall_ns());
        let ring = ring_path(&r.runtime, "wtst", Role::Fallback).unwrap();
        let t0 = Instant::now();
        let (mut moved, mut stalls) = (0, 0);
        let mut last = ring_heartbeat_ms(&ring);
        let mut playhead = 1_000;
        while t0.elapsed() < Duration::from_millis(2_000) {
            playhead += 5;
            r.ctl.publish(playhead, wall_ns());
            std::thread::sleep(Duration::from_millis(50));
            let hb = ring_heartbeat_ms(&ring);
            if hb > last {
                moved += 1;
            } else {
                stalls += 1;
            }
            last = hb;
            // Never more than a moment behind the moving playhead.
            assert!(wait_for(1, || read_ring(&r, playhead + 20)).is_some(), "fell behind at {playhead}");
        }
        assert!(moved >= 30 && stalls <= 4, "heartbeat moved {moved} times, stalled {stalls}");
        assert_eq!(read_ring(&r, playhead + 29), Some(block_of(&expect, playhead + 29)));
    });
}

/// An opener that panics ends the helper thread; the reader starts another and carries on.
#[test]
fn helper_thread_that_dies_is_replaced_and_reported() {
    let r = rig();
    write(&r.audio, "0001.wav", &good_wav(&ramp(9, 1)));
    let expect = Loop::open(&r.audio);
    let calls = Arc::new(AtomicU64::new(0));
    let c = calls.clone();
    let opener: ControlOpener = Arc::new(move |p: &Path| {
        if c.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("test: the opener blew up");
        }
        ControlBlock::open(p).ok()
    });
    r.ctl.publish(2_000, wall_ns());
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    run_in_process(&r, opener, aired_fallback::Timing::default(), || {
        let got = wait_for(10, || read_ring(&r, 2_029));
        let reported = wait_for(10, || events_text(&r).contains("playhead_helper_restarted").then_some(()));
        std::panic::set_hook(hook);
        assert_eq!(got.expect("playhead after the panic was not followed"), block_of(&expect, 2_029));
        assert!(reported.is_some(), "{}", events_text(&r));
    });
}

#[test]
fn no_playhead_is_reported_and_clears() {
    let r = rig();
    write(&r.audio, "0001.wav", &good_wav(&ramp(9, 1)));
    let timing = aired_fallback::Timing { no_playhead_after: Duration::from_millis(400) };
    run_in_process(&r, plain_opener(), timing, || {
        assert!(wait_for(10, || events_text(&r).contains("\"no_playhead\"").then_some(())).is_some());
        r.ctl.publish(300, wall_ns());
        assert!(wait_for(10, || events_text(&r).contains("playhead_back").then_some(())).is_some());
    });
}

/// The runtime folder is removed and made again under the running player (a service manager or
/// tmp cleaner): within about a second it writes into a new ring at the path again, following
/// the new control file.
#[test]
fn removed_runtime_folder_is_followed() {
    let r = rig();
    std::fs::create_dir_all(r.audio.parent().unwrap().join("state")).unwrap();
    write(&r.audio, "0001.wav", &good_wav(&ramp(9, 1)));
    let expect = Loop::open(&r.audio);
    let _child = spawn(&r, &[]);
    r.ctl.publish(1_000, wall_ns());
    wait_for(10, || read_ring(&r, 1_029)).expect("first window");
    std::fs::remove_dir_all(&r.runtime).unwrap();
    let t0 = Instant::now();
    let fresh = ControlBlock::open(&ctl_path(&r.runtime, "wtst", "main").unwrap()).unwrap();
    fresh.publish(5_000, wall_ns());
    let got = wait_for(8, || read_ring(&r, 5_029)).expect("the new ring was never written");
    assert!(t0.elapsed() < Duration::from_secs(4), "took {:?}", t0.elapsed());
    assert_eq!(got, block_of(&expect, 5_029));
    let text = wait_for(5, || {
        let t = events_text(&r);
        (t.contains("\"file\":\"ring\"") && t.contains("\"file\":\"control\"")).then_some(t)
    });
    assert!(text.is_some(), "{}", events_text(&r));
}

/// SIGHUP (the terminal closed), like SIGTERM and Ctrl-C, is a clean stop.
#[cfg(unix)]
#[test]
fn sighup_is_a_clean_stop() {
    let r = rig();
    write(&r.audio, "0001.wav", &good_wav(&ramp(9, 1)));
    let mut child = spawn(&r, &[]);
    r.ctl.publish(1_000, wall_ns());
    wait_for(10, || read_ring(&r, 1_029)).expect("never started writing");
    let pid = child.0.id() as libc::pid_t;
    // SAFETY: sends a signal to our own child, which is still running (not yet reaped).
    assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
    let status = wait_for(4, || child.0.try_wait().unwrap()).expect("did not stop");
    assert_eq!(status.code(), Some(0));
}

/// Linux: crash dumps are off unless `--crash-dumps` is given (core-size limit 0 and not
/// dumpable, so its `/proc` files belong to root); with it, the limits it was started with stay.
#[cfg(target_os = "linux")]
#[test]
fn crash_dumps_are_off_unless_asked_for() {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    for (extra, off) in [(&[][..], true), (&["--crash-dumps"][..], false)] {
        let r = rig();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aired-fallback"));
        cmd.arg("--runtime-dir").arg(&r.runtime).args(["--station", "wtst"]).arg("--audio-dir").arg(&r.audio);
        cmd.args(extra).stdout(Stdio::null()).stderr(Stdio::null());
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
        let child = Kill(cmd.spawn().unwrap());
        let ring = ring_path(&r.runtime, "wtst", Role::Fallback).unwrap();
        assert!(wait_for(10, || ring.exists().then_some(())).is_some(), "{extra:?}: no ring");
        let pid = child.0.id();
        let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
        let core = limits.lines().find(|l| l.starts_with("Max core file size")).unwrap();
        let soft: Vec<&str> = core.split_whitespace().skip(4).take(2).collect();
        let owner = std::fs::metadata(format!("/proc/{pid}/status")).unwrap().uid();
        if off {
            assert_eq!(soft, ["0", "0"], "{core}");
            assert_eq!(owner, 0, "dumpable");
        } else {
            assert_ne!(soft[0], "0", "{core}");
            assert_eq!(owner, me, "not dumpable");
        }
    }
}

/// The pid file a restarted supervisor reads: written at start, removed on a clean stop.
#[cfg(unix)]
#[test]
fn pid_file_written_at_start_and_removed_on_stop() {
    let r = rig();
    let mut child = spawn(&r, &[]);
    let pid_path = aired_proc::pid_file_path(&r.runtime, "wtst", "fallback");
    let pid = child.0.id();
    let rec = wait_for(10, || aired_proc::read_pid_file(&pid_path).filter(|p| p.pid == pid));
    assert!(rec.is_some(), "no pid file naming {pid} at {}", pid_path.display());
    // SAFETY: signals our own running child.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) }, 0);
    let status = child.0.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert!(!pid_path.exists(), "the pid file outlived a clean stop");
}
