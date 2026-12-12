//! Packet encode and decode, exactly as `remote-link.md` sections 3 to 7 lay them out: every
//! packet type, every malformed input, and a round trip over random values from a small fixed
//! generator.

mod common;

use aired_remote::control::{
    CONTROL_HEADER_LEN, ControlPacket, MAX_BODY, MAX_DIGEST, MAX_JSON, MESSAGE_HEADER_LEN, Message, Quality, kind,
    start_packet, write_message,
};
use aired_remote::wire::{
    AUDIO_HEADER_LEN, AudioFrame, FLAG_SILENCE, HEADER_LEN, Header, Hello, MAX_COPY, MAX_PLAINTEXT, PROBE_LEN,
    PacketType, Probe, STREAM_MIC, STREAM_RETURN, VERSION, Welcome, WireError,
};
use aired_remote::{AirState, MAX_DATAGRAM, PeerAddr};
use common::{Rng, hex, unhex};

// ---- the outer header ----------------------------------------------------------------------

#[test]
fn header_layout_and_every_type() {
    for (byte, packet_type) in [
        (1u8, PacketType::Handshake1),
        (2, PacketType::Handshake2),
        (3, PacketType::Audio),
        (4, PacketType::Control),
        (5, PacketType::Probe),
    ] {
        let header = Header { packet_type, session: 0xa1b2_c3d4, counter: 0x0102_0304_0506_0708 };
        let mut out = [0u8; HEADER_LEN + 3];
        header.write(&mut out).unwrap();
        assert_eq!(hex(&out), format!("{byte:02x}01a1b2c3d40102030405060708000000"));
        let (back, rest) = Header::parse(&out).unwrap();
        assert_eq!(back, header);
        assert_eq!(rest, &[0, 0, 0]);
    }
}

#[test]
fn header_refuses_what_section_3_says_to_drop() {
    let good = unhex("0401a1b2c3d40000000000000000");
    assert!(Header::parse(&good).is_ok());
    for len in 0..HEADER_LEN {
        assert_eq!(Header::parse(&good[..len]), Err(WireError::TooShort), "{len} bytes");
    }
    let mut long = vec![0u8; MAX_DATAGRAM + 1];
    long[..HEADER_LEN].copy_from_slice(&good);
    assert_eq!(Header::parse(&long), Err(WireError::TooLong));
    assert!(Header::parse(&long[..MAX_DATAGRAM]).is_ok(), "exactly 1200 bytes is allowed");
    for bad_type in [0u8, 6, 7, 0x10, 0xff] {
        let mut d = good.clone();
        d[0] = bad_type;
        assert_eq!(Header::parse(&d), Err(WireError::UnknownType), "type {bad_type} (6 is relay-wrap: not built now)");
    }
    for bad_version in [0u8, 2, 0xff] {
        let mut d = good.clone();
        d[1] = bad_version;
        assert_eq!(Header::parse(&d), Err(WireError::WrongVersion));
    }
    assert_eq!(VERSION, 1);
    assert_eq!(Header { packet_type: PacketType::Audio, session: 1, counter: 1 }.write(&mut [0u8; 13]), Err(WireError::NoRoom));
}

// ---- the probe -----------------------------------------------------------------------------

#[test]
fn probe_malformed() {
    let request = unhex(
        "0501000000000102030405060708011e1c177be4a37ca2c0eac45a12b4d33700
         000000000000000000000000000000000000",
    );
    let reply = unhex(
        "0501000000000102030405060708021e1c177be4a37ca2c0eac45a12b4d33704
         c0a80117000000000000000000000000c3cb",
    );
    assert!(Probe::parse(&request).unwrap().seen.is_none());
    assert_eq!(Probe::parse(&reply).unwrap().seen.unwrap().port, 50123);
    for len in 0..PROBE_LEN {
        assert!(Probe::parse(&request[..len]).is_err(), "{len} bytes");
    }
    let mut long = request.clone();
    long.push(0);
    assert_eq!(Probe::parse(&long), Err(WireError::TooLong), "a reply is never larger than what provoked it");
    for (at, value, what) in [(0usize, 4u8, "not a probe"), (2, 1, "a session number"), (14, 0, "kind 0"), (14, 3, "kind 3")] {
        let mut d = request.clone();
        d[at] = value;
        assert!(Probe::parse(&d).is_err(), "{what}");
    }
    let mut d = reply.clone();
    d[31] = 5;
    assert_eq!(Probe::parse(&d), Err(WireError::BadValue), "address family 5");
    let mut d = reply.clone();
    d[40] = 1;
    assert_eq!(Probe::parse(&d), Err(WireError::BadValue), "an IPv4 address with bytes after it");
    // An IPv6 reply.
    let mut ip = [0u8; 16];
    ip[0] = 0xfe;
    ip[1] = 0x80;
    ip[15] = 9;
    let v6 = Probe { token: 7, key_id: [3; 16], seen: Some(PeerAddr { ip, port: 9, v6: true }) };
    let mut out = [0u8; PROBE_LEN];
    assert_eq!(v6.write(&mut out), Ok(PROBE_LEN));
    assert_eq!(Probe::parse(&out), Ok(v6));
    assert_eq!(v6.write(&mut [0u8; PROBE_LEN - 1]), Err(WireError::NoRoom));
}

