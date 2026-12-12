//! The handshake, pairing and the link's state machine, end to end: a `Station` and one or
//! more `Phone`s joined by a simulated network with a simulated clock (`common`). Nothing here
//! sleeps or opens a socket.

mod common;

use aired_remote::wire::{Header, PacketType, Probe};
use aired_remote::{
    AirState, ConnectionState, Identity, Invite, KnownDevice, LinkChange, MAX_DATAGRAM, PairedStation, PairingState,
    Phone, PhoneEvent, PhoneId, RequestState, Station, StationEvent, key_id,
};
use common::{Dir, MS, Rng, SECOND, WALL, World, addr, config, hex, key, tone, unhex};

fn air_links(events: &[&StationEvent]) -> Vec<LinkChange> {
    events.iter().filter_map(|e| if let StationEvent::AirLink { change, .. } = e { Some(*change) } else { None }).collect()
}

fn on_air(w: &mut World, i: usize) {
    let id = w.phones[i].id;
    w.station.set_air(id, AirState::OnAir, 2, 0, 2, "You are on air.");
    w.run_for(SECOND);
    assert!(
        w.phones[i].events.iter().any(|(_, e)| matches!(e, PhoneEvent::Air { state: AirState::OnAir, by_station: true, .. })),
        "{:?}",
        w.phones[i].events
    );
}

fn connection_states(events: &[&PhoneEvent]) -> Vec<ConnectionState> {
    events.iter().filter_map(|e| if let PhoneEvent::Connection { state, .. } = e { Some(*state) } else { None }).collect()
}

// ---- the vectors, through the public interface ---------------------------------------------

/// A random source that gives out a fixed script of bytes (then zeros).
fn scripted(bytes: Vec<u8>) -> Box<dyn FnMut(&mut [u8]) + Send> {
    let mut script = std::collections::VecDeque::from(bytes);
    Box::new(move |out| {
        for b in out {
            *b = script.pop_front().unwrap_or(0);
        }
    })
}

/// With the keys and "random" values of `remote-link.md` 14.1, a real `Phone` and a real
/// `Station` put V2, V3 and V4 on the wire byte for byte.
#[test]
fn the_cores_put_v2_v3_and_v4_on_the_wire() {
    const V2: &str = "010100000000000000000000000079a631eede1bf9c98f12032cdeadd0e7a079
398fc786b88cc846ec89af85a51a5a5d3ec50c63b0e0156101cf138f46d05427
ed87f592c2009bab26f178d726e3ff54b774db015b183445dd58f2a44ec98768
c18309d271567c63cd001b873c922bde535a0576ce022677c07f96fea4ee433d
42c3abbad57c6f58a076608bff168988edf838249c";
    const V3: &str = "0201112233440000000000000000675dd574ed7789310b3d2e7681f3790b466c
773b1521fecf36577958371ea52fd852721ab0f86f5a036b181bfbb24dcb341d
ea1cf4acc06baede11d6133be603b3c2";
    const V4: &str = "0401a1b2c3d400000000000000000d949eba1835197bf6edc189d48e35cbe7b2
eff68a4ba8a49417ff56474ee201";

    let station_identity = Identity::from_private(key(0x00));
    let station_key = station_identity.public();
    let phone_identity = Identity::from_private(key(0x20));
    let phone_key = phone_identity.public();
    let (station_addr, phone_addr) = (addr(1, 47001), addr(23, 50123));

    let mut phone_script = key(0x40).to_vec();
    phone_script.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]);
    let (mut phone, _phone_audio) = Phone::new(phone_identity, "Test phone".to_string(), scripted(phone_script));
    phone.set_route(true, false);
    phone.open_mic(false);
    phone.set_battery(Some(87));

    let mut station_script = key(0x60).to_vec();
    station_script.extend_from_slice(&[0xa1, 0xb2, 0xc3, 0xd4]);
    let (mut station, _station_audio) = Station::new(station_identity, config(5000), scripted(station_script));
    station.set_devices(vec![KnownDevice { key: phone_key, name: "Test phone".into(), revoked: false }]);

    let paired = PairedStation { id: "wxyz-fm".into(), name: "WXYZ-FM".into(), key: station_key, addresses: vec![station_addr] };
    let mut buf = [0u8; MAX_DATAGRAM];

    phone.connect(1000, &paired, &[]);
    let (to, n) = phone.poll_transmit(1000, &mut buf).expect("handshake-1");
    assert_eq!(to, station_addr);
    assert_eq!(hex(&buf[..n]), hex(&unhex(V2)), "V2");
    assert!(phone.poll_transmit(1000, &mut buf).is_none());

    station.handle_datagram(2000, WALL, phone_addr, &unhex(V2));
    let (to, n) = station.poll_transmit(2000, &mut buf).expect("handshake-2");
    assert_eq!(to, phone_addr);
    assert_eq!(hex(&buf[..n]), hex(&unhex(V3)), "V3");
    assert!(station.poll_event().is_none(), "half open: nothing has happened yet");

    phone.handle_datagram(3000, station_addr, &unhex(V3));
    let (to, n) = phone.poll_transmit(3000, &mut buf).expect("the first control packet");
    assert_eq!(to, station_addr);
    assert_eq!(hex(&buf[..n]), hex(&unhex(V4)), "V4");

    station.handle_datagram(4000, WALL, phone_addr, &unhex(V4));
    let id = PhoneId::of(&phone_key);
    assert_eq!(id.to_hex(), aired_remote::device_id(&phone_key));
    assert_eq!(
        station.poll_event(),
        Some(StationEvent::Connected { phone: id, name: "Test phone".into(), continues: false })
    );
    assert_eq!(
        station.poll_event(),
        Some(StationEvent::PhoneState {
            phone: id,
            mic_open: true,
            headphones: true,
            bluetooth_mic: false,
            interrupted: false,
            background: false,
            battery: Some(87),
        })
    );
    assert_eq!(phone.session_settings(), Some((5000, aired_remote::DelayMode::Balanced, 3)));
}

// ---- connect and live -----------------------------------------------------------------------

#[test]
fn connect_then_live_both_ways() {
    let mut w = World::new(1, config(5000), 1);
    let id = w.phones[0].id;
    let t0 = w.now;
    w.connect_with_mic(0);
    assert_eq!(
        connection_states(&w.phone_events_since(0, t0)),
        vec![ConnectionState::Connecting, ConnectionState::Direct]
    );
    let events = w.station_events_since(t0);
    assert!(matches!(events[0], StationEvent::Connected { phone, name, continues: false } if *phone == id && name == "Phone 0"));
    assert!(events.iter().any(|e| matches!(e, StationEvent::PhoneState { mic_open: true, headphones: true, .. })));

    w.run_for(3 * SECOND);
    let mut block = [1.0f32; 960];
    let info = w.station_audio.pull_block(id, w.now, &mut block);
    assert!(info.since_last_playable_ms <= 20, "{info:?}");
    assert_eq!(info.peak_db, -12.0);
    assert!(!info.muted && !info.silent_flag);
    assert!(block.iter().all(|s| *s == 0.0), "no decoded audio yet: silence, and playable says so");
    assert!(!info.playable);
    assert_eq!(w.station.stats(id).unwrap().addr, w.phones[0].addr);

    // Standby: no grant, so the drop rule has nothing to say whatever happens.
    assert!(air_links(&w.station_events_since(t0)).is_empty());

    on_air(&mut w, 0);
    let events = w.phone_events_since(0, t0);
    assert!(events.iter().any(|e| matches!(e,
        PhoneEvent::Air { state: AirState::OnAir, why: "operator", by_station: true, text, .. } if text == "You are on air.")));
    assert!(events.iter().any(|e| matches!(e, PhoneEvent::May { request_air: false, start_break: true, .. })));

    w.run_for(5 * SECOND);
    assert!(air_links(&w.station_events_since(t0)).is_empty(), "live: nothing to report");
    assert_eq!(connection_states(&w.phone_events_since(0, t0)).len(), 2, "and the phone never lost the station");

    // Mute acts in the phone at once; the frames keep coming and say why they are quiet.
    w.phones[0].phone.set_mute(true, false);
    w.run_for(100 * MS);
    let info = w.station_audio.pull_block(id, w.now, &mut block);
    assert!(info.muted && info.since_last_playable_ms <= 20 && info.peak_db == -12.0, "{info:?}");
    w.phones[0].phone.set_mute(false, false);
    w.phones[0].phone.set_mute(true, true);
    w.run_for(100 * MS);
    assert!(w.station_audio.pull_block(id, w.now, &mut block).muted);
    assert!(w.station_events_since(t0).iter().any(|e| matches!(e, StationEvent::PhoneState { interrupted: true, .. })));
    assert!(air_links(&w.station_events_since(t0)).is_empty(), "muted is quiet on purpose, not gone");
}

// ---- the drop rule (remote-link.md 9.4) ----------------------------------------------------

/// Stall at 400 ms ± 20 ms; a return inside the grace keeps the grant; past it the grant is
/// dropped for good and the phone stays in standby until told.
#[test]
fn stall_then_return_or_drop_by_the_table() {
    // (how long the phone's audio is gone, in ms; what the station reports)
    let table: &[(u64, &[&str])] = &[
        (300, &[]),
        (500, &["stalled", "returned"]),
        (1000, &["stalled", "returned"]),
        (4900, &["stalled", "returned"]),
        (5100, &["stalled", "dropped"]),
        (9000, &["stalled", "dropped"]),
    ];
    for (gap, expected) in table {
        let mut w = World::new(*gap, config(5000), 1);
        let id = w.phones[0].id;
        w.connect_with_mic(0);
        on_air(&mut w, 0);
        let t0 = w.now;
        let last = w.last_audio_at_station;
        assert!(t0 - last <= 20 * MS);
        // The phone's packets stop arriving. (The phone still hears the station.)
        w.net.blackout_to_station = true;
        w.run_for(gap * MS);
        w.net.blackout_to_station = false;
        w.run_for(3 * SECOND);

        let events = w.station_events_since(t0);
        let names: Vec<&str> = air_links(&events)
            .iter()
            .map(|c| match c {
                LinkChange::Stalled { .. } => "stalled",
                LinkChange::Returned => "returned",
                LinkChange::Dropped => "dropped",
            })
            .collect();
        assert_eq!(&names, expected, "gap {gap} ms");
        for (at, event) in w.station_events.iter().filter(|(t, _)| *t >= t0) {
            match event {
                StationEvent::AirLink { change: LinkChange::Stalled { grace_left_ms }, .. } => {
                    let after = (*at - last) / MS;
                    assert!((380..=420).contains(&after), "gap {gap}: stalled {after} ms after the last frame");
                    assert_eq!(*grace_left_ms, 4600);
                }
                StationEvent::AirLink { change: LinkChange::Dropped, .. } => {
                    assert_eq!((*at - last) / MS, 5000, "gap {gap}: dropped when the grace ran out");
                }
                _ => {}
            }
        }
        assert!(!events.iter().any(|e| matches!(e, StationEvent::Closed { .. })), "the session itself goes on");

        // The grant: alive after a return, gone for good after a drop.
        let t1 = w.now;
        w.net.blackout_to_station = true;
        w.run_for(600 * MS);
        w.net.blackout_to_station = false;
        w.run_for(SECOND);
        let again = air_links(&w.station_events_since(t1));
        if expected.contains(&"dropped") {
            assert!(again.is_empty(), "gap {gap}: standby, so another gap means nothing");
            // Until told: an operator puts the phone on air again and the rule is armed again.
            w.station.set_air(id, AirState::OnAir, 2, 0, 0, "");
            w.run_for(SECOND);
            let t2 = w.now;
            w.net.blackout_to_station = true;
            w.run_for(600 * MS);
            w.net.blackout_to_station = false;
            w.run_for(SECOND);
            assert_eq!(air_links(&w.station_events_since(t2)).len(), 2, "gap {gap}: stalled and returned again");
        } else {
            assert_eq!(again.len(), 2, "gap {gap}: the same grant stalls and returns again");
        }
    }
}

