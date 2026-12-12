//! The audio halves never allocate: `pull_block`, `push_return`, `push_mic` and `pull_return`
//! are called from the thread that mixes or captures, where a call into the allocator can
//! make sound stutter.
//!
//! This file is its own test program with one test, so its counting allocator sees only
//! what that test does. Allocations are counted only on the thread that asks, and only
//! while it asks.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use aired_remote::{AirState, PhoneEvent};
use common::{MS, SECOND, World, config, tone};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
}

fn note() {
    // `try_with`: the allocator is also called while a thread is being torn down.
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

// SAFETY: every call is passed straight to the system allocator; the counting on the side
// touches only an atomic and a thread-local flag.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note();
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Runs `f` and gives back how many times it allocated, freed or resized memory.
fn allocations_in(f: impl FnOnce()) -> u64 {
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    COUNTING.with(|c| c.set(true));
    f();
    COUNTING.with(|c| c.set(false));
    ALLOCATIONS.load(Ordering::Relaxed) - before
}

#[test]
fn the_audio_halves_never_allocate() {
    // The counter does count.
    assert!(allocations_in(|| drop(std::hint::black_box(vec![1u8; 100]))) >= 2);

    let mut w = World::new(200, config(5000), 2);
    w.connect_with_mic(0);
    let (id0, id1) = (w.phones[0].id, w.phones[1].id);
    w.station.set_air(id0, AirState::OnAir, 2, 0, 2, "You are on air.");
    w.run_for(SECOND);
    // The world's own audio tick stops; from here this test is the audio thread.
    w.phones[0].mic = false;
    w.phones[0].ret = false;
    w.run_for(100 * MS);

    let pcm = tone();
    let stereo: Vec<f32> = pcm.iter().flat_map(|s| [*s, -*s]).collect();
    let odd = vec![0.1f32; 777];
    let mut block = [0f32; 960];
    let mut back = vec![0f32; 480];
    let mut frames_out = 0u32;
    let mut sent_before = w.datagrams_to_station + w.datagrams_to_phone;

    // Five seconds of both directions, through the states the audio half can be in: talking,
    // muted, muted by the system, stereo input, odd-sized pushes, a phone that is not
    // connected, and a new session in the middle (which restarts the return feed's encoder).
    // (The rate steps other than the starting one are not reachable through the public
    // interface in this slice: nothing sends `set_step` yet.)
    for tick in 0..250u32 {
        match tick {
            50 => w.phones[0].phone.set_mute(true, false),
            70 => w.phones[0].phone.set_mute(false, false),
            80 => w.phones[0].phone.set_mute(true, true),
            90 => w.phones[0].phone.set_mute(false, true),
            100 => w.phones[0].phone.open_mic(true),
            150 => w.phones[0].phone.open_mic(false),
            160 => {
                // The app restarts its connection: a new session, the same audio halves.
                let station = w.paired_station();
                let now = w.now;
                w.phones[0].phone.connect(now, &station, &[]);
            }
            _ => {}
        }
        w.run_for(MS);
        let now = w.now;
        let n = allocations_in(|| {
            let audio = &mut w.phones[0].audio;
            if tick % 7 == 3 {
                // The same 20 ms in two uneven pieces.
                let _ = audio.push_mic(now, &odd);
                let _ = audio.push_mic(now, &odd[..183]);
            } else if (100..150).contains(&tick) {
                let _ = audio.push_mic(now, &stereo);
            } else if audio.push_mic(now, &pcm) {
                frames_out += 1;
            }
            audio.pull_return(now, &mut back);
            if w.station_audio.push_return(id0, now, &pcm) {
                frames_out += 1;
            }
            let info = w.station_audio.pull_block(id0, now, &mut block);
            std::hint::black_box(info);
            // A phone the station knows but that is not connected, and one it never heard of.
            let _ = w.station_audio.push_return(id1, now, &pcm);
            let _ = w.station_audio.pull_block(id1, now, &mut block);
            let _ = w.station_audio.pull_block(aired_remote::PhoneId([9; 8]), now, &mut block);
        });
        assert_eq!(n, 0, "the audio half allocated {n} time(s) at tick {tick}");
        // The other half's work (encrypting, sending, timers) is outside the count.
        w.run_for(19 * MS);
    }
    assert!(frames_out > 300, "audio really flowed: {frames_out} frames were handed over");
    let sent = w.datagrams_to_station + w.datagrams_to_phone - sent_before;
    assert!(sent > 400, "and went out as datagrams: {sent}");
    sent_before += sent;
    let mut info = w.station_audio.pull_block(id0, w.now, &mut block);
    assert!(info.since_last_playable_ms <= 40 && !info.muted, "{info:?}");

    // And what the audio half was told through the shared state did reach the station.
    w.phones[0].phone.set_mute(true, false);
    for _ in 0..5 {
        w.run_for(MS);
        let now = w.now;
        let n = allocations_in(|| {
            let _ = w.phones[0].audio.push_mic(now, &pcm);
        });
        assert_eq!(n, 0);
        w.run_for(19 * MS);
    }
    info = w.station_audio.pull_block(id0, w.now, &mut block);
    assert!(info.muted, "{info:?}");
    assert!(w.datagrams_to_station + w.datagrams_to_phone > sent_before);
    assert!(w.phones[0].events.iter().any(|(_, e)| matches!(e, PhoneEvent::Air { state: AirState::OnAir, .. })));
}