// ---- hello and welcome ---------------------------------------------------------------------

fn hello() -> Hello {
    Hello {
        session: 0x1122_3344,
        purpose: 2,
        features: 0x8001,
        continues: 0xdead_beef,
        secret: [0xab; 16],
        name: "Sam's phone".to_string(),
    }
}

#[test]
fn hello_malformed() {
    let mut bytes = [0u8; 128];
    let n = hello().write(&mut bytes).unwrap();
    let bytes = &bytes[..n];
    assert_eq!(n, 29 + 11);
    assert_eq!(Hello::parse(bytes).unwrap(), hello());
    for len in 0..n {
        assert!(Hello::parse(&bytes[..len]).is_err(), "{len} bytes");
    }
    // Bytes after the name are room to grow: ignored.
    let mut longer = bytes.to_vec();
    longer.extend_from_slice(&[9, 9, 9]);
    assert_eq!(Hello::parse(&longer).unwrap(), hello());
    // The name's length: 0, over 64, and past the end.
    for bad in [0u8, 65, 200, 255] {
        let mut d = bytes.to_vec();
        d[28] = bad;
        d.resize(29 + 255, b'x');
        assert_eq!(Hello::parse(&d), Err(WireError::BadLength), "name length {bad}");
    }
    let mut d = bytes.to_vec();
    d[28] = 12;
    assert_eq!(Hello::parse(&d), Err(WireError::BadLength), "name runs one byte past the end");
    // Session number 0 is never a session.
    let mut d = bytes.to_vec();
    d[..4].fill(0);
    assert_eq!(Hello::parse(&d), Err(WireError::BadValue));
    // A name that is not UTF-8 is replaced, not rejected.
    let mut d = bytes.to_vec();
    d[29] = 0xff;
    assert_eq!(Hello::parse(&d).unwrap().name, "\u{fffd}am's phone");
    // The reserved byte and unknown feature bits are ignored.
    let mut d = bytes.to_vec();
    d[5] = 0x77;
    assert_eq!(Hello::parse(&d).unwrap(), hello());
    // Writing: a name that is empty or too long, a session of 0, a buffer too small.
    assert_eq!(Hello { name: String::new(), ..hello() }.write(&mut [0u8; 128]), Err(WireError::BadLength));
    assert_eq!(Hello { name: "x".repeat(65), ..hello() }.write(&mut [0u8; 128]), Err(WireError::BadLength));
    let mut no_session = hello();
    no_session.session = 0;
    assert_eq!(no_session.write(&mut [0u8; 128]), Err(WireError::BadValue));
    assert_eq!(hello().write(&mut [0u8; 39]), Err(WireError::NoRoom));
    assert_eq!(Hello { name: "x".repeat(64), ..hello() }.write(&mut [0u8; 128]), Ok(Hello::MAX_LEN));
    // The secret never shows in Debug output.
    assert!(!format!("{:?}", hello()).contains("171"), "{:?}", hello());
}

