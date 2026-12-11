//! `Resampler::process` allocates nothing: it runs in the audio callback. A counting allocator
//! (this test binary only) counts the allocations made on this thread while it runs.

use aired_output::clock::Resampler;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: forwards to the system allocator; only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        // SAFETY: same contract as ours.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as ours.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        // SAFETY: same contract as ours.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn no_allocation_in_process() {
    let mut res = Resampler::new();
    let mut out = vec![0.0f32; 4096 * 2];
    let mut n = 0u32;
    let mut pull = |buf: &mut [f32]| {
        for s in buf.iter_mut() {
            n = n.wrapping_add(1);
            *s = (n % 97) as f32 / 100.0;
        }
    };
    let before = ALLOCS.with(Cell::get);
    for (i, ratio) in [1.0, 1.0005, 0.995, 1.0, f64::NAN, 1.005, 1.0].iter().cycle().take(200).enumerate() {
        let frames = [1usize, 256, 480, 1023, 2048, 4096][i % 6];
        res.process(*ratio, &mut out[..frames * 2], &mut pull);
    }
    res.reset();
    res.process(1.0, &mut out, &mut pull);
    let after = ALLOCS.with(Cell::get);
    assert_eq!(after - before, 0, "process allocated");
}
