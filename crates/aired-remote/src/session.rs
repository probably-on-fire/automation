//! What both ends of an established session share: the keys, the counters and the replay
//! window (`remote-link.md` section 3), the reliable and unreliable control messages and
//! their timers (section 7), and the queue of datagrams waiting to be sent.

use std::collections::VecDeque;

use crate::control::{ControlPacket, Message, kind, start_packet, write_message};
use crate::noise::{TAG_LEN, Transport};
use crate::reliable::{Arrival, Inbox, Outbox};
use crate::replay::ReplayWindow;
use crate::wire::{CONTROL_MARK, HEADER_LEN, Header, MAX_PLAINTEXT, PacketType, STREAM_MIC, STREAM_RETURN};
use crate::{MAX_DATAGRAM, Micros, PeerAddr};

/// An end that has sent nothing for this long sends an empty control packet. The contract's
/// bound is 1 s; 300 ms is used, because the other end calls the connection "reconnecting"
/// after exactly 1 s of hearing nothing: a keep-alive sent at 1 s would arrive too late, and
/// at 500 ms a single lost one would do the same. At 300 ms three in a row must be lost.
pub(crate) const KEEP_ALIVE: Micros = 300_000;
/// A bare acknowledgement is owed within 50 ms; it is sent after this, to leave the caller's
/// timer some room.
pub(crate) const ACK_DELAY: Micros = 20_000;
/// No valid packet for this long ends the session.
pub(crate) const SESSION_TIMEOUT: Micros = 15_000_000;
/// `bye` is sent three times, this far apart.
pub(crate) const BYE_GAP: Micros = 50_000;

const MAX_UNRELIABLE: usize = 32;
const MAX_QUEUED_DATAGRAMS: usize = 512;

/// Datagrams waiting for `poll_transmit`, each with the time it may leave.
pub(crate) struct TxQueue {
    items: VecDeque<(Micros, PeerAddr, Vec<u8>)>,
}

impl TxQueue {
    pub(crate) fn new() -> TxQueue {
        TxQueue { items: VecDeque::new() }
    }

    /// Queues a datagram. When the queue is full (nobody is polling) the oldest is lost.
    pub(crate) fn push(&mut self, at: Micros, to: PeerAddr, datagram: Vec<u8>) {
        if datagram.is_empty() || datagram.len() > MAX_DATAGRAM {
            return;
        }
        if self.items.len() >= MAX_QUEUED_DATAGRAMS {
            self.items.pop_front();
        }
        self.items.push_back((at, to, datagram));
    }

    /// The first datagram that may leave by `now`, copied into `out`.
    pub(crate) fn pop(&mut self, now: Micros, out: &mut [u8; MAX_DATAGRAM]) -> Option<(PeerAddr, usize)> {
        let i = self.items.iter().position(|(at, _, _)| *at <= now)?;
        let (_, to, datagram) = self.items.remove(i)?;
        out[..datagram.len()].copy_from_slice(&datagram);
        Some((to, datagram.len()))
    }

    pub(crate) fn next_time(&self) -> Option<Micros> {
        self.items.iter().map(|(at, _, _)| *at).min()
    }
}

/// One established session, as either end holds it.
pub(crate) struct Session {
    /// The number this end chose: the other end puts it in the header of all it sends.
    pub(crate) local: u32,
    /// The number the other end chose: this end puts it in its headers.
    pub(crate) remote: u32,
    transport: Transport,
    send_counter: u64,
    replay: ReplayWindow,
    /// Where this end sends: the address the newest valid packet came from.
    pub(crate) addr: PeerAddr,
    pub(crate) outbox: Outbox,
    inbox: Inbox,
    unreliable: VecDeque<(u8, Vec<u8>)>,
    ack_due: Option<Micros>,
    /// When the last valid packet arrived.
    pub(crate) last_rx: Micros,
    last_tx: Micros,
}

impl Session {
    pub(crate) fn new(local: u32, remote: u32, transport: Transport, addr: PeerAddr, now: Micros) -> Session {
        Session {
            local,
            remote,
            transport,
            send_counter: 0,
            replay: ReplayWindow::new(),
            addr,
            outbox: Outbox::new(),
            inbox: Inbox::new(),
            unreliable: VecDeque::new(),
            ack_due: None,
            last_rx: now,
            last_tx: now,
        }
    }