#[test]
fn with_a_grace_of_zero_the_stall_is_at_once_the_drop() {
    let mut w = World::new(3, config(0), 1);
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    assert_eq!(w.phones[0].phone.session_settings().unwrap().0, 0, "the welcome says grace 0");
    let (t0, last) = (w.now, w.last_audio_at_station);
    w.net.blackout_to_station = true;
    w.run_for(SECOND);
    w.net.blackout_to_station = false;
    w.run_for(3 * SECOND);
    let dropped: Vec<_> = w
        .station_events
        .iter()
        .filter(|(t, e)| *t >= t0 && matches!(e, StationEvent::AirLink { .. }))
        .collect();
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert!(matches!(dropped[0].1, StationEvent::AirLink { change: LinkChange::Dropped, .. }), "never Stalled");
    assert_eq!((dropped[0].0 - last) / MS, 400);
}

/// Drops every audio and control packet from the station, but lets handshakes through: the
/// phone hears nothing on its session, so after a second it makes a continuing handshake.
fn deaf_session(w: &mut World) {
    w.net.filter = Some(Box::new(|dir, data| dir == Dir::ToPhone && matches!(data[0], 3 | 4)));
}

#[test]
fn a_continuing_handshake_keeps_the_grant_and_a_fresh_one_never_does() {
    // Continuing, inside the grace: kept.
    let mut w = World::new(4, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    deaf_session(&mut w);
    w.run_for(2500 * MS);
    w.net.filter = None;
    w.run_for(SECOND);
    let events = w.station_events_since(t0);
    assert!(
        events.iter().any(|e| matches!(e, StationEvent::Connected { phone, continues: true, .. } if *phone == id)),
        "{events:?}"
    );
    assert!(!events.iter().any(|e| matches!(e, StationEvent::Connected { continues: false, .. })));
    assert!(events.iter().any(|e| matches!(e, StationEvent::Closed { why: 4, .. })), "the older session was replaced");
    assert!(air_links(&events).is_empty(), "the microphone never stopped arriving: no stall, no drop");
    let phone = w.phone_events_since(0, t0);
    assert!(connection_states(&phone).contains(&ConnectionState::Reconnecting));
    assert_eq!(connection_states(&phone).last(), Some(&ConnectionState::Direct));
    assert!(phone.iter().any(|e| matches!(e, PhoneEvent::Air { state: AirState::Stalled, by_station: false, .. })));
    assert!(!phone.iter().any(|e| matches!(e, PhoneEvent::Air { state: AirState::OffDropped, .. })));
    // The grant really is alive: a gap now stalls and returns.
    let t1 = w.now;
    w.net.blackout_to_station = true;
    w.run_for(600 * MS);
    w.net.blackout_to_station = false;
    w.run_for(SECOND);
    assert_eq!(air_links(&w.station_events_since(t1)).len(), 2);

    // Fresh (the app was restarted: a new core with the same key): never kept.
    let mut w = World::new(5, config(5000), 1);
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    w.restart_phone(0, 99);
    w.connect_with_mic(0);
    let events = w.station_events_since(t0);
    assert!(events.iter().any(|e| matches!(e, StationEvent::Connected { continues: false, .. })), "{events:?}");
    assert_eq!(air_links(&events), vec![LinkChange::Dropped], "dropped at once, with no stall first");
    let t1 = w.now;
    w.net.blackout_to_station = true;
    w.run_for(600 * MS);
    w.net.blackout_to_station = false;
    w.run_for(SECOND);
    assert!(air_links(&w.station_events_since(t1)).is_empty(), "standby until told");

    // With a grace of 0 a continuing handshake is never honoured.
    let mut w = World::new(6, config(0), 1);
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    deaf_session(&mut w);
    w.run_for(2500 * MS);
    let events = w.station_events_since(t0);
    assert!(events.iter().any(|e| matches!(e, StationEvent::Connected { continues: false, .. })), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, StationEvent::Connected { continues: true, .. })));
    assert!(air_links(&events).contains(&LinkChange::Dropped));
    assert!(!air_links(&events).iter().any(|c| matches!(c, LinkChange::Stalled { .. })), "never Stalled with grace 0");
}

#[test]
fn after_a_station_restart_the_grant_is_kept_only_if_it_was_handed_back() {
    for handed_back in [true, false] {
        let mut w = World::new(7, config(5000), 1);
        let id = w.phones[0].id;
        w.connect_with_mic(0);
        on_air(&mut w, 0);
        let t0 = w.now;
        w.restart_station(1234, config(5000), 1);
        if handed_back {
            // aired-live read its events file: this phone was on air 300 ms ago.
            assert!(w.station.restore_grant(id, w.now, 300));
        }
        w.run_for(4 * SECOND);
        let events = w.station_events_since(t0);
        assert!(
            events.iter().any(|e| matches!(e, StationEvent::Connected { continues, .. } if *continues == handed_back)),
            "handed back {handed_back}: {events:?}"
        );
        if handed_back {
            let links = air_links(&events);
            assert!(matches!(links[0], LinkChange::Stalled { grace_left_ms } if grace_left_ms <= 4700), "{links:?}");
            assert_eq!(links[1], LinkChange::Returned);
            assert_eq!(links.len(), 2);
        } else {
            assert!(air_links(&events).is_empty(), "no grant to keep, none to drop");
        }
    }
    // Handed back but the phone comes too late: dropped, and then not continued.
    let mut w = World::new(8, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    w.restart_station(1234, config(5000), 1);
    assert!(w.station.restore_grant(id, w.now, 4800));
    w.run_for(4 * SECOND);
    let events = w.station_events_since(t0);
    assert!(air_links(&events).contains(&LinkChange::Dropped), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, StationEvent::Connected { continues: false, .. })), "{events:?}");
    // A grace of 0, or a phone the station does not know: nothing to hand back.
    let mut w = World::new(9, config(0), 1);
    let id = w.phones[0].id;
    assert!(!w.station.restore_grant(id, w.now, 0));
    let mut w = World::new(9, config(5000), 1);
    assert!(!w.station.restore_grant(PhoneId([9; 8]), w.now, 0));
}

