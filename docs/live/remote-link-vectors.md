# Aired Remote Link, version 1: the test vectors, confirmed

`remote-link.md` section 14.2 gives byte strings that were computed from the Noise
specification by a script that does not use `snow`, "to be confirmed with `snow` by track C,
then frozen". This page is that confirmation. `remote-link.md` itself is not changed.

**Result (2026-12-11, track LIVE-C): every vector of 14.1 and 14.2 is confirmed. `snow`
0.10.3 and the contract agree byte for byte. Nothing in section 14 needs correcting. The
vectors are frozen as written there.**

How they were checked: `aired/crates/aired-remote`, with `snow` 0.10.3 (features `std`,
`default-resolver`, `use-curve25519`, `use-chacha20poly1305`, `use-blake2`; pure Rust).
Run them again with

```
cargo test -p aired-remote vectors
cargo test -p aired-remote --test link the_cores_put_v2_v3_and_v4_on_the_wire
cargo test -p aired-remote --test wire vectors
```

## 1. What was confirmed, vector by vector

| Vector (`remote-link.md`) | Confirmed how | Test |
|---|---|---|
| 14.1 the four public keys | X25519 of each private key, through `snow`'s own Curve25519 | `vectors::keys_and_key_id_of_14_1` |
| 14.1 station key id `1e1c177be4a37ca2c0eac45a12b4d337` | first 16 bytes of BLAKE2s-256 of the station's public key, through `snow`'s own BLAKE2s | same |
| V1a, V1b (probe request and reply) | written by the encoder, compared; read back by the decoder | `vectors::v1_probe_request_and_reply` |
| `hello` (39 bytes), `welcome` (18 bytes) | written, compared, read back | `vectors::hello_and_welcome_plaintexts_of_14_1` |
| V4, V7 plaintexts (control) | written message by message, compared, read back | `wire.rs`: `control_vectors_v4_and_v7_of_14_1` |
| V5, V6 plaintexts (audio) | written, compared, read back | `wire.rs`: `audio_vectors_v5_and_v6_of_14_1` |
| **V2**, handshake-1, 149 bytes | `snow` as initiator, with the phone's static key, the station's public key, the prologue, and the phone ephemeral key of 14.1: identical bytes. Then `snow` as responder reads the contract's V2 and gives back the `hello` and the phone's public key | `vectors::v2_to_v7_agree_with_snow` |
| **V3**, handshake-2, 80 bytes | `snow` as responder, with the station ephemeral key of 14.1: identical bytes. Then the initiator reads the contract's V3 and gives back the `welcome` | same |
| Handshake hash `4267…d3dd` | `get_handshake_hash()` at both ends after message 2 | same |
| **V4, V5, V6** (phone → station), **V7** (station → phone) | both ways: sealing the plaintext of 14.1 with `snow`'s stateless transport (nonce = the header's counter, no associated data) gives the contract's datagram; opening the contract's datagram gives the plaintext. Opening with the other direction's key, or with the counter one higher, fails | same |
| Transport keys `8b2f…71b6` and `e8f7…a99b` | **Indirectly.** `snow` only gives out the raw keys with its `risky-raw-split` feature, which this crate does not switch on. Three ciphertexts and tags under the first key and one under the second agree exactly, which they could not under any other key | same |
| V2, V3, V4 again, end to end | a real `Phone` and a real `Station` (the public interface only), given the keys of 14.1 and the "random" values `40 41 … 5f` + `11223344` and `60 61 … 7f` + `a1b2c3d4`, put exactly V2, V3 and V4 on the wire: the phone's first datagram after the handshake is V4, the `state` message that opens the session | `link.rs`: `the_cores_put_v2_v3_and_v4_on_the_wire` |

No disagreement was found between `snow`, the Noise specification (revision 34) and the
contract's script.

## 2. Vectors that 14.3 asks track C to make

Made in this slice (the bytes live in the tests named; they are not repeated here so there is
one copy):

