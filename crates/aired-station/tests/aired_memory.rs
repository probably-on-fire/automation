//! The record reads the output's events file in bounded memory, however large the file is.
//! A counting global allocator watches every allocation in the process while a large events
//! file (a source flapping for hours among many other events) is opened.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use aired_ring::source_runs;
use aired_station::aired::SourceTail;

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let now = LIVE.fetch_add(by, Relaxed) + by;
    PEAK.fetch_max(now, Relaxed);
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

#[test]
fn a_large_events_file_is_read_in_bounded_memory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("output-main.events.jsonl");
    let old = dir.path().join("output-main.events.jsonl.1");
    // About 40 MB over the two files: 150 000 source changes (engine A and fallback taking
    // turns every 2 s), each followed by checkpoints and other events.
    let changes = 150_000u64;
    let start = 179_000_000_000u64;
    for (file, range) in [(&old, 0..changes / 2), (&path, changes / 2..changes)] {
        let mut f = BufWriter::new(std::fs::File::create(file).unwrap());
        for i in range {
            let block = start + i * 200;
            let source = if i % 2 == 0 { "a" } else { "fallback" };
            let first = if i == 0 { r#","start":true"# } else { "" };
            writeln!(f, r#"{{"wall_ns":{i},"kind":"source","block":{block},"source":"{source}"{first}}}"#).unwrap();
            writeln!(f, r#"{{"wall_ns":{i},"kind":"source_at","block":{},"source":"{source}"}}"#, block + 100).unwrap();
            writeln!(f, r#"{{"wall_ns":{i},"kind":"xruns","count":1,"detail":"the device asked for more than was ready, again"}}"#).unwrap();
            writeln!(f, r#"{{"wall_ns":{i},"kind":"source_at","block":{},"source":"{source}"}}"#, block + 150).unwrap();
        }
    }
    let size = std::fs::metadata(&old).unwrap().len() + std::fs::metadata(&path).unwrap().len();
    assert!(size > 30_000_000, "{size} bytes");
    // The runs a whole-file reading gives (streamed, so it does not count against the tail).
    let lines = [&old, &path].into_iter().flat_map(|p| BufReader::new(std::fs::File::open(p).unwrap()).lines().map(Result::unwrap));
    let all = source_runs(lines);
    assert_eq!(all.len() as u64, changes);
    // Keep the last thousand runs.
    let keep_from = start + (changes - 1_000) * 200 + 1;
    let want: Vec<_> = all.iter().copied().skip_while(|r| r.to_block < keep_from).collect();
    assert_eq!(want.len(), 1_000);
    drop(all);

    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    let tail = SourceTail::open(path.clone(), keep_from).unwrap();
    let runs = tail.runs();
    let peak = PEAK.load(Relaxed) - base;
    assert_eq!(runs, want);
    assert!(peak < 3 << 20, "peak {peak} bytes over {size} bytes of events");
}