/// The phone's own half of the rule: it goes by what it hears from the station.
#[test]
fn the_phone_takes_itself_off_air_when_it_cannot_hear_the_station() {
    let mut w = World::new(10, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    // One way only: the station still hears the phone perfectly.
    w.net.blackout_to_phone = true;
    w.run_for(4900 * MS);
    let mut block = [0f32; 960];
    assert!(!w.station_audio.pull_block(id, w.now, &mut block).silent_flag, "still sending its microphone");
    w.run_for(300 * MS);

    let timed: Vec<(u64, &PhoneEvent)> =
        w.phones[0].events.iter().filter(|(t, _)| *t >= t0).map(|(t, e)| ((*t - t0) / MS, e)).collect();
    let at = |want: &dyn Fn(&PhoneEvent) -> bool| timed.iter().find(|(_, e)| want(e)).map(|(t, _)| *t);
    let reconnecting = at(&|e| matches!(e, PhoneEvent::Connection { state: ConnectionState::Reconnecting, .. })).unwrap();
    assert!((980..=1020).contains(&reconnecting), "reconnecting after {reconnecting} ms");
    let stalled = timed
        .iter()
        .find_map(|(t, e)| match e {
            PhoneEvent::Air { state: AirState::Stalled, by_station: false, countdown_ms, text, .. } => {
                Some((*t, *countdown_ms, text.clone()))
            }
            _ => None,
        })
        .unwrap();
    assert!((980..=1020).contains(&stalled.0));
    assert!((3980..=4020).contains(&stalled.1), "what is left of the grace: {}", stalled.1);
    assert_eq!(stalled.2, "Connection trouble. You may not be on air.");
    let dropped = at(&|e| matches!(e, PhoneEvent::Air { state: AirState::OffDropped, by_station: false, .. })).unwrap();
    assert!((4980..=5020).contains(&dropped), "off after {dropped} ms");

    // From that moment its microphone is withheld, and the station is told to take it off.
    let info = w.station_audio.pull_block(id, w.now, &mut block);
    assert!(info.silent_flag && info.since_last_playable_ms <= 20, "{info:?}");
    let events = w.station_events_since(t0);
    assert!(events.iter().any(|e| matches!(e, StationEvent::LeaveAir { why: 2, .. })), "{events:?}");
    assert_eq!(air_links(&events), vec![LinkChange::Dropped], "the station heard frames all along: no stall first");
    // Its handshakes after that never say "I continue".
    assert!(!events.iter().any(|e| matches!(e, StationEvent::Connected { continues: true, .. })));

    // 15 s of nothing: the session is over.
    w.run_until(t0 + 15_100 * MS);
    let last = w.phones[0].events.last().unwrap();
    assert!(
        matches!(&last.1, PhoneEvent::Connection { state: ConnectionState::Failed, why: "no_answer", .. }),
        "{last:?}"
    );
    assert!((14_980..=15_020).contains(&((last.0 - t0) / MS)));
    assert!(w.phones[0].phone.next_timeout().is_none_or(|t| t > w.now), "nothing left to do");

    // The connection comes back before the grace is over: back to normal, nothing withheld.
    let mut w = World::new(11, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    w.net.blackout_to_phone = true;
    w.run_for(3 * SECOND);
    w.net.blackout_to_phone = false;
    w.run_for(SECOND);
    let phone = w.phone_events_since(0, t0);
    assert_eq!(connection_states(&phone).last(), Some(&ConnectionState::Direct));
    assert!(!phone.iter().any(|e| matches!(e, PhoneEvent::Air { state: AirState::OffDropped, .. })));
    assert!(!w.station_audio.pull_block(id, w.now, &mut block).silent_flag);
    assert!(!w.station_events_since(t0).iter().any(|e| matches!(e, StationEvent::LeaveAir { .. })));

    // With the station's grace at 0 the phone's own rule still waits a full second.
    let mut w = World::new(12, config(0), 1);
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    w.net.blackout_to_phone = true;
    w.run_for(2 * SECOND);
    let off = w.phones[0]
        .events
        .iter()
        .find(|(t, e)| *t >= t0 && matches!(e, PhoneEvent::Air { state: AirState::OffDropped, .. }))
        .map(|(t, _)| (*t - t0) / MS)
        .unwrap();
    assert!((980..=1020).contains(&off), "{off}");
}

// ---- a bad network -------------------------------------------------------------------------

/// 10 % loss, 5 % duplicates, up to 60 ms of jitter (so packets overtake each other): the
/// handshake completes, every reliable message arrives exactly once and in order, and a phone
/// on air is never stalled by it.
#[test]
fn a_lossy_reordering_duplicating_network() {
    for seed in 1..=6u64 {
        let mut w = World::new(seed, config(5000), 1);
        let id = w.phones[0].id;
        w.net.loss = 100;
        w.net.duplicate = 50;
        w.net.delay = 5 * MS;
        w.net.jitter = 60 * MS;
        w.connect(0);
        w.phones[0].phone.open_mic(false);
        w.phones[0].mic = true;
        w.phones[0].ret = true;
        w.run_for(6 * SECOND);
        let connected = w.station_events.iter().filter(|(_, e)| matches!(e, StationEvent::Connected { .. })).count();
        assert_eq!(connected, 1, "seed {seed}: {:?}", w.station_events);

        w.station.set_air(id, AirState::OnAir, 2, 1_000_000, 0, "start");
        for k in 0..40u32 {
            w.station.set_air(id, AirState::OnAir, 2, k, 0, &format!("message {k}"));
            w.station.notice(id, false, &format!("notice {k}"));
            let number = w.phones[0].phone.command(&format!(r#"{{"n":{k}}}"#));
            assert_ne!(number, 0);
            w.run_for(70 * MS);
        }
        w.run_for(3 * SECOND);

        let countdowns: Vec<u32> = w.phones[0]
            .events
            .iter()
            .filter_map(|(_, e)| match e {
                PhoneEvent::Air { countdown_ms, by_station: true, .. } if *countdown_ms < 1000 => Some(*countdown_ms),
                _ => None,
            })
            .collect();
        assert_eq!(countdowns, (0..40).collect::<Vec<u32>>(), "seed {seed}: once each, in order");
        let notices: Vec<String> = w.phones[0]
            .events
            .iter()
            .filter_map(|(_, e)| if let PhoneEvent::Notice { text, .. } = e { Some(text.clone()) } else { None })
            .collect();
        assert_eq!(notices, (0..40).map(|k| format!("notice {k}")).collect::<Vec<_>>(), "seed {seed}");
        let commands: Vec<(u32, String)> = w
            .station_events
            .iter()
            .filter_map(|(_, e)| if let StationEvent::Command { message, json, .. } = e { Some((*message, json.clone())) } else { None })
            .collect();
        assert_eq!(commands.len(), 40, "seed {seed}");
        for (k, (number, json)) in commands.iter().enumerate() {
            assert_eq!(json, &format!(r#"{{"n":{k}}}"#), "seed {seed}");
            if k > 0 {
                assert!(*number > commands[k - 1].0, "numbers rise");
            }
        }
        assert!(!w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Closed { .. })), "seed {seed}");
        assert!(air_links(&w.station_events_since(0)).is_empty(), "seed {seed}: on air and never stalled");
        assert!(
            !w.phones[0].events.iter().any(|(_, e)| matches!(e, PhoneEvent::Connection { state: ConnectionState::Reconnecting | ConnectionState::Failed, .. })),
            "seed {seed}"
        );
        assert!(w.datagrams_to_station > 300 && w.datagrams_to_phone > 300);
    }
}

// ---- pairing --------------------------------------------------------------------------------

fn invite_for(w: &World, secret: [u8; 16], expires: u64) -> Invite {
    Invite {
        station_id: "wxyz-fm".into(),
        station_name: "WXYZ-FM".into(),
        station_key: w.station_key,
        addresses: vec![w.station_addr],
        secret,
        expires_unix: expires,
    }
}

fn pairing_states(w: &World, i: usize) -> Vec<PairingState> {
    w.phones[i]
        .events
        .iter()
        .filter_map(|(_, e)| if let PhoneEvent::Pairing { state, .. } = e { Some(*state) } else { None })
        .collect()
}

#[test]
fn pairing_with_an_invite_and_a_person_who_allows_it() {
    let mut w = World::new(20, config(5000), 0);
    let sam = w.add_stranger(0x90, "Sam's phone");
    let id = w.phones[sam].id;
    let secret = [0x5a; 16];
    w.station.set_invites(vec![(secret, WALL + 600)]);
    // The invite travels as text (a QR code), as it does for real.
    let invite = Invite::parse(&invite_for(&w, secret, WALL + 600).to_text()).unwrap();
    let now = w.now;
    w.phones[sam].phone.pair(now, &invite);
    w.phones[sam].phone.open_mic(false);
    w.phones[sam].mic = true;
    w.run_for(3 * SECOND);

    let requests: Vec<_> = w.station_events.iter().filter(|(_, e)| matches!(e, StationEvent::PairRequest { .. })).collect();
    assert_eq!(requests.len(), 1, "asked once, however many times the handshake was sent");
    assert_eq!(
        requests[0].1,
        StationEvent::PairRequest { phone: id, key: w.phones[sam].key, name: "Sam's phone".into(), secret }
    );
    assert_eq!(pairing_states(&w, sam), vec![PairingState::Connecting, PairingState::Waiting]);
    // While waiting: control packets only. No audio, no requests, nothing but the wait.
    assert_eq!(w.station_events.len(), 1, "{:?}", w.station_events);
    assert_eq!(w.phones[sam].phone.request_air(false), 0);
    assert_eq!(w.phones[sam].phone.command("{}"), 0);
    let mut block = [0f32; 960];
    assert_eq!(w.station_audio.pull_block(id, w.now, &mut block).since_last_playable_ms, u32::MAX);
    w.station.set_air(id, AirState::OnAir, 0, 0, 0, "");
    w.run_for(SECOND);
    assert!(!w.phones[sam].events.iter().any(|(_, e)| matches!(e, PhoneEvent::Air { .. })), "not while waiting");
    assert!(air_links(&w.station_events_since(0)).is_empty());

    // Another phone with the same invite: it is good for one phone.
    let eve = w.add_stranger(0xb0, "Eve's phone");
    let now = w.now;
    w.phones[eve].phone.pair(now, &invite);
    w.run_for(SECOND);
    assert_eq!(pairing_states(&w, eve), vec![PairingState::Connecting, PairingState::Expired]);
    assert!(matches!(&w.phones[eve].events.last().unwrap().1,
        PhoneEvent::Pairing { text, .. } if text == "That code has expired. Ask for a new one."));
    assert!(w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Refused { status: 6, .. })));

    // A person at the station presses Allow.
    w.station.set_devices(vec![KnownDevice { key: w.phones[sam].key, name: "Sam's phone".into(), revoked: false }]);
    w.station.paired(id, 0);
    w.run_for(SECOND);
    assert!(w.station_events.iter().any(|(_, e)| matches!(e,
        StationEvent::Connected { phone, name, continues: false } if *phone == id && name == "Sam's phone")));
    assert_eq!(pairing_states(&w, sam), vec![PairingState::Connecting, PairingState::Waiting, PairingState::Paired]);
    assert_eq!(connection_states(&w.phone_events_since(sam, 0)), vec![ConnectionState::Direct]);
    // What the phone said about itself while it waited is told now, after `Connected`.
    assert!(matches!(w.station_events.last().unwrap().1, StationEvent::PhoneState { mic_open: true, .. }));
    // Now it is an ordinary session: audio arrives, and it may ask to go on air.
    assert!(w.station_audio.pull_block(id, w.now, &mut block).since_last_playable_ms <= 20);
    let number = w.phones[sam].phone.request_air(true);
    assert_ne!(number, 0);
    w.run_for(200 * MS);
    assert!(w.station_events.iter().any(|(_, e)| matches!(e,
        StationEvent::RequestAir { message, after_item: true, .. } if *message == number)));
    w.station.answer(id, number, 202, r#"{"asked":true,"expires_at":"2026-12-12T19:21:05-05:00","say":"Asked the studio."}"#);
    w.run_for(200 * MS);
    assert!(w.phones[sam].events.iter().any(|(_, e)| matches!(e,
        PhoneEvent::Request { state: RequestState::Asked, ms_left: 60_000, text } if text == "Asked the studio.")));
    w.station.answer(id, number + 100, 403, r#"{"error":"Only start_break may be sent from a phone."}"#);
    w.run_for(200 * MS);
    assert!(w.phones[sam].events.iter().any(|(_, e)| matches!(e,
        PhoneEvent::Notice { warning: true, text } if text == "Only start_break may be sent from a phone.")));

    // From then on the phone connects as a paired phone, with no invite.
    let now = w.now;
    w.phones[sam].phone.disconnect(now);
    w.run_for(300 * MS);
    assert!(w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Closed { why: 0, .. })));
    let t1 = w.now;
    w.connect(sam);
    w.run_for(SECOND);
    assert!(w.station_events_since(t1).iter().any(|e| matches!(e, StationEvent::Connected { .. })));
}

#[test]
fn pairing_that_does_not_work() {
    // A wrong secret, an expired invite, an invite of all zeros.
    for (secret, offered, expires, what) in [
        ([1u8; 16], [2u8; 16], WALL + 600, "wrong secret"),
        ([1u8; 16], [1u8; 16], WALL, "expired this second"),
        ([0u8; 16], [0u8; 16], WALL + 600, "an all-zero secret is never an invite"),
    ] {
        let mut w = World::new(21, config(5000), 0);
        let p = w.add_stranger(0x90, "Sam's phone");
        w.station.set_invites(vec![(secret, expires)]);
        let invite = invite_for(&w, offered, expires);
        let now = w.now;
        w.phones[p].phone.pair(now, &invite);
        w.run_for(SECOND);
        assert_eq!(pairing_states(&w, p), vec![PairingState::Connecting, PairingState::Expired], "{what}");
        assert_eq!(w.station_events.len(), 1, "{what}");
        assert!(matches!(w.station_events[0].1, StationEvent::Refused { status: 6, .. }), "{what}");
    }

    // A person says no.
    let mut w = World::new(22, config(5000), 0);
    let p = w.add_stranger(0x90, "Sam's phone");
    let id = w.phones[p].id;
    w.station.set_invites(vec![([3; 16], WALL + 600)]);
    let invite = invite_for(&w, [3; 16], WALL + 600);
    let now = w.now;
    w.phones[p].phone.pair(now, &invite);
    w.run_for(SECOND);
    w.station.paired(id, 1);
    w.run_for(4 * SECOND);
    assert_eq!(pairing_states(&w, p), vec![PairingState::Connecting, PairingState::Waiting, PairingState::Refused]);
    assert!(!w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Connected { .. })));
    assert!(w.station.stats(id).is_none(), "the session is gone");

    // Nobody answers for ten minutes.
    let mut w = World::new(23, config(5000), 0);
    let p = w.add_stranger(0x90, "Sam's phone");
    let id = w.phones[p].id;
    w.station.set_invites(vec![([3; 16], WALL + 600)]);
    let invite = invite_for(&w, [3; 16], WALL + 600);
    let (now, t0) = (w.now, w.now);
    w.phones[p].phone.pair(now, &invite);
    w.run_for(599 * SECOND);
    assert_eq!(pairing_states(&w, p), vec![PairingState::Connecting, PairingState::Waiting], "still waiting");
    w.run_for(3 * SECOND);
    let states = pairing_states(&w, p);
    assert!(matches!(states.last(), Some(PairingState::Expired | PairingState::Failed)), "{states:?}");
    let closed = w.station_events.iter().find(|(_, e)| matches!(e, StationEvent::Closed { .. })).unwrap();
    assert!((600..=601).contains(&((closed.0 - t0) / SECOND)));
    assert!(w.station.stats(id).is_none());

    // The station cannot be reached at all.
    let mut w = World::new(24, config(5000), 0);
    let p = w.add_stranger(0x90, "Sam's phone");
    w.net.blackout_to_station = true;
    let invite = invite_for(&w, [3; 16], WALL + 600);
    let (now, t0) = (w.now, w.now);
    w.phones[p].phone.pair(now, &invite);
    w.run_for(11 * SECOND);
    assert_eq!(pairing_states(&w, p), vec![PairingState::Connecting, PairingState::Failed]);
    assert_eq!((w.phones[p].events.last().unwrap().0 - t0) / SECOND, 10, "gives up after 10 s");
}