#[test]
fn welcome_malformed() {
    let welcome = Welcome {
        session: 0xa1b2_c3d4,
        status: 1,
        start_step: 3,
        features: 0,
        delay_mode: 2,
        grace_seconds: 15,
        name: "WXYZ-FM".to_string(),
    };
    let mut bytes = [0u8; 128];
    let n = welcome.write(&mut bytes).unwrap();
    let bytes = &bytes[..n];
    assert_eq!(Welcome::parse(bytes).unwrap(), welcome);
    for len in 0..n {
        assert!(Welcome::parse(&bytes[..len]).is_err(), "{len} bytes");
    }
    for bad in [0u8, 65, 255] {
        let mut d = bytes.to_vec();
        d[10] = bad;
        d.resize(11 + 255, b'x');
        assert_eq!(Welcome::parse(&d), Err(WireError::BadLength), "name length {bad}");
    }
    let mut longer = bytes.to_vec();
    longer.push(1);
    assert_eq!(Welcome::parse(&longer).unwrap(), welcome);
    assert_eq!(Welcome { name: String::new(), ..welcome.clone() }.write(&mut [0u8; 128]), Err(WireError::BadLength));
    assert_eq!(welcome.write(&mut [0u8; 17]), Err(WireError::NoRoom));
}

// ---- audio ---------------------------------------------------------------------------------

#[test]
fn audio_vectors_v5_and_v6_of_14_1() {
    let opus = unhex("f8fffe0001020304");
    let v5 = AudioFrame { stream: STREAM_MIC, frame: 0, capture: 0, flags: 0, peak: 12, back: 0, copy: &[], opus: &opus };
    let mut out = [0u8; 64];
    let n = v5.write(&mut out).unwrap();
    assert_eq!(hex(&out[..n]), "000000000000000000000c0000f8fffe0001020304");
    assert_eq!(AudioFrame::parse(&out[..n]).unwrap(), v5);

    let newer = unhex("f8fffe0005060708");
    let v6 = AudioFrame {
        stream: STREAM_MIC,
        frame: 2,
        capture: 1920,
        flags: 0,
        peak: 14,
        back: 2,
        copy: &opus,
        opus: &newer,
    };
    let n = v6.write(&mut out).unwrap();
    assert_eq!(hex(&out[..n]), "000000000200000780000e4008f8fffe0001020304f8fffe0005060708");
    assert_eq!(AudioFrame::parse(&out[..n]).unwrap(), v6);
}

#[test]
fn audio_malformed() {
    let good = unhex("000000000200000780000e4008f8fffe0001020304f8fffe0005060708");
    assert!(AudioFrame::parse(&good).is_ok());
    for len in 0..AUDIO_HEADER_LEN {
        assert_eq!(AudioFrame::parse(&good[..len]), Err(WireError::TooShort), "{len} bytes");
    }
    // The copy's length runs past the end: every cut inside the copy.
    for len in AUDIO_HEADER_LEN..AUDIO_HEADER_LEN + 8 {
        assert_eq!(AudioFrame::parse(&good[..len]), Err(WireError::BadLength), "{len} bytes");
    }
    // The copy is whole but this frame's own packet is missing, and the flags do not say
    // "silence".
    assert_eq!(AudioFrame::parse(&good[..AUDIO_HEADER_LEN + 8]), Err(WireError::BadLength));
    // The same with the silence flag is a frame.
    let mut silent = good[..AUDIO_HEADER_LEN + 8].to_vec();
    silent[9] = FLAG_SILENCE;
    assert!(AudioFrame::parse(&silent).unwrap().opus.is_empty());
    // A stream byte that is neither 00 nor 01 (10 is a control packet's first byte).
    for bad in [2u8, 0x10, 0xff] {
        let mut d = good.clone();
        d[0] = bad;
        assert_eq!(AudioFrame::parse(&d), Err(WireError::BadValue), "stream {bad:02x}");
    }
    // A copy length over 1100, with the bytes really there.
    let mut d = vec![0u8; AUDIO_HEADER_LEN + 1101 + 4];
    d[11..13].copy_from_slice(&(0x4000u16 | 1101).to_be_bytes());
    assert_eq!(AudioFrame::parse(&d), Err(WireError::BadLength));
    d[11..13].copy_from_slice(&(0x4000u16 | 1100).to_be_bytes());
    assert!(AudioFrame::parse(&d).is_ok(), "1100 is the limit");
    // The largest length the field can hold, in a short packet: no allocation, no panic.
    let mut d = good.clone();
    d[11..13].copy_from_slice(&0xffffu16.to_be_bytes());
    assert_eq!(AudioFrame::parse(&d), Err(WireError::BadLength));
    // "Which frame" without a length, and a length without "which frame".
    let mut d = good.clone();
    d[11..13].copy_from_slice(&0x4000u16.to_be_bytes());
    assert_eq!(AudioFrame::parse(&d), Err(WireError::BadValue));
    let mut d = good.clone();
    d[11..13].copy_from_slice(&0x0008u16.to_be_bytes());
    assert_eq!(AudioFrame::parse(&d), Err(WireError::BadValue));
    // Longer than a datagram's plaintext.
    assert_eq!(AudioFrame::parse(&vec![0u8; MAX_PLAINTEXT + 1]), Err(WireError::TooLong));
    // Flag bits 5 to 7 are ignored.
    let mut d = good.clone();
    d[9] = 0xe0;
    assert_eq!(AudioFrame::parse(&d).unwrap().flags, 0);
    // Writing what cannot be sent.
    let opus = [1u8; 8];
    let frame = AudioFrame { stream: STREAM_RETURN, frame: 1, capture: 2, flags: 0, peak: 3, back: 0, copy: &[], opus: &opus };
    let mut out = [0u8; MAX_PLAINTEXT];
    assert!(frame.write(&mut out).is_ok());
    assert_eq!(AudioFrame { stream: 9, ..frame }.write(&mut out), Err(WireError::BadValue));
    assert_eq!(AudioFrame { back: 8, copy: &opus, ..frame }.write(&mut out), Err(WireError::BadValue));
    assert_eq!(AudioFrame { back: 2, ..frame }.write(&mut out), Err(WireError::BadValue), "back with no copy");
    assert_eq!(AudioFrame { copy: &opus, ..frame }.write(&mut out), Err(WireError::BadValue), "a copy with no back");
    assert_eq!(AudioFrame { opus: &[], ..frame }.write(&mut out), Err(WireError::BadLength), "empty and not flagged");
    assert_eq!(AudioFrame { flags: 0x20, ..frame }.write(&mut out), Err(WireError::BadValue));
    let big = vec![0u8; MAX_COPY + 1];
    assert_eq!(AudioFrame { back: 1, copy: &big, ..frame }.write(&mut out), Err(WireError::BadLength));
    let big = vec![0u8; MAX_PLAINTEXT];
    assert_eq!(AudioFrame { opus: &big, ..frame }.write(&mut out), Err(WireError::NoRoom));
    assert_eq!(frame.write(&mut [0u8; 20]), Err(WireError::NoRoom));
}