    /// Checks an arriving type 3 or 4 datagram and decrypts it into `plain`. `None`, and no
    /// change to anything, unless the counter is new, the tag is good and the first plaintext
    /// byte agrees with the header's type. (A copy of a packet with its type byte changed
    /// therefore does not spend the counter: the real packet is still accepted after it.)
    pub(crate) fn open(
        &mut self,
        header: &Header,
        sealed: &[u8],
        from: PeerAddr,
        now: Micros,
        plain: &mut [u8; MAX_PLAINTEXT],
    ) -> Option<usize> {
        if sealed.len() < TAG_LEN + 1 || sealed.len() > MAX_PLAINTEXT + TAG_LEN {
            return None;
        }
        if !self.replay.would_accept(header.counter) {
            return None;
        }
        let n = self.transport.open(header.counter, sealed, plain)?;
        let agrees = match header.packet_type {
            PacketType::Audio => n > 0 && (plain[0] == STREAM_MIC || plain[0] == STREAM_RETURN),
            PacketType::Control => n > 0 && plain[0] == CONTROL_MARK,
            _ => false,
        };
        if !agrees {
            return None;
        }
        let newest = self.replay.is_newest(header.counter);
        self.replay.accept(header.counter);
        if newest {
            self.addr = from;
        }
        self.last_rx = now;
        Some(n)
    }

    /// Encrypts one plaintext into a datagram and queues it to leave at `at`.
    fn seal(&mut self, packet_type: PacketType, plain: &[u8], at: Micros, tx: &mut TxQueue) -> bool {
        if plain.len() > MAX_PLAINTEXT || self.send_counter == u64::MAX {
            return false;
        }
        let mut datagram = vec![0u8; HEADER_LEN + plain.len() + TAG_LEN];
        let header = Header { packet_type, session: self.remote, counter: self.send_counter };
        if header.write(&mut datagram).is_err() {
            return false;
        }
        match self.transport.seal(self.send_counter, plain, &mut datagram[HEADER_LEN..]) {
            Some(n) => datagram.truncate(HEADER_LEN + n),
            None => return false,
        }
        // The counter is the nonce: it is spent whether or not the datagram ever leaves.
        self.send_counter += 1;
        tx.push(at, self.addr, datagram);
        true
    }

    /// Sends one audio plaintext now.
    pub(crate) fn send_audio(&mut self, plain: &[u8], now: Micros, tx: &mut TxQueue) {
        if self.seal(PacketType::Audio, plain, now, tx) {
            self.last_tx = now;
        }
    }

    /// Queues a reliable message; its number, or 0 if it could not be queued.
    pub(crate) fn send_reliable(&mut self, message: &Message) -> u32 {
        match message.body() {
            Ok(body) if body.len() <= crate::control::MAX_BODY => self.outbox.push(message.kind(), body).unwrap_or(0),
            _ => 0,
        }
    }

    /// Queues an unreliable message. For the kinds where only the newest counts, it replaces
    /// one of the same kind still waiting.
    pub(crate) fn send_unreliable(&mut self, message: &Message) {
        let Ok(body) = message.body() else { return };
        if body.len() > crate::control::MAX_BODY {
            return;
        }
        let k = message.kind();
        if matches!(k, kind::QUALITY | kind::SET_STEP | kind::DIGEST) {
            self.unreliable.retain(|(other, _)| *other != k);
        }
        if self.unreliable.len() >= MAX_UNRELIABLE {
            self.unreliable.pop_front();
        }
        self.unreliable.push_back((k, body));
    }

    /// Takes in a control plaintext: the acknowledgement, then every message that can be
    /// handed over now, in order, each with its number (0 for unreliable ones). A packet with
    /// a length that runs past its end is ignored whole.
    pub(crate) fn receive_control(&mut self, plain: &[u8], now: Micros) -> Vec<(u32, Message)> {
        let mut out = Vec::new();
        let Ok(packet) = ControlPacket::parse(plain) else { return out };
        self.outbox.acknowledged(packet.ack);
        for raw in packet.messages() {
            if raw.number == 0 {
                if let Ok(Some(message)) = Message::parse(raw.kind, raw.body) {
                    if !message.is_reliable() {
                        out.push((0, message));
                    }
                }
                continue;
            }
            match self.inbox.receive(raw.number, raw.kind, raw.body) {
                Arrival::Deliver(ready) => {
                    self.owe_ack(now);
                    for (number, k, body) in ready {
                        // An unknown kind, or a body that makes no sense, is skipped but
                        // still acknowledged: that is how the protocol grows.
                        if let Ok(Some(message)) = Message::parse(k, &body) {
                            out.push((number, message));
                        }
                    }
                }
                Arrival::Nothing => self.owe_ack(now),
                Arrival::TooEarly => {}
            }
        }
        out
    }

    fn owe_ack(&mut self, now: Micros) {
        let due = now.saturating_add(ACK_DELAY);
        self.ack_due = Some(self.ack_due.map_or(due, |d| d.min(due)));
    }