| 14.3 asks for | Where | State |
|---|---|---|
| One vector for every control message kind 1 to 14 | `aired/crates/aired-remote/tests/wire.rs`, `one_of_each()` | made; listed below |
| The replay window: a list of counters and, for each, accept or drop | `aired/crates/aired-remote/src/replay.rs`, `TABLE` | made; listed below |
| The pairing exchange | `link.rs`: `pairing_with_an_invite_and_a_person_who_allows_it` runs it end to end from a fixed seed | behaviour tested; **fixed bytes not frozen yet** (next slice, with the scripted session) |
| Real Opus packets for each rate step | `audio_tx.rs`: `every_step_encodes_what_the_ladder_says` checks each step's packets decode to the right length and channels | behaviour tested; **packet files not frozen yet** (next slice, with the decoder) |
| A scripted session with losses, a stall, a return and a drop | — | **next slice** (needs the jitter buffer) |

### 2.1 One body for every control message kind

The body only (after the message's own 7-byte header: u32 number, u8 kind, u16 length).

| kind | name | value | body |
|---|---|---|---|
| 1 | `state` | microphone open, headphones, battery 87 | `01010057` |
| 2 | `quality` | loss 1.2 %, round trip 38 ms, depth 80 ms, concealed 20 ms, delay to air 210 ms, 4 bars | `000c00260050001400d204` |
| 3 | `set_step` | step 3 | `0300` |
| 4 | `ping` | id 7, clock `00010203` | `0000000700010203` |
| 5 | `pong` | the same two words | `0000000700010203` |
| 6 | `request_air` | after the item on air | `0100` |
| 7 | `leave_air` | why 2 | `02` |
| 8 | `command` | `{"command":"start_break"}` | `7b22636f6d6d616e64223a2273746172745f627265616b227d` |
| 9 | `answer` | to message 5, status 202, `{}` | `0000000500ca7b7d` |
| 10 | `digest` | `{"v":1}` | `7b2276223a317d` |
| 11 | `air` | `stalled`, why 4, countdown 4600 ms, may start a break, "Hold on" | `0504000011f80207486f6c64206f6e` |
| 12 | `bye` | why 4 | `04` |
| 13 | `paired` | allowed | `00` |
| 14 | `notice` | warning, "Muted" | `01054d75746564` |

### 2.2 The replay window

Counters in the order they arrive on one direction of one session; "accept" means new (and,
if the tag is good, recorded), "drop" means seen already or more than 1023 below the highest.

| counter | verdict | why |
|---|---|---|
| 0 | accept | the first |
| 0 | drop | seen |
| 1 | accept | |
| 5 | accept | |
| 3 | accept | below the highest, not seen |
| 3 | drop | seen |
| 5 | drop | seen |
| 2 | accept | |
| 4 | accept | |
| 1500 | accept | a jump of more than the window |
| 1500 | drop | seen |
| 477 | accept | exactly 1023 below the highest: the last counter inside |
| 476 | drop | 1024 below: outside |
| 477 | drop | seen |
| 1499 | accept | |
| 5 | drop | long gone |
| 2523 | accept | a jump of 1023: 1500 is now the last one inside |
| 1500 | drop | inside, and seen |
| 1501 | accept | inside, not seen |
| 1499 | drop | outside now |
| 10000 | accept | |
| 8977 | accept | 1023 below |
| 8976 | drop | 1024 below |
| 2⁶⁴ − 2 | accept | |
| 2⁶⁴ − 2 | drop | seen |
| 2⁶⁴ − 3 | accept | |

(2⁶⁴ − 1 is never sent or accepted: Noise reserves that nonce.)

## 3. Calls made while building against the contract

Places where `remote-link.md` leaves a choice or two of its lines pull apart. Each keeps the
contract's intent; none changes a layout or a vector. They are listed so the contract's owner
can write them in or overrule them.

| # | Call | Why | Cost if wrong |
|---|---|---|---|
| C1 | A keep-alive is sent after **500 ms** of sending nothing, not 1 s | 9.4 has the phone say "reconnecting" after exactly 1 s of hearing nothing; a keep-alive sent at 1 s arrives just too late, so an idle session (no return feed, no digest) would say "reconnecting" every second. 1 s stays the upper bound the contract sets | about 70 bytes a second on an idle session |
| C2 | A bare acknowledgement is sent after 20 ms (the contract says "within 50 ms") | leaves the caller's timer 30 ms of room | none |
| C3 | An invite's secret is tied to the **first phone key that presents it**: that same key may present it again (its handshake-1 is sent to several addresses and again every second), any other key gets status 6. The person at the station is asked once | 10.2 says "marks it used"; taken literally the phone's own second copy of handshake-1 would be refused | none to security: the secret still admits one phone |
| C4 | `hello` and `welcome` may be followed by bytes this version does not know; they are ignored | the same growth rule the contract gives feature bits and control kinds | a stricter reader would reject a later phone |
| C5 | A readable handshake whose `hello` cannot be read (too short, a purpose that is neither 1 nor 2) is answered status 5, "wrong version", if at least its session number can be read; otherwise not at all | "always answered with a status" needs somewhere to send the answer | none |
| C6 | `max_connected: 0` is how a station says "phone remotes are switched off" (status 4) | `StationConfig` in `tracks.md` has no other switch | track B may prefer not to run the core at all |
| C7 | At most 8 phones wait to be allowed at once; a 9th gets status 3 | bounded memory; the contract gives no number | a classroom of phones pairing in the same ten minutes |
| C8 | When all 8 half-open places are taken, a further readable handshake gets no answer (the phone tries again a second later) | "at most 8 half-open sessions exist" | a slower connect while someone replays handshakes at the limit of 5 a second |
| C9 | Two phones that race for the last free place: the one whose session opens second is told `bye` with reason 5 and gets the plain "too many phones" when it tries again | the limit is checked when the handshake is answered and again when the session opens; half-open sessions must not count, or a replayed handshake could keep real phones out | a moment's wrong wording on the losing phone |
| C10 | In an audio packet, a copy length with *back* 0, or *back* without a length, makes the packet invalid | "0 = no copy" covers only the whole field being 0 | a sender that does this loses those frames |
| C11 | A control message of a known kind whose body is too short or holds a value that is not allowed is skipped like an unknown kind, and acknowledged if it was numbered | otherwise it would be sent again for ever | none |
| C12 | A reliable kind that arrives unnumbered (number 0) is ignored | its answer and its request id need a number | none |
| C13 | The drop rule runs **inside the core** (`aired_remote::DropRule`, public, with no clock of its own) and the station core reports its decisions as a new event, `StationEvent::AirLink { phone, change }` (stalled with the grace left, returned, dropped). `tracks.md` lists no such event: it has only `PullInfo.since_last_playable_ms`, which is still filled in | the core must know the rule anyway to decide whether a continuing handshake keeps the grant; one implementation instead of two | track B ignores the event and keeps its own count |
| C14 | `Station::restore_grant(phone, now, since_last_on_air_ms)` is how `aired-live` hands a grant back after its own restart (9.4: "counts the grace from the last line it wrote to its events file"); only then is a `continues` that is "simply not 0" honoured | the core remembers nothing across a restart and must not trust `continues` alone | track B must call it at start-up for a phone that was on air |
| C15 | The phone's own rule (9.4) treats `counting_in` as on air too | a talent about to go on air who loses the station should be told and taken off | a count-in lost to a 5 s gap |
| C16 | After the phone declared the drop itself, its microphone is withheld (frames flagged silence, no Opus packet) **until its `leave_air` is acknowledged**; then it sends real audio again, in standby. A late `air: on_air` from the station in between is not shown | "from that moment" has no stated end; the acknowledgement is when the station knows | none |
| C17 | A phone that hears nothing for 1 s starts its new handshake whether or not it is on air; `continues` is set by the contract's four conditions and nothing else | a station that restarted can only be reached again by a handshake | one handshake's work per second of silence |
| C18 | `Phone::set_battery` (not in `tracks.md`) carries the battery byte of `state` | V4 has a battery of 87; without it the byte is always 255 | none |