// ---- control -------------------------------------------------------------------------------

/// One of every kind, 1 to 14, with its exact bytes (`remote-link.md` 14.3 asks for these).
fn one_of_each() -> Vec<(Message, &'static str)> {
    vec![
        (Message::State { mic_open: true, route: 1, system: 0, battery: 87 }, "01010057"),
        (
            Message::Quality(Quality {
                loss_tenths: 12,
                round_trip_ms: 38,
                depth_ms: 80,
                concealed_ms: 20,
                delay_to_air_ms: 210,
                bars: 4,
            }),
            "000c00260050001400d204",
        ),
        (Message::SetStep { step: 3 }, "0300"),
        (Message::Ping { id: 7, clock_ms: 0x0001_0203 }, "0000000700010203"),
        (Message::Pong { id: 7, clock_ms: 0x0001_0203 }, "0000000700010203"),
        (Message::RequestAir { after_item: true }, "0100"),
        (Message::LeaveAir { why: 2 }, "02"),
        (Message::Command { json: r#"{"command":"start_break"}"#.into() }, "7b22636f6d6d616e64223a2273746172745f627265616b227d"),
        (Message::Answer { message: 5, status: 202, json: "{}".into() }, "0000000500ca7b7d"),
        (Message::Digest { json: r#"{"v":1}"#.into() }, "7b2276223a317d"),
        (
            Message::Air { state: AirState::Stalled, why: 4, countdown_ms: 4600, may: 2, text: "Hold on".into() },
            "0504000011f80207486f6c64206f6e",
        ),
        (Message::Bye { why: 4 }, "04"),
        (Message::Paired { result: 0 }, "00"),
        (Message::Notice { warning: true, text: "Muted".into() }, "01054d75746564"),
    ]
}

#[test]
fn one_vector_for_every_control_kind() {
    for (i, (message, bytes)) in one_of_each().into_iter().enumerate() {
        let kind = i as u8 + 1;
        assert_eq!(message.kind(), kind);
        assert_eq!(hex(&message.body().unwrap()), bytes, "kind {kind}");
        assert_eq!(Message::parse(kind, &unhex(bytes)).unwrap(), Some(message.clone()), "kind {kind}");
        // Reliable or not, as the table of section 7 says.
        let reliable = matches!(kind, 1 | 6 | 7 | 8 | 9 | 11 | 13 | 14);
        assert_eq!(message.is_reliable(), reliable, "kind {kind}");
        // Bytes after the fields a kind defines are ignored (kinds that are all text aside).
        if !matches!(kind, 8 | 9 | 10) {
            let mut longer = unhex(bytes);
            longer.extend_from_slice(&[0xee; 3]);
            assert_eq!(Message::parse(kind, &longer).unwrap(), Some(message.clone()), "kind {kind} with a tail");
        }
        // Every shorter body is an error or, for the all-text kinds, shorter text: never a panic.
        let full = unhex(bytes);
        for len in 0..full.len() {
            let cut = Message::parse(kind, &full[..len]);
            if !matches!(kind, 8 | 10) && !(kind == 9 && len >= 6) {
                assert!(cut.is_err(), "kind {kind} cut to {len} bytes: {cut:?}");
            }
        }
    }
    assert_eq!(kind::NOTICE, 14);
}

#[test]
fn control_vectors_v4_and_v7_of_14_1() {
    let v4 = unhex("10000000000000000101000401010057");
    let packet = ControlPacket::parse(&v4).unwrap();
    assert_eq!(packet.ack, 0);
    let messages: Vec<_> = packet.messages().collect();
    assert_eq!(messages.len(), 1);
    assert_eq!((messages[0].number, messages[0].kind), (1, 1));
    assert_eq!(
        Message::parse(messages[0].kind, messages[0].body).unwrap(),
        Some(Message::State { mic_open: true, route: 1, system: 0, battery: 87 })
    );
    let mut out = Vec::new();
    start_packet(0, &mut out);
    assert!(write_message(1, 1, &unhex("01010057"), &mut out));
    assert_eq!(out, v4);

    let v7 = unhex("1000000001000000000300020300");
    let packet = ControlPacket::parse(&v7).unwrap();
    assert_eq!(packet.ack, 1);
    let messages: Vec<_> = packet.messages().collect();
    assert_eq!((messages[0].number, messages[0].kind, messages[0].body), (0, 3, &[3u8, 0][..]));
    start_packet(1, &mut out);
    assert!(write_message(0, kind::SET_STEP, &Message::SetStep { step: 3 }.body().unwrap(), &mut out));
    assert_eq!(out, v7);
}

#[test]
fn control_malformed() {
    // No messages at all: the keep-alive and the bare acknowledgement.
    let bare = unhex("1000000009");
    let packet = ControlPacket::parse(&bare).unwrap();
    assert_eq!(packet.ack, 9);
    assert_eq!(packet.messages().count(), 0);
    for len in 0..CONTROL_HEADER_LEN {
        assert_eq!(ControlPacket::parse(&bare[..len]), Err(WireError::TooShort));
    }
    // The first byte must repeat what the packet is.
    for bad in [0x00u8, 0x01, 0x11, 0xff] {
        let mut d = bare.clone();
        d[0] = bad;
        assert_eq!(ControlPacket::parse(&d), Err(WireError::BadValue));
    }
    // Two messages; then every way of cutting the packet short makes the whole packet invalid.
    let two = unhex("10000000000000000101000401010057 00000000030002 0300");
    assert_eq!(ControlPacket::parse(&two).unwrap().messages().count(), 2);
    for len in CONTROL_HEADER_LEN + 1..two.len() {
        if len == 16 {
            continue; // exactly the first message: a whole packet
        }
        assert_eq!(ControlPacket::parse(&two[..len]), Err(WireError::BadLength), "{len} bytes");
    }
    // A length field far larger than the packet: no allocation, no panic.
    let mut d = two.clone();
    d[10..12].copy_from_slice(&0xffffu16.to_be_bytes());
    assert_eq!(ControlPacket::parse(&d), Err(WireError::BadLength));
    assert_eq!(ControlPacket::parse(&vec![0x10; MAX_PLAINTEXT + 1]), Err(WireError::TooLong));
    // A kind from the future is skipped by its length; the message after it is still read.
    let future = unhex("1000000000 000000020f0003aabbcc 00000000030002 0300");
    let messages: Vec<_> = ControlPacket::parse(&future).unwrap().messages().collect();
    assert_eq!(messages.len(), 2);
    assert_eq!(Message::parse(messages[0].kind, messages[0].body), Ok(None));
    assert_eq!(Message::parse(messages[1].kind, messages[1].body), Ok(Some(Message::SetStep { step: 3 })));
    for unknown in [0u8, 15, 16, 200, 255] {
        assert_eq!(Message::parse(unknown, &[1, 2, 3]), Ok(None));
    }
    // Values a field may not hold, and inner lengths that run past the body.
    assert_eq!(Message::parse(kind::SET_STEP, &[6, 0]), Err(WireError::BadValue));
    assert_eq!(Message::parse(kind::AIR, &unhex("0804000011f80200")), Err(WireError::BadValue), "air state 8");
    assert_eq!(Message::parse(kind::AIR, &unhex("0504000011f80208486f6c64206f6e")), Err(WireError::BadLength));
    assert_eq!(Message::parse(kind::NOTICE, &unhex("01064d75746564")), Err(WireError::BadLength));
    // Text that is not UTF-8 is replaced, not rejected.
    assert_eq!(
        Message::parse(kind::NOTICE, &unhex("0102ff41")),
        Ok(Some(Message::Notice { warning: true, text: "\u{fffd}A".into() }))
    );
    assert_eq!(Message::parse(kind::DIGEST, &[0xff]), Ok(Some(Message::Digest { json: "\u{fffd}".into() })));
}

#[test]
fn control_limits_when_writing() {
    assert!(Message::Command { json: "x".repeat(MAX_JSON) }.body().is_ok());
    assert_eq!(Message::Command { json: "x".repeat(MAX_JSON + 1) }.body(), Err(WireError::TooLong));
    assert_eq!(Message::Answer { message: 1, status: 200, json: "x".repeat(MAX_JSON + 1) }.body(), Err(WireError::TooLong));
    assert!(Message::Digest { json: "x".repeat(MAX_DIGEST) }.body().is_ok());
    assert_eq!(Message::Digest { json: "x".repeat(MAX_DIGEST + 1) }.body(), Err(WireError::TooLong));
    // Text behind a one-byte length is cut at a character boundary, never split.
    let long = "é".repeat(200); // 400 bytes
    let body = Message::Notice { warning: false, text: long.clone() }.body().unwrap();
    assert_eq!(body[1], 254, "255 would split an é");
    assert_eq!(Message::parse(kind::NOTICE, &body), Ok(Some(Message::Notice { warning: false, text: "é".repeat(127) })));
    let body = Message::Air { state: AirState::OnAir, why: 0, countdown_ms: 0, may: 0, text: long }.body().unwrap();
    assert_eq!(body.len(), 8 + 254);
    // A packet never grows past one datagram.
    let mut out = Vec::new();
    start_packet(0, &mut out);
    assert!(write_message(1, kind::COMMAND, &vec![b'x'; MAX_JSON], &mut out));
    assert!(!write_message(2, kind::COMMAND, &vec![b'x'; MAX_JSON], &mut out), "the second does not fit");
    assert!(write_message(0, kind::SET_STEP, &[3, 0], &mut out));
    assert!(out.len() <= MAX_PLAINTEXT);
    assert_eq!(ControlPacket::parse(&out).unwrap().messages().count(), 2);
    let mut out = Vec::new();
    start_packet(0, &mut out);
    assert!(write_message(1, 200, &vec![0; MAX_BODY], &mut out));
    assert_eq!(out.len(), MAX_PLAINTEXT);
    start_packet(0, &mut out);
    assert!(!write_message(1, 200, &vec![0; MAX_BODY + 1], &mut out));
    assert_eq!(MESSAGE_HEADER_LEN, 7);
}

// ---- the round-trip property ----------------------------------------------------------------

fn random_text(rng: &mut Rng, max_bytes: usize) -> String {
    const ALPHABET: [&str; 12] = ["a", "Z", "0", " ", "'", "\"", "{", "é", "ß", "日", "🎙", "\u{0}"];
    let mut out = String::new();
    let want = rng.below(max_bytes as u64 + 1) as usize;
    loop {
        let piece = ALPHABET[rng.below(ALPHABET.len() as u64) as usize];
        if out.len() + piece.len() > want {
            return out;
        }
        out.push_str(piece);
    }
}

fn random_name(rng: &mut Rng) -> String {
    // A name is read back without characters that are not shown (see
    // `names_lose_control_and_direction_characters`), so none are put in here.
    let name = random_text(rng, 64).replace('\u{0}', "");
    // … and a name of nothing but spaces is read back as "?".
    if name.trim().is_empty() { "x".to_string() } else { name }
}

fn random_message(rng: &mut Rng) -> Message {
    match rng.below(14) + 1 {
        1 => Message::State { mic_open: rng.chance(500), route: rng.next() as u8, system: rng.next() as u8, battery: rng.next() as u8 },
        2 => Message::Quality(Quality {
            loss_tenths: rng.next() as u16,
            round_trip_ms: rng.next() as u16,
            depth_ms: rng.next() as u16,
            concealed_ms: rng.next() as u16,
            delay_to_air_ms: rng.next() as u16,
            bars: rng.next() as u8,
        }),
        3 => Message::SetStep { step: rng.below(6) as u8 },
        4 => Message::Ping { id: rng.next() as u32, clock_ms: rng.next() as u32 },
        5 => Message::Pong { id: rng.next() as u32, clock_ms: rng.next() as u32 },
        6 => Message::RequestAir { after_item: rng.chance(500) },
        7 => Message::LeaveAir { why: rng.next() as u8 },
        8 => Message::Command { json: random_text(rng, 300) },
        9 => Message::Answer { message: rng.next() as u32, status: rng.next() as u16, json: random_text(rng, 300) },
        10 => Message::Digest { json: random_text(rng, 300) },
        11 => Message::Air {
            state: AirState::from_u8(rng.below(8) as u8).unwrap(),
            why: rng.next() as u8,
            countdown_ms: rng.next() as u32,
            may: rng.next() as u8,
            text: random_text(rng, 255),
        },
        12 => Message::Bye { why: rng.next() as u8 },
        13 => Message::Paired { result: rng.next() as u8 },
        _ => Message::Notice { warning: rng.chance(500), text: random_text(rng, 255) },
    }
}

/// Whatever is written reads back the same, for every layout, over 20 000 random values.
#[test]
fn round_trip_over_random_values() {
    let mut rng = Rng(0xA1DE_D001);
    let mut buf = [0u8; MAX_DATAGRAM];
    for round in 0..20_000 {
        // Header.
        let header = Header {
            packet_type: PacketType::from_u8(rng.below(5) as u8 + 1).unwrap(),
            session: rng.next() as u32,
            counter: rng.next(),
        };
        header.write(&mut buf).unwrap();
        let tail = rng.below(40) as usize;
        assert_eq!(Header::parse(&buf[..HEADER_LEN + tail]).unwrap().0, header, "round {round}");

        // Probe.
        let mut key_id = [0u8; 16];
        rng.fill(&mut key_id);
        let seen = match rng.below(3) {
            0 => None,
            1 => {
                let mut ip = [0u8; 16];
                rng.fill(&mut ip[..4]);
                Some(PeerAddr { ip, port: rng.next() as u16, v6: false })
            }
            _ => {
                let mut ip = [0u8; 16];
                rng.fill(&mut ip);
                Some(PeerAddr { ip, port: rng.next() as u16, v6: true })
            }
        };
        let probe = Probe { token: rng.next(), key_id, seen };
        let n = probe.write(&mut buf).unwrap();
        assert_eq!(Probe::parse(&buf[..n]).unwrap(), probe, "round {round}");

        // Hello and welcome.
        let mut secret = [0u8; 16];
        rng.fill(&mut secret);
        let hello = Hello {
            session: (rng.next() as u32).max(1),
            purpose: rng.next() as u8,
            features: rng.next() as u16,
            continues: rng.next() as u32,
            secret,
            name: random_name(&mut rng),
        };
        let n = hello.write(&mut buf).unwrap();
        assert_eq!(Hello::parse(&buf[..n]).unwrap(), hello, "round {round}");
        let welcome = Welcome {
            session: rng.next() as u32,
            status: rng.next() as u8,
            start_step: rng.next() as u8,
            features: rng.next() as u16,
            delay_mode: rng.next() as u8,
            grace_seconds: rng.next() as u8,
            name: random_name(&mut rng),
        };
        let n = welcome.write(&mut buf).unwrap();
        assert_eq!(Welcome::parse(&buf[..n]).unwrap(), welcome, "round {round}");

        // Audio.
        let mut flags = rng.next() as u8 & 0x1f;
        let mut opus = vec![0u8; rng.below(400) as usize];
        rng.fill(&mut opus);
        if opus.is_empty() {
            flags |= FLAG_SILENCE;
        }
        let back = rng.below(8) as u8;
        let mut copy = vec![0u8; if back == 0 { 0 } else { 1 + rng.below(600) as usize }];
        rng.fill(&mut copy);
        let frame = AudioFrame {
            stream: rng.below(2) as u8,
            frame: rng.next() as u32,
            capture: rng.next() as u32,
            flags,
            peak: rng.next() as u8,
            back,
            copy: &copy,
            opus: &opus,
        };
        let n = frame.write(&mut buf).unwrap();
        assert_eq!(AudioFrame::parse(&buf[..n]).unwrap(), frame, "round {round}");

        // A control packet of several messages.
        let mut packet = Vec::new();
        let ack = rng.next() as u32;
        start_packet(ack, &mut packet);
        let mut written = Vec::new();
        for _ in 0..rng.below(6) {
            let message = random_message(&mut rng);
            let number = if message.is_reliable() { rng.next() as u32 } else { 0 };
            if write_message(number, message.kind(), &message.body().unwrap(), &mut packet) {
                written.push((number, message));
            }
        }
        let parsed = ControlPacket::parse(&packet).unwrap();
        assert_eq!(parsed.ack, ack);
        let read: Vec<(u32, Message)> =
            parsed.messages().map(|m| (m.number, Message::parse(m.kind, m.body).unwrap().unwrap())).collect();
        assert_eq!(read, written, "round {round}");
    }
}

/// Random bytes, and real packets with random damage, never panic any decoder.
#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng(0xBAD_C0DE);
    let seeds: Vec<Vec<u8>> = vec![
        unhex("000000000200000780000e4008f8fffe0001020304f8fffe0005060708"),
        unhex("10000000000000000101000401010057 00000000030002 0300"),
        unhex("0501000000000102030405060708021e1c177be4a37ca2c0eac45a12b4d33704c0a80117000000000000000000000000c3cb"),
        unhex("112233440100000000000000 00000000000000000000000000000000 0a546573742070686f6e65"),
        unhex("a1b2c3d4000300000105075758595a2d464d"),
    ];
    for round in 0..40_000u32 {
        let mut bytes = if round % 2 == 0 {
            let mut b = vec![0u8; rng.below(80) as usize];
            rng.fill(&mut b);
            b
        } else {
            let mut b = seeds[rng.below(seeds.len() as u64) as usize].clone();
            for _ in 0..=rng.below(3) {
                if !b.is_empty() {
                    let at = rng.below(b.len() as u64) as usize;
                    b[at] = rng.next() as u8;
                }
            }
            b.truncate(rng.below(b.len() as u64 + 8) as usize);
            b
        };
        if round % 97 == 0 {
            bytes.resize(1300, 0xff);
        }
        let _ = Header::parse(&bytes);
        let _ = Probe::parse(&bytes);
        let _ = Hello::parse(&bytes);
        let _ = Welcome::parse(&bytes);
        let _ = AudioFrame::parse(&bytes);
        if let Ok(packet) = ControlPacket::parse(&bytes) {
            for m in packet.messages() {
                let _ = Message::parse(m.kind, m.body);
            }
        }
        for kind in 0..=16u8 {
            let _ = Message::parse(kind, &bytes);
        }
    }
}

/// A phone's name is shown to a person ("Allow this phone?"): what could hide or reorder the
/// words on that screen is taken out when the name is read.
#[test]
fn names_lose_control_and_direction_characters() {
    let mut h = hello();
    h.name = "Sam\u{202E}s\n pho\u{7}ne\u{200B}\u{FEFF}!".to_string();
    let mut bytes = [0u8; 128];
    let n = h.write(&mut bytes).unwrap();
    assert_eq!(Hello::parse(&bytes[..n]).unwrap().name, "Sams phone!");
    h.name = "\u{202E}\n\t".to_string();
    let n = h.write(&mut bytes).unwrap();
    assert_eq!(Hello::parse(&bytes[..n]).unwrap().name, "?", "never empty");
    // Ordinary names in any script are untouched.
    for name in ["Sam's phone", "Zoë – Küche", "ラジオ", "راديو"] {
        h.name = name.to_string();
        let n = h.write(&mut bytes).unwrap();
        assert_eq!(Hello::parse(&bytes[..n]).unwrap().name, name);
    }
    assert!(aired_remote::wire::is_session_packet(&[3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    assert!(aired_remote::wire::is_session_packet(&[4, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9]));
    assert!(!aired_remote::wire::is_session_packet(&[1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    assert!(!aired_remote::wire::is_session_packet(&[3, 1, 0]));
}
