//! The test vectors of `remote-link.md` section 14, checked against `snow`.
//!
//! 14.2 was computed by a script that does not use `snow`; these tests are the confirmation
//! the contract asks track C for (`docs/live/remote-link-vectors.md` records the result).

use crate::keys::{Identity, device_id, hex};
use crate::noise;
use crate::wire::{Header, Hello, PacketType, Probe, Welcome};
use crate::PeerAddr;

pub(crate) fn unhex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    assert!(digits.len() % 2 == 0, "odd number of hex digits");
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

pub(crate) fn key(first: u8) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = first + i as u8;
    }
    out
}

pub(crate) const STATION_PUBLIC: &str = "8f40c5adb68f25624ae5b214ea767a6ec94d829d3d7b5e1ad1ba6f3e2138285f";
pub(crate) const PHONE_PUBLIC: &str = "358072d6365880d1aeea329adf9121383851ed21a28e3b75e965d0d2cd166254";
const PHONE_EPHEMERAL_PUBLIC: &str = "79a631eede1bf9c98f12032cdeadd0e7a079398fc786b88cc846ec89af85a51a";
const STATION_EPHEMERAL_PUBLIC: &str = "675dd574ed7789310b3d2e7681f3790b466c773b1521fecf36577958371ea52f";
const STATION_KEY_ID: &str = "1e1c177be4a37ca2c0eac45a12b4d337";

const HELLO: &str = "112233440100000000000000 00000000000000000000000000000000 0a546573742070686f6e65";
const WELCOME: &str = "a1b2c3d4000300000105075758595a2d464d";
pub(crate) const V2: &str = "010100000000000000000000000079a631eede1bf9c98f12032cdeadd0e7a079
398fc786b88cc846ec89af85a51a5a5d3ec50c63b0e0156101cf138f46d05427
ed87f592c2009bab26f178d726e3ff54b774db015b183445dd58f2a44ec98768
c18309d271567c63cd001b873c922bde535a0576ce022677c07f96fea4ee433d
42c3abbad57c6f58a076608bff168988edf838249c";
pub(crate) const V3: &str = "0201112233440000000000000000675dd574ed7789310b3d2e7681f3790b466c
773b1521fecf36577958371ea52fd852721ab0f86f5a036b181bfbb24dcb341d
ea1cf4acc06baede11d6133be603b3c2";
const HANDSHAKE_HASH: &str = "42671a1fc6794978bf407efdceb756bf3d6502f5d2de9f5bda5e6f5210ccd3dd";

const V4_PLAIN: &str = "10000000000000000101000401010057";
const V5_PLAIN: &str = "000000000000000000000c0000f8fffe0001020304";
const V6_PLAIN: &str = "000000000200000780000e4008f8fffe0001020304f8fffe0005060708";
const V7_PLAIN: &str = "1000000001000000000300020300";
const V4: &str = "0401a1b2c3d400000000000000000d949eba1835197bf6edc189d48e35cbe7b2
eff68a4ba8a49417ff56474ee201";
const V5: &str = "0301a1b2c3d40000000000000001648271d3f89231faa5ca09dab28d553fc960
5d73e2665ae5a1f24eb093527071133894e201";
const V6: &str = "0301a1b2c3d4000000000000000278420e59f49b10d4a64e862adbd61a455e40
3c7820cef293c54fdca5a97c2b73fb1ed7ef9db2d3d0e28dcd1ac6";
const V7: &str = "040111223344000000000000000034ff285979178d381b711bb366e5e25c2fab
0c811d96c5fb3d2d17e99381";

#[test]
fn keys_and_key_id_of_14_1() {
    assert_eq!(hex(&Identity::from_private(key(0x00)).public()), STATION_PUBLIC);
    assert_eq!(hex(&Identity::from_private(key(0x20)).public()), PHONE_PUBLIC);
    assert_eq!(hex(&noise::public_key(&key(0x40))), PHONE_EPHEMERAL_PUBLIC);
    assert_eq!(hex(&noise::public_key(&key(0x60))), STATION_EPHEMERAL_PUBLIC);
    assert_eq!(hex(&Identity::from_private(key(0x00)).key_id()), STATION_KEY_ID);
    assert_eq!(device_id(&Identity::from_private(key(0x20)).public()).len(), 16);
}

#[test]
fn v1_probe_request_and_reply() {
    let mut key_id = [0u8; 16];
    key_id.copy_from_slice(&unhex(STATION_KEY_ID));
    let request = Probe { token: 0x0102_0304_0506_0708, key_id, seen: None };
    let mut out = [0u8; 64];
    let n = request.write(&mut out).unwrap();
    let v1a = unhex(
        "0501000000000102030405060708011e1c177be4a37ca2c0eac45a12b4d33700
         000000000000000000000000000000000000",
    );
    assert_eq!(&out[..n], &v1a[..]);
    assert_eq!(Probe::parse(&v1a).unwrap(), request);

    let mut ip = [0u8; 16];
    ip[..4].copy_from_slice(&[192, 168, 1, 23]);
    let reply = Probe { seen: Some(PeerAddr { ip, port: 50123, v6: false }), ..request };
    let n = reply.write(&mut out).unwrap();
    let v1b = unhex(
        "0501000000000102030405060708021e1c177be4a37ca2c0eac45a12b4d33704
         c0a80117000000000000000000000000c3cb",
    );
    assert_eq!(&out[..n], &v1b[..]);
    assert_eq!(Probe::parse(&v1b).unwrap(), reply);
}