// ---- who is let in --------------------------------------------------------------------------

#[test]
fn every_refusal_has_its_status_and_its_sentence() {
    // Not paired.
    let mut w = World::new(30, config(5000), 0);
    let p = w.add_stranger(0x90, "A stranger");
    w.connect(p);
    w.run_for(SECOND);
    assert!(matches!(&w.phones[p].events.last().unwrap().1,
        PhoneEvent::Connection { state: ConnectionState::Failed, why: "not_paired", text } if text.contains("not paired")));
    assert!(matches!(w.station_events[0].1, StationEvent::Refused { status: 7, from } if from == w.phones[p].addr));
    assert_eq!(w.station_events.len(), 1);

    // Removed at the station.
    let mut w = World::new(31, config(5000), 1);
    let mut devices = w.devices(1);
    devices[0].revoked = true;
    w.station.set_devices(devices);
    w.connect(0);
    w.run_for(SECOND);
    assert!(matches!(&w.phones[0].events.last().unwrap().1, PhoneEvent::Connection { why: "removed", .. }));
    assert!(matches!(w.station_events[0].1, StationEvent::Refused { status: 2, .. }));

    // Phone remotes switched off.
    let mut cfg = config(5000);
    cfg.max_connected = 0;
    let mut w = World::new(32, cfg, 1);
    w.connect(0);
    w.run_for(SECOND);
    assert!(matches!(&w.phones[0].events.last().unwrap().1, PhoneEvent::Connection { why: "switched_off", .. }));
    assert!(matches!(w.station_events[0].1, StationEvent::Refused { status: 4, .. }));

    // Too many phones.
    let mut cfg = config(5000);
    cfg.max_connected = 2;
    let mut w = World::new(33, cfg, 3);
    w.connect_with_mic(0);
    w.connect_with_mic(1);
    w.connect(2);
    w.run_for(SECOND);
    assert!(matches!(&w.phones[2].events.last().unwrap().1, PhoneEvent::Connection { why: "too_many", .. }));
    assert!(w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Refused { status: 3, .. })));
    // A phone that is already connected may always connect again (it replaces itself).
    let now = w.now;
    w.restart_phone(0, 5);
    let station = w.paired_station();
    w.phones[0].phone.connect(now, &station, &[]);
    w.run_for(SECOND);
    assert_eq!(w.station_events.iter().filter(|(_, e)| matches!(e, StationEvent::Connected { .. })).count(), 3);
    // When one leaves, the third gets in.
    let now = w.now;
    w.phones[1].phone.disconnect(now);
    w.run_for(SECOND);
    let t1 = w.now;
    w.connect(2);
    w.run_for(SECOND);
    assert!(w.station_events_since(t1).iter().any(|e| matches!(e, StationEvent::Connected { .. })));
}

/// A handshake made with the wrong station key is unreadable: no answer of any kind, so a
/// stranger learns nothing, not even that something is listening.
#[test]
fn an_unreadable_handshake_gets_no_answer() {
    let mut w = World::new(34, config(5000), 1);
    let mut station = w.paired_station();
    station.key = Identity::from_private(key(0x70)).public();
    let (now, t0) = (w.now, w.now);
    w.phones[0].phone.connect(now, &station, &[addr(255, 47001)]);
    w.run_for(11 * SECOND);
    assert!(w.datagrams_to_station >= 10, "handshakes every second, then probes too");
    assert_eq!(w.datagrams_to_phone, 0, "not one datagram came back");
    assert!(w.station_events.is_empty());
    let last = w.phones[0].events.last().unwrap();
    assert!(matches!(&last.1, PhoneEvent::Connection { state: ConnectionState::Failed, why: "no_answer", .. }));
    assert_eq!((last.0 - t0) / SECOND, 10);
}

// ---- finding the station ---------------------------------------------------------------------

#[test]
fn a_station_whose_address_changed_is_found_by_a_probe() {
    let mut w = World::new(40, config(5000), 1);
    let id = w.phones[0].id;
    w.net.keep_sent = true;
    let mut station = w.paired_station();
    station.addresses = vec![addr(9, 47001)]; // where the station used to be
    let (now, t0) = (w.now, w.now);
    w.phones[0].phone.connect(now, &station, &[addr(255, 47001)]);
    w.run_for(4 * SECOND);
    let connected = w.station_events.iter().find(|(_, e)| matches!(e, StationEvent::Connected { .. })).unwrap();
    let after = (connected.0 - t0) / MS;
    assert!((2000..=2100).contains(&after), "found {after} ms after starting: probes begin at 2 s");
    assert_eq!(w.station.stats(id).unwrap().addr, w.phones[0].addr);
    // The probe and its reply are 50 bytes each, and the reply says where the phone was seen.
    let reply = w.net.sent.iter().find(|(_, dir, _, _, d)| *dir == Dir::ToPhone && d[0] == 5).unwrap();
    assert_eq!(reply.4.len(), 50);
    let probe = Probe::parse(&reply.4).unwrap();
    assert_eq!(probe.seen, Some(w.phones[0].addr));
    assert_eq!(probe.key_id, key_id(&w.station_key));
}

#[test]
fn probes_are_answered_only_for_this_station_and_at_most_ten_a_second() {
    let mut w = World::new(41, config(5000), 0);
    let mut out = [0u8; 50];
    let mine = Probe { token: 77, key_id: key_id(&w.station_key), seen: None };
    mine.write(&mut out).unwrap();
    for i in 0..30 {
        w.net.inject(w.now, addr(50 + i, 4000), w.station_addr, &out);
    }
    // For another station; a reply instead of a request; one byte too long.
    Probe { key_id: [7; 16], ..mine }.write(&mut out).unwrap();
    w.net.inject(w.now, addr(90, 4000), w.station_addr, &out);
    Probe { seen: Some(addr(1, 1)), ..mine }.write(&mut out).unwrap();
    w.net.inject(w.now, addr(91, 4000), w.station_addr, &out);
    mine.write(&mut out).unwrap();
    let mut long = out.to_vec();
    long.push(0);
    w.net.inject(w.now, addr(92, 4000), w.station_addr, &long);
    w.net.keep_sent = true;
    w.run_for(500 * MS);
    assert_eq!(w.net.sent.len(), 10, "ten answers in the second, the rest silence");
    assert!(w.net.sent.iter().all(|(_, _, _, to, d)| d.len() == 50 && to.ip[3] >= 50 && to.ip[3] < 80));
    assert!(w.station_events.is_empty());
    // The next second has its own ten.
    w.run_for(SECOND);
    for i in 0..3 {
        w.net.inject(w.now, addr(50 + i, 4000), w.station_addr, &out);
    }
    w.run_for(100 * MS);
    assert_eq!(w.net.sent.len(), 13);
}

// ---- hostile input ---------------------------------------------------------------------------

/// Records phone `i`'s handshake-1 without letting it reach the station.
fn record_handshake(w: &mut World, i: usize) -> Vec<u8> {
    let (kept, blocked) = (w.net.keep_sent, w.net.blackout_to_station);
    w.net.keep_sent = true;
    w.net.blackout_to_station = true;
    let from = w.net.sent.len();
    w.connect(i);
    w.run_for(50 * MS);
    let now = w.now;
    w.phones[i].phone.disconnect(now);
    w.run_for(200 * MS);
    let recorded = w.net.sent[from..].iter().find(|s| s.4[0] == 1).unwrap().4.clone();
    w.net.keep_sent = kept;
    w.net.blackout_to_station = blocked;
    w.phones[i].events.clear();
    recorded
}

fn handshake_answers(w: &World) -> usize {
    w.net.sent.iter().filter(|(_, dir, _, _, d)| *dir == Dir::ToPhone && d[0] == 2).count()
}

