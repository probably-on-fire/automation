//! The store writer converts a file of any length in bounded memory. A counting global
//! allocator watches every allocation in the process (decoder, meters and all) while a
//! 30-minute file is converted.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use aired_media::{Shape, StoreReader, tone, write_store_file};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static LARGEST: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let now = LIVE.fetch_add(by, Relaxed) + by;
    PEAK.fetch_max(now, Relaxed);
    LARGEST.fetch_max(by, Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grew(l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            grew(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            LIVE.fetch_sub(l.size(), Relaxed);
            grew(new);
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// A WAV of `seconds` of one second of tone repeated, written without holding it whole.
fn write_long_wav(path: &std::path::Path, seconds: u32) {
    let shape = Shape { lead_silence_ms: 0, body_ms: 1000, fade_out_ms: 0, tail_silence_ms: 0, freq_hz: 440.0, level_dbfs: -12.0 };
    let one: Vec<u8> = tone(48_000, 2, shape).iter().flat_map(|s| ((s * 32768.0).round() as i16).to_le_bytes()).collect();
    let data = seconds * 48_000 * 4;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    f.write_all(b"RIFF").unwrap();
    f.write_all(&(36 + data).to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&48_000u32.to_le_bytes()).unwrap();
    f.write_all(&(48_000u32 * 4).to_le_bytes()).unwrap();
    f.write_all(&4u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data.to_le_bytes()).unwrap();
    for _ in 0..seconds {
        f.write_all(&one).unwrap();
    }
}

#[test]
fn thirty_minutes_converts_in_bounded_memory() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("long.wav");
    let dest = dir.path().join("out.wav");
    let seconds = 30 * 60;
    write_long_wav(&src, seconds);

    let baseline = LIVE.load(Relaxed);
    PEAK.store(baseline, Relaxed);
    LARGEST.store(0, Relaxed);
    let written = write_store_file(&src, &dest).unwrap();
    let peak_above = PEAK.load(Relaxed) - baseline;
    let largest = LARGEST.load(Relaxed);

    assert_eq!(written.frames, u64::from(seconds) * 48_000);
    assert_eq!(StoreReader::open(&dest).unwrap().frames(), written.frames);
    // A whole-file buffer would be 345 MB (i16) to 690 MB (f32).
    println!("peak live above baseline: {peak_above} bytes; largest single allocation: {largest} bytes");
    // Measured: about 12 MB live and a 7.7 MB largest block, the same for a 5-minute file: the
    // cue detector's fixed 10 s segue window of f64 energies. 32 MB / 16 MB is a bound that
    // length cannot grow past, and a hundredth of a whole-file buffer.
    assert!(peak_above < 32 << 20, "peak live bytes {peak_above}");
    assert!(largest < 16 << 20, "largest allocation {largest}");
}