    /// Sends whatever control traffic is due: unreliable messages, reliable messages never
    /// sent or due again, an acknowledgement that is owed, the keep-alive.
    pub(crate) fn flush(&mut self, now: Micros, tx: &mut TxQueue) {
        let mut plain = Vec::with_capacity(256);
        // Each pass sends one packet; a few passes cover messages that did not fit in one.
        for _ in 0..8 {
            let wanted = !self.unreliable.is_empty()
                || self.outbox.next_deadline().is_some_and(|d| d <= now)
                || self.ack_due.is_some_and(|d| d <= now)
                || now.saturating_sub(self.last_tx) >= KEEP_ALIVE;
            if !wanted {
                break;
            }
            start_packet(self.inbox.ack(), &mut plain);
            self.outbox.write_due(now, &mut plain);
            while let Some((k, body)) = self.unreliable.front() {
                if write_message(0, *k, body, &mut plain) {
                    self.unreliable.pop_front();
                } else if plain.len() == crate::control::CONTROL_HEADER_LEN {
                    // It would not fit even alone: it can never be sent.
                    self.unreliable.pop_front();
                } else {
                    break;
                }
            }
            if !self.seal(PacketType::Control, &plain, now, tx) {
                break;
            }
            self.last_tx = now;
            self.ack_due = None;
        }
    }

    /// When [`Session::flush`] next has something to do.
    pub(crate) fn next_deadline(&self) -> Micros {
        let mut at = self.last_tx.saturating_add(KEEP_ALIVE);
        if !self.unreliable.is_empty() {
            at = 0;
        }
        if let Some(d) = self.outbox.next_deadline() {
            at = at.min(d);
        }
        if let Some(d) = self.ack_due {
            at = at.min(d);
        }
        at
    }

    /// Says goodbye: three control packets carrying `bye`, 50 ms apart. They are sealed now,
    /// so the session can be forgotten at once.
    pub(crate) fn send_bye(&mut self, why: u8, now: Micros, tx: &mut TxQueue) {
        let Ok(body) = (Message::Bye { why }).body() else { return };
        let mut plain = Vec::with_capacity(32);
        for i in 0..3 {
            start_packet(self.inbox.ack(), &mut plain);
            write_message(0, kind::BYE, &body, &mut plain);
            self.seal(PacketType::Control, &plain, now.saturating_add(i * BYE_GAP), tx);
        }
        self.last_tx = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::noise;

    fn pair() -> (Session, Session) {
        let station_key = [3u8; 32];
        let mut m1 = [0u8; 200];
        let (initiator, n1) =
            noise::initiate(&[9u8; 32], &noise::public_key(&station_key), &[4u8; 32], b"hi", &mut m1).unwrap();
        let mut payload = [0u8; 200];
        let (responder, _) = noise::respond(&station_key, &[5u8; 32], &m1[..n1], &mut payload).unwrap();
        let mut m2 = [0u8; 200];
        let (station, n2, _) = responder.finish(b"yo", &mut m2).unwrap();
        let (phone, _, _) = initiator.finish(&m2[..n2], &mut payload).unwrap();
        let addr = PeerAddr { ip: [0; 16], port: 1, v6: false };
        (Session::new(1, 2, phone, addr, 0), Session::new(2, 1, station, addr, 0))
    }

    /// A numbered message of a kind this version does not know is skipped, and acknowledged
    /// like any other: that is how the protocol grows (section 7).
    #[test]
    fn an_unknown_numbered_kind_is_skipped_and_acknowledged() {
        let (mut phone, mut station) = pair();
        let mut tx = TxQueue::new();
        assert_eq!(phone.outbox.push(200, vec![1, 2, 3]), Some(1));
        let second = phone.send_reliable(&Message::LeaveAir { why: 0 });
        assert_eq!(second, 2);
        phone.flush(0, &mut tx);
        let mut datagram = [0u8; MAX_DATAGRAM];
        let (_, n) = tx.pop(0, &mut datagram).unwrap();
        let (header, sealed) = Header::parse(&datagram[..n]).unwrap();
        let mut plain = [0u8; MAX_PLAINTEXT];
        let len = station.open(&header, sealed, phone.addr, 0, &mut plain).unwrap();
        let got = station.receive_control(&plain[..len], 0);
        assert_eq!(got, vec![(2, Message::LeaveAir { why: 0 })], "the unknown one is not handed over");
        // The acknowledgement covers both.
        station.flush(ACK_DELAY, &mut tx);
        let (_, n) = tx.pop(ACK_DELAY, &mut datagram).unwrap();
        let (header, sealed) = Header::parse(&datagram[..n]).unwrap();
        let len = phone.open(&header, sealed, station.addr, ACK_DELAY, &mut plain).unwrap();
        assert!(phone.receive_control(&plain[..len], ACK_DELAY).is_empty());
        assert!(phone.outbox.is_acknowledged(1) && phone.outbox.is_acknowledged(2));
    }
}