/// What a recording of a paired phone's handshake-1 can and cannot do when it is played
/// back: it is answered within fixed limits, never with more than it brought, and it opens
/// nothing.
#[test]
fn a_replayed_handshake_is_answered_within_limits_and_opens_nothing() {
    let mut w = World::new(50, config(5000), 2);
    let work = w.count_station_work(config(5000), 2);
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let recorded = record_handshake(&mut w, 1);
    w.run_for(6 * SECOND);
    w.net.keep_sent = true;
    w.net.sent.clear();
    let (t0, work0) = (w.now, work.load(std::sync::atomic::Ordering::Relaxed));

    // A hundred copies at once, each from another address: the station does the costly part
    // once and gives that one answer again to twenty more, and to no more than that.
    for i in 0..100 {
        w.net.inject(w.now, addr(120 + i, 6000), w.station_addr, &recorded);
    }
    w.run_for(200 * MS);
    assert_eq!(handshake_answers(&w), 21, "the answer, and twenty a second sent again");
    assert_eq!(work.load(std::sync::atomic::Ordering::Relaxed) - work0, 1, "one key agreement, not twenty");
    let first = w.net.sent.iter().find(|s| s.4[0] == 2).unwrap().4.clone();
    assert!(w.net.sent.iter().filter(|s| s.4[0] == 2).all(|s| s.4 == first), "the same answer every time");
    // One address, ten times in the next second: four.
    w.run_until(t0 + 1100 * MS);
    for port in 0..10 {
        w.net.inject(w.now, addr(119, 7000 + port), w.station_addr, &recorded);
    }
    w.run_for(200 * MS);
    assert_eq!(handshake_answers(&w), 25, "four a second from one address, whatever the port");
    // After 5 s the half-open session is forgotten; the recording then makes one again.
    w.run_until(t0 + 8 * SECOND);
    w.net.inject(w.now, addr(119, 6000), w.station_addr, &recorded);
    w.run_for(200 * MS);
    assert_eq!(handshake_answers(&w), 26);
    assert_eq!(work.load(std::sync::atomic::Ordering::Relaxed) - work0, 2);

    // None of it meant anything: nobody connected, nobody was closed, phone 0 is still on air.
    let events = w.station_events_since(t0);
    assert!(events.is_empty(), "{events:?}");
    assert!(air_links(&w.station_events_since(0)).is_empty());
    let mut block = [0f32; 960];
    let id = w.phones[0].id;
    assert!(w.station_audio.pull_block(id, w.now, &mut block).since_last_playable_ms <= 20);
    // And every answer was smaller than what provoked it.
    assert!(w.net.sent.iter().filter(|s| s.4[0] == 2).all(|s| s.4.len() < recorded.len()));
}

/// A stranger with no key sends handshake-1 packets that cannot be read, as fast as it
/// likes. The station does a bounded amount of work, the phone on air is not disturbed, and
/// (when the flood comes from one address) another phone still connects.
#[test]
fn a_flood_of_unreadable_handshakes_costs_a_bounded_amount() {
    let mut w = World::new(53, config(5000), 2);
    let work = w.count_station_work(config(5000), 2);
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let mut rng = Rng(0xF100D);
    let junk = |rng: &mut Rng| {
        let mut d = vec![0u8; 150];
        rng.fill(&mut d);
        d[..14].copy_from_slice(&[1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        d
    };

    // 20 000 in two seconds from two hundred addresses.
    let (t0, work0) = (w.now, work.load(std::sync::atomic::Ordering::Relaxed));
    for step in 0..100u64 {
        for n in 0..200u8 {
            let d = junk(&mut rng);
            w.net.inject(w.now, addr(n, 6000 + step as u16), w.station_addr, &d);
        }
        w.run_for(20 * MS);
    }
    let done = work.load(std::sync::atomic::Ordering::Relaxed) - work0;
    assert!(done <= 60, "{done} key agreements for 20 000 packets in 2 s: the budget is 20 a second");
    assert!(done >= 20, "{done}: the budget is used, not zero");
    assert!(w.station_events_since(t0).is_empty(), "{:?}", w.station_events_since(t0));
    assert!(air_links(&w.station_events_since(0)).is_empty(), "the phone on air never stalled");

    // The same from one address: 4 a second, and the rest of the budget is everyone else's.
    w.run_for(2 * SECOND);
    let (t1, work1) = (w.now, work.load(std::sync::atomic::Ordering::Relaxed));
    for step in 0..100u64 {
        for _ in 0..100 {
            let d = junk(&mut rng);
            w.net.inject(w.now, addr(66, 6000 + step as u16), w.station_addr, &d);
        }
        if step == 10 {
            w.connect_with_mic(1);
        } else {
            w.run_for(20 * MS);
        }
    }
    let done = work.load(std::sync::atomic::Ordering::Relaxed) - work1;
    assert!(done <= 4 * 4 + 2, "{done} key agreements: 4 a second for the flooding address, 1 for the phone");
    let connected: Vec<_> = w.station_events.iter().filter(|(t, e)| *t >= t1 && matches!(e, StationEvent::Connected { .. })).collect();
    assert_eq!(connected.len(), 1, "phone 1 got in during the flood");
    assert!((connected[0].0 - t1) / MS < 700);
    assert!(air_links(&w.station_events_since(0)).is_empty());
}

/// An attacker holds a recording of phone 1's handshake-1 and plays it back fifty times a
/// second from made-up addresses. One recording holds one place (phone 1's own), so another
/// phone connects as if nothing were going on; phone 0's live session is not touched, not
/// even by a recording of its own handshake; and phone 1 itself still gets in.
#[test]
fn a_real_phone_gets_in_while_a_recording_is_replayed() {
    let mut w = World::new(54, config(5000), 3);
    w.net.keep_sent = true;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let own = w.net.sent.iter().find(|s| s.4[0] == 1).unwrap().4.clone();
    w.net.keep_sent = false;
    let recorded = record_handshake(&mut w, 1);
    w.run_for(6 * SECOND);
    let t0 = w.now;
    let mut rng = Rng(0xA77);
    let step = |w: &mut World, rng: &mut Rng| {
        // 20 ms of the attack: one playback of each recording.
        let from = addr(100 + rng.below(100) as u8, 1024 + rng.below(60000) as u16);
        w.net.inject(w.now, from, w.station_addr, &recorded);
        w.net.inject(w.now, w.phones[0].addr, w.station_addr, &own);
        w.run_for(20 * MS);
    };
    for _ in 0..100 {
        step(&mut w, &mut rng);
    }
    // Phone 2 connects in the middle of it.
    w.connect(2);
    w.phones[2].phone.open_mic(false);
    w.phones[2].mic = true;
    let t1 = w.now;
    for _ in 0..100 {
        step(&mut w, &mut rng);
    }
    let id2 = w.phones[2].id;
    let at = w
        .station_events
        .iter()
        .find(|(_, e)| matches!(e, StationEvent::Connected { phone, .. } if *phone == id2))
        .map(|(t, _)| (*t - t1) / MS)
        .expect("phone 2 connected while the recording was replayed");
    assert!(at < 500, "phone 2 was in after {at} ms");
    // So does phone 1, whose own recording it is.
    w.connect(1);
    let t2 = w.now;
    for _ in 0..150 {
        step(&mut w, &mut rng);
    }
    let id1 = w.phones[1].id;
    let at = w
        .station_events
        .iter()
        .find(|(_, e)| matches!(e, StationEvent::Connected { phone, .. } if *phone == id1))
        .map(|(t, _)| (*t - t2) / MS)
        .expect("phone 1 connected while its own recording was replayed");
    assert!(at < 2500, "phone 1 was in after {at} ms");
    // Phone 0: on air all along, same session, never stalled, never closed.
    let id0 = w.phones[0].id;
    let about_0: Vec<_> = w
        .station_events
        .iter()
        .filter(|(t, e)| *t >= t0 && matches!(e, StationEvent::Closed { phone, .. } | StationEvent::AirLink { phone, .. } | StationEvent::Connected { phone, .. } if *phone == id0))
        .collect();
    assert!(about_0.is_empty(), "{about_0:?}");
    assert!(w.phone_events_since(0, t0).is_empty(), "{:?}", w.phone_events_since(0, t0));
    let mut block = [0f32; 960];
    assert!(w.station_audio.pull_block(id0, w.now, &mut block).since_last_playable_ms <= 20);
}

/// The device list is asked again at every step that lets a phone in. A phone that shook
/// hands and was then removed does not get the session it shook hands for.
#[test]
fn a_phone_removed_while_its_handshake_is_half_open_gets_no_session() {
    for how in ["revoked", "deleted", "closed"] {
        let mut w = World::new(55, config(5000), 1);
        let id = w.phones[0].id;
        // The handshake goes through; what the phone sends next is held back.
        w.net.keep_sent = true;
        w.net.filter = Some(Box::new(|dir, data| dir == Dir::ToStation && data[0] != 1));
        w.connect(0);
        w.phones[0].phone.open_mic(false);
        w.phones[0].mic = true;
        w.run_for(100 * MS);
        assert!(w.station_events.is_empty(), "half open: {:?}", w.station_events);
        assert!(matches!(&w.phones[0].events.last().unwrap().1, PhoneEvent::Connection { state: ConnectionState::Direct, .. }));
        let held: Vec<Vec<u8>> = w.net.sent.iter().filter(|s| s.1 == Dir::ToStation && s.4[0] != 1).map(|s| s.4.clone()).collect();
        assert!(held.iter().any(|d| d[0] == 4) && held.iter().any(|d| d[0] == 3));

        // The operator removes the phone (or ends its connection).
        match how {
            "revoked" => {
                let mut devices = w.devices(1);
                devices[0].revoked = true;
                w.station.set_devices(devices);
            }
            "deleted" => w.station.set_devices(Vec::new()),
            _ => w.station.close(id, 2),
        }
        // Now the phone's packets arrive: valid, under keys the station itself agreed to.
        w.net.filter = None;
        for d in &held {
            w.net.inject(w.now, w.phones[0].addr, w.station_addr, d);
        }
        w.run_for(300 * MS);
        assert!(w.station_events.is_empty(), "{how}: {:?}", w.station_events);
        assert!(w.station.stats(id).is_none(), "{how}: no session");
        if how == "closed" {
            // `close` ends what there was. The phone is still paired and may connect anew
            // (it will, a second after it last heard the station), never on the old handshake.
            continue;
        }
        w.run_for(2 * SECOND);
        assert!(
            !w.station_events.iter().any(|(_, e)| !matches!(e, StationEvent::Refused { .. })),
            "{how}: {:?}",
            w.station_events
        );
        assert!(w.station.stats(id).is_none(), "{how}: no session");
        let mut block = [0f32; 960];
        assert_eq!(w.station_audio.pull_block(id, w.now, &mut block).since_last_playable_ms, u32::MAX, "{how}");
    }

    // Removed between the handshake and the first packet with nothing held back by a test:
    // the same through the ordinary path, with the phone told why.
    let mut w = World::new(56, config(5000), 1);
    w.net.blackout_to_station = false;
    w.net.delay = 30 * MS;
    w.connect(0);
    w.run_for(45 * MS); // handshake-1 arrived at 30 ms; the answer is on its way
    let mut devices = w.devices(1);
    devices[0].revoked = true;
    w.station.set_devices(devices);
    w.run_for(2 * SECOND);
    assert!(!w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Connected { .. })), "{:?}", w.station_events);
    assert!(
        w.phones[0].events.iter().any(|(_, e)| matches!(e, PhoneEvent::Connection { state: ConnectionState::Failed, why: "removed", .. })),
        "{:?}",
        w.phones[0].events
    );
}