#[test]
fn hello_and_welcome_plaintexts_of_14_1() {
    let hello = Hello {
        session: 0x1122_3344,
        purpose: 1,
        features: 0,
        continues: 0,
        secret: [0; 16],
        name: "Test phone".into(),
    };
    let mut out = [0u8; 128];
    let n = hello.write(&mut out).unwrap();
    assert_eq!(n, 39);
    assert_eq!(&out[..n], &unhex(HELLO)[..]);
    assert_eq!(Hello::parse(&unhex(HELLO)).unwrap(), hello);

    let welcome = Welcome {
        session: 0xa1b2_c3d4,
        status: 0,
        start_step: 3,
        features: 0,
        delay_mode: 1,
        grace_seconds: 5,
        name: "WXYZ-FM".into(),
    };
    let n = welcome.write(&mut out).unwrap();
    assert_eq!(n, 18);
    assert_eq!(&out[..n], &unhex(WELCOME)[..]);
    assert_eq!(Welcome::parse(&unhex(WELCOME)).unwrap(), welcome);
}

/// The first headless test of `tracks.md`, track C: `snow` builds V2 and V3 byte for byte from
/// the fixed keys, the handshake hash agrees, and V4 to V7 are the plaintexts of 14.1 under
/// the session's keys, both ways (sealing gives the vector; opening the vector gives the
/// plaintext). The transport keys of 14.2 cannot be read out of `snow` without a feature this
/// crate does not switch on; four ciphertexts and tags agreeing confirms them.
#[test]
fn v2_to_v7_agree_with_snow() {
    let station = Identity::from_private(key(0x00));
    let phone = Identity::from_private(key(0x20));

    // V2: the phone writes handshake-1.
    let mut v2 = [0u8; 256];
    Header { packet_type: PacketType::Handshake1, session: 0, counter: 0 }.write(&mut v2).unwrap();
    let (initiator, n) =
        noise::initiate(phone.private(), &station.public(), &key(0x40), &unhex(HELLO), &mut v2[14..]).unwrap();
    assert_eq!(14 + n, 149);
    assert_eq!(hex(&v2[..14 + n]), hex(&unhex(V2)), "V2 (handshake-1)");

    // The station reads it and learns the phone's key and the hello.
    let mut payload = [0u8; 256];
    let (responder, n) = noise::respond(station.private(), &key(0x60), &unhex(V2)[14..], &mut payload).unwrap();
    assert_eq!(&payload[..n], &unhex(HELLO)[..]);
    assert_eq!(hex(&responder.phone_key), PHONE_PUBLIC);

    // V3: the station writes handshake-2.
    let mut v3 = [0u8; 256];
    Header { packet_type: PacketType::Handshake2, session: 0x1122_3344, counter: 0 }.write(&mut v3).unwrap();
    let (station_keys, n, station_hash) = responder.finish(&unhex(WELCOME), &mut v3[14..]).unwrap();
    assert_eq!(14 + n, 80);
    assert_eq!(hex(&v3[..14 + n]), hex(&unhex(V3)), "V3 (handshake-2)");
    assert_eq!(hex(&station_hash), HANDSHAKE_HASH);

    // The phone reads it.
    let (phone_keys, n, phone_hash) = initiator.finish(&unhex(V3)[14..], &mut payload).unwrap();
    assert_eq!(&payload[..n], &unhex(WELCOME)[..]);
    assert_eq!(hex(&phone_hash), HANDSHAKE_HASH);

    // V4 to V6: phone to station. V7: station to phone.
    let cases = [
        ("V4", V4, V4_PLAIN, 4u8, 0xa1b2_c3d4u32, 0u64, true),
        ("V5", V5, V5_PLAIN, 3, 0xa1b2_c3d4, 1, true),
        ("V6", V6, V6_PLAIN, 3, 0xa1b2_c3d4, 2, true),
        ("V7", V7, V7_PLAIN, 4, 0x1122_3344, 0, false),
    ];
    for (name, datagram, plain, packet_type, session, counter, from_phone) in cases {
        let datagram = unhex(datagram);
        let plain = unhex(plain);
        let (sender, receiver) = if from_phone { (&phone_keys, &station_keys) } else { (&station_keys, &phone_keys) };

        let (header, sealed) = Header::parse(&datagram).unwrap();
        assert_eq!(header.packet_type as u8, packet_type, "{name}");
        assert_eq!(header.session, session, "{name}");
        assert_eq!(header.counter, counter, "{name}");

        let mut opened = [0u8; 128];
        let n = receiver.open(counter, sealed, &mut opened).unwrap_or_else(|| panic!("{name} does not open"));
        assert_eq!(hex(&opened[..n]), hex(&plain), "{name} plaintext");

        let mut built = [0u8; 128];
        header.write(&mut built).unwrap();
        let n = sender.seal(counter, &plain, &mut built[14..]).unwrap();
        assert_eq!(hex(&built[..14 + n]), hex(&datagram), "{name} datagram");

        // The other direction's key, or another counter, must not open it.
        assert!(sender.open(counter, sealed, &mut opened).is_none(), "{name} opened with the wrong key");
        assert!(receiver.open(counter + 1, sealed, &mut opened).is_none(), "{name} opened with the wrong counter");
    }
}

#[test]
fn a_handshake_for_another_station_is_unreadable() {
    let phone = Identity::from_private(key(0x20));
    let other_station = Identity::from_private(key(0x80));
    let mut payload = [0u8; 256];
    assert!(noise::respond(other_station.private(), &key(0x60), &unhex(V2)[14..], &mut payload).is_err());
    // And a damaged one.
    let mut damaged = unhex(V2);
    damaged[100] ^= 1;
    let station = Identity::from_private(key(0x00));
    assert!(noise::respond(station.private(), &key(0x60), &damaged[14..], &mut payload).is_err());
    let _ = phone;
}
