# Aired Remote Link, version 1: the phone-to-station protocol

Contract for Project 6 (design sections 8 and 10). Written before any code, so the station
side (`aired-live`), the protocol core (`aired-remote`), the test client and the phone app
build against the same page.

**What is built now:** a phone on the **same Wi-Fi or LAN** as the station PC. No relay
server, no hole punching, no TCP fallback (owner's decision, 2026-12-11). Everything that
exists only for the relay is marked **deferred, not built now**; section 12 says how it is
added later without changing a packet fixed here.

Approved for this: the `snow` crate (Noise protocol) and its dependencies; the Opus encoder
already in the workspace (`opus`, `audiopus_sys`, libopus 1.3.1).

Lines starting **Call:** are decisions made while writing this page, each with its cost if
wrong. Where this page differs from the design's sketch in section 8.3 it says so.

---

## 1. Shape

- One UDP socket per station, owned by `aired-live`. One UDP socket on the phone.
- One **session** per phone at a time: a Noise IK handshake (one round trip), then encrypted
  **audio** and **control** packets both ways inside that session.
- The phone is the **initiator**; the station is the **responder**. The station never sends
  a packet to an address that has not just sent it a valid one.
- The protocol core does no I/O and reads no clock: it is given datagrams and a time, and
  gives back datagrams, audio and events. The same Rust code runs in the station, the test
  client and the phone.

## 2. Keys and names

| Thing | What |
|---|---|
| Station identity | an X25519 key pair, made once, in `<station dir>/state/identity.key` (the 32 private bytes, readable by the station's user only); the public half as 64 hex characters in `state/identity.pub` |
| Phone identity | an X25519 key pair made once by the remote core in the app's private storage |
| Station key id | the first 16 bytes of BLAKE2s-256(station public key) |
| Device id | the first 8 bytes of BLAKE2s-256(phone public key), written as 16 hex characters. Sources are named `phone:<device id>` |
| Noise protocol name | `Noise_IK_25519_ChaChaPoly_BLAKE2s` |
| Prologue | the 15 ASCII bytes `AiredRemoteLink` followed by the version byte `01` |

**Call:** one identity key **per station** (the design says "per station" in 8.8 and "per
station PC" in 11.4). `aired-live` is one process and one UDP port per station, and a phone
is paired with a station. *Cost if wrong:* Project 2 pairs a PC that runs several stations
with one of several keys, or adds a PC key of its own beside these.

## 3. The datagram

All integers on the wire are **big-endian**. A datagram is at most **1200 bytes**.

**Outer header, 14 bytes, never encrypted:**

| offset | type | field |
|---|---|---|
| 0 | u8 | type: 1 handshake-1, 2 handshake-2, 3 audio, 4 control, 5 probe, 6 relay-wrap (**deferred, not built now**: silently dropped) |
| 1 | u8 | version, `1` |
| 2 | u32 | **receiver's** session number: chosen by the receiver in the handshake. 0 in handshake-1 and probes |
| 6 | u64 | counter. For types 3 and 4 it is also the encryption nonce. 0 in handshakes; an echo token in probes |

A datagram shorter than 14 bytes, longer than 1200, of an unknown type or of another
version is dropped without an answer.

**Session numbers** are random, non-zero 32-bit numbers. Each end chooses the number the
*other* end must put in the header of everything it sends. A receiver finds the session by
this number alone, never by the sender's address.

**Types 3 and 4** carry, after the header, one Noise transport message: the plaintext
encrypted with ChaCha20-Poly1305 under the sender's key for this session, nonce = the
header's counter, no associated data, followed by the 16-byte tag. (This is exactly
`snow`'s stateless transport mode, `write_message(counter, plaintext, out)`.) Each direction
has its own key and its own counter, starting at 0 and rising by 1 with every datagram sent,
audio and control together.

**How the header is protected though it is not encrypted** (the design asks for "protected
against tampering"):

- counter: it is the nonce, so a changed counter fails the tag;
- session number: another number finds another key or none, so the tag fails;
- type: the **first plaintext byte repeats what the packet is** (`00` or `01` for audio,
  `10` for control). A receiver drops a packet whose type and first byte disagree;
- version: fixed for a session by the prologue. A transport packet whose version byte is
  not the session's is dropped.

**Call:** this construction instead of passing the header as associated data, because it
uses only `snow`'s public interface and needs no direct use of a cipher crate. *Cost if
wrong:* none to security as far as this page can tell; a reviewer who prefers associated
data would change the encryption call and every ciphertext vector, not the layouts.

**Replay.** Each end keeps, per session, the highest counter accepted and a 1024-bit window
below it. A counter already seen, or more than 1023 below the highest, is dropped. The tag
is checked **before** the window is updated.

**Roaming.** A valid packet (tag good, counter higher than any accepted so far) from a new
address moves the session's return address to that address. An older or replayed packet
never moves it. This is all a phone needs to change Wi-Fi access point, and later network,
without a new handshake.

## 4. Probe (type 5): finding the station on the LAN

Not encrypted, carries nothing secret. Used when the addresses the phone remembers do not
answer (the station PC got a new address from the router).

| offset | type | request | reply |
|---|---|---|---|
| 0 | header | type 5, session 0, counter = any 64-bit token | the same token |
| 14 | u8 | `1` | `2` |
| 15 | 16 bytes | key id of the station wanted | the station's own key id |
| 31 | u8 | 0 | address family of the sender as the station saw it: 4 or 6 |
| 32 | 16 bytes | 0 | that address (IPv4 in the first 4 bytes, the rest 0) |
| 48 | u16 | 0 | that port |

Both are exactly 50 bytes, so a reply is never larger than what provoked it. A station
answers only a request that names its own key id, and at most 10 a second in all. The phone
sends requests to the remembered addresses and to the network's broadcast address
(`255.255.255.255` and the subnet's) on the station's port, once a second while it is
looking. A reply proves nothing: the phone then starts a handshake to the address the reply
came from, and only the handshake proves it is the station.

The "address as the station saw it" is not needed on a LAN. It is there because the relay
will answer the same packet the same way (**deferred, not built now**).

**Call:** the station's UDP port must not change between restarts, or every paired phone
loses the station when there is no relay to ask. So `live.phones.port: 0` means "take a free
port the first time and keep it in `<station dir>/state/live-port`" (`control-api-live.md`).
*Cost if wrong:* a port another program takes later makes `aired-live` raise an alarm
instead of quietly moving.

## 5. The handshake (types 1 and 2)

Noise IK: the phone already knows the station's public key (from the invite); the station
learns the phone's public key inside message 1.

```
handshake-1  phone → station   header(type 1, session 0, counter 0)
                                | Noise message 1:  e (32) | encrypted s (32 + 16) | encrypted hello (+ 16)
handshake-2  station → phone   header(type 2, session = hello's session number, counter 0)
                                | Noise message 2:  e (32) | encrypted welcome (+ 16)
```

**`hello`** (the payload of message 1):

| offset | type | field |
|---|---|---|
| 0 | u32 | the phone's session number (what the station must put in its headers) |
| 4 | u8 | purpose: 1 session, 2 pairing |
| 5 | u8 | 0 |
| 6 | u16 | feature bits. All 0 now. Bit 0 "can use a relay" is **deferred, not built now**. A receiver ignores bits it does not know |
| 8 | u32 | **continues**: 0 for a fresh start; otherwise the session number the *station* chose for the session this one carries on from (section 9.4) |
| 12 | 16 bytes | the invite's one-time secret when purpose is 2; else zero |
| 28 | u8 | length *n* of the name, 1 to 64 |
| 29 | *n* bytes | the phone's name as the person typed it, UTF-8 ("Sam's phone") |

**`welcome`** (the payload of message 2):

| offset | type | field |
|---|---|---|
| 0 | u32 | the station's session number |
| 4 | u8 | status (table below) |
| 5 | u8 | the rate step to start at (3) |
| 6 | u16 | feature bits, as in hello |
| 8 | u8 | delay mode: 0 quickest, 1 balanced, 2 safest |
| 9 | u8 | grace, in seconds (0 to 15) |
| 10 | u8 | length *n* of the station's name, 1 to 64 |
| 11 | *n* bytes | the station's name, UTF-8 |

| status | meaning | the session then |
|---|---|---|
| 0 | accepted | is up |
| 1 | pairing: waiting for a person at the station to press Allow | is up, control packets only, until a `paired` message (section 7) or 10 minutes |
| 2 | this phone was removed at the station | ends |
| 3 | too many phones are connected (`max_connected`) | ends |
| 4 | phone remotes are switched off at this station | ends |
| 5 | this version of the app is too old or too new | ends |
| 6 | the invite has expired, was used already, or is not this station's | ends |
| 7 | this phone is not paired with this station | ends |

**Station rules.**

- A handshake-1 that Noise cannot read (wrong station key, damaged, replay of garbage) gets
  **no answer**. So a stranger who does not hold the station's public key learns nothing,
  not even that something is listening.
- One that Noise can read is always answered with a status, at most 5 answers a second in
  all and 1 a second per sender address. Refused keys are counted for the
  `live-unknown-device` alarm.
- Until the first valid transport packet arrives on it, a new session is **half open**: at
  most 8 half-open sessions exist, each for at most 5 s, and a half-open session never
  replaces or disturbs the phone's existing session. A recorded handshake-1 played back by
  someone else therefore changes nothing: they cannot send a valid transport packet.
- When the first valid transport packet arrives, the new session replaces any older session
  of the same phone (which is sent `bye` with reason 4).
- The station keeps removed phones' keys (marked revoked) so it can answer 2 instead of 7.

**Phone rules.** Send handshake-1 to every address it knows for the station, 250 ms apart,
again every second, until a handshake-2 that Noise accepts arrives; give up and report
`failed` after 10 s. The first datagram after the handshake is a control packet carrying
`state` (section 7), which also opens the session at the station.

## 6. Audio packets (type 3)

Plaintext:

| offset | type | field |
|---|---|---|
| 0 | u8 | stream: `00` the phone's microphone (phone → station), `01` the return feed (station → phone) |
| 1 | u32 | frame number: counts 20 ms steps since the stream began. A 20 ms frame is 1 more than the one before; a 40 ms frame is 2 more. Never reused in a session |
| 5 | u32 | capture time: the sender's sample counter (48 kHz) at the frame's first sample, modulo 2³² |
| 9 | u8 | flags: bit 0 stereo; bit 1 muted by the talent; bit 2 this frame is nothing but silence; bit 3 the frame is 40 ms; bit 4 muted by the phone's system (a call took the microphone). Bits 5–7 are 0 and ignored |
| 10 | u8 | peak level of the frame before any mute, in −dBFS: 0 = full scale, 126 = −126 or quieter, 255 = not known |
| 11 | u16 | the copy: bits 15–13 = *back* (0 to 7), bits 12–0 = its length *c* in bytes (0 to 1100). 0 = no copy |
| 13 | *c* bytes | the complete Opus packet of frame number (this one − *back*) |
| 13 + *c* | the rest | the Opus packet of this frame. May be empty only when flag bit 2 is set |

Rules both ends follow:

- The sender sends **every** frame at its time: no "discontinuous transmission", no bursts
  of more than 3 frames. A muted or silent frame is still sent (with bit 1, 2 or 4), so the
  station can tell "quiet on purpose" from "gone".
- The level byte is measured before the mute is applied, so meters work while muted and
  before the phone is on air.
- The Opus packet describes itself (its first byte says mono or stereo, the bandwidth and
  the frame length), so the receiver needs no negotiation to decode any rate step.
- Flag bit 0 and bit 3 must agree with the Opus packet; if they do not, the frame is
  treated as lost.

**Different from the design's sketch:** the design had "u16 length of the copy of the
previous frame". The top three bits now say *which* frame the copy is of. **Call:** with
Opus's own FEC already carrying the frame before, a copy of the frame **two** before is
what makes "two losses in a row cost nothing" true. *Cost if wrong:* three bits; a sender
can still send *back* = 1.

## 7. Control packets (type 4)

Plaintext:

| offset | type | field |
|---|---|---|
| 0 | u8 | `10` |
| 1 | u32 | acknowledgement: the highest number *N* such that every reliable message numbered 1 to *N* from the other end has arrived (0 = none yet) |
| 5 | … | zero or more messages, each: u32 number, u8 kind, u16 length *L*, *L* bytes of body |

- **Reliable** messages are numbered 1, 2, 3 … by each end, per session. Unacknowledged
  ones are sent again every 200 ms. At most 32 may be outstanding; a 33rd waits. The
  receiver hands them to its application in order, once each, keeping up to 32 that arrived
  early.
- **Unreliable** messages have number 0: never acknowledged, never sent again; the newest
  one is the one that counts.
- An end that owes an acknowledgement and has nothing else to send sends a control packet
  with no messages within 50 ms.
- An end that has sent nothing at all for 1 s sends a control packet with no messages (the
  keep-alive).
- A message of a kind the receiver does not know is skipped by its length (and acknowledged
  if it was numbered). This is how the protocol grows.

**Messages.** "R" reliable, "U" unreliable. Text is UTF-8.

| kind | name | from | | body |
|---|---|---|---|---|
| 1 | `state` | phone | R | u8 microphone: 0 closed, 1 open. u8 route: bit 0 headphones present, bit 1 a Bluetooth microphone is in use, bit 2 the return is muted because there are no headphones. u8 system: bit 0 the system took the microphone (a call), bit 1 the app is in the background. u8 battery percent, 255 = unknown. Sent first in every session and on every change |
| 2 | `quality` | either | U | what this end hears of the other's audio stream, once a second: u16 loss over the last 3 s, in tenths of a percent; u16 round trip in ms; u16 jitter-buffer depth in ms; u16 concealed ms in the last second; u16 (station only) estimated delay from microphone to air in ms, 0 from the phone; u8 (station only) bars 0–4, 0 from the phone |
| 3 | `set_step` | station | U | u8 rate step 0–5 for the microphone stream; u8 0. Once a second and at once on a change. The phone uses it from its next frame |
| 4 | `ping` | either | U | u32 an id; u32 the sender's own clock in ms (any origin) |
| 5 | `pong` | either | U | the two words of the ping, unchanged. Sent at once. Round trip = the sender's clock now − the echoed word |
| 6 | `request_air` | phone | R | u8 when: 0 now, 1 after the item on air; u8 0 |
| 7 | `leave_air` | phone | R | u8 why: 0 the talent pressed it, 1 the app is going away, 2 the phone heard nothing from the station for 5 s |
| 8 | `command` | phone | R | a control-API command as JSON, at most 1024 bytes (section 10) |
| 9 | `answer` | station | R | u32 the number of the phone's message being answered (kind 6, 7 or 8); u16 a status as the control API would give (200, 202, 400, 403, 409, 503 …); then JSON, at most 1024 bytes: the API's answer, or `{"error":"plain words"}`. 202 to a `request_air` means "the studio is being asked" (`control-api-live.md` 4.2): its JSON carries `expires_at` and `say` |
| 10 | `digest` | station | U | the status digest as JSON, at most 900 bytes (section 11). Once a second and at once on a change |
| 11 | `air` | station | R | u8 air state (section 9.2); u8 why (section 9.3); u32 a countdown in ms (the count-in; the break's time left; while `stalled`, what is left of the grace; else 0); u8 may: bit 0 request air, bit 1 start a break; u8 length and that many bytes of plain words to show |
| 12 | `bye` | either | U ×3 | u8 why: 0 the person disconnected, 1 the app is closing, 2 the station's live audio is shutting down, 3 this phone was removed, 4 a newer session from the same phone took over, 5 idle too long. Sent three times, 50 ms apart; the session ends without waiting |
| 13 | `paired` | station | R | u8 result: 0 allowed, 1 refused, 2 the invite ran out while waiting. After 0 the session is an ordinary one |
| 14 | `notice` | station | R | u8 0 information, 1 warning; u8 length and plain words ("Muted for 10 seconds: the station went back to its music.") |

**Different from the design's sketch:** "hello" is the handshake's payload, not a control
message; "request air" and "leave air" are small messages of their own instead of JSON
commands. **Call:** `leave_air` is carried out by `aired-live` itself, at once, even with
the supervisor dead (it then tells the supervisor for the audit). Coming off the air must
never wait for anything. *Cost if wrong:* the audit line for a talent's own hand-back can be
late; the air is not.

## 8. Rates

### 8.1 The microphone ladder

The station decides the step and tells the phone with `set_step`. Every step uses the Opus
"audio" application (not "voip": no speech-call processing), constrained VBR, 48 kHz input.

| step | channels | Opus bandwidth | bitrate | frame | Opus in-band FEC | expected-loss setting | copy (*back*) |
|---|---|---|---|---|---|---|---|
| 5 | stereo | fullband | 128 kbps | 20 ms | on | 5 % | none |
| 4 | mono | fullband | 96 kbps | 20 ms | on | 5 % | none |
| **3** | mono | fullband | **64 kbps** | 20 ms | on | 10 % | none |
| 2 | mono | fullband | 32 kbps | 20 ms | on | 15 % | 2 |
| 1 | mono | wideband | 16 kbps | 20 ms | on | 20 % | 2 |
| 0 | mono | wideband | 12 kbps | 40 ms | off | 0 | 2 (the previous 40 ms frame) |

A session starts at the step in `welcome` (3). Step 5 is used only when the source's
settings ask for stereo.

**The rule (fixed):** congestion lowers the rate; random loss adds protection. Every second
the station looks at the last 3 s of the microphone stream:

- **down one step** when loss is over the limit for the step in use (step 5, 4, 3: 3 %;
  step 2: 8 %; step 1: 15 %), **or** the round trip has risen more than 100 ms above its
  lowest value of the last 60 s;
- **up one step** after 20 s in a row with loss under 1 % and the round trip within 50 ms
  of that lowest value; never above 4 unless stereo was asked for; never above
  `max_step` for the source;
- at most one change every 3 s.

The numbers are defaults the builder tunes in the simulator (design 8.2); the rule and the
table's shape are fixed.

### 8.2 The return feed

Mono, fullband, 20 ms, FEC on, no copy: 48 kbps; 32 kbps while the phone's `quality` reports
loss over 3 % or a round trip risen by 100 ms; back to 48 kbps after 20 s clean. The phone
does not choose it.

## 9. What both ends must agree on

### 9.1 Receiving audio (the jitter buffer)

- Frames are played in frame-number order. A frame already played, or a duplicate, is
  dropped. A frame number more than 250 (5 s) away from the last one played restarts the
  buffer.
- **Target depth** = the lateness that 99 in 100 of the last 10 s of frames stayed under,
  plus one frame (plus two at steps that carry a copy), kept inside the limits of the
  source's delay mode:

  | mode | limits | used for |
  |---|---|---|
  | 0 quickest | 40–120 ms | a back-and-forth with the studio; **always** for the return feed on the phone |
  | 1 balanced | 60–250 ms | the default |
  | 2 safest | 150–1000 ms | one person talking on a poor connection |

- The buffer **grows at once** when a frame arrives too late to be played, and **shrinks
  slowly**: at most 20 ms every 10 s, by playing very slightly fast, never by cutting.
- **A missing frame *n*** is filled, in this order: (1) a whole copy of *n* found in a
  later packet that has arrived; (2) Opus's FEC for *n* decoded from packet *n* + 1; (3)
  Opus's own concealment, for at most 5 frames in a row (100 ms), after which the stream is
  silent until frames return. Milliseconds made by (2) and (3) are counted as "concealed".
- **Clocks.** The receiver holds its depth at the target by resampling the incoming audio
  by at most ±0.5 %, from the trend of the depth over 10 s or more. Capture times, not wall
  clocks, say where a frame belongs; a gap in capture time is played as that much silence.

### 9.2 Air states

The station owns the truth and sends it in `air` (reliable) and in every digest.

| value | state | meaning |
|---|---|---|
| 0 | `listening` | connected, microphone closed. The phone hears the station |
| 1 | `standby` | microphone open and arriving; not on air |
| 2 | `counting_in` | going on air at the end of the countdown (3 s unless the grant says "now") |
| 3 | `on_air` | this phone's audio is in the live mix |
| 4 | `in_break` | this phone's window is open but a break is playing; the countdown is the break's time left |
| 5 | `stalled` | on air, but no microphone audio for 400 ms: the station is playing its log and waiting out the grace |
| 6 | `off_dropped` | was on air and was dropped. Off until a person acts |
| 7 | `off` | was on air and was taken off (see why) |

`off_dropped` and `off` are shown once and then the state is `standby` or `listening`
again, according to the microphone.

### 9.3 Why (in `air`)

0 nothing to say; 1 the talent asked; 2 an operator at the station; 3 the scheduled time
ended; 4 the connection dropped; 5 silent too long; 6 muted too long; 7 the station was
stopped; 8 this phone was removed; 9 an emergency alert took the air; 10 the open-ended
limit (4 hours) was reached; 11 the station's live audio restarted.

### 9.4 The drop rule

For a phone that is `on_air` (or `in_break`), measured at the station from the arrival of
microphone frames (a frame that can be played, by any of the three ways in 9.1 except
concealment):

| No playable frame for | Station |
|---|---|
| up to 400 ms | plays what the buffer and concealment give |
| **400 ms** | **stall:** fades the log up over 100 ms; state `stalled`. The grant is kept |
| frames return within the **grace** (default 5 s, counted from the last playable frame) | fades the phone back over 300 ms; state `on_air`; same grant |
| the grace runs out | **drop:** the grant is ended for good (`dropped`), state `off_dropped`, alarm. A grant that was dropped never comes back to life |

**The grace is the station's setting `phones.grace_seconds`** (`control-api-live.md` 2.1):
0 to 15 s, default 5 (a provisional default: `docs/api/owner-questions.md`, question 1).
**With a grace of 0 nobody is ever put back on air by itself:** the stall at 400 ms is at
once the drop (the state goes from `on_air` straight to `off_dropped`, never `stalled`), and
`continues` is never honoured. Everything below reads the same with "the grace" as 0.
While `stalled`, the `air` message's countdown is what is left of the grace, so the phone
can say truthfully "If the connection returns in the next 4 seconds you are back on air."

A drop is also declared at once when: a `bye` arrives; a `leave_air` with why 1 or 2
arrives; a new session from the same phone becomes up **without** a valid `continues`;
the phone is removed.

**After a drop the phone is never put back on air by itself.** It goes to `standby` when
its audio returns, hears the station, and is on air again only by an operator's command or
by the talent's own `request_air` where the rules allow one (`control-api-live.md`).

**The same session, or a new one?** Within the grace a phone normally just keeps sending on
its session (roaming, section 3). It may also make a new handshake, but only as a
continuation:

- The phone core sets `continues` to the station's session number of the session it held,
  and only while **all** of these are true: it is the same running core that held it; the
  person has not disconnected; the core has not itself declared the drop (below); no `bye`
  was received.
- The phone may start a continuing handshake once it has heard nothing from the station for
  1 s, and goes on sending on the old session meanwhile.
- The station keeps the grant across a continuing handshake only if the phone's key is the
  same, `continues` names the session that phone last had (or, right after `aired-live`
  itself restarted and remembers no sessions, is simply not 0), the grace has not run out,
  and the grant is not ended. After a restart `aired-live` counts the grace from the last
  line it wrote to its events file while that phone was on air.
- Anything else is a fresh session: the phone is in `standby` or `listening`.

**The phone's own half of the rule.** The phone cannot see whether its microphone frames
arrive. It goes by what it hears from the station:

| Nothing from the station for | Phone core |
|---|---|
| 400 ms | conceals the return feed |
| 1 s | event `connection: reconnecting`; if on air, event `air: stalled` ("Connection trouble. You may not be on air.") |
| **the grace in `welcome`** (5 s by default; never less than 1 s here, also when the station's grace is 0) while on air | declares the drop itself: sends `leave_air` (why 2) on every retry, sends its microphone frames as silence (flag bit 2) from that moment, clears `continues`, event `air: off_dropped` |
| 15 s | the session is over; event `connection: failed` or back to looking (probe, handshake) |

So when the phone says "You are NOT on air", its microphone is no longer being sent, even
if the station can still hear the phone and the phone cannot hear the station.

**The station's session timer:** no valid packet of any kind for 15 s ends the session
(source state `offline`).

### 9.5 Mute

- Mute acts on the phone at once: the frames that follow are silence with flag bit 1 (or
  bit 4 when the system took the microphone). No round trip is needed.
- At the station a muted or silent on-air phone is "a covering source that is quiet": after
  the source's `silence_seconds` (default 10) the station goes back to its log and the grant
  ends (`silent`, why 5 or 6). Unmuting before that changes nothing on air.

### 9.6 Timers and limits in one place

| What | Value |
|---|---|
| Largest datagram | 1200 bytes |
| Replay window | 1024 counters |
| Handshake-1 retry / give up | 1 s / 10 s |
| Half-open sessions | 8, 5 s each |
| Handshake answers | 5 a second in all, 1 a second per address |
| Probe answers | 10 a second in all |
| Reliable message retry / most outstanding | 200 ms / 32 |
| Bare acknowledgement within | 50 ms |
| Keep-alive after | 1 s of sending nothing |
| `set_step`, `quality`, `ping`, `digest` | once a second each |
| Stall | 400 ms without a playable frame |
| Grace | 5 s (setting `phones.grace_seconds`, 0–15; 0 = never back on air by itself), sent in `welcome` |
| Session ends after | 15 s with no valid packet |
| Pairing wait | 10 minutes |
| Phones connected / on air per station | 4 / 2 (settings) |

## 10. Pairing, and what a phone may ask for

### 10.1 The invite

The station makes an invite (control API, `control-api-live.md`); the status page shows it
as a QR code and as a link. Both hold the same text:

```
aired://pair?v=1&st=<station id>&n=<station name, percent-encoded>&k=<station public key>
            &a=<address:port>[,<address:port>…]&s=<secret>&x=<expiry, Unix seconds>
```

`k` is 32 bytes and `s` is 16 random bytes, each in base64url without padding (43 and 22
characters). `a` lists up to 8 addresses of the station PC with the station's UDP port;
IPv6 in square brackets. A relay's name will be one more parameter, `r=` (**deferred, not
built now**); an app that does not know a parameter ignores it. An invite is good for 10
minutes and for one phone.

### 10.2 Pairing

1. The phone sends handshake-1 with purpose 2, the secret, and its name.
2. The station checks the secret (right station, not expired, not used), marks it used,
   records the phone as **waiting**, and answers status 1. A wrong secret is status 6.
3. The station's screens (the built-in page and the app) show "Sam's phone wants to be a
   remote for WXYZ. Allow?". A person allows it (or refuses). No tool, script or assistant
   can: `control-api-live.md` 5.1.
4. The station sends `paired`. From then on the phone connects with purpose 1.

While waiting, the session carries control packets only; audio packets are dropped.

### 10.3 What a paired phone may send

| Message | Carried out when |
|---|---|
| `state`, `quality`, `ping`, `pong`, `bye` | always |
| microphone audio | when its `state` says the microphone is open; it is in standby, heard by nobody |
| `request_air` | passed to the supervisor as `live_on` for this phone and nothing else. Carried out only where `control-api-live.md` section 4.2 says a talent may start (the log window, an operator's permission for this phone, or the station's "paired phones may put themselves on air" setting); otherwise it becomes a request the studio sees, answered 202, and the phone shows "waiting for the studio" |
| `leave_air` | always, at once |
| `command` | only `{"command":"start_break", …}`; anything else is answered 403 |

`aired-live` adds `who` (the phone's name) and `source: "phone"` and sends the command to
the supervisor on 127.0.0.1. The `request_id` it uses is
`rl-<device id>-<station session number in hex>-<message number>`, so a message sent again
is the same command and is never carried out twice. The supervisor's answer, a refusal in
plain words included, goes back in `answer`.

## 11. The status digest

JSON, at most 900 bytes; titles are cut to 60 characters to fit. Every field is always
present; `null` where there is nothing.

```json
{ "v": 1,
  "station": "WXYZ-FM",
  "clock": "2026-12-12T19:20:05-05:00",
  "air": "on_air",
  "mode": "cover",
  "may": ["start_break"],
  "window_ends_in_ms": 4195000,
  "ends_at_next_timed": false,
  "asked_ms_left": null,
  "break_left_ms": null,
  "log_now":  { "kind": "song", "title": "Blue Sky Morning", "artist": "The Harbour Lights", "ends_in_ms": 127000 },
  "log_next": { "kind": "spot", "title": null },
  "next_break": { "break_id": "B1920", "in_ms": 127000, "items": 3, "length_ms": 90000 },
  "next_timed": { "title": "News", "in_ms": 760000 },
  "stopped": false,
  "on_fallback": false,
  "quality": { "bars": 4, "loss_pct": 0.2, "round_trip_ms": 38, "step": 3, "delay_to_air_ms": 210 },
  "contact": { "name": "Pat", "phone": "555-0142" },
  "notice": null }
```

- `window_ends_in_ms` is when this phone's grant (or open log window) ends.
  `ends_at_next_timed` is true when that end **is** the next timed item (the grant was made
  with `until: "next_timed_item"`, the default for a remote started by a button): only then
  may a screen say "News in 2:00: the station takes over then". When it is false the timed
  item plays underneath and the remote stays on air until `window_ends_in_ms`.
- `asked_ms_left`: while this phone's request to go on air is being shown to the studio
  (`control-api-live.md` 4.2), the milliseconds until it lapses; else null.
- `contact` is the station's "who to call" (`control-api-v2.md` 11.4: `GET …/contact`), or
  null when none is set or the Aired has no such route. The name is cut to 30 characters
  and the number to 24 to keep the digest inside its 900 bytes. A phone remote has no API
  key, so this is the only way it learns the number.

- `air` is the name from 9.2. `may` lists what this phone may do right now: `request_air`,
  `start_break`.
- `log_now` / `log_next` are what the log is doing, on air or underneath the phone. Spot and
  other non-song titles are `null` (an advertiser's file name is not shown on a phone).
- `quality.bars`: 4 = loss under 1 % and round trip under 150 ms; 3 = under 3 % and 300 ms;
  2 = loss under 8 %; 1 = under 20 %; 0 = worse, or stalled.
  **The three words** Project 4's screens use: GOOD = 3 or 4 bars, FAIR = 2, POOR = 0 or 1.

## 12. The relay parts: deferred, not built now

Nothing below exists in the first build. It is written so that adding it changes no layout
above.

| Later feature | What it will use that is already fixed |
|---|---|
| Introductions through a relay | a station WebSocket to the relay (needs a TLS client: not approved yet); candidate addresses exchanged as new **control message kinds** (skipped by old receivers) and in the invite's `r=` |
| "Your public address is …" | the **probe** reply's address fields (section 4), answered by the relay |
| Hole punching | handshake-1 sent to several addresses at once (the phone already does this); the station learning addresses from valid packets (roaming, section 3) |
| Forwarding by the relay | the **receiver's session number in the clear header**: the relay forwards by it and cannot read or change anything else. Type **6 relay-wrap** is reserved for the envelope a relay needs around a handshake-1 (which has session 0) |
| TCP fallback | the same datagrams, each with a 2-byte length in front, inside a WebSocket; delay mode forced to 2 |
| Trying a direct path again every 15 s | roaming (section 3) |
| Telling the app the path | `connection` already has the values `relayed` and `tcp`; only `direct` is produced now |
| Feature discovery | the feature bits in `hello` and `welcome` |

A station built now drops type 6, ignores unknown feature bits and control kinds, and
ignores `r=`: a later phone still works with it on the LAN.

## 13. Hostile input

The core must never panic, never allocate without bound, and never change any state
because of a datagram that failed its tag. In particular: lengths inside a control packet
or an audio packet that run past the end make the whole packet invalid (after the tag was
good, this is a bug at the sender; the session goes on). Names and texts that are not valid
UTF-8 are replaced, not rejected. A JSON body over its limit is answered 413.

## 14. Test vectors

### 14.1 Fixed here

Keys for all vectors (X25519 private keys are these 32 bytes as given to the library):

| | private key | public key |
|---|---|---|
| station static | `00 01 02 … 1f` | `8f40c5adb68f25624ae5b214ea767a6ec94d829d3d7b5e1ad1ba6f3e2138285f` |
| phone static | `20 21 22 … 3f` | `358072d6365880d1aeea329adf9121383851ed21a28e3b75e965d0d2cd166254` |
| phone ephemeral | `40 41 42 … 5f` | `79a631eede1bf9c98f12032cdeadd0e7a079398fc786b88cc846ec89af85a51a` |
| station ephemeral | `60 61 62 … 7f` | `675dd574ed7789310b3d2e7681f3790b466c773b1521fecf36577958371ea52f` |

Station key id: `1e1c177be4a37ca2c0eac45a12b4d337`.

**V1a, probe request** (token `0102030405060708`), 50 bytes:

```
0501000000000102030405060708011e1c177be4a37ca2c0eac45a12b4d33700
000000000000000000000000000000000000
```

**V1b, probe reply** (the phone was seen at 192.168.1.23 port 50123), 50 bytes:

```
0501000000000102030405060708021e1c177be4a37ca2c0eac45a12b4d33704
c0a80117000000000000000000000000c3cb
```

**Plaintexts** (exact by this page alone):

| | what | bytes |
|---|---|---|
| hello | session `11223344`, purpose 1, no features, continues 0, no secret, name "Test phone" | `112233440100000000000000` + 16 × `00` + `0a546573742070686f6e65` (39 bytes) |
| welcome | session `a1b2c3d4`, accepted, step 3, balanced, grace 5, name "WXYZ-FM" | `a1b2c3d4000300000105075758595a2d464d` (18 bytes) |
| V4 | control: ack 0; reliable message 1 `state`: microphone open, headphones, battery 87 | `10000000000000000101000401010057` |
| V5 | audio: microphone, frame 0, capture 0, peak −12, no copy, 8 opaque bytes standing in for an Opus packet | `000000000000000000000c0000f8fffe0001020304` |
| V6 | audio: microphone, frame 2, capture 1920, peak −14, a copy of frame 0 (*back* 2, 8 bytes), then 8 opaque bytes | `000000000200000780000e4008f8fffe0001020304f8fffe0005060708` |
| V7 | control from the station: ack 1; unreliable `set_step` 3 | `1000000001000000000300020300` |

The live word's vectors are in `live-ring.md`, section 2.

### 14.2 Computed independently; to be confirmed with `snow` by track C, then frozen

These were computed from the Noise specification (revision 34) by the script in 14.4, which
does not use `snow`. Track C's first test builds the same handshake with `snow`
(`fixed_ephemeral_key_for_testing_only`) and compares. **If `snow` disagrees, `snow` and the
Noise specification win, this section is corrected, and the difference is reported**; after
that these bytes are frozen and both the Rust tests and the app's build check them.

**V2, handshake-1 datagram**, 149 bytes:

```
010100000000000000000000000079a631eede1bf9c98f12032cdeadd0e7a079
398fc786b88cc846ec89af85a51a5a5d3ec50c63b0e0156101cf138f46d05427
ed87f592c2009bab26f178d726e3ff54b774db015b183445dd58f2a44ec98768
c18309d271567c63cd001b873c922bde535a0576ce022677c07f96fea4ee433d
42c3abbad57c6f58a076608bff168988edf838249c
```

**V3, handshake-2 datagram**, 80 bytes:

```
0201112233440000000000000000675dd574ed7789310b3d2e7681f3790b466c
773b1521fecf36577958371ea52fd852721ab0f86f5a036b181bfbb24dcb341d
ea1cf4acc06baede11d6133be603b3c2
```

Handshake hash after message 2: `42671a1fc6794978bf407efdceb756bf3d6502f5d2de9f5bda5e6f5210ccd3dd`.
Transport keys: phone → station `8b2f6bbba15ce6d607c316355f2d3c93f62dcbe39b04eb873b5b2e2812dc71b6`,
station → phone `e8f7da7193cd2dd7834427bc5de410cc7fa42ea2bddb06906a91b23daf60a99b`.

**V4 datagram** (phone → station, type 4, session `a1b2c3d4`, counter 0), 46 bytes:

```
0401a1b2c3d400000000000000000d949eba1835197bf6edc189d48e35cbe7b2
eff68a4ba8a49417ff56474ee201
```

**V5 datagram** (phone → station, type 3, counter 1), 51 bytes:

```
0301a1b2c3d40000000000000001648271d3f89231faa5ca09dab28d553fc960
5d73e2665ae5a1f24eb093527071133894e201
```

**V6 datagram** (phone → station, type 3, counter 2), 59 bytes:

```
0301a1b2c3d4000000000000000278420e59f49b10d4a64e862adbd61a455e40
3c7820cef293c54fdca5a97c2b73fb1ed7ef9db2d3d0e28dcd1ac6
```

**V7 datagram** (station → phone, type 4, session `11223344`, counter 0), 44 bytes:

```
040111223344000000000000000034ff285979178d381b711bb366e5e25c2fab
0c811d96c5fb3d2d17e99381
```

### 14.3 To be generated by track C and frozen (they need the reference implementation)

- Real Opus packets for each rate step from a fixed input (the encoder's output is what the
  vendored libopus 1.3.1 gives; a different build may differ, so these vectors pin the
  decoder's behaviour, not the encoder's bytes): for each step, a packet that a conforming
  decoder turns into the expected number of samples, mono or stereo, 20 or 40 ms.
- A scripted session (handshake, 50 audio packets with losses at fixed places, a stall, a
  return inside the grace, a drop) as a list of datagrams with times, and the events and
  air states each end must report, from a fixed seed.
- The pairing exchange: handshake-1 with purpose 2 and a fixed secret, the `welcome` with
  status 1, the `paired` message.
- One vector for every control message kind 1 to 14.
- The replay window: a list of counters and, for each, accept or drop.

### 14.4 The script behind 14.2

Python 3 with the `cryptography` package. It is a document aid, not part of the build.

```python
import hashlib, hmac, struct
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

H = lambda b: hashlib.blake2s(b).digest()
HM = lambda k, b: hmac.new(k, b, hashlib.blake2s).digest()
def hkdf2(ck, ikm):
    t = HM(ck, ikm); o1 = HM(t, b"\x01"); o2 = HM(t, o1 + b"\x02"); return o1, o2
def aead(k, n, ad, pt): return ChaCha20Poly1305(k).encrypt(b"\0\0\0\0" + struct.pack("<Q", n), pt, ad)
def priv(first): return X25519PrivateKey.from_private_bytes(bytes(range(first, first + 32)))
def pub(p): return p.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
def dh(p, q): return p.exchange(X25519PublicKey.from_public_bytes(q))

class Sym:
    def __init__(self, prologue, rs):
        self.h = H(b"Noise_IK_25519_ChaChaPoly_BLAKE2s"); self.ck = self.h; self.k = None; self.n = 0
        self.mix_hash(prologue); self.mix_hash(rs)
    def mix_hash(self, d): self.h = H(self.h + d)
    def mix_key(self, ikm): self.ck, self.k = hkdf2(self.ck, ikm); self.n = 0
    def enc(self, pt):
        c = aead(self.k, self.n, self.h, pt); self.n += 1; self.mix_hash(c); return c

s_stat, p_stat, p_eph, s_eph = priv(0x00), priv(0x20), priv(0x40), priv(0x60)
S, P, PE, SE = pub(s_stat), pub(p_stat), pub(p_eph), pub(s_eph)
sym = Sym(b"AiredRemoteLink\x01", S)

hello = struct.pack(">IBBHI", 0x11223344, 1, 0, 0, 0) + bytes(16) + bytes([10]) + b"Test phone"
m1 = PE; sym.mix_hash(PE)                       # e
sym.mix_key(dh(p_eph, S))                       # es
m1 += sym.enc(P)                                # s
sym.mix_key(dh(p_stat, S))                      # ss
m1 += sym.enc(hello)
v2 = struct.pack(">BBIQ", 1, 1, 0, 0) + m1

welcome = struct.pack(">IBBHBB", 0xA1B2C3D4, 0, 3, 0, 1, 5) + bytes([7]) + b"WXYZ-FM"
m2 = SE; sym.mix_hash(SE)                       # e
sym.mix_key(dh(s_eph, PE))                      # ee
sym.mix_key(dh(s_eph, P))                       # se
m2 += sym.enc(welcome)
v3 = struct.pack(">BBIQ", 2, 1, 0x11223344, 0) + m2

k_phone_to_station, k_station_to_phone = hkdf2(sym.ck, b"")
def packet(ptype, session, counter, key, plain):
    return struct.pack(">BBIQ", ptype, 1, session, counter) + aead(key, counter, b"", plain)
v4 = packet(4, 0xA1B2C3D4, 0, k_phone_to_station, bytes.fromhex("10000000000000000101000401010057"))
# V5, V6, V7 likewise, with the plaintexts of 14.1 and counters 1, 2 (phone) and 0 (station).
```

## 15. Calls made on this page

| # | Call | Cost if wrong |
|---|---|---|
| L1 | Header protected by construction (nonce, key lookup, repeated type byte, prologue), using `snow`'s stateless transport only | section 3 |
| L2 | Identity key per station | section 2 |
| L3 | The station's UDP port is kept across restarts; LAN discovery by a probe to the broadcast address on that port | section 4. Broadcast is blocked on some guest Wi-Fi: the phone then needs the station's address typed or a new invite |
| L4 | The copy field says which frame it copies; default two back | section 6 |
| L5 | `hello` and `welcome` are the handshake payloads; a readable handshake is always answered with a status, an unreadable one never | a phone with an old invite gets a clear sentence; someone holding the station's public key can tell the station is there |
| L6 | Half-open sessions never disturb a live one | a replayed handshake costs a little memory for 5 s |
| L7 | `continues` lets a new handshake keep a grant inside the grace; a fresh handshake never does | without it a restart of `aired-live` would always need a person; with it a paired phone's own claim "I am the same session" is trusted for 5 s |
| L8 | The phone declares the drop itself after hearing nothing for the grace, and stops sending its microphone | a phone with a one-way fault takes itself off air though the station could still hear it; the alternative is a talent told "not on air" who is |
| L9 | `leave_air` is carried out by `aired-live` without the supervisor | section 7 |
| L10 | The digest is JSON, the rest binary | 900 bytes a second to the phone; easy for the app to grow |
| L11 | Whole copy preferred over FEC when both are there (the design lists FEC first) | none audible; the copy is the original frame |
| L13 | A grace of 0 means "never back on air by itself": no `stalled` state, no `continues`; the phone's own rule never goes under 1 s | 9.4. With 0, a half-second Wi-Fi blip ends the remote until a person acts |
| L14 | The digest carries `ends_at_next_timed`, `asked_ms_left` and the station's `contact` (cut short) | about 90 more bytes a second; the phone's screen needs no API key |
| L12 | No timestamp against replay of handshake-1 (WireGuard has one): phone clocks are not trusted; L6 covers it | a replay makes the station do one handshake's work, rate-limited |

---

## Proposed amendments from LIVE-C

*Written by track LIVE-C (fix round 1, 2026-12-11) for the contract's owner to fold in or
overrule. Nothing above this line was changed. Where the code already does what an amendment
says, the amendment says "built"; where it needs a new protocol version, it says "not built".*

### A1. Keep-alive after 300 ms, not 1 s (section 7, table 9.6) — built

9.6 says "Keep-alive after 1 s of sending nothing"; 9.4 has the phone say "reconnecting" and
start a new handshake after 1 s of hearing nothing. With both at 1 s, an idle session (no
return feed) reconnects every second. The code sends a keep-alive after **300 ms** of sending
nothing, so three in a row must be lost before the 1 s rule fires. Proposed text for 9.6:
"Keep-alive after | 300 ms of sending nothing". Cost: about 120 bytes a second each way on
an idle session.

### A2. An invite is tied to the first phone key that presents it (section 10.2, step 2) — built

10.2 says the station "marks it used" on the first handshake. A phone sends handshake-1 to
every address it knows and again every second, so its own second copy would be refused.
Proposed text: "…checks the secret (right station, not expired, not yet tied to another
phone's key), ties it to this phone's key once its answer has been sent, records the phone
as **waiting** when the phone's first valid transport packet arrives, and answers status 1.
The same key may present the secret again until a person has answered; any other key gets
status 6. Once a person has allowed or refused, the secret is spent for every key."

### A3. What a readable handshake-1 gets (section 5, station rules; table 9.6) — built

The contract says a readable handshake "is always answered with a status, at most 5 answers
a second in all and 1 a second per sender address", and that at most 8 half-open sessions
exist. The security review showed that these two together let one recording of a paired
phone's handshake-1 keep every phone out (the recording used up the answers and the
half-open places), and that the unreadable ones cost a key agreement each with no limit.
Proposed replacement for the second and third station rules:

- **Work before answers.** The station does the costly part (the key agreements) for no
  more than **20 handshake-1 packets a second in all and 4 a second from one IP address**
  (the address, not the port). The rest are dropped unanswered. These limits are counted
  before any key agreement. Packets of sessions that are up (types 3 and 4) are not counted
  against them and are handled first.
- **The same handshake-1 again costs a hash.** While a half-open place exists, a
  byte-for-byte copy of the handshake-1 that made it gets the stored answer again and
  creates nothing; it is recognised by a BLAKE2s hash of the packet, before the work limits
  and without touching them. Stored answers sent again have their own limit, 20 a second in
  all and 4 a second per IP address. So a recording played back, however fast, costs the
  station one key agreement every 5 s and holds one place.
- **Two half-open places per phone key at most.** A third different handshake-1 from the
  same key takes the older of the two. (One place is enough for a phone; the second is so
  that a recording of the phone being played back cannot push the phone's own new handshake
  out in the moment before its first transport packet arrives.) At most 8 places exist, 5 s
  each; when all are taken and the key has fewer than two of them, a further handshake gets
  **no answer** and the phone tries again a second later ("always answered" no longer holds
  there).
- **Answers.** An accepted session handshake (status 0): at most 2 new answers a second per
  phone key. Every other status (1, pairing waits, and the refusals 2 to 7): at most 5 a
  second in all and 1 a second per IP address, as the contract has it now.
- **No answer is longer than the handshake-1 it answers.** The station's name in `welcome`
  is cut short if it must be (it only matters for a handshake-1 whose `hello` is too short to
  be a `hello`).
- **The device list is asked again** when the first valid transport packet arrives: a phone
  removed in between is sent `bye` 3 and gets no session. Removing a phone ends its live
  session and any half-open one at once.

Table 9.6: "Handshake answers | 5 a second in all, 1 a second per address" becomes
"Handshake-1 worked on | 20 a second in all, 4 a second per IP address", "Stored answers
sent again | 20 a second in all, 4 a second per IP address" and "New handshake answers |
status 0: 2 a second per phone key; any other status: 5 a second in all, 1 a second per IP
address". "Half-open sessions | 8, 5 s each" gains "two per phone key".

What is left, all of it about new connections and none about sessions that are up:

- Someone who can send 20 *different* handshake-1 packets a second from more than five
  addresses (made-up packets will do; on the open internet that means forged source
  addresses) uses up the station's handshake work, and new connections wait while it lasts.
  No fixed budget can avoid this; A4's first check makes each such packet cost a hash.
- Someone with **two or more different** recordings of the same phone can keep that phone's
  two places turning over and use up its two answers a second, which keeps *that phone* from
  connecting while they send. Other phones are not affected.
- Someone with recordings of four or more different paired phones, two of each, can fill
  the 8 places and keep every phone out while they send.

A4 closes the last two.

### A4. A counter in `hello`, and a cheap first check (sections 5 and 13, L6 and L12) — not built, needs a new version

`hello` carries no time and no counter, so the station cannot tell an old handshake-1 from a
new one; the code enforces nothing here because there is nothing to enforce, and no wire
change was made. L12 ("no timestamp: phone clocks are not trusted; L6 covers it") does not
hold up: L6 covers the live session, not the places and answers a recording uses.

Proposed for protocol version 2 (a v1 station keeps answering v1 phones as today):

1. `hello` offset 5 (now "u8, 0") stays 0; a new **u64 "handshake counter"** is appended
   after the name. The phone keeps one counter per station, stored with its key, and adds 1
   for every handshake-1 it builds (never reused, also across app restarts; a phone that
   lost its storage pairs again). It need not be a clock, so phone clocks stay untrusted.
2. The station stores, per paired device, the highest counter of a handshake whose session
   **opened** (first valid transport packet), and ignores without an answer any handshake-1
   whose counter is not higher. The stored value survives restarts (it belongs in the device
   list; `KnownDevice` gains `last_handshake_counter: u64` and the station reports a new one
   with an event).
3. Optional, after that: WireGuard's `mac1`, a 16-byte keyed hash of handshake-1 under a key
   derived from the station's public key, checked before any key agreement. It turns away
   packets from someone who does not know the station's public key at the cost of one hash,
   where today they cost a key agreement inside the 20-a-second budget.

With 1 and 2, a recording is worth nothing once its phone has connected again, and L6's
text can become: "a replayed handshake costs one hash".

### A5. Smaller things the code does that the contract does not say — built

- Section 7, `leave_air`: it survives a new handshake. If the session is replaced before the
  station acknowledged it, the phone sends it again on the new session; and while it is
  unacknowledged (or after the phone declared the drop itself) a new handshake carries
  `continues` 0. A handshake-1 already built with `continues` set is thrown away when the
  talent presses leave. The station may therefore see `leave_air` twice for one press.
- Section 9.4, the four conditions for `continues`: add a fifth, "the talent has not asked
  to leave since" (this is the one above, seen from the station).
- Section 5, `hello` name and section 4 station name: characters that are not shown or that
  change the direction of text (controls, U+00AD, U+061C, U+180E, U+200B–U+200F,
  U+2028–U+202E, U+2060–U+206F, U+FEFF, U+FFF9–U+FFFB) are taken out when the name is read;
  a name left empty becomes "?".
- Section 4, probes: an address learnt from a probe reply never replaces a remembered one;
  the phone tries at most 4 such addresses at a time, newest first out.
- Section 5, phone rules: the phone works on at most 20 handshake-2 packets a second for one
  attempt.
- A phone whose identity key is one of the few "low order" X25519 values is not answered.