/// The same for a phone on air: removing it takes it off air at once, with the events in
/// the order that says so.
#[test]
fn removing_a_phone_on_air_takes_it_off_at_once() {
    let mut w = World::new(57, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    w.station.set_devices(Vec::new());
    assert_eq!(w.station.poll_event(), Some(StationEvent::AirLink { phone: id, change: LinkChange::Dropped }));
    assert_eq!(w.station.poll_event(), Some(StationEvent::Closed { phone: id, why: 3 }));
    w.run_for(SECOND);
    assert!(w.station.stats(id).is_none());
    assert!(w.station_events_since(t0).iter().all(|e| matches!(e, StationEvent::Refused { status: 7, .. })));
    // A grant handed back after a restart, for a phone that is then removed: dropped too.
    let mut w = World::new(58, config(5000), 1);
    let id = w.phones[0].id;
    assert!(w.station.restore_grant(id, w.now, 100));
    w.station.set_devices(Vec::new());
    w.run_for(3 * SECOND);
    let links = air_links(&w.station_events_since(0));
    assert!(links.contains(&LinkChange::Dropped), "{links:?}");
    assert!(!w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Connected { .. })));
}

/// Replays, damage and garbage change nothing at either end.
#[test]
fn replayed_damaged_and_random_datagrams_change_nothing() {
    let mut w = World::new(51, config(5000), 1);
    let id = w.phones[0].id;
    w.net.keep_sent = true;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    w.phones[0].phone.command(r#"{"command":"start_break"}"#);
    w.run_for(500 * MS);
    let recorded = std::mem::take(&mut w.net.sent);
    w.net.keep_sent = false;
    assert!(recorded.len() > 150);
    let station_before = w.station_events.len();
    let phone_before = w.phones[0].events.len();
    let attacker = addr(66, 6666);
    let mut rng = Rng(0xE71_1);

    // Everything that was ever sent, sent again: from the right address and from a wrong one.
    for (_, dir, from, to, data) in &recorded {
        let target = if *dir == Dir::ToStation { w.station_addr } else { *to };
        w.net.inject(w.now, *from, target, data);
        w.net.inject(w.now, attacker, target, data);
    }
    w.run_for(300 * MS);
    // Every recorded datagram with one bit changed, and cut short, and grown.
    for (k, (_, dir, from, to, data)) in recorded.iter().enumerate() {
        let target = if *dir == Dir::ToStation { w.station_addr } else { *to };
        let mut damaged = data.clone();
        let bit = rng.below(damaged.len() as u64 * 8) as usize;
        damaged[bit / 8] ^= 1 << (bit % 8);
        w.net.inject(w.now, *from, target, &damaged);
        w.net.inject(w.now, *from, target, &data[..rng.below(data.len() as u64) as usize]);
        let mut grown = data.clone();
        grown.resize(data.len() + 1 + rng.below(40) as usize, 0);
        w.net.inject(w.now, *from, target, &grown);
        if k % 16 == 0 {
            w.run_for(20 * MS);
        }
    }
    // Pure garbage, with and without a plausible header.
    for k in 0..4000u32 {
        let mut junk = vec![0u8; rng.below(1300) as usize];
        rng.fill(&mut junk);
        if k % 2 == 0 && junk.len() >= 14 {
            junk[0] = 1 + rng.below(6) as u8;
            junk[1] = 1;
        }
        let to = if k % 3 == 0 { w.phones[0].addr } else { w.station_addr };
        w.net.inject(w.now, attacker, to, &junk);
        if k % 200 == 0 {
            w.run_for(20 * MS);
        }
    }
    w.run_for(SECOND);

    // Nothing happened: no event at either end beyond what the live session itself produces
    // (none), the command was carried out once, the phone is where it was and still on air.
    let commands = w.station_events.iter().filter(|(_, e)| matches!(e, StationEvent::Command { .. })).count();
    assert_eq!(commands, 1);
    let new: Vec<_> = w.station_events[station_before..]
        .iter()
        .filter(|(_, e)| !matches!(e, StationEvent::Refused { .. }))
        .collect();
    assert!(new.is_empty(), "{new:?}");
    assert_eq!(w.phones[0].events.len(), phone_before, "{:?}", &w.phones[0].events[phone_before..]);
    assert_eq!(w.station.stats(id).unwrap().addr, w.phones[0].addr, "a replay never moves the session");
    // The session still works both ways.
    w.station.notice(id, false, "still here");
    let number = w.phones[0].phone.request_air(false);
    w.run_for(200 * MS);
    assert!(matches!(&w.phones[0].events.last().unwrap().1, PhoneEvent::Notice { text, .. } if text == "still here"));
    assert!(matches!(w.station_events.last().unwrap().1, StationEvent::RequestAir { message, .. } if message == number));
}

/// The clear header is protected though it is not encrypted (section 3): change any field of
/// a packet nobody has seen yet and it is dropped; the untouched packet is then still good.
#[test]
fn a_changed_header_fails() {
    let mut w = World::new(52, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    w.run_for(200 * MS);
    // Catch fresh packets from the phone before they arrive.
    w.net.keep_sent = true;
    w.net.blackout_to_station = true;
    w.phones[0].phone.command(r#"{"n":1}"#);
    w.run_for(100 * MS);
    let fresh: Vec<Vec<u8>> = w.net.sent.iter().filter(|(_, d, ..)| *d == Dir::ToStation).map(|s| s.4.clone()).collect();
    w.net.keep_sent = false;
    let audio = fresh.iter().find(|d| d[0] == 3).unwrap().clone();
    let control = fresh.iter().rev().find(|d| d[0] == 4).unwrap().clone();
    let before = w.station_events.len();
    let mut block = [0f32; 960];
    let quiet = w.station_audio.pull_block(id, w.now, &mut block).since_last_playable_ms;

    for original in [&audio, &control] {
        let (header, _) = Header::parse(original).unwrap();
        let mut variants: Vec<Vec<u8>> = Vec::new();
        // The type: audio as control and control as audio (the tag is good; the first
        // plaintext byte gives it away).
        let mut v = original.clone();
        v[0] = if header.packet_type == PacketType::Audio { 4 } else { 3 };
        variants.push(v);
        // The version, the session number, the counter.
        let mut v = original.clone();
        v[1] = 2;
        variants.push(v);
        let mut v = original.clone();
        v[5] ^= 1;
        variants.push(v);
        let mut v = original.clone();
        v[13] ^= 1;
        variants.push(v);
        let mut v = original.clone();
        v[6] ^= 0x80;
        variants.push(v);
        for v in variants {
            w.net.inject(w.now, w.phones[0].addr, w.station_addr, &v);
        }
    }
    w.run_for(50 * MS);
    assert_eq!(w.station_events.len(), before, "{:?}", &w.station_events[before..]);
    assert!(w.station_audio.pull_block(id, w.now, &mut block).since_last_playable_ms >= quiet + 50);

    // None of the damaged twins spent its packet's counter: the untouched packet is still
    // accepted afterwards, once.
    w.net.inject(w.now, w.phones[0].addr, w.station_addr, &audio);
    w.net.inject(w.now, w.phones[0].addr, w.station_addr, &audio);
    w.run_for(10 * MS);
    assert!(w.station_audio.pull_block(id, w.now, &mut block).since_last_playable_ms <= 10);
    for d in fresh.iter().filter(|d| d[0] == 4) {
        w.net.inject(w.now, w.phones[0].addr, w.station_addr, d);
        w.net.inject(w.now, w.phones[0].addr, w.station_addr, d);
    }
    w.run_for(10 * MS);
    let commands: Vec<_> = w.station_events[before..].iter().filter(|(_, e)| matches!(e, StationEvent::Command { .. })).collect();
    assert_eq!(commands.len(), 1, "the command the damaged copies did not spend, carried out once");
}

// ---- roaming ---------------------------------------------------------------------------------

#[test]
fn a_phone_that_changes_address_keeps_its_session() {
    let mut w = World::new(60, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    let old = w.phones[0].addr;
    let new = addr(77, 6001);
    w.phones[0].addr = new; // another access point
    w.run_for(SECOND);
    assert_eq!(w.station.stats(id).unwrap().addr, new, "the session moved to where the newest valid packet came from");
    assert!(w.station_events_since(t0).is_empty(), "no new handshake, no stall: {:?}", w.station_events_since(t0));
    assert_eq!(w.phones[0].events.iter().filter(|(t, _)| *t >= t0).count(), 0, "and the phone still hears the station");
    let _ = old;
}

// ---- timers ----------------------------------------------------------------------------------

#[test]
fn an_idle_session_stays_up_on_keep_alives_alone() {
    let mut w = World::new(70, config(5000), 1);
    w.net.keep_sent = true;
    w.connect(0);
    w.run_for(SECOND);
    let (t0, sent0) = (w.now, w.net.sent.len());
    w.run_for(30 * SECOND);
    assert!(!w.station_events_since(t0).iter().any(|e| matches!(e, StationEvent::Closed { .. })));
    assert!(w.phone_events_since(0, t0).is_empty(), "{:?}", w.phone_events_since(0, t0));
    // Nothing but small empty control packets, each end at least once a second.
    let sent = &w.net.sent[sent0..];
    for dir in [Dir::ToStation, Dir::ToPhone] {
        let times: Vec<u64> = sent.iter().filter(|s| s.1 == dir).map(|s| s.0).collect();
        assert!(times.len() >= 95 && times.len() <= 130, "{} keep-alives in 30 s", times.len());
        assert!(times.windows(2).all(|p| p[1] - p[0] <= SECOND), "never more than a second of silence");
    }
    assert!(sent.iter().all(|s| s.4[0] == 4 && s.4.len() == 14 + 5 + 16), "an empty control packet is 35 bytes");
}

#[test]
fn fifteen_seconds_of_nothing_ends_the_session_at_both_ends() {
    let mut w = World::new(71, config(5000), 1);
    let id = w.phones[0].id;
    w.connect(0);
    w.run_for(SECOND);
    let t0 = w.now;
    w.net.blackout_to_station = true;
    w.net.blackout_to_phone = true;
    w.run_for(16 * SECOND);
    let closed = w.station_events.iter().find(|(_, e)| matches!(e, StationEvent::Closed { .. })).unwrap();
    assert_eq!(closed.1, StationEvent::Closed { phone: id, why: 5 });
    let after = (closed.0 - t0) / MS;
    assert!((14_400..=15_100).contains(&after), "closed {after} ms after the blackout began");
    assert!(w.station.stats(id).is_none());
    let phone: Vec<(u64, ConnectionState)> = w.phones[0]
        .events
        .iter()
        .filter(|(t, _)| *t >= t0)
        .filter_map(|(t, e)| if let PhoneEvent::Connection { state, .. } = e { Some(((*t - t0) / MS, *state)) } else { None })
        .collect();
    assert_eq!(phone.len(), 2, "{phone:?}");
    assert_eq!(phone[0].1, ConnectionState::Reconnecting);
    assert!((300..=1010).contains(&phone[0].0));
    assert_eq!(phone[1].1, ConnectionState::Failed);
    assert!((14_400..=15_100).contains(&phone[1].0));
    // Not on air: no air events were made up.
    assert!(!w.phones[0].events.iter().any(|(t, e)| *t >= t0 && matches!(e, PhoneEvent::Air { .. })));
}

#[test]
fn goodbyes() {
    // The person disconnects while on air: bye, three times, 50 ms apart; a drop at once.
    let mut w = World::new(72, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    w.phones[0].mic = false;
    w.phones[0].ret = false;
    w.run_for(100 * MS);
    w.net.keep_sent = true;
    let (now, t0) = (w.now, w.now);
    w.phones[0].phone.disconnect(now);
    w.run_for(SECOND);
    let byes: Vec<u64> = w.net.sent.iter().filter(|s| s.1 == Dir::ToStation).map(|s| (s.0 - t0) / MS).collect();
    assert_eq!(byes, vec![0, 50, 100]);
    let events = w.station_events_since(t0);
    assert_eq!(
        events,
        vec![
            &StationEvent::AirLink { phone: id, change: LinkChange::Dropped },
            &StationEvent::Closed { phone: id, why: 0 }
        ]
    );
    assert_eq!((w.station_events.last().unwrap().0 - t0) / MS, 0, "at once, on the first of the three");
    assert!(matches!(&w.phones[0].events.last().unwrap().1,
        PhoneEvent::Connection { state: ConnectionState::Idle, why: "you", .. }));

    // The station's live audio shuts down.
    let mut w = World::new(73, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    w.station.close(id, 2);
    w.run_for(SECOND);
    let phone = w.phone_events_since(0, t0);
    assert!(matches!(phone[0], PhoneEvent::Air { state: AirState::OffDropped, by_station: false, .. }), "{phone:?}");
    assert!(matches!(phone[1], PhoneEvent::Connection { state: ConnectionState::Failed, why: "station_closed", .. }));
    assert!(w.station_events_since(t0).is_empty(), "the caller asked: no event back");
    assert!(w.station.stats(id).is_none());

    // The phone is removed at the station: told so, dropped, and refused when it tries again.
    let mut w = World::new(74, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    let mut devices = w.devices(1);
    devices[0].revoked = true;
    w.station.set_devices(devices);
    w.run_for(SECOND);
    assert_eq!(
        w.station_events_since(t0),
        vec![
            &StationEvent::AirLink { phone: id, change: LinkChange::Dropped },
            &StationEvent::Closed { phone: id, why: 3 }
        ]
    );
    assert!(matches!(w.phones[0].events.last().unwrap().1,
        PhoneEvent::Connection { state: ConnectionState::Failed, why: "removed", .. }));
    w.connect(0);
    w.run_for(SECOND);
    assert!(matches!(w.station_events.last().unwrap().1, StationEvent::Refused { status: 2, .. }));

    // The talent leaves the air (why 0): passed on, and the grant is the caller's to end. The
    // app going away (close_mic while on air is a leave first) is the same message.
    let mut w = World::new(75, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    let number = w.phones[0].phone.leave_air();
    w.run_for(100 * MS);
    assert_eq!(w.station_events_since(t0), vec![&StationEvent::LeaveAir { phone: id, message: number, why: 0 }]);
    w.station.set_air(id, AirState::Off, 1, 0, 1, "You are off air.");
    w.run_for(100 * MS);
    assert!(matches!(&w.phones[0].events.last().unwrap().1, PhoneEvent::May { request_air: true, start_break: false, .. }));
    let t1 = w.now;
    w.net.blackout_to_station = true;
    w.run_for(SECOND);
    assert!(air_links(&w.station_events_since(t1)).is_empty(), "off air: the rule is not armed");
}

// ---- nothing secret is ever printed ---------------------------------------------------------

#[test]
fn debug_output_and_events_hold_no_key() {
    let mut w = World::new(80, config(5000), 1);
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let mut text = format!("{:?} {:?}", w.station, w.phones[0].phone);
    text.push_str(&format!("{:?} {:?}", w.station_events, w.phones[0].events));
    let station_private = hex(&key(0x00));
    let phone_private = hex(&key(0x20));
    assert!(text.len() > 200);
    for secret in [&station_private[..16], &phone_private[..16]] {
        assert!(!text.contains(secret), "a private key in: {text}");
    }
    let decimal = |k: &[u8]| k[..6].iter().map(|b| b.to_string()).collect::<Vec<_>>().join(", ");
    assert!(!text.contains(&decimal(&key(0x00))) && !text.contains(&decimal(&key(0x20))), "{text}");
    let _ = tone();
}

// ---- a random source that is not the one given is never used ---------------------------------

/// Two worlds from the same seed behave the same, datagram for datagram: the cores take all
/// their randomness from the caller and all their time from the caller.
#[test]
fn the_same_seed_gives_the_same_datagrams() {
    let run = || {
        let mut w = World::new(90, config(5000), 1);
        w.net.keep_sent = true;
        w.connect_with_mic(0);
        on_air(&mut w, 0);
        w.net.loss = 50;
        w.net.duplicate = 50;
        w.net.jitter = 30 * MS;
        w.run_for(2 * SECOND);
        w.net.blackout_to_station = true;
        w.run_for(700 * MS);
        w.net.blackout_to_station = false;
        w.run_for(SECOND);
        (w.net.sent, w.station_events, w.phones.remove(0).events)
    };
    let (a, b) = (run(), run());
    assert_eq!(a.0.len(), b.0.len());
    assert!(a.0.iter().zip(&b.0).all(|(x, y)| x.0 == y.0 && x.4 == y.4));
    assert_eq!(a.1, b.1);
    assert_eq!(a.2, b.2);
}

// ---- "leave air" is never lost (fix round 1) ------------------------------------------------

/// The talent presses leave while the phone is finding its way back to the station. Whatever
/// the network does next, the station ends up told to take the phone off, and never keeps
/// the grant on the strength of a handshake made before the press.
/// The session numbers in use right now (both directions), read off the wire.
fn session_numbers(w: &mut World) -> Vec<[u8; 4]> {
    let kept = w.net.keep_sent;
    w.net.keep_sent = true;
    let from = w.net.sent.len();
    w.run_for(100 * MS);
    let mut numbers: Vec<[u8; 4]> =
        w.net.sent[from..].iter().filter(|s| matches!(s.4[0], 3 | 4)).map(|s| [s.4[2], s.4[3], s.4[4], s.4[5]]).collect();
    numbers.sort_unstable();
    numbers.dedup();
    w.net.keep_sent = kept;
    assert_eq!(numbers.len(), 2);
    numbers
}

/// The network works again, but nothing of the sessions in `old` ever arrives: what happens
/// next can only happen on a new session.
fn only_new_sessions(w: &mut World, old: Vec<[u8; 4]>) {
    w.net.blackout_to_phone = false;
    w.net.blackout_to_station = false;
    w.net.filter = Some(Box::new(move |_, d| matches!(d[0], 3 | 4) && old.iter().any(|n| n[..] == d[2..6])));
}

#[test]
fn leave_air_pressed_during_a_reconnect_takes_the_talent_off() {
    // (a) The station hears the phone; the phone hears nothing. After a second the phone has
    // a handshake on its way that says "I continue". Then the talent presses leave.
    let mut w = World::new(100, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let t0 = w.now;
    w.net.blackout_to_phone = true;
    w.run_for(1200 * MS);
    assert!(connection_states(&w.phone_events_since(0, t0)).contains(&ConnectionState::Reconnecting));
    assert!(w.station_events_since(t0).iter().all(|e| matches!(e, StationEvent::AirLink { .. })), "nothing opened yet");
    let number = w.phones[0].phone.leave_air();
    assert_ne!(number, 0);
    w.run_for(1500 * MS);
    // Handshake answers get through again; the old session stays unheard, so the phone goes
    // on to the new one.
    w.net.blackout_to_phone = false;
    deaf_session(&mut w);
    w.run_for(1500 * MS);
    let events = w.station_events_since(t0);
    assert!(events.iter().any(|e| matches!(e, StationEvent::LeaveAir { phone, why: 0, .. } if *phone == id)), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, StationEvent::Connected { continues: false, .. })), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, StationEvent::Connected { continues: true, .. })), "{events:?}");

    // (b) Worse: nothing gets through either way, so the leave can only arrive on the new
    // session. It does, and the new session did not keep the grant.
    let mut w = World::new(101, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let old = session_numbers(&mut w);
    let t0 = w.now;
    w.net.blackout_to_phone = true;
    w.net.blackout_to_station = true;
    w.run_for(1200 * MS);
    w.phones[0].phone.leave_air();
    w.run_for(1500 * MS);
    only_new_sessions(&mut w, old);
    w.run_for(1500 * MS);
    let events = w.station_events_since(t0);
    assert!(!events.iter().any(|e| matches!(e, StationEvent::Connected { continues: true, .. })), "{events:?}");
    assert!(air_links(&events).contains(&LinkChange::Dropped), "a session that does not continue drops the grant: {events:?}");
    assert!(events.iter().any(|e| matches!(e, StationEvent::LeaveAir { phone, why: 0, .. } if *phone == id)), "{events:?}");
    let phone = w.phone_events_since(0, t0);
    assert!(
        phone.iter().any(|e| matches!(e, PhoneEvent::Air { state: AirState::Off, why: "talent", by_station: false, .. })),
        "{phone:?}"
    );
    assert!(!phone.iter().any(|e| matches!(e, PhoneEvent::Air { state: AirState::OffDropped, .. })), "{phone:?}");

    // (c) Leave pressed just before the phone would start its way back: the handshake it
    // then makes does not say "I continue" while the leave is unacknowledged.
    let mut w = World::new(102, config(5000), 1);
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    let old = session_numbers(&mut w);
    let t0 = w.now;
    w.net.blackout_to_phone = true;
    w.net.blackout_to_station = true;
    w.run_for(300 * MS);
    w.phones[0].phone.leave_air();
    w.run_for(2 * SECOND);
    only_new_sessions(&mut w, old);
    w.run_for(1500 * MS);
    let events = w.station_events_since(t0);
    assert!(!events.iter().any(|e| matches!(e, StationEvent::Connected { continues: true, .. })), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, StationEvent::Connected { continues: false, .. })), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, StationEvent::LeaveAir { why: 0, .. })), "{events:?}");
}

/// Pressing leave once does not cost the rest of the session its grace: back on air, a short
/// loss of the station is ridden out like any other.
#[test]
fn after_leaving_and_going_back_on_air_the_grace_is_there_again() {
    let mut w = World::new(103, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    w.phones[0].phone.leave_air();
    w.run_for(200 * MS);
    w.station.set_air(id, AirState::Off, 1, 0, 1, "You are off air.");
    w.run_for(SECOND);
    w.station.set_air(id, AirState::OnAir, 2, 0, 2, "You are on air.");
    w.run_for(SECOND);
    let t0 = w.now;
    deaf_session(&mut w);
    w.run_for(1500 * MS);
    w.net.filter = None;
    w.run_for(SECOND);
    let events = w.station_events_since(t0);
    assert!(events.iter().any(|e| matches!(e, StationEvent::Connected { continues: true, .. })), "{events:?}");
    assert!(air_links(&events).is_empty(), "no stall, no drop: {events:?}");
    let phone = w.phone_events_since(0, t0);
    assert!(!phone.iter().any(|e| matches!(e, PhoneEvent::Air { state: AirState::OffDropped, .. })), "{phone:?}");
    // The same after a drop the phone declared itself and the station then undid.
    let mut w = World::new(104, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    on_air(&mut w, 0);
    w.net.blackout_to_phone = true;
    w.run_for(5200 * MS);
    w.net.blackout_to_phone = false;
    w.run_for(SECOND);
    assert!(w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::LeaveAir { why: 2, .. })));
    w.station.set_air(id, AirState::OnAir, 2, 0, 2, "You are on air.");
    w.run_for(SECOND);
    let t0 = w.now;
    deaf_session(&mut w);
    w.run_for(1500 * MS);
    w.net.filter = None;
    w.run_for(SECOND);
    let events = w.station_events_since(t0);
    assert!(events.iter().any(|e| matches!(e, StationEvent::Connected { continues: true, .. })), "{events:?}");
    assert!(air_links(&events).is_empty(), "{events:?}");
}

// ---- smaller things (fix round 1) -----------------------------------------------------------

/// The half-open table is full when a phone with an invite shakes hands, so it gets no
/// answer. When there is room again and it is answered, the person at the station is asked:
/// the request is not lost with the first try.
#[test]
fn a_pairing_request_is_not_lost_when_there_was_no_room_at_first() {
    let mut cfg = config(5000);
    cfg.max_connected = 16;
    let mut w = World::new(110, cfg, 8);
    let sam = w.add_stranger(0x05, "Sam's phone");
    let secret = [0x5a; 16];
    w.station.set_invites(vec![(secret, WALL + 600)]);
    // Eight paired phones shake hands and then nothing more of theirs arrives: eight half-open.
    w.net.filter = Some(Box::new(|dir, data| dir == Dir::ToStation && data[0] != 1));
    for i in 0..8 {
        w.connect(i);
    }
    w.run_for(100 * MS);
    for i in 0..8 {
        let now = w.now;
        w.phones[i].phone.disconnect(now);
    }
    w.run_for(100 * MS);
    w.net.filter = None;
    let invite = invite_for(&w, secret, WALL + 600);
    let (now, t0) = (w.now, w.now);
    w.phones[sam].phone.pair(now, &invite);
    w.run_for(2 * SECOND);
    assert_eq!(pairing_states(&w, sam), vec![PairingState::Connecting], "no room: no answer yet");
    assert!(w.station_events_since(t0).is_empty(), "{:?}", w.station_events_since(t0));
    w.run_for(5 * SECOND);
    assert_eq!(pairing_states(&w, sam), vec![PairingState::Connecting, PairingState::Waiting]);
    let requests = w.station_events.iter().filter(|(_, e)| matches!(e, StationEvent::PairRequest { .. })).count();
    assert_eq!(requests, 1, "{:?}", w.station_events);
}

#[test]
fn allowing_a_phone_that_is_not_in_the_device_list_refuses_it_and_the_invite_is_spent() {
    let mut w = World::new(111, config(5000), 0);
    let sam = w.add_stranger(0x90, "Sam's phone");
    let id = w.phones[sam].id;
    w.station.set_invites(vec![([3; 16], WALL + 600)]);
    let invite = invite_for(&w, [3; 16], WALL + 600);
    let now = w.now;
    w.phones[sam].phone.pair(now, &invite);
    w.run_for(SECOND);
    // The caller forgot `set_devices`.
    w.station.paired(id, 0);
    w.run_for(3 * SECOND);
    assert_eq!(pairing_states(&w, sam), vec![PairingState::Connecting, PairingState::Waiting, PairingState::Refused]);
    assert!(!w.station_events.iter().any(|(_, e)| matches!(e, StationEvent::Connected { .. })));
    // Trying the same invite again does not ask the person again.
    let now = w.now;
    w.phones[sam].events.clear();
    w.phones[sam].phone.pair(now, &invite);
    w.run_for(2 * SECOND);
    assert_eq!(pairing_states(&w, sam), vec![PairingState::Connecting, PairingState::Expired]);
    assert_eq!(w.station_events.iter().filter(|(_, e)| matches!(e, StationEvent::PairRequest { .. })).count(), 1);
}

/// A random source that gives nothing but zeros: the phone says so in plain words and
/// stops, it does not spin for ever or go out with a key anyone can guess.
#[test]
fn a_phone_with_a_broken_random_source_says_so() {
    let station = PairedStation { id: "x".into(), name: "X".into(), key: key(0x33), addresses: vec![addr(1, 47001)] };
    let (mut phone, _audio) = Phone::new(Identity::from_private(key(0x20)), "P".into(), Box::new(|out| out.fill(0)));
    phone.connect(1000, &station, &[]);
    let mut events = Vec::new();
    while let Some(e) = phone.poll_event() {
        events.push(e);
    }
    assert!(
        matches!(events.last(), Some(PhoneEvent::Connection { state: ConnectionState::Failed, text, .. }) if text.contains("random numbers")),
        "{events:?}"
    );
    let mut buf = [0u8; MAX_DATAGRAM];
    assert!(phone.poll_transmit(1000, &mut buf).is_none(), "nothing was sent");
    let invite = Invite {
        station_id: "x".into(),
        station_name: "X".into(),
        station_key: key(0x33),
        addresses: vec![addr(1, 47001)],
        secret: [1; 16],
        expires_unix: WALL + 60,
    };
    phone.pair(2000, &invite);
    let mut last = None;
    while let Some(e) = phone.poll_event() {
        last = Some(e);
    }
    assert!(matches!(last, Some(PhoneEvent::Pairing { state: PairingState::Failed, .. })), "{last:?}");
}

/// Probe replies are not signed, so anyone can write one. Twenty forged ones do not use up
/// the phone's list of addresses: the real station's reply is still taken.
#[test]
fn forged_probe_replies_cannot_crowd_out_the_station() {
    let mut w = World::new(112, config(5000), 1);
    w.net.keep_sent = true;
    let mut station = w.paired_station();
    station.addresses = vec![addr(9, 47001)]; // where the station used to be
    let (now, t0) = (w.now, w.now);
    w.phones[0].phone.connect(now, &station, &[addr(255, 47001)]);
    // The first round of probes goes unanswered (the reply is lost).
    w.net.blackout_to_phone = true;
    w.run_for(2500 * MS);
    let probe = w.net.sent.iter().find(|s| s.1 == Dir::ToStation && s.4[0] == 5).map(|s| Probe::parse(&s.4).unwrap()).unwrap();
    w.net.blackout_to_phone = false;
    let mut out = [0u8; 50];
    for n in 0..20u8 {
        Probe { seen: Some(w.phones[0].addr), ..probe }.write(&mut out).unwrap();
        w.net.inject(w.now, addr(200 + n, 47001), w.phones[0].addr, &out);
    }
    w.run_for(2 * SECOND);
    let connected = w.station_events.iter().find(|(_, e)| matches!(e, StationEvent::Connected { .. }));
    let at = connected.map(|(t, _)| (*t - t0) / MS).expect("the station was found all the same");
    assert!((3000..=3100).contains(&at), "found at the next probe round: {at} ms");
    // And the forged addresses got a handshake from at most four at a time.
    let tried: std::collections::BTreeSet<u8> =
        w.net.sent.iter().filter(|s| s.1 == Dir::ToStation && s.4[0] == 1 && s.3.ip[3] >= 200).map(|s| s.3.ip[3]).collect();
    assert!(tried.len() <= 20 && !tried.is_empty());
    let at_once = w.net.sent.iter().filter(|s| s.0 == t0 + 3000 * MS && s.4[0] == 1 && s.3.ip[3] >= 200).count();
    assert!(at_once <= 4, "{at_once} forged addresses were tried in one round");
}

/// One keep-alive lost on an idle link is nothing: the phone does not call it "reconnecting"
/// and no new handshake replaces the session.
#[test]
fn one_lost_keep_alive_does_not_start_a_new_handshake() {
    let mut w = World::new(113, config(5000), 1);
    w.net.delay = 5 * MS;
    w.net.jitter = 40 * MS;
    w.connect(0);
    w.run_for(2 * SECOND);
    let t0 = w.now;
    for round in 0..10u32 {
        // Lose exactly one packet from the station, then let ten seconds pass.
        let mut lost = false;
        w.net.filter = Some(Box::new(move |dir, _| {
            let drop = dir == Dir::ToPhone && !lost;
            lost |= drop;
            drop
        }));
        w.run_for(SECOND + u64::from(round) * 37 * MS);
    }
    w.net.filter = None;
    w.run_for(SECOND);
    assert!(w.phone_events_since(0, t0).is_empty(), "{:?}", w.phone_events_since(0, t0));
    assert!(w.station_events_since(t0).is_empty(), "{:?}", w.station_events_since(t0));
}

/// A packet that is valid and not seen before, but older than the newest, does not move the
/// session to the address it came from (only the newest valid packet does).
#[test]
fn an_older_valid_packet_from_elsewhere_does_not_move_the_session() {
    let mut w = World::new(114, config(5000), 1);
    let id = w.phones[0].id;
    w.connect_with_mic(0);
    w.run_for(200 * MS);
    // Hold back two fresh packets.
    w.net.keep_sent = true;
    w.net.blackout_to_station = true;
    w.run_for(60 * MS);
    w.net.blackout_to_station = false;
    w.net.keep_sent = false;
    let held: Vec<Vec<u8>> = w.net.sent.iter().filter(|s| s.1 == Dir::ToStation && s.4[0] == 3).map(|s| s.4.clone()).collect();
    assert!(held.len() >= 2);
    let (older, newer) = (&held[0], &held[1]);
    let thief = addr(66, 6666);
    w.net.inject(w.now, w.phones[0].addr, w.station_addr, newer);
    w.run_for(MS);
    w.net.inject(w.now, thief, w.station_addr, older);
    w.run_for(MS);
    assert_eq!(w.station.stats(id).unwrap().addr, w.phones[0].addr, "accepted, but the session stays where it is");
    // The newest valid packet from a new address does move it (that is roaming).
    w.phones[0].addr = thief;
    w.run_for(100 * MS);
    assert_eq!(w.station.stats(id).unwrap().addr, thief);
}

/// The two halves of each end can live on different threads.
#[test]
fn every_half_can_be_sent_to_another_thread() {
    fn sendable<T: Send>() {}
    sendable::<Station>();
    sendable::<aired_remote::StationAudio>();
    sendable::<Phone>();
    sendable::<aired_remote::PhoneAudio>();
}
