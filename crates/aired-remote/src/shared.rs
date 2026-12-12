//! What the audio half and the control half of an end share: fixed-size state, made once
//! when the end is made, reached only through atomics. No lock, no allocation after
//! construction, on either side.
//!
//! The control half owns everything that needs a key or a decision: handshakes, the cipher,
//! the nonce counter, the drop rule. The audio half owns the codec. Between them travel
//! audio frames as plaintext (encoded, not yet encrypted) through a [`FrameRing`], and a
//! handful of numbers.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::Micros;
use crate::keys::PhoneId;
use crate::wire::MAX_PLAINTEXT;

/// Frames a ring holds: 160 ms of 20 ms frames. The control half empties it every time it is
/// called; if it is not called for that long the newest frames are lost, never the ring's order.
pub(crate) const RING_FRAMES: usize = 8;

struct FrameSlot {
    tag: UnsafeCell<u32>,
    len: UnsafeCell<usize>,
    data: UnsafeCell<[u8; MAX_PLAINTEXT]>,
}

/// A queue of audio plaintexts with exactly one producer and exactly one consumer, each on
/// its own thread. Fixed size; when it is full the frame being pushed is lost.
pub(crate) struct FrameRing {
    /// The next slot the consumer reads. Written only by the consumer.
    head: AtomicUsize,
    /// The next slot the producer writes. Written only by the producer.
    tail: AtomicUsize,
    slots: Box<[FrameSlot]>,
}

// SAFETY: a slot's cells are written only by the producer, and only while the slot lies
// outside `head..tail`; they are read only by the consumer, and only while the slot lies
// inside `head..tail`. `tail` is published (Release) after the write and `head` after the
// read, and each side reads the other's index with Acquire, so no slot is ever read and
// written at once. One producer and one consumer are guaranteed by the owners of the two
// handles: the audio half and the control half are each one object behind `&mut self`, and
// neither can be cloned.
unsafe impl Sync for FrameRing {}

impl FrameRing {
    pub(crate) fn new() -> FrameRing {
        let slots = (0..RING_FRAMES)
            .map(|_| FrameSlot {
                tag: UnsafeCell::new(0),
                len: UnsafeCell::new(0),
                data: UnsafeCell::new([0u8; MAX_PLAINTEXT]),
            })
            .collect();
        FrameRing { head: AtomicUsize::new(0), tail: AtomicUsize::new(0), slots }
    }

    /// Producer only. `false`: the ring is full (or the frame is too long) and the frame is lost.
    pub(crate) fn push(&self, tag: u32, frame: &[u8]) -> bool {
        if frame.is_empty() || frame.len() > MAX_PLAINTEXT {
            return false;
        }
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= RING_FRAMES {
            return false;
        }
        let slot = &self.slots[tail % RING_FRAMES];
        // SAFETY: see the `Sync` note: this slot is outside `head..tail`, so the consumer
        // does not touch it until `tail` is stored below.
        unsafe {
            *slot.tag.get() = tag;
            *slot.len.get() = frame.len();
            (&mut *slot.data.get())[..frame.len()].copy_from_slice(frame);
        }
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    /// Consumer only. The oldest frame, copied into `out`: its tag and its length.
    pub(crate) fn pop(&self, out: &mut [u8; MAX_PLAINTEXT]) -> Option<(u32, usize)> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let slot = &self.slots[head % RING_FRAMES];
        // SAFETY: see the `Sync` note: this slot is inside `head..tail`, so the producer
        // does not touch it until `head` is stored below.
        let (tag, len) = unsafe {
            let len = (*slot.len.get()).min(MAX_PLAINTEXT);
            out[..len].copy_from_slice(&(&*slot.data.get())[..len]);
            (*slot.tag.get(), len)
        };
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Some((tag, len))
    }

    /// Whether a frame waits (either side may ask).
    pub(crate) fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire) == self.tail.load(Ordering::Acquire)
    }
}

/// How many phones a station holds audio state for at once: connected ones, ones waiting to
/// be allowed, and grants handed back after a restart.
pub(crate) const PHONE_SLOTS: usize = 48;
/// "No frame has arrived."
pub(crate) const NEVER: u64 = u64::MAX;

