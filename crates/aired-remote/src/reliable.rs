//! Reliable control messages (`remote-link.md` section 7): numbered 1, 2, 3 … per session,
//! sent again every 200 ms until acknowledged, at most 32 outstanding, handed over in order
//! and once each.

use std::collections::VecDeque;

use crate::Micros;
use crate::control::write_message;

/// Unacknowledged messages are sent again this often.
pub(crate) const RETRY: Micros = 200_000;
/// At most this many may be outstanding; the receiver keeps this many that arrived early.
pub(crate) const WINDOW: usize = 32;
/// Messages waiting behind the window. More than this and the newest is refused: the other
/// end has not acknowledged anything for far longer than a session lives.
const MAX_WAITING: usize = 256;

struct Pending {
    number: u32,
    kind: u8,
    body: Vec<u8>,
    sent_at: Option<Micros>,
}

/// The sending half.
pub(crate) struct Outbox {
    next_number: u32,
    queue: VecDeque<Pending>,
}

impl Outbox {
    pub(crate) fn new() -> Outbox {
        Outbox { next_number: 1, queue: VecDeque::new() }
    }

    /// Queues a message and returns its number, or `None` if the queue is full.
    pub(crate) fn push(&mut self, kind: u8, body: Vec<u8>) -> Option<u32> {
        if self.queue.len() >= MAX_WAITING || self.next_number == u32::MAX {
            return None;
        }
        let number = self.next_number;
        self.next_number += 1;
        self.queue.push_back(Pending { number, kind, body, sent_at: None });
        Some(number)
    }

    /// The other end has every message up to `number`. An acknowledgement of something never
    /// sent is ignored.
    pub(crate) fn acknowledged(&mut self, number: u32) {
        if number >= self.next_number {
            return;
        }
        while self.queue.front().is_some_and(|p| p.number <= number) {
            self.queue.pop_front();
        }
    }

    /// Whether message `number` has been acknowledged.
    pub(crate) fn is_acknowledged(&self, number: u32) -> bool {
        number < self.next_number && self.queue.front().is_none_or(|p| p.number > number)
    }

    /// When something is next due to be sent (0 for "now"), if anything is outstanding.
    pub(crate) fn next_deadline(&self) -> Option<Micros> {
        self.queue.iter().take(WINDOW).map(|p| p.sent_at.map_or(0, |t| t.saturating_add(RETRY))).min()
    }

    /// Appends every outstanding message that is due and fits. Says whether any was added.
    pub(crate) fn write_due(&mut self, now: Micros, out: &mut Vec<u8>) -> bool {
        let mut any = false;
        for p in self.queue.iter_mut().take(WINDOW) {
            let due = p.sent_at.is_none_or(|t| now >= t.saturating_add(RETRY));
            if due && write_message(p.number, p.kind, &p.body, out) {
                p.sent_at = Some(now);
                any = true;
            }
        }
        any
    }
}

/// What became of an arriving reliable message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// It, and perhaps messages that had arrived early, can be handed over now, in order.
    Deliver(Vec<(u32, u8, Vec<u8>)>),
    /// Already handed over, or kept for later: nothing to hand over, but an
    /// acknowledgement is owed.
    Nothing,
    /// Further ahead than the window allows: dropped as if it never arrived.
    TooEarly,
}

/// The receiving half.
pub(crate) struct Inbox {
    delivered: u32,
    early: Vec<(u32, u8, Vec<u8>)>,
}

impl Inbox {
    pub(crate) fn new() -> Inbox {
        Inbox { delivered: 0, early: Vec::new() }
    }

    /// The acknowledgement to send: every message up to this number has arrived.
    pub(crate) fn ack(&self) -> u32 {
        self.delivered
    }

    pub(crate) fn receive(&mut self, number: u32, kind: u8, body: &[u8]) -> Arrival {
        if number <= self.delivered {
            return Arrival::Nothing;
        }
        if number - self.delivered > WINDOW as u32 {
            return Arrival::TooEarly;
        }
        // (`number > delivered`, so `delivered + 1` cannot overflow.)
        if number != self.delivered + 1 {
            if !self.early.iter().any(|m| m.0 == number) && self.early.len() < WINDOW {
                self.early.push((number, kind, body.to_vec()));
            }
            return Arrival::Nothing;
        }
        let mut ready = vec![(number, kind, body.to_vec())];
        self.delivered = number;
        while let Some(i) = self.early.iter().position(|m| Some(m.0) == self.delivered.checked_add(1)) {
            let message = self.early.swap_remove(i);
            self.delivered = message.0;
            ready.push(message);
        }
        self.early.retain(|m| m.0 > self.delivered);
        Arrival::Deliver(ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{ControlPacket, start_packet};

    fn numbers(out: &[u8]) -> Vec<u32> {
        ControlPacket::parse(out).unwrap().messages().map(|m| m.number).collect()
    }

    #[test]
    fn at_most_32_outstanding_and_a_retry_every_200_ms() {
        let mut outbox = Outbox::new();
        for i in 0..40u8 {
            assert_eq!(outbox.push(1, vec![i; 4]), Some(u32::from(i) + 1));
        }
        assert_eq!(outbox.next_deadline(), Some(0));
        let mut out = Vec::new();
        start_packet(0, &mut out);
        assert!(outbox.write_due(1_000, &mut out));
        assert_eq!(numbers(&out), (1..=32).collect::<Vec<u32>>(), "the 33rd waits");

        start_packet(0, &mut out);
        assert!(!outbox.write_due(1_000 + RETRY - 1, &mut out), "not yet");
        assert_eq!(outbox.next_deadline(), Some(1_000 + RETRY));
        assert!(outbox.write_due(1_000 + RETRY, &mut out));
        assert_eq!(numbers(&out), (1..=32).collect::<Vec<u32>>());

        outbox.acknowledged(30);
        assert!(outbox.is_acknowledged(30));
        assert!(!outbox.is_acknowledged(31));
        start_packet(0, &mut out);
        assert!(outbox.write_due(1_000 + RETRY + 1, &mut out));
        assert_eq!(numbers(&out), (33..=40).collect::<Vec<u32>>(), "the waiting ones go out; 31 and 32 are not due");

        outbox.acknowledged(1000); // never sent: ignored
        assert!(!outbox.is_acknowledged(31));
        outbox.acknowledged(40);
        assert_eq!(outbox.next_deadline(), None);
    }

    #[test]
    fn handed_over_in_order_and_once() {
        let mut inbox = Inbox::new();
        assert_eq!(inbox.receive(2, 1, b"b"), Arrival::Nothing);
        assert_eq!(inbox.receive(3, 1, b"c"), Arrival::Nothing);
        assert_eq!(inbox.receive(3, 1, b"c"), Arrival::Nothing);
        assert_eq!(inbox.ack(), 0);
        assert_eq!(
            inbox.receive(1, 1, b"a"),
            Arrival::Deliver(vec![(1, 1, b"a".to_vec()), (2, 1, b"b".to_vec()), (3, 1, b"c".to_vec())])
        );
        assert_eq!(inbox.ack(), 3);
        assert_eq!(inbox.receive(2, 1, b"b"), Arrival::Nothing, "a duplicate");
        assert_eq!(inbox.receive(3 + 33, 1, b"x"), Arrival::TooEarly);
        assert_eq!(inbox.receive(3 + 32, 1, b"y"), Arrival::Nothing, "the last one the window holds");
        assert_eq!(inbox.ack(), 3);
    }
}