/// One phone's shared state at the station.
pub(crate) struct PhoneSlot {
    /// 0: the slot is free. Otherwise it changes every time the slot is given to a phone or
    /// that phone starts a new session, so frames made for an earlier one can be told apart.
    pub(crate) epoch: AtomicU32,
    id: AtomicU64,
    /// The return feed is wanted: a session is up and the phone is not waiting to be allowed.
    pub(crate) return_on: AtomicBool,
    /// When the newest microphone frame arrived ([`NEVER`] if none has).
    pub(crate) last_frame_at: AtomicU64,
    pub(crate) last_flags: AtomicU8,
    pub(crate) last_peak: AtomicU8,
    /// Return-feed frames, audio half to control half.
    pub(crate) return_ring: FrameRing,
}

/// Everything a station's two halves share.
pub(crate) struct StationShared {
    pub(crate) slots: Box<[PhoneSlot]>,
    next_epoch: AtomicU32,
}

impl StationShared {
    pub(crate) fn new() -> StationShared {
        let slots = (0..PHONE_SLOTS)
            .map(|_| PhoneSlot {
                epoch: AtomicU32::new(0),
                id: AtomicU64::new(0),
                return_on: AtomicBool::new(false),
                last_frame_at: AtomicU64::new(NEVER),
                last_flags: AtomicU8::new(0),
                last_peak: AtomicU8::new(255),
                return_ring: FrameRing::new(),
            })
            .collect();
        StationShared { slots, next_epoch: AtomicU32::new(1) }
    }

    /// Control half: takes a free slot for `phone`.
    pub(crate) fn claim(&self, phone: PhoneId) -> Option<usize> {
        let i = self.slots.iter().position(|s| s.epoch.load(Ordering::Acquire) == 0)?;
        self.slots[i].id.store(u64::from_be_bytes(phone.0), Ordering::Release);
        self.renew(i);
        Some(i)
    }

    /// Control half: a new session (or a new owner) for slot `i`. What the audio half made
    /// for the one before is thrown away, here and by the tag check when the ring is emptied.
    pub(crate) fn renew(&self, i: usize) {
        let slot = &self.slots[i];
        slot.return_on.store(false, Ordering::Release);
        slot.last_frame_at.store(NEVER, Ordering::Release);
        slot.last_flags.store(0, Ordering::Release);
        slot.last_peak.store(255, Ordering::Release);
        let mut epoch = self.next_epoch.fetch_add(1, Ordering::Relaxed);
        if epoch == 0 {
            epoch = self.next_epoch.fetch_add(1, Ordering::Relaxed);
        }
        slot.epoch.store(epoch, Ordering::Release);
    }

    /// Control half: gives slot `i` back.
    pub(crate) fn release(&self, i: usize) {
        let slot = &self.slots[i];
        slot.return_on.store(false, Ordering::Release);
        slot.epoch.store(0, Ordering::Release);
    }

    /// Audio half: the slot that is `phone`'s now, and its epoch.
    pub(crate) fn find(&self, phone: PhoneId) -> Option<(usize, u32)> {
        let want = u64::from_be_bytes(phone.0);
        for (i, slot) in self.slots.iter().enumerate() {
            let epoch = slot.epoch.load(Ordering::Acquire);
            if epoch != 0
                && slot.id.load(Ordering::Acquire) == want
                && slot.epoch.load(Ordering::Acquire) == epoch
            {
                return Some((i, epoch));
            }
        }
        None
    }
}

/// What the phone's audio half does with the samples it is given.
pub(crate) mod mic_mode {
    /// Nothing is sent: the microphone is closed or there is no session.
    pub(crate) const CLOSED: u8 = 0;
    /// The audio as it is.
    pub(crate) const AUDIO: u8 = 1;
    /// Silence, flagged "muted by the talent".
    pub(crate) const MUTED: u8 = 2;
    /// Silence, flagged "muted by the phone's system".
    pub(crate) const SYSTEM_MUTED: u8 = 3;
    /// Frames flagged silence with no Opus packet: the phone took itself off air.
    pub(crate) const WITHHELD: u8 = 4;
}

/// Everything a phone's two halves share.
pub(crate) struct PhoneShared {
    /// One of [`mic_mode`].
    pub(crate) mode: AtomicU8,
    pub(crate) stereo: AtomicBool,
    /// The rate step in use.
    pub(crate) step: AtomicU8,
    /// Microphone frames, audio half to control half.
    pub(crate) mic_ring: FrameRing,
}

impl PhoneShared {
    pub(crate) fn new(step: u8) -> PhoneShared {
        PhoneShared {
            mode: AtomicU8::new(mic_mode::CLOSED),
            stereo: AtomicBool::new(false),
            step: AtomicU8::new(step),
            mic_ring: FrameRing::new(),
        }
    }
}

/// Milliseconds from `at` to `now`, for a figure a person reads.
pub(crate) fn ms_since(now: Micros, at: u64) -> u32 {
    if at == NEVER { u32::MAX } else { (now.saturating_sub(at) / 1000).min(u64::from(u32::MAX - 1)) as u32 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn frames_come_out_in_order_and_a_full_ring_loses_the_newest() {
        let ring = FrameRing::new();
        let mut out = [0u8; MAX_PLAINTEXT];
        assert!(ring.is_empty() && ring.pop(&mut out).is_none());
        for i in 0..RING_FRAMES {
            assert!(ring.push(i as u32, &[i as u8; 10]));
        }
        assert!(!ring.push(99, &[9; 10]), "full");
        assert!(!ring.push(1, &[]) && !ring.push(1, &[0; MAX_PLAINTEXT + 1]));
        for i in 0..RING_FRAMES {
            assert_eq!(ring.pop(&mut out), Some((i as u32, 10)));
            assert_eq!(out[..10], [i as u8; 10]);
        }
        assert!(ring.pop(&mut out).is_none());
        assert!(ring.push(7, &[7; MAX_PLAINTEXT]));
        assert_eq!(ring.pop(&mut out), Some((7, MAX_PLAINTEXT)));
    }

    /// One thread pushes numbered frames as fast as it can, another pops: every frame that
    /// comes out is whole, and they come out in rising order.
    #[test]
    fn one_producer_and_one_consumer_on_two_threads() {
        let ring = Arc::new(FrameRing::new());
        let producer = Arc::clone(&ring);
        const COUNT: u32 = 200_000;
        let thread = std::thread::spawn(move || {
            let mut frame = [0u8; 64];
            for n in 1..=COUNT {
                frame.fill(n as u8);
                frame[..4].copy_from_slice(&n.to_be_bytes());
                while !producer.push(n, &frame) {
                    std::thread::yield_now();
                }
            }
        });
        let mut out = [0u8; MAX_PLAINTEXT];
        let mut last = 0u32;
        while last < COUNT {
            if let Some((tag, len)) = ring.pop(&mut out) {
                assert_eq!(len, 64);
                assert_eq!(tag, last + 1, "in order, none twice");
                assert_eq!(out[..4], tag.to_be_bytes());
                assert!(out[4..64].iter().all(|b| *b == tag as u8), "a torn frame");
                last = tag;
            } else {
                std::thread::yield_now();
            }
        }
        thread.join().unwrap();
        assert!(ring.is_empty());
    }

    #[test]
    fn slots_are_claimed_found_renewed_and_released() {
        let shared = StationShared::new();
        let (a, b) = (PhoneId([1; 8]), PhoneId([2; 8]));
        assert!(shared.find(a).is_none());
        let i = shared.claim(a).unwrap();
        let j = shared.claim(b).unwrap();
        assert_ne!(i, j);
        let (found, epoch) = shared.find(a).unwrap();
        assert_eq!(found, i);
        shared.renew(i);
        let (_, newer) = shared.find(a).unwrap();
        assert_ne!(epoch, newer);
        shared.release(i);
        assert!(shared.find(a).is_none());
        assert_eq!(shared.find(b).unwrap().0, j);
        for n in 0..PHONE_SLOTS - 1 {
            assert!(shared.claim(PhoneId([n as u8 + 10; 8])).is_some());
        }
        assert!(shared.claim(PhoneId([255; 8])).is_none(), "all taken");
        assert_eq!(ms_since(5_000_000, NEVER), u32::MAX);
        assert_eq!(ms_since(5_000_000, 4_000_000), 1000);
    }
}
