# Aired — Project 6: live sources, phone remotes and the internet stream (design, 2026-12-11)

Status: **draft for approval**. Docs only; nothing is built. It covers Project 6 from
`aired/docs/superpowers/specs/2026-12-03-aired-design.md` ("the main design"), the part of
Project 2 (the relay) that phone remotes need, and, because Chris answered "both" to what
"phone streaming" means, the **stream out to listeners** that the main design had under
"Later".

The screens (Project 4, including the phone app's screens) are a sibling design. This one is
the audio and the plumbing, and it states the interface the app builds on (section 9).

Lines marked **(my call)** are Claude's proposals; they are collected in section 20 with what
each costs if it is wrong. Facts about software that is *not* already in the workspace
(licences, maturity, patents) are from Claude's knowledge and were **not looked up today**
(no downloads were allowed for this document); each is marked "to verify" and the existing
licence script (`scripts/dependency-licences.py`) remains the gate before anything is added.

Words a non-engineer may not know are explained where they first appear, and again in the
glossary at the end.

---

## 1. Why

Chris: "the best most stable radio automation around", "easy to use for all skill levels",
controllable by AI, and "don't forget phone streaming and the phone app for live remotes".

A station is not only files. It takes a satellite show, a studio microphone, a high-school
football game called from a phone, and it sends itself out to listeners' phones as well as to
the transmitter. Today a small station does a remote with a paid codec box or a phone call
patched into a mixer, and streams with a separate encoder program fed from a spare sound-card
output. Each is another thing to buy, wire, and have fail at 7 pm on a Friday.

Aired's edge, from the main design: "running on every platform, staying up, phone remotes, and
one-click LRN content". This project delivers the phone remotes and the other live audio, and
the stream out, **without giving up anything the engine build has proven**: two engines making
identical audio from files, a tiny output process that never waits for anything, and a station
that keeps playing whatever else breaks.

## 2. The whole thing in plain words

- A new small program per station, **`aired-live`**, owns every live input: sound-card inputs
  (satellite receiver, studio) and phones. It mixes them, keeps them from clipping, and hands
  the output process finished 10-millisecond pieces of live audio, each carrying one number:
  *how loud the log should be underneath it*.
- **The log never stops playing underneath.** The two engines carry on exactly as today and
  know nothing about live audio. If the live program dies, freezes, or a phone drops, the very
  next piece of audio the output plays is the log at full level. "Back to the log" is not a
  recovery step; it is what happens when live audio is simply not there.
- A **phone** sends its microphone to the station as Opus audio (a free, high-quality codec
  already inside Aired) over a small protocol of our own, encrypted end to end. It goes
  straight from the phone to the station PC whenever the networks allow, and through a small
  rented relay server when they do not. The station's router needs no ports opened.
- The talent **hears the station back** on the phone, without their own voice in it, and can
  **start a break** from the phone.
- A second new program per station, **`aired-stream`**, sends the station to internet
  listeners (Icecast/SHOUTcast servers; MP3 and Opus first). It is a separate process, so the
  internet can never disturb the transmitter feed, and it keeps streaming even if the
  transmitter's sound card is unplugged.
- A **relay** (`aired-relay`), one small program on a small rented server, introduces phones
  to stations and carries the audio only when a direct path is impossible. It must not run on
  today's aired.com server. Whatever happens to it, every station keeps playing its log.

## 3. Goals, non-goals, anti-goals

### Goals

1. A live source on air never weakens the engine guarantees: the engines stay pure functions
   of files; the output's audio callback never allocates, locks, blocks or does I/O.
2. Any fault in live audio (process, phone, network, relay, input card) puts the log back on
   air **within 50 ms** when the live process is gone, and **within 0.5 s** when a phone's
   packets stop, with no person involved.
3. A phone on the same Wi-Fi as the station PC goes on air with: install app, scan a code,
   press a button. No account, no cloud, no router changes.
4. A phone on mobile data reaches a station behind an ordinary router with no ports opened.
5. Talent hears the station back, minus themselves, and can start breaks from the phone.
6. The what-aired record stays truthful: a spot that was covered by live audio is recorded as
   **not aired**.
7. A beginner sets up an internet stream by pasting a server address and password and
   pressing **Test**.
8. Everything except the feel of a real phone and a real card is proven on the headless build
   server (no sound card), with simulated networks.

### Non-goals (this project)

- The screens (Project 4). This design fixes the data and commands they use.
- Accounts on aired.com, the music scheduler, self-update (rest of Project 2).
- A profanity delay ("dump button") for live audio. Listed under Later (section 21).
- Call-in listeners on air (telephone hybrids, call screening). Later.
- A guest joining from a web browser with nothing installed. Later; the design leaves room.
- Air-chain processing. The live path has a **safety limiter** only (it stops clipping; it is
  not there to make the station louder). **(my call)**: this is a narrow exception to the main
  design's "no limiting" non-goal, because a shouted word into a phone must not reach the
  transmitter as distortion.
- Generating Emergency Alert System tones. Aired never does (section 14).

### Anti-goals (never do these)

- Dead air caused by a live feature. If in doubt, the log plays.
- An engine reading anything live, or the output process doing networking, decoding or mixing
  decisions.
- A reconnecting phone going back on air by itself after a real drop (section 8.9).
- Covering a paid spot with live audio without the log saying so.
- Station audio through aired.com in normal running. Phone audio is relayed only when no
  direct path exists, and never on today's aired.com server. Listener audio is not hosted by
  Aired at all in this project (section 13.8).
- A station having to open a router port.
- Any dependency that is not permissively licensed, without Chris's explicit exception. (One
  exception is requested: the MP3 encoder, section 19.)

## 4. Constraints (what is true today, checked in the code)

- Audio moves in **10 ms blocks** (480 stereo frames at 48 kHz, 32-bit float), numbered since
  1970. Each engine writes its own shared-memory **ring** (64 slots) and keeps 300 ms ahead
  (the look-ahead, 100 to 500 ms).
- The output process (`aired-output`) already has the hook this project needs:
  `aired_ring::Role::Live` exists (`live.ring`), the output opens it as its fourth source, and
  `aired_output::select_block` picks engine A, else B, else fallback, else silence, **then adds
  the live block if there is one**, then clamps to ±1.0. What is missing: the log's level
  cannot be lowered under the live audio, the source record does not say live was on, and
  nothing writes `live.ring` except a test tone (`aired-testsource --signal live-tone`).
- Every ring slot has a spare, always-zero 64-bit word after its stamp
  (`crates/aired-ring/src/ring.rs`: "Stamp u64, a zero u64, then the samples"). The output's
  control block (version 2, 128 bytes) has a spare 32-bit word at offset 60.
- The supervisor (`aired-station`) is not in the audio path and must stay that way. The
  silence watch reads the main output's level about ten times a second and can force the
  fallback with a lease that expires by itself.
- Commands that change what the engines render (skip, stop, play_now) are heard 0.4 to 0.5 s
  after they are sent (look-ahead plus margin). Live audio does not pass through the engines,
  so it is not subject to that delay.
- The log format has a `command` item kind that takes no time and that engines ignore. An
  unknown `kind` is an error.
- libopus 1.3.1 (BSD-3-Clause, with the royalty-free patent grants named in its COPYING) is
  already vendored through `audiopus_sys` and used for decoding in `aired-media`. The `opus`
  crate (MIT/Apache-2.0) already exposes the **encoder**, in-band FEC, packet-loss settings
  and loss concealment (`decode_float(.., fec)`), so Opus encoding needs **no new download**.
- `aired-sound` has output streams only (cpal, PortAudio, null). It has no input side yet.
- The station has no TLS code and no async runtime, by choice: the control API is Aired's own
  small bounded server because a library (`tiny_http`) could be made to abort the process.
  New network code here follows the same habit: small, bounded, std threads.
- Test hardware: the headless build server rvc-125 (no sound card), Chris's Windows 11 PC
  (Realtek, a USB mic), a Windows test PC. No Mac. No pro card. Phones: unknown (section 22).
- On a Mac a background service cannot get microphone permission (main design, "Running in
  the background"); card inputs there need the logged-in-session fallback.

## 5. Approaches considered

### 5.1 Where live audio joins

| Approach | What it means | Verdict |
|---|---|---|
| **A. A separate `aired-live` process writes a live ring; the output adds it and lowers the log by a gain the live block itself carries** | Engines untouched. Output gains one multiply and one ramp. No live block = log at full level. | **Chosen.** |
| B. Engines mix live audio | Engines read live rings and mix | Rejected. Engines stop being pure functions of files: A and B would no longer be bit-identical, the look-ahead would add 300 ms to every microphone, and a bad live input could crash both engines at once. |
| C. The output process owns inputs and mixes | Card inputs opened in `aired-output`; decoding and jitter buffers there | Rejected. Every byte of audio lost in the engine tests was lost in the output process; it must stay tiny. Networking in it is out of the question. |
| D. A third "live engine" that replaces A/B while live | Output switches to a live engine ring | Rejected. Switching *sources* means a dead live engine leaves the output choosing again after a miss; A already gives that for free and also allows talk-over. |
| E. An external mixer does it; Aired only plays files | What stations do today | Rejected by Chris's decision "Aired mixes live audio itself", but it remains possible: a station can still wire Aired into a console. |

A wins because the failure behaviour is a consequence of the design rather than a feature of
it: the output never has to *decide* that live has failed. It reads block *k* of the live
ring; if that block is not there, intact, the log plays at full level. This is the main
design's own call ("a separate live-mix process per station hands the output process ready
blocks"), kept, with one addition: the block carries the log's gain.

### 5.2 Mixing or switching

Both are needed, and one mechanism gives both: every live block carries a **programme gain**
between 0 and 1.

- **Over** (mix): live on top, log lowered by a set amount (talking over a song intro or a
  bed). Programme gain e.g. 0.18 (−15 dB).
- **Cover** (switch): live replaces the log on air; programme gain 0. The log keeps moving
  underneath, silent.
- No live block: programme gain is 1.

A hard "switch" inside the output (play live *instead of* the programme) was considered and
rejected: it is the same thing as gain 0, but cannot fade.

### 5.3 Phone transport

Section 10 compares WebRTC, plain RTP/SRTP, a small custom protocol, SRT/RIST, QUIC-based
stacks and a WebSocket fallback. **Chosen: a small custom UDP protocol ("Aired Remote Link")
carrying Opus, written once in Rust and used by the station, the relay, the phone app and the
test client; with the same packets inside a TLS WebSocket as the fallback for networks that
block UDP.**

### 5.4 Where the stream encoder taps the audio

| Approach | Verdict |
|---|---|
| **A. `aired-stream` is an output with no sound card**: it reads the same rings by the same rule as `aired-output`, paced by the computer's clock, and feeds encoders | **Chosen.** Independent of every sound card; uses code already proven; a fault in it cannot reach the transmitter's process. |
| B. The transmitter's output process copies what it played into an extra ring | Rejected. Adds work to the one callback that must not grow, and the stream would die with the sound card. |
| C. Loop a spare sound-card output into a separate encoder program | What stations do today. Still works; not needed. |

---

## 6. Architecture

```
Station PC, per station (new parts marked *)

 files ─► engine A ─► engine-a.ring ─┐
 files ─► engine B ─► engine-b.ring ─┤
          fallback ─► fallback.ring ─┤
                                     ├─► aired-output (one per sound device) ─► transmitter
 card inputs ─┐                      │      picks A, else B, else fallback, else silence;
 phones ──────┼─► *aired-live ─► live.ring   × programme gain from the live block; + live block
 (UDP / relay)│        │             │
              │        │             └─► *aired-stream (no sound card) ─► MP3 / Opus encoders
              │        │                      same rule, same rings          ─► Icecast / SHOUTcast
              │        └─ reads engine rings read-only for the talent's return feed
 closures ───►*aired-gpio ─► control API (127.0.0.1) ─► supervisor

 supervisor: starts and watches all of the above; control API; alarms; what aired; audit

Rented server (not aired.com's):  *aired-relay  introductions + relayed audio when needed
Phone:  app screens (Project 4) on top of *the remote core (this project, section 9)
```

### 6.1 New processes

| Process | One per | Does | If it dies |
|---|---|---|---|
| `aired-live` | station (only if the station has live sources configured) | opens card inputs; talks to phones; decodes, buffers, mixes, limits; writes `live.ring`; makes each phone's return feed; records feeds to files | the log is on air at full level from the next block; supervisor restarts it |
| `aired-stream` | station (only if streams are configured) | reads the rings like an output; encodes; sends to stream servers; sends now-playing | online listeners lose the stream for a second or two; transmitter untouched |
| `aired-gpio` | PC (only if closures are configured) | reads and drives relay closures; turns them into control-API commands | closures stop; audio untouched |
| `aired-relay` | rented server | introduces phones to stations; forwards encrypted packets when asked | new mobile-data remotes cannot connect; everything else carries on |

All three station processes are started, watched (heartbeat, 5 s hang rule), restarted and
adopted by the supervisor exactly like the existing ones. None is in the path between the
engines and the transmitter.

**An amendment to the main design.** It says the link process is "the only process that talks
to aired.com". That stays true for the web app. But `aired-live` talks to phones and to the
relay's audio port directly, and `aired-stream` talks to the station's stream server, because
audio hopping through another process would add delay and a second thing to fail. **(my call)**

### 6.2 The live ring (the interface everything else depends on)

`live.ring` is an ordinary ring of the existing kind and geometry (stereo, 480 frames, 64
slots), written by `aired-live` only. Two things are defined on top:

1. **The live word.** The spare 64-bit word in each slot, zero today, becomes:

   | bits | meaning |
   |---|---|
   | 0–15 | **programme attenuation** *a*, 0 to 65535. Programme gain = 1 − *a*/65535. **0 means "leave the log alone"**, so a block written by today's test tone behaves exactly as today. |
   | 16–17 | class, for the record: 0 none (monitoring only, should not occur on air), 1 over, 2 cover, 3 priority (EAS pass-through, section 14) |
   | 18–31 | mix number: which set of sources is in this block (looked up in `aired-live`'s own events file; the output does not interpret it) |
   | 32–63 | zero, reserved |

   The word is written and read inside the slot's existing stamp check, so a block and its
   word are always from the same write.

2. **The lead.** `aired-live` writes block *k* when the furthest playhead of the station's
   outputs is at *k* − `lead_blocks`. Default **3 blocks (30 ms)**, settable 2 to 10. This is
   the only buffering between a mixed live sample and the output, and it is what protects the
   live audio from the live process being held up for a few milliseconds. A block that arrives
   too late is simply not there when the output looks; the log plays for those 10 ms and
   `aired-live` counts it (`live_late`).

### 6.3 What changes in the output process (and what must not)

Inside `select_block`, after the programme block is chosen and before the clamp:

```
g_target = live block present ? gain from its live word : 1.0
ramp the programme samples linearly from g_prev to g_target across this block
add the live samples (if present)
g_prev = g_target
```

- No live block ⇒ `g_target` = 1.0 ⇒ after at most one 10 ms ramp, the output is
  **bit-identical to today's**. When `g_prev` and `g_target` are both exactly 1.0 the
  multiply is skipped, so a station with no live sources renders exactly the same bytes as
  before. This is tested (section 16).
- A fade is made by `aired-live` writing successive blocks with stepping gains; the output
  joins them with straight lines. The output holds one extra `f32` of state.
- The source record gains live runs. The callback already hands `SourceChange` records to the
  main thread through a wait-free queue; a change of live class (none/over/cover/priority)
  becomes one more kind of change. New events-file lines:
  `{"kind":"live","block":N,"class":"cover","mix":7}` opens a run;
  `{"kind":"live","block":M,"class":"none"}` ends it; `live_at` checkpoints every 5 s like
  `source_at`; the reading rule is the same as for `source`.
- The control block's spare word at offset 60 becomes "live class of the last fetched block"
  (low 2 bits) so the supervisor can see it without reading files. Version stays 2: zero
  still means what it meant. (The builder may bump the version instead if a mixed install is
  possible; it is not possible with one installer.)
- Unchanged: no allocation, lock, I/O or panic in the callback; the output reads no files,
  knows no logs, does no networking; the clamp stays the last step.
- The silence watch's forced fallback still works under live audio: the live block is added to
  whichever base was chosen.

This is the only change to proven code on the audio path. It gets one owner, the heaviest
review, and a before/after proof run.

### 6.4 `aired-live` inside

Threads (std threads, no async runtime **(my call)**):

- **Mix thread**, raised priority, wakes every 10 ms on the output's playhead (read from the
  control files with the existing `Playheads` code). For block *k* it pulls 480 frames from
  each active source's buffer, applies each source's gain and its on/off fade, sums, runs the
  limiter, writes the block and its live word. It never waits on a socket, a device or a file.
  It also writes each phone's return mix into that phone's send queue (section 8.6).
- **One capture callback per card input** (through `aired-sound`'s new input side), pushing
  frames into a wait-free queue (`rtrb`, already a dependency). A small-ratio resampler (the
  one in `aired_output::clock`) keeps each card on the block clock, as the output does for
  its own card.
- **One network thread** owning the UDP socket(s): receives packets, hands them to the
  protocol core, pushes decoded audio into each phone's jitter buffer; sends return audio.
- **One housekeeping thread**: reads the published log and the live command list, writes the
  events file and heartbeat, records feeds to disk, talks to the relay.

**What is on air is a pure function of things on disk plus what `aired-live` hears**, decided
per block:

1. `live` items in the published log (section 7.1), read with `aired-log`'s own `in_force`
   rule, the same way engines read logs. So a scheduled satellite show goes on air with the
   supervisor dead.
2. `<station dir>/state/live.jsonl`: operator and phone commands, appended only by the
   supervisor: `{"kind":"on"|"off"|"level","grant":"g123","source":"phone:7f3a","mode":"cover",
   "from_block":N,"until_block":M|null,"by":"..."}`. A later record wins from its block on,
   exactly the rule of `commands.jsonl`.
3. `commands.jsonl` (stop/resume): **a stopped station is silent, live included.**
   `aired-live` applies the same stop rule and fade the engines do.
4. `aired-live`'s own health rules (a source with no audio, a dropped phone), recorded in
   `<runtime dir>/<station>/live.events.jsonl`. A grant that `aired-live` has recorded a drop
   against is **void** and stays void across a restart of `aired-live`.

Because none of this passes through the engines, a go-live or a drop is heard at the next
block the mix thread writes: about `lead_blocks` (30 ms) after the decision, not 0.4 s.

### 6.5 Levels and the limiter

- Each source has a fixed **gain** in dB (its "trim"), set when the source is set up, with a
  meter. Phones also send their own microphone level in every packet, so meters work before a
  phone is on air.
- **Safety limiter** on the live mix: look-ahead 5 ms, ceiling **−3 dBFS**, release 100 ms,
  stereo-linked. Below the ceiling it does nothing at all. Cost: 5 ms of delay.
- **Over** mode cannot clip by construction: settings are refused unless
  `ceiling (0.708) + programme gain when live (default 0.178) ≤ 1.0`. The output's clamp
  remains the last backstop.
- Fades: live on 30 ms; programme down 300 ms for a planned start, 100 ms for a hot start;
  programme back up 200 ms. All settings.
- Loudness: files are levelled to −18 LUFS. A source's trim is set so normal speech sits near
  the same loudness; the set-up screen shows "too quiet / good / too loud" from a 10 s
  measurement (same R128 code already in `aired-media`). No automatic gain riding on air
  **(my call)**: it pumps, and stations have processors.
- The priority class (EAS pass-through) bypasses the limiter and trim entirely: unity gain.

### 6.6 Delay budget, microphone to transmitter

"Delay" here is the time from sound entering a microphone to the same sound leaving the
station's output card.

**Card input (studio mic, satellite):**

| Stage | Pro card (ASIO, 256-frame periods) | Everyday card (WASAPI shared) |
|---|---|---|
| Input card and driver | 5–8 ms | 15–30 ms |
| Clock resampler and queue | 2–5 ms | 2–5 ms |
| Assembling a 10 ms block | up to 10 ms | up to 10 ms |
| Limiter look-ahead | 5 ms | 5 ms |
| Lead (3 blocks) | 30 ms | 30 ms |
| Output: resampler, card period, driver | 8–12 ms | 20–40 ms |
| **Total** | **about 60–70 ms; target ≤ 75 ms** | **about 80–120 ms** |

Plainly: this is fine for listeners and for a satellite feed, but **an announcer must not
monitor their own voice from Aired's output**: beyond about 15 ms your own voice in headphones
sounds like an echo. A studio microphone is monitored at the console or interface, before
Aired, as in any studio. The lead can be lowered to 2 blocks on a good PC (−10 ms).

**Phone:**

| Stage | Typical |
|---|---|
| Phone microphone and system audio | 10–40 ms (some Android phones more) |
| Opus encoding (20 ms frames + 6.5 ms look-ahead) | 26.5 ms |
| Network, direct | 10–30 ms Wi-Fi, 40–100 ms mobile data |
| Network, relayed | add 20–60 ms |
| Jitter buffer (section 8.3) | 60–120 ms, more on a bad connection |
| Limiter + lead + output | 45–60 ms |
| **Total** | **about 180–300 ms direct; 250–400 ms relayed; up to 700 ms on a very bad connection in "Safe" mode** |

That is as good as a hardware codec on the same networks and far better than a satellite hop.
It is too long for the talent to hear *themselves* back, which is why the return feed leaves
their voice out (section 8.6).

---

## 7. Putting a source on air

### 7.1 From the log: a `live` item

New item kind `live` in the Aired log format. Like `command`, it **takes no time in the
running order and engines ignore it**; the songs and spots around it are the log that plays
underneath and that the station falls back to.

```json
{ "id": "L0900", "kind": "live", "time": "2026-12-12T09:00:00-05:00", "timing": "hard",
  "source": "sat-1", "until": "2026-12-12T10:00:00-05:00",
  "mode": "cover", "cover_spots": false, "talent_may_start": false,
  "title": "The Morning Network Show" }
```

| Field | Meaning |
|---|---|
| `source` | a source id from the settings (`sat-1`, `studio`), a paired phone (`phone:<device>`), or `phone:any` (any paired phone allowed for this station) |
| `until` | when the window closes (required; at most 24 h after `time`) |
| `mode` | `cover` (default) or `over` |
| `cover_spots` | default `false`: **items of kind `spot` are never covered.** When the log underneath reaches a spot, the live audio fades out, the spot airs, and live returns after the break's last item. `true` only for a show that carries its own commercials. |
| `talent_may_start` | default `false` for phones: the window opens with the phone in standby and it goes on air when an operator says so. `true`: the talent's own On Air button works inside the window. Card sources ignore this and go on at `time`. |
| `title` | what the status page and the record show |

Rules:

- At `time` (to the block), if the source **has audio** (connected, and above the silence
  level in the last 2 s), `aired-live` fades it on. If it has none, nothing changes on air,
  the alarm `live-missing:<source>` is raised ("The 9:00 network show has no audio from
  'Satellite 1'. The log is playing instead."), and it is put on the moment audio appears
  (card sources) or by the phone rule (phones).
- At `until` it fades off. A well-made log has a hard item at `until`, so the log starts a
  fresh item exactly as the show ends. If it does not, the log is joined wherever it is.
- A log reload follows the existing takeover rule, with one difference: a `live` item that is
  already on air is ended only by its own `until`, by a command, or by a new version of the
  log that removes or shortens it (taking effect 2 s ahead like any reload). This is the one
  place live differs from "a stretch on air never changes", because a wrong live window must
  be fixable at once.
- `aired-log` accepts the new kind and fields; `aired-render` treats `live` exactly like
  `command`. That is the whole change to the engines: they still read only files, and A and B
  still agree.

**What plays underneath is the scheduler's choice** (Project 2): normally music or a standby
show, so that a failed remote sounds like the station and not like a fault.

### 7.2 From a person: go live now

New control-API commands (same envelope as today: `reason` required, `who`, `request_id`):

```text
{"command":"live_on","source":"phone:7f3a","mode":"cover","until":"2026-12-12T20:30:00-05:00","reason":"football"}
{"command":"live_off","source":"phone:7f3a","reason":"game over"}      // "source":"all" allowed
{"command":"live_level","source":"studio","gain_db":-4.0,"reason":"too hot"}
{"command":"start_break","break_id":"B1920","reason":"talent"}          // break_id optional: the next one
```

- `live_on` is refused (409) if the source has no audio right now ("'Sam's phone' is
  connected but silent, so it was not put on air"). `until` is optional; without it the
  source stays on until `live_off`, a drop, or 4 hours **(my call)**, whichever is first, with
  a warning alarm at 3 h 50 min. An open-ended live with nobody watching is how stations end
  up broadcasting a pocket.
- `live_off` always works and always returns the station to the log. It can never cause
  silence, so it is the safe way out for people and tools alike.
- The answer carries `from_block` and `heard_at` like other commands; for live commands that
  is about 50 ms after the command is taken, not 0.4 s.
- Every one is in the audit, as today.

### 7.3 Breaks during a live show

- By default a break airs **when the log reaches it** (`cover_spots: false`): the talent's
  phone shows a countdown ("Break in 0:20"), the live audio fades out, the spots play, the
  live audio returns ("Back on air in 0:05").
- **`start_break`** starts it early: it is `play_now` on the first item of the named (or
  next) break inside the stretch on air, which the engines already support, so the break
  starts about 0.4 s after the press and the log carries on from there. The live cover lifts
  for the break's items and returns after the last one. If no break remains in the stretch it
  is refused in plain words.
- A satellite receiver's "local break" closure is mapped to the same `start_break`
  (section 14). One mechanism for a phone button, a studio button and a relay.

**Not in this project: the log *waiting* for the talent** (the live-assist "stop and start"
way of working, where a song does not begin until someone presses Start). That needs the
engines to pause the running order from a record on disk. A safe shape exists (a pause that
expires by itself unless renewed, so a dead supervisor cannot leave a station paused) and is
sketched in section 21; it belongs with Project 4's live assist, which needs the same thing,
and the two designs should agree it once.

### 7.4 What the record of what aired says

- **A row for each time a live source was on air:**

  ```text
  {"kind":"live","source":"phone:7f3a","title":"Sam at the stadium","grant":"g123",
   "log_item":"L1900"|null,"mode":"cover","start":"…","end":"…","on_air_ms":3541200,
   "ended":"complete"|"operator"|"dropped"|"silent"|"window_closed"|"stopped",
   "path":"direct"|"relayed"|"tcp"|"card","faults":["dropout 2300 ms","concealed 480 ms"],
   "by":"Sam (phone)"}
  ```

  `on_air_ms` comes from the main output's own record of live blocks it actually mixed (the
  new `live` runs), not from what was intended. A break inside a show ends one row and
  starts another.
- **Items underneath.** Blocks where the output's programme gain was below −20 dB do not
  count toward an item's `on_air_ms`. An item mostly covered gets
  `"ended":"covered","aired":false,"faults":["covered by live 187000 ms"]`. In **over** mode
  (gain above −20 dB) the item counts as aired, with `"faults":["live over 12000 ms"]`.
  Affidavits (Project 5) must treat `covered` as not aired.
- The existing 500 ms / one-tenth rule then decides `aired` as before, on the reduced count.

### 7.5 The silence watch and live sources

Today: 20 s of silence on the main output while it plays an engine switches every output to
the fallback audio.

With live:

- The watch judges the output's level **after** the live mix, as now. Live audio counts as
  sound.
- **A covering source that goes quiet is taken off air; the fallback is not forced.**
  `aired-live` itself measures each on-air source. If a source in **cover** mode is below the
  silence level for `live_silence_seconds` (default **10 s**; per source; talk shows with long
  pauses may raise it, a satellite music feed may lower it), `aired-live` fades the log back
  up and records the grant as ended `silent`; the supervisor raises `live-silent:<source>`.
  This is faster and kinder than the 20 s watch, and the log is right there underneath.
- If the log underneath is itself silent, the ordinary watch then runs exactly as today.
- While any source is on air in cover mode the supervisor's own watch does not start a
  fallback switch (the output is silent because of the live source, and `aired-live` owns
  that decision); it resumes the moment the cover ends. If `aired-live`'s heartbeat is stale,
  the cover has already ended at the output (no blocks), so the watch is back in force by
  itself.
- A phone's talent pressing **Mute** on the app is deliberate quiet: after 10 s the same rule
  returns the station to the log, and the app says so before they press ("Muting for more
  than 10 seconds puts the station back on its music").

---

## 8. The phone remote, concretely

### 8.1 Codec

**Opus**, the codec in WhatsApp, Zoom and most broadcast codec boxes. Free of royalties
(BSD-licensed library; patent grants from Xiph, Microsoft and Broadcom), already vendored and
approved in this workspace for decoding; the encoder is the same library.

- 48 kHz, **20 ms frames**, constrained VBR, complexity 10 on the station, 5–8 on phones.
- **Mono by default** (a phone microphone is mono). Stereo is an option for a phone with a
  stereo interface plugged in.
- libopus 1.3.1 is what is vendored. Newer libopus (1.5) has much better loss concealment
  ("deep PLC"), but only with large optional model files; staying on 1.3.1 keeps one audited
  copy **(my call)**. The wire format does not change if it is upgraded later.

### 8.2 The bitrate ladder

The phone steps down when the connection gets worse and back up when it recovers. The station
decides (it sees the losses) and tells the phone once a second.

| Step | Audio | Bitrate | Protection | Used when |
|---|---|---|---|---|
| 5 | stereo, full band | 128 kbps | FEC | opt-in "music" setting, good Wi-Fi |
| 4 | mono, full band | 96 kbps | FEC | very good connection |
| **3** | mono, full band | **64 kbps** | FEC | **start here** |
| 2 | mono, full band | 32 kbps | FEC + copy of previous frame | loss over 3 % or delay rising |
| 1 | mono, wide band | 16 kbps | FEC + copy of previous frame | loss over 8 % |
| 0 | mono, wide band, 40 ms frames | 12 kbps | copy of previous frame | last resort; still clearly speech |

- **FEC** (forward error correction): each Opus packet carries a low-quality copy of the
  previous frame, so one lost packet costs nothing if the next arrives. Built into Opus.
- **Copy of previous frame**: at low rates the previous packet's Opus data rides along whole
  (a few kbps), covering two losses in a row.
- Step down when, over 3 s, loss exceeds the row's limit **or** the round-trip time has risen
  by more than 100 ms over its recent minimum (the link is congested, and sending more
  protection would make it worse). Step up one row after 20 s clean. The numbers are the
  builder's to tune in the simulator; the rule that congestion lowers the rate and random
  loss adds protection is fixed.
- On the wire, step 3 is about 95 kbps with headers; a one-hour remote uses about 45 MB each
  way.

### 8.3 Packets

All integers big-endian. One UDP datagram, at most 1200 bytes:

```
outer (not encrypted, but protected against tampering):
  u8   type      1 handshake-1, 2 handshake-2, 3 audio, 4 control, 5 probe, 6 relay-wrap
  u8   version   1
  u32  receiver session number   (chosen by the receiver in the handshake; lets either end
                                  and the relay recognise a session whatever address it
                                  comes from, so a phone that changes network keeps going)
  u64  counter   (also the encryption nonce; replays and anything older than a 1024-packet
                  window are thrown away)
encrypted, then a 16-byte tag:
  audio:
    u8   stream     0 microphone, 1 return feed
    u32  frame number (in 20 ms units since the stream began)
    u32  capture time, 48 kHz samples
    u8   flags      bit0 stereo, bit1 muted by talent, bit2 nothing-but-silence, bit3 40 ms
    u8   microphone peak level, −dBFS
    u16  length of the copy of the previous frame (0 = none), then those bytes
    …    the Opus frame
  control (small messages, each with a number, acknowledged and re-sent every 200 ms
           until acknowledged; at most 32 outstanding):
    hello, state, quality report, set step, time ping/pong, request air, leave air,
    command, command answer, status digest, bye
```

Why not standard RTP: see section 10. The fields are the ones RTP has (sequence, timestamp)
plus the three it lacks and a remote needs (a session number that survives roaming, the
previous-frame copy, the level).

The protocol is specified in a separate document, `docs/live/remote-link.md`, with byte-exact
test vectors, **written before any code** so the station side and the app side build against
the same page (section 18).

### 8.4 Jitter buffer and loss concealment

"Jitter" is packets arriving unevenly. The **jitter buffer** holds a little audio so the
station can play it out evenly; deeper is safer and later.

- Target depth = the 99th percentile of arrival lateness over the last 10 s, plus one frame
  (so FEC can work), within limits set by a per-source **delay mode**:

  | Mode (what the screen says) | Limits | For |
  |---|---|---|
  | "Quickest" | 40–120 ms | a back-and-forth with someone in the studio |
  | **"Balanced"** (default) | 60–250 ms | most remotes |
  | "Safest" | 150–1000 ms | one person talking on a poor connection; the TCP fallback always uses this |

- It **grows at once** when a packet arrives too late to play, and **shrinks slowly** (at most
  20 ms every 10 s), by playing very slightly fast, never by cutting.
- A missing frame is filled, in order of preference: the FEC copy in the next packet; the
  whole-frame copy; Opus's own concealment (it continues the sound and fades it over about
  60–100 ms). The record counts concealed milliseconds.
- Packets out of order or duplicated are sorted or dropped by frame number. A frame number
  that jumps by more than 5 s restarts the buffer.

### 8.5 Clocks

A phone's idea of 48,000 samples a second differs from the station's by up to a few hundred
parts per million (more over Bluetooth). Unchecked, the buffer slowly fills or empties.

- The station measures the buffer's depth trend over 10+ s and **resamples the phone's audio
  by up to ±0.5 %** (the same small-ratio resampler the output uses for sound cards; inaudible
  at these ratios) to hold the target depth.
- The phone does the same for the return feed.
- A **step** in the station's clock (the 5 s rule in the output) makes block numbers jump.
  `aired-live` follows the output's playhead, not the wall clock, so live audio simply
  continues at the new block numbers; the jitter buffers are untouched.
- A step in the phone's clock is invisible: the protocol uses the phone's sample counter, not
  its wall clock. Round-trip time comes from ping/pong with the station's own timestamps.

### 8.6 The return feed (what the talent hears)

**Mix-minus** is the broadcast word for "everything on air except me". Here it falls out of
the design: a phone's own voice is never in the engine rings, so

```
return to phone i  =  programme × the gain it has on air  +  every other live source on air
```

and before the phone is on air it is simply the station as it airs, so the talent hears
their introduction.

- Encoded as Opus mono, 32–48 kbps (it is a monitor, not a broadcast), 20 ms frames, with
  FEC; the phone's jitter buffer uses the "Quickest" limits.
- **Its delay, and a trick.** Sent naively the talent would hear the station about 150–250 ms
  late, and then their reply takes another 200 ms to reach air: half a second of dead time
  after every song. But the engines have the next 300 ms of the log ready *before* it airs.
  `aired-live` therefore takes the programme for the return feed from **ahead of air**, by
  the measured delay of the trip to the phone, up to the look-ahead minus 50 ms. On a normal
  connection the talent hears the station at about the moment it airs. **(my call)** A skip
  or stop in that last third of a second can make the talent hear something that then does
  not air; that is rare and harmless.
- While the phone covers the log, the programme part of the return is silent (it is silent on
  air). The app shows what the log is doing underneath and the countdown to the next break.
- **Headphones are required to hear the return while the microphone is live.** Without them
  the station would come out of the phone's speaker into its microphone and back on air. The
  remote core reports the audio route; with no headphones the return is muted while the mic
  is open and the app says why. No echo canceller **(my call)**: the ones built into phones
  are made for calls and damage broadcast audio.
- The same return feed, with the microphone never opened, is a **"Listen" button**: staff can
  hear their station from anywhere without it going through a stream server.
- Hearing your own voice instantly (sidetone) is the phone's job, done on the phone, never a
  round trip to the station.

### 8.7 Direct when possible, relayed when not

The phone and the station each gather the addresses they might be reached at, swap them
through an introduction, and try them all at once:

1. **Same network**: the station PC's local addresses. Works with no internet at all.
2. **IPv6**: most mobile carriers and many home connections have it; no address translation
   in the way, only firewalls, which the next step opens.
3. **Hole punching.** Both ends send to each other's public address at the same moment (each
   learned its own public address from the relay's reply to a probe). Most home routers then
   let the reply traffic through. No port is opened by anyone; the router only sees the
   station talking outward.
4. **Relay.** Mobile carriers often translate addresses in a way that defeats step 3. If no
   direct path answers within **2 s**, audio goes through the relay: both ends send their
   already-encrypted packets to it and it forwards them by session number. The relay cannot
   hear the audio.
5. **TCP fallback.** If UDP does not get through at all (hotel and office Wi-Fi), the same
   packets go inside a TLS WebSocket on port 443 to the relay, which forwards them to the
   station by UDP if it can. Delay mode is forced to "Safest".

While relayed, the ends keep trying for a direct path every 15 s and move over without a
break when one appears (packets are accepted from whichever address they come, by session
number and encryption). A phone walking from Wi-Fi to mobile data keeps its session the same
way; the gap is whatever the phone's network change takes.

Optional later: asking the station's router to map a port by itself (UPnP / NAT-PMP). Off by
default; it would raise the share of direct connections. Not in this project.

### 8.8 Pairing, encryption, who may do what

No passwords, no open ports, and the relay never holds a key.

- **Identities.** Each station PC and each app install makes its own key pair once (X25519).
  The station's lives in `<station dir>/state/identity.key`, readable by the station's user
  only. This is the same identity Project 2 will use to pair the PC with aired.com.
- **Pairing a phone** is swapping public keys with a human in the loop:
  1. On the status page (or the studio screen) press **Add a phone**. Aired shows a QR code
     and a link, valid 10 minutes, usable once. It contains the station's public key, its
     name, its local addresses and port, the relay's name, and a 128-bit one-time secret.
  2. The phone scans it (or opens the link, sent by text for someone who is not in the
     building), connects directly or through the relay, proves it knows the secret inside an
     encrypted handshake, and gives its own public key and a name ("Sam's iPhone").
  3. The station shows "Sam's iPhone wants to be a remote for WXYZ. Allow?" A person presses
     **Allow**. The phone is now in `state/remote-devices.json` with what it may do.
  A typed short code instead of a QR is possible later; done properly it needs an extra
  cryptographic step (a "PAKE") and so an extra dependency. Not in the first version.
- **Every session** starts with a one-round-trip handshake (the Noise protocol's "IK"
  pattern, the same shape WireGuard uses): the phone already knows the station's key, the
  station recognises the phone's key from its list, and both derive fresh keys for this
  session only. Audio and control packets are encrypted and authenticated with
  ChaCha20-Poly1305. A recorded session cannot be decrypted later even if a phone is stolen.
- **A paired phone may**: connect, listen, send its microphone to standby, ask to go on air,
  leave the air, and send `start_break` and nothing else, and only for itself and only inside
  the rules below. It is not a general remote control: that is the control API through
  Project 2's relay, with accounts.
- **Revoking**: remove the phone on the status page; its key is refused from then on, and if
  it is on air it is taken off (back to the log).
- At most 4 phones connected per station and 2 on air **(my call)**, to bound CPU and
  confusion.

### 8.9 What "a dropped phone" means, in milliseconds

Packets arrive every 20 ms. For a phone that is on air covering the log:

| No audio for | Called | What the station does | What listeners hear |
|---|---|---|---|
| up to 60 ms | loss | fills from FEC / the copy / concealment | nothing, or a faint blur |
| 60–400 ms | gap | concealment fades out; buffer waits | a short hole in the talent's voice |
| **400 ms** | **stall** | **fades the log up over 100 ms.** State `stalled`. | the log (music) from 0.5 s after the last word |
| packets return within **5 s** of the last one (the *grace*) | blip | fades the talent back over 300 ms; same session, same permission | the talent again |
| **5 s** with nothing, or the app says goodbye, or the session's keys fail | **drop** | the on-air permission is ended (`ended: dropped`); alarm `live-dropped`; the log simply continues | the log |

- "Back to the log at the next block": the decision at 400 ms is carried out by the next live
  block written, about 30 ms later; and if `aired-live` itself is gone there are no blocks
  and the output is on the log within 10–40 ms.
- The grace is a setting, 0 to 15 s. **(my call: 5 s)** A phone moving between cell towers or
  from Wi-Fi to mobile data typically loses 1–5 s. If every such blip needed a person, phone
  remotes would be useless at the unattended stations Aired is for.
- **After a drop, a phone that reconnects is put in standby, not on air.** It hears the
  station; the app says "You are off the air. The station is playing its log." It returns to
  the air only by:
  1. an operator's `live_on`; or
  2. the **talent pressing On Air** on the phone, which works only if the log has a `live`
     window open for that phone with `talent_may_start: true`, or an operator ticked "this
     phone may put itself on air until <time>" when granting it. A deliberate press, then a
     3-2-1 the talent hears.
  It is **never** automatic. **Why:** after more than a few seconds the talent has looked
  away, said something to the person next to them, or is fighting with the phone. Automation
  that opens a microphone on its own, at a moment nobody chose, is how words go to air that
  end careers. Meanwhile the station sounds fine, because it is playing its log. The cost of
  this rule is one button press; the cost of the opposite is unbounded.
- A drop while the log's `live` window is still open raises the alarm as **critical** (a
  scheduled show is not airing); otherwise as a warning.
- If the app is killed or the phone dies there is no goodbye: that is the 5 s rule.
- If a phone call arrives on the phone and takes the microphone, the remote core sends
  "muted by system", and the mute rule (10 s, section 7.5) applies; the app should ask for Do
  Not Disturb before going on air (Project 4).

### 8.10 Commands from the phone

During a session, commands ride the session's own control channel, not the cloud: it is
already open, already encrypted to the station, and works on a local network with the
internet down.

- The phone sends a `command` message containing the same JSON as the control API's
  `POST …/commands` body, with a `request_id`.
- `aired-live` checks the device's permissions and forwards it to the supervisor on
  127.0.0.1 with the station's token, adding `"who":"<device name>","source":"phone"`. (New
  audited `source` value.) The answer, including a refusal in plain words, goes back to the
  phone.
- Allowed from a paired phone: `live_on` for itself (as "request air", under the rules
  above), `live_off` for itself, `start_break`. Everything else is refused.
- Lost messages are re-sent with the same `request_id`, which the supervisor already treats
  as one command. A command is never carried out twice.
- `aired-live` also sends the phone a **status digest** once a second and on change: on-air
  state, what is on air now and next, countdown to the next break and to the window's end,
  the station's clock, connection quality, and any alarm about this remote.

The **full** control API on a phone (board, log edits, other stations) is Project 4 through
Project 2's relayed API and accounts. A phone doing a remote needs neither.

---

## 9. The interface the phone app builds on

Project 4 owns every screen. This project delivers a **remote core**: one library, the same
Rust code the station runs, compiled for Android and iOS, that owns the phone's audio and
network. The app calls it; it never touches audio or sockets itself.

**Calls** (exact names are the builder's; plain C functions so Flutter can call them with
`dart:ffi`, no code generator needed **(my call)**):

| Call | Does |
|---|---|
| `init(storage_dir)` | loads or creates the phone's identity and its list of paired stations |
| `pair(invite_text, my_name)` | uses a scanned QR / opened link; result arrives as an event |
| `stations()` | paired stations: id, name, last connected |
| `connect(station)` / `disconnect()` | start / end a session (listen-only until the mic is opened) |
| `open_mic(options)` / `close_mic()` | start / stop sending the microphone (standby, not on air) |
| `set_mic_mute(bool)`, `set_mic_gain(db)`, `set_return_volume(0..1)` | |
| `request_air()` / `leave_air()` | ask to go on air / come off |
| `start_break(break_id or none)` | |
| `forget(station)` | unpair |

**Events** (a stream the app listens to; all text is plain words ready to show):

| Event | Carries |
|---|---|
| `connection` | `connecting`, `direct`, `relayed`, `tcp`, `reconnecting`, `failed` (with why) |
| `air` | `listening`, `standby`, `counting_in` (3-2-1), `on_air`, `in_break` (seconds left), `stalled`, `off_dropped`, `off` (with who/why) |
| `levels` | microphone and return peaks, ten times a second |
| `quality` | 0–4 bars, loss %, round trip ms, bitrate step, estimated delay to air |
| `station` | now/next titles, next break in, window ends in, station clock |
| `route` | headphones present or not; Bluetooth microphone in use (warns: phone-call quality) |
| `may` | what this phone may do right now (`request_air`, `start_break`), so buttons can be enabled truthfully |
| `notice` | plain-words messages: "Muted for 10 seconds: the station went back to its music." |

**What the app must do that the core cannot** (for Project 4's design): ask for microphone
and local-network permission; keep running with the screen off (iOS background audio mode,
Android foreground service of microphone type); suggest Do Not Disturb; show the QR scanner;
handle the invite link.

**Who owns phone audio.** The core, through `cpal`'s Android and iOS back ends (already the
project's sound library) plus about a hundred lines each of Kotlin and Swift to set the audio
session (play-and-record, no voice processing) and report the route. **(my call)** If cpal
proves weak on phones, the core's audio is one small trait and can sit on a native plugin
instead without changing anything above.

Until the real app exists, this project ships a **bare test app** (one screen: pair, connect,
level meter, On Air) so audio can be proven on a real phone early. It is throwaway.

---

## 10. Transport choice

Judged on: stability; delay; getting through phone networks and station routers; how much
must be written and tested; licences (permissive only); what can be proven on a headless
server.

| | WebRTC | Plain RTP / SRTP | **Small custom UDP protocol + Opus (chosen)** | SRT / RIST | QUIC-based (quinn, iroh) | WebSocket / TCP only |
|---|---|---|---|---|---|---|
| What it is | The browser calling stack: ICE, STUN/TURN, DTLS-SRTP, RTP, its own jitter buffer and audio processing | The classic media packet format, with or without encryption | Section 8 | Broadcast contribution protocols that re-send lost packets | The modern encrypted transport, with datagrams | Audio over an ordinary web connection |
| Permissive implementations (to verify) | Station: `webrtc-rs` (MIT/Apache; large, async, many dependencies, still changing), `str0m` (MIT/Apache; smaller, no I/O of its own, needs a crypto back end), Google's libwebrtc (BSD; enormous C++ build). Phone: `flutter_webrtc` (MIT) wrapping libwebrtc; mature | `webrtc-srtp`, `libsrtp` (BSD), or write it | Ours; crypto from `snow` (Apache-2.0) | libsrt (MPL-2.0, C++), librist (BSD-2, C) | `quinn` (MIT/Apache) + `rustls`; `iroh` (MIT/Apache) adds hole punching and relays | `tungstenite` already approved |
| Stability | Phone side excellent. Station side: a young Rust stack, or a C++ giant, inside our station | Good | As good as our tests; small enough to test exhaustively | Good on fixed links | Good; large moving stack | Good until the network hiccups |
| Delay | Low; but its jitter buffer and audio processing are tuned for calls and are hard to control | Low | Low and fully under our control | 120 ms and up by design (waits for re-sends) | Low | Spikes: one lost packet holds everything behind it |
| Through NAT / phone networks | Best in class, needs STUN + TURN servers | Nothing by itself | Our own simple version of the same thing (section 8.7); same physics, same success rate in principle | Weak for phone-to-NAT; made for known addresses | iroh: very good. quinn alone: none | Always works (it is a web connection) but always through a server |
| Roaming Wi-Fi ↔ mobile | Needs an "ICE restart" | No | Yes, by session number | No | Yes | Reconnect |
| What we must write | Glue, signalling, and taming its audio processing; then test a stack we do not control | Handshake, keys, NAT, jitter buffer, everything but the header | Handshake (using Noise), packets, jitter buffer, drift, rate control, hole punching: perhaps 4–6 thousand lines with tests | Phone bindings; NAT; a second stream for the return | Jitter buffer, drift, rate control still ours | Jitter buffer, rate control |
| New dependencies in the station | 100–300 packages, an async runtime | Few | **A handful** (Noise and its ciphers) | A C/C++ library | 150+ packages, async runtime, TLS | TLS client |
| Headless proof | Hard to simulate deterministically; phone half cannot run on the server at all | Possible | **Complete: the core does no I/O, so tests feed it packets and a fake clock; the same code is the phone** | Possible with effort | Possible, not deterministic | Easy |
| Bonus | **A guest could join from a browser with nothing installed** | Interop with some hardware | One implementation at both ends | **Interop with hardware codecs and encoders** | | |

**Why the small custom protocol wins.** The bar is "the best most stable". The risk in a
phone remote is not the packet format; it is behaviour in the bad five seconds: how deep the
buffer is, when to give up, what the station does next. With our own small core those rules
are exactly the ones in section 8, written once, and run through thousands of simulated bad
networks on the build server before any phone exists. With WebRTC the phone half is a huge
library whose behaviour we would configure and hope, and the station half is either a young
Rust stack or Google's C++ inside the station; either would be by far the largest dependency
in a product that wrote its own 400-line HTTP server to avoid a risky small one. Everything
WebRTC would save us (NAT traversal, encryption) is, for one phone talking to one known
station through a relay we run, a few hundred lines on top of audited building blocks.

**What we give up, and how it comes back.** A browser guest, and talking to other makers'
codecs. `aired-live` treats a network source as "something that yields decoded 48 kHz frames
with a state", so a WebRTC gateway or an SRT listener can be added later as another kind of
source without touching the ring, the output, or the phone protocol (section 21).

**The fallback** is the same packets inside a TLS WebSocket on port 443 through the relay.
Same encryption inside, so the relay still cannot hear it.

Not rolling our own cryptography: the handshake is the published Noise IK pattern through the
`snow` library; the ciphers are standard. Only the framing around them is ours.

---

## 11. The relay

### 11.1 The minimum cloud piece

One small program, `aired-relay`, in the same workspace, doing three jobs:

1. **Introductions (rendezvous).** Each station that allows phone remotes keeps one outbound
   TLS WebSocket open to the relay, announcing its public key. A phone connects, names the
   station's key, and the relay passes a few small messages between them: their candidate
   addresses and "start trying now". It also answers UDP probes with "this is the address I
   saw you come from". It does not decide who may connect: the station does, from its own
   list of paired phones. Messages between phone and station are already encrypted to each
   other.
2. **Forwarding audio when asked** (UDP by session number; or WebSocket on 443 for the TCP
   fallback). It sees packet sizes and timing, never content.
3. **(Project 2, later) Relaying the control API** for remote screens: the same station
   WebSocket carries HTTP-like requests to the station's local API, with accounts and
   per-station permissions. Phone remotes do not need this; it is listed so the two projects
   build one connection, not two.

It keeps **nothing on disk**: no accounts, no keys, no audio. State is in memory and is
rebuilt in seconds when stations reconnect. So a relay can be restarted, replaced or doubled
freely.

Limits, so it cannot be abused as a free proxy: forwarding only between a phone and a station
that both asked for that session through a live introduction; 256 kbps and 6 hours per
session; a cap on sessions per station and per source address; idle sessions closed after
30 s.

TLS is not in our code **(my call)**: the relay listens on localhost and a standard web
server in front of it (Caddy or nginx) holds the certificate, renewed automatically by Let's
Encrypt. UDP is our own socket.

### 11.2 Where it runs

**Not on today's aired.com server** (2 GB of memory, already swapping, shared with about 20
sites; main design, Constraints).

| Option | Monthly | Notes |
|---|---|---|
| **One small VPS (1–2 vCPU, 2 GB) at a mainstream host, US-central or US-east** | **about $5–12** | **Recommended to start.** Typical plans include 1–20 TB of traffic. |
| A second one at a different provider / coast | the same again | For redundancy and shorter detours; add when real stations depend on it. |
| A platform that runs containers in many regions with UDP support | usage-based | Good later for coverage; more moving parts now. |
| A hosted TURN service | per GB | Only fits WebRTC. Not applicable. |

**Cost of the audio itself**: a relayed remote at the default rate is about 90 MB an hour
(both directions). 1 TB carries roughly 11,000 relayed remote-hours. Only remotes that cannot
connect directly use it at all (a guess, to be measured: a third of mobile-data remotes).
Bandwidth is not the cost; the server's flat fee is.

Prices and included traffic are from memory and must be checked when the account is opened.

### 11.3 When the relay fails

| | Effect |
|---|---|
| Every station's log, engines, output | **None.** The relay is not in any station's audio path. |
| Remotes on the same network as the station | None. They never use it. |
| A remote in progress on a direct path | None. The relay is not in the path once connected. |
| A remote in progress *through* the relay | Packets stop: the 400 ms and 5 s rules of section 8.9. The station is on its log half a second later. The phone retries the second relay (if there is one) and direct paths. |
| A new remote from mobile data | Cannot be introduced. The app says: "Can't reach Aired's connection service. If you are on the station's Wi-Fi, you can still connect." It retries known addresses from last time (which work for stations with IPv6 or a stable public address). |
| The station | Warning alarm `relay-unreachable` after 2 minutes: "Aired can't reach the connection service for phone remotes. The station is not affected. Phones away from the building may not be able to connect." |

The station's WebSocket reconnects with back-off (1 s up to 60 s) forever.

### 11.4 What it shares with Project 2's pairing

- **The station's identity key.** One per station PC, used both to pair with aired.com
  (Project 2) and to be found by phones.
- **The station's one outbound connection.** Built here for introductions; Project 2 adds
  the relayed control API and log delivery to it (or to its own, if it decides aired.com and
  the relay are different machines, which this design recommends).
- **The station's TLS client.** The station has none today. Both projects need one; it is
  chosen once (section 19).
- **Invites.** This project's invite is a link the station makes by itself. When accounts
  exist, "invite Sam by email" on aired.com produces the same link.
- **The device list.** Lives on the station. Project 2 may show and sync it per account.

### 11.5 What needs Chris

The domain name for the relay (the main design's open question 1 is still open); a hosting
account and payment; someone to hold its login. Listed in section 22.

---

## 12. Other live sources (outline)

### 12.1 Sound-card inputs: satellite receiver, studio

- `aired-sound` gains an **input** side (the same three back ends: cpal, PortAudio, null).
  The null input makes a known signal at a chosen clock error, for tests.
- Settings per station (`aired.json`, section 15): each source has an id, a name, back end,
  device, first channel, mono or stereo, trim, and its silence time.
- A source that disappears (USB unplugged, driver reset): it is off air at once (no frames ⇒
  its buffer empties ⇒ faded out within the 400 ms rule, log back up), alarm
  `live-input-lost:<source>`, and `aired-live` keeps trying to reopen it every second, as the
  output does. When it returns inside its log window with audio, a **card** source goes back
  on by itself (there is no person at the other end to embarrass); a phone does not.
- Card inputs on the same PortAudio/ASIO device as an output: most ASIO drivers allow one
  program per card. Where that is so, inputs need their own card, or a Windows (WASAPI) view
  of the same card. This joins the bake-off list in the main design. **Untestable on
  today's hardware** beyond the USB mic.
- Background service: a Windows service session and a Mac daemon may not get microphone
  access. Same fallback as the main design: `aired-live` runs in the logged-in session when
  needed, the supervisor stays a service.

### 12.2 Relay closures in and out

A "closure" is a pair of contacts that a device shorts to say "now": a satellite receiver
saying "play your local break", or Aired telling a console "I'm live".

A separate process, `aired-gpio`, so a stuck serial driver can never hold anything else. It
turns closures **in** into control-API commands (by a table in the settings: "input 1 →
`start_break`", "input 2 → `live_off sat-1`") and drives closures **out** on events it reads
from the live status ("item of kind `id` started → pulse output 3 for 500 ms", "live on air →
hold output 1").

Hardware approaches, cheapest first:

| Approach | Needs | Notes |
|---|---|---|
| **Network closure**: any device or script sends the command to the control API | nothing new | Already possible today on the PC; over the LAN with `allow_lan`. First to ship: it is only documentation and a `closure` command for the audit. |
| **Serial port control lines** (the CTS/DSR/DCD pins as 3 inputs, RTS/DTR as 2 outputs; a USB serial adapter works) | our own thin serial code on the `windows` and `libc` crates already in the workspace, or the `serialport` crate | The classic low-cost way; debounce 30 ms. |
| **USB relay / GPIO boards that appear as a serial port** (text commands) | the same serial code | Many makes; a small per-board table. |
| **Livewire GPIO** (Axia; a documented text protocol over TCP) | nothing new | For stations with Axia gear. |
| **Tones in the audio** (25/35 Hz or DTMF cue tones on a satellite channel) | nothing new; detected in `aired-live` | No hardware at all. Old, still used. |
| USB HID relay boards, game-port/joystick boards, WheatNet, others | a HID library; per-maker protocols | Later, on request. |

First build: network closure and serial control lines. Everything else follows demand.
**Which satellite receivers and closure hardware LRN's affiliates actually have** would focus
this; it does not block.

### 12.3 Recording a feed for delayed play

- A `record` log item (kind `record`, no running time, ignored by engines, like `live`) or a
  command: `{"command":"record_start","source":"sat-1","name":"network-news-0900",
  "max_seconds":3600,"reason":"…"}` / `record_stop`.
- `aired-live` writes the source (after trim, before the limiter) to a temporary WAV in the
  station folder, and when it ends renames it into `<station dir>/audio/recordings/<name>.wav`
  with a cart chunk (title, date, length). From there it is an **ordinary file**: the library
  checks, measures and converts it, and a later log item plays `recordings/<name>.wav`. No
  new playback path, and the engines still play only files the library has proven.
- A recording replaces the previous one of the same name only when complete, so a failed
  recording leaves yesterday's in place and raises `record-failed:<name>` ("Today's Network
  News did not record. Yesterday's will play instead.").
- Leading and trailing silence is trimmed by the cue-point logic the library already has.
- Limits: the item that plays it must be at least the library's intake time after the
  recording ends (seconds to a minute; the log checker warns). Playing a feed *while* it is
  still being recorded (a 10-minute time-shift of an hour show) is not supported: Later.
- Disk: refused when `disk-low` is active.

### 12.4 EAS (US Emergency Alert System): pass-through and logging

**This section says what Aired is built to do and what must be verified by a broadcast
engineer and a communications lawyer. Nothing here is legal advice and none of the rule
citations have been checked.**

What Claude understands, to verify:

- US stations must have certified EAS equipment (an "ENDEC": Sage, Digital Alert Systems and
  others), monitor assigned sources, relay certain alerts and tests, and keep records. The
  rules are in 47 CFR Part 11.
- At most stations the EAS box is wired **in line after the automation**, between it and the
  transmitter, and interrupts audio by itself.

Design:

1. **Recommended wiring: leave the EAS box in line after Aired.** Aired is then not part of
   EAS at all, and nothing in this project can delay or block an alert. This is what the
   set-up guide will say.
2. **Pass-through, for stations wired the other way** (the EAS box's audio comes *into* the
   automation with a closure): a card source marked `"priority": true` with a closure input.
   When the closure closes, that source goes on air **at once in cover mode, at unity gain,
   bypassing trim and limiter** (alert tones must not be altered), over anything, including
   another live source, a break and a stopped station **(my call: an alert overrides Stop;
   verify)**, until the closure opens or a maximum time (default 5 min, then alarm). No
   command, operator, phone or LLM can take a priority source off air or lower it.
3. **Logging.** Each pass-through is in the what-aired record (`kind: live`,
   `class: priority`) with times to the block. If the EAS box offers a text or network
   output, importing its own log into Aired's record is Later. Whether Aired's record can
   serve as the station's required EAS log, or only the box's own, is a question for the
   lawyer.
4. **Aired never generates EAS tones or headers**, and the library should refuse or warn on
   files that contain them, because airing them outside a real alert is a violation with
   large fines (to verify: the rule and the detection approach). Detection is Later; the
   principle is fixed now.

**To verify before any station relies on pass-through**: the rule sections; whether
automation in the EAS audio path is acceptable and under what conditions; maximum allowed
delay; whether an alert must override a deliberately stopped station; the logging duty and
who may hold the log; Canada and other countries (out of scope). Until verified, only option
1 is documented and option 2 ships switched off.

Also to check with the lawyer, noted here so it is not lost: broadcasting a telephone
conversation needs the other party's prior knowledge under FCC rules. That concerns callers,
which are out of scope, not a station's own talent on a remote.

---

## 13. The stream out to listeners

Chris: "both". So the built-in encoder moves from "Later" into this project, as its own track.

### 13.1 The tap: `aired-stream`

One process per station that has streams. It is **an output without a sound card**:

- It opens the same four rings and applies the same `select_block` rule (engine A, else B,
  else fallback, with the live mix and the forced-fallback lease), so the stream carries
  exactly what the station is: the log, live sources, and the fallback audio when the station
  is on its fallback.
- It is paced by the computer's clock (the null back end's timer; no device). It publishes a
  control file like any output, named `stream`, so the supervisor watches it, the silence
  switch reaches it, and its level shows on the status page. It is never the main output: the
  what-aired record ignores it.
- From its pacing thread, blocks go through a wait-free queue to one **encoder thread per
  stream**, and from each encoder through a bounded buffer to one **network thread per
  server**. A slow or dead server fills only its own buffer.
- **Its own failure domain.** It shares nothing writable with `aired-output` or the engines.
  The engines do read every output's playhead, including this one's; a stuck one is simply
  behind the others and is ignored by the existing "furthest playhead" rule. If `aired-stream`
  crashes or is killed, the transmitter's output does not know.
- A side benefit: **the stream keeps going if the transmitter's sound card is unplugged**,
  and the transmitter keeps going if the internet is down.

### 13.2 Codecs, licences and patents

To verify with a lawyer where marked; Claude is not one.

| Codec | Who can play it | Patents | Encoders and their licences | Verdict |
|---|---|---|---|---|
| **MP3** | Everything, everywhere: every player, directory, smart speaker, car | Expired (the licensing programme ended in 2017) | **LAME: LGPL.** Shine: LGPL. Claude knows of **no** good permissively licensed MP3 encoder. Windows has a built-in MP3 encoder (to verify) but Mac and Linux do not. | **Needed** (it is what stream hosts and directories expect). **Needs Chris's decision**: allow LAME as the one LGPL exception, shipped as a separate helper program (below). |
| **Opus** (in Ogg) | Icecast only (not SHOUTcast). Modern browsers and apps; many hardware radios and directories do not | Royalty-free | **libopus, BSD, already in Aired.** Ogg packaging is a few hundred lines of our own. | **Ships first**: zero new licence, best quality per bit. Not enough alone. |
| **AAC** (LC, HE) | Nearly everything; preferred by mobile apps and HLS | AAC-LC: Claude believes the core patents have largely expired, but a licence programme still exists; HE-AAC patents are still running. **Lawyer.** | FDK-AAC: Fraunhofer's own licence, not a standard permissive one, and it grants no patent rights. FFmpeg's: LGPL. **The operating system's own**: Windows Media Foundation and Apple AudioToolbox include AAC encoders, licensed by Microsoft and Apple; no code of ours, nothing bundled. Linux has none. | **Phase 2, through the operating system's encoder on Windows and Mac only.** Never bundle an AAC encoder without a lawyer's yes. |

**The MP3 exception, precisely.** LGPL lets a program of any licence *use* the library as
long as the user can replace the library. Shipping LAME inside its own tiny helper
executable, `aired-mp3enc` (raw audio in on a pipe, MP3 out), with LAME's licence text and a
link to its source, satisfies that whether Aired ends up open or closed, and keeps LGPL code
out of every Aired process proper. If Chris says no: streams are Opus-only on Icecast, plus
MP3 on Windows through the system encoder if that checks out, and SHOUTcast users on Mac and
Linux are told to use an external encoder.

### 13.3 Where the stream goes

- **Icecast 2** (most stream hosts): one long HTTP `PUT` (or the older `SOURCE`) to
  `http(s)://host:port/mount` with user `source` and a password.
- **SHOUTcast** v1-style source (password line, then headers), which SHOUTcast 2 servers
  also accept in their legacy mode (`password:#streamid`). The native SHOUTcast 2 protocol is
  not built unless a host turns out to require it.
- Plain HTTP is what most hosts use for the source connection (the password crosses the
  internet in clear; the page says so). HTTPS needs the station's TLS client (section 19) and
  comes with it.
- **HLS** (the way Apple devices and most apps prefer to play streams: the audio is cut into
  files of a few seconds and listed in a small playlist file). `aired-stream` can cut the
  encoded audio into segments and a rolling playlist; someone must then *host* those files,
  because the station PC must not be a public web server (no open ports). Targets: upload by
  HTTP PUT or the S3 protocol to the station's web host or a storage bucket. Good for phone
  listeners (it survives a phone changing networks, and a content network can serve any
  number of them cheaply); 10–30 s behind air. **Phase 2**, after Icecast works, because it
  needs AAC or MP3 and a host.

### 13.4 Several streams

Each station has up to **4 streams** **(my call)**. A stream is one encoding (codec, bitrate,
mono/stereo) sent to one or two servers (a main and a backup). Typical: MP3 128 kbps stereo
for the website, MP3 or AAC 48–64 kbps for phones, Opus 96 kbps for the app.

Presets on the screen: **Standard** (MP3 128k stereo), **Saver** (MP3 64k stereo joint),
**Best** (MP3 192k), **Opus** (96k, Icecast only). Sample rate 44.1 kHz for MP3 by default
(what players expect), 48 kHz for Opus. CPU cost: a percent or two of one core per stream.

### 13.5 Now-playing

- The supervisor's status maker already knows what is on air. It writes a small file,
  `<runtime dir>/<station>/now-playing.json`, replaced atomically at each change:
  `{"block":…,"kind":"song","title":"…","artist":"…","text":"Artist - Title","since":"…"}`.
  `aired-stream` reads it (it still reads no logs) and sends the text to each server:
  Icecast `GET /admin/metadata?mount=…&mode=updinfo&song=…`, SHOUTcast
  `GET /admin.cgi?mode=updinfo&song=…`, UTF-8, percent-encoded.
- What is shown, by kind **(my call, all settings)**: songs → "Artist - Title". Spots, voice
  tracks, imaging, IDs → the station's name (never an advertiser's file title). Live →
  the live item's title ("Friday Night Football"). Fallback → the station's name.
- Sent once per change, delayed to match the encoder's buffering; a failure is retried once
  and then waits for the next change, with a warning alarm only after 10 failures in a row.
- Ogg Opus carries titles inside the stream instead, by starting a new chapter; some players
  click at the join, so for Opus it is **off by default**.
- The same file is the source for RDS and the website "now playing" on the main design's
  Later list, and an optional "send now-playing to this web address" setting comes free.

### 13.6 Reconnecting, and what listeners hear on each fault

Rules: a connection that fails or drops is retried after 1, 2, 5, 10, 30 s, then every 30 s
for ever. A send that does not move for 10 s is a drop. Each server has a 10 s buffer of
encoded audio; when it is full the oldest is thrown away (never blocking the encoder), and
after a reconnect sending starts from **now**, not from the backlog. A wrong password is
retried only once a minute.

| Fault | Online listeners hear | Transmitter | Alarm, in the words shown |
|---|---|---|---|
| Station's internet drops for 2 s | usually nothing (buffer) or a skip | nothing | none |
| Internet down for a minute | their player stalls, then (most players) picks up when it is back; some players need Play pressed again; a host's "fallback mount" may play something meanwhile | nothing | `stream-down:<name>` after 15 s: "The internet stream 'Website' is not reaching its server (no connection). Listeners online hear nothing. The transmitter is not affected. Aired keeps trying." |
| Stream server refuses the password | nothing | nothing | `stream-password:<name>`: "The stream server refused the password for 'Website'. Check the password in Streams." |
| Someone else is already sending to that address | the other source | nothing | `stream-in-use:<name>`: "Another encoder is already connected to that stream address." |
| Upload too slow for the bitrate | skips | nothing | `stream-slow:<name>`: "The internet connection is too slow for 'Website' at 128 kbps; some audio is being dropped. Try the Saver setting." |
| `aired-stream` crashes | a 1–3 s interruption; as above for players | nothing | `stream-down` if over 15 s; `crash-loop:stream` on the third in a minute |
| MP3 helper crashes | the same, for MP3 streams only | nothing | the same |
| Station on its fallback audio | the fallback audio; title shows the station name | the fallback audio | the existing `on-fallback` / `silence` |
| Both engines down, no fallback | silence (the connection is kept, so they are still tuned in when audio returns) | silence | existing |
| Station stopped on purpose | silence | silence | none (deliberate) |
| A live source on air | the live source | the same | — |
| Transmitter's sound card unplugged | **the station, uninterrupted** | nothing reaches that card | existing `output-down` |
| Computer's clock stepped | a skip or repeat | as today | existing `clock-jump` |

### 13.7 Set-up a beginner can finish

On the status page (and later the studio screen), **Streams → Add a stream**:

1. **"Paste your stream server address"**: one box. It accepts what hosts hand out
   (`http://stream.example.com:8000/live`, with or without the mount) and works out host,
   port and mount. Server type is detected by trying Icecast, then SHOUTcast.
2. **"Password"** (and a user name box, pre-filled `source`, behind "more").
3. **Quality**: Standard / Saver / Best (/ Opus).
4. **Test.** Aired connects, signs in, sends five seconds of the station, and answers in a
   sentence: "It works. Listeners can hear you at http://stream.example.com:8000/live" (with
   a Play button), or exactly what is wrong ("The server answered, but refused the password",
   "Nothing answered at that address: check the address and port", "That address is already
   in use by another encoder").
5. **Save.** The stream starts. Nothing on air is touched.

Stream settings live in `<station dir>/streams.json`, written only through the control API,
and applied by restarting only `aired-stream` (unlike `aired.json`, which needs a supervisor
restart). The password is stored in that file, readable by the station's user only, and is
never returned by the API, the audit, or the logs.

API: `GET …/streams` (status: connected since, bytes, listeners if the server tells, last
error in plain words), `PUT …/streams/<name>` (with a reason), `DELETE …/streams/<name>`,
`POST …/streams/test`.

### 13.8 A built-in "listen link" for small stations

A small station often has no stream host and no website player.

- **Recommended now: a listen page, not a listening service.** A page per station (a player,
  the logo, now-playing) that plays **the station's own stream address**. It costs Aired
  nothing in audio, because the audio comes from the station's stream host. It can be a
  single self-contained HTML file Aired generates for the station to put on its own website
  today, and a page at an Aired address once Project 2's web app exists.
- **Not now: Aired carrying the audio.** It is the easiest thing for a beginner ("press
  Start streaming, here is your link"), and it conflicts with the main design's anti-goal
  that station audio does not flow through Aired's servers in a free product. The numbers: a
  64 kbps stream is about 29 MB per listener-hour; one station with 25 listeners around the
  clock is about 0.5 TB a month. Dozens of stations fit on a few rented servers; thousands do
  not fit a free product. And in the US, streaming music to the public needs licences and
  royalty reporting, which are the station's duty, but **a service that carries the stream
  may have duties of its own: lawyer first.**

  If Chris wants it later, the shape is: HLS segments uploaded by `aired-stream` to storage
  behind a content network, a listener cap per station, on its own hosting, never on today's
  aired.com server.

This is flagged for the owner in section 22, with the recommendation above as the default so
nothing waits on it.

---

## 14. Summary of closures, satellite and EAS wiring (how the pieces meet)

| Station has | Set up as | On air by |
|---|---|---|
| A satellite receiver with audio out and a "local break" closure | card source `sat-1`; closure input → `start_break` | a `live` item in the log for each network show |
| A studio console feeding the PC | card source `studio` | a `live` item, or `live_on` from the studio screen |
| A remote from a phone | a paired phone | a `live` item with `phone:…`, or `live_on` |
| An EAS box in line after Aired | nothing | — |
| An EAS box feeding audio into the PC | card source with `"priority": true` and its closure | the closure, over everything (off until verified) |

---

## 15. Settings and control-API additions (fixed before building)

### 15.1 `aired.json` (per station; unknown fields remain errors)

```json
"live": {
  "lead_blocks": 3,
  "ceiling_dbfs": -3.0,
  "over_gain_db": -15.0,
  "sources": [
    { "id": "sat-1", "name": "Satellite 1", "type": "card", "backend": "cpal",
      "device": "Line In", "first_channel": 1, "channels": 2, "gain_db": 0.0,
      "silence_seconds": 10, "priority": false }
  ],
  "phones": { "enabled": true, "port": 0, "max_connected": 4, "max_on_air": 2,
              "grace_seconds": 5, "delay_mode": "balanced",
              "relays": ["relay.example.com"], "allow_relay": true }
},
"closures": { "inputs": [ … ], "outputs": [ … ] }
```

`port: 0` takes any free UDP port (written to `<runtime dir>/<station>/live-port`). A station
with no `live` section runs no `aired-live` and behaves exactly as today.

### 15.2 Routes

| Route | |
|---|---|
| `GET …/live` | sources (id, name, type, state `offline/connected/standby/on_air/stalled`, level, for phones: path, loss, delay, bitrate, device name), what is on air, the open log window, grants |
| `POST …/commands` | new commands: `live_on`, `live_off`, `live_level`, `start_break`, `record_start`, `record_stop`, `closure` |
| `POST …/live/invites` | makes a pairing invite: `{link, qr_svg, expires}` |
| `GET …/live/devices`, `POST …/live/devices/<id>/allow`, `DELETE …/live/devices/<id>` | paired phones; allow a waiting one; revoke |
| `GET/PUT/DELETE …/streams[/<name>]`, `POST …/streams/test` | section 13.7 |
| `GET …/status` | gains `live` (summary) and `streams` (summary); each output gains `live_class` |

### 15.3 New alarms (plain words; keys are stable)

| Key | Severity | Text (example) |
|---|---|---|
| `live-down` | critical if a source should be on air, else warning | "The live-audio part of Aired stopped and is being restarted. The station is playing its log." |
| `live-missing:<source>` | critical | "The 9:00 network show has no audio from 'Satellite 1'. The log is playing instead." |
| `live-dropped:<source>` | critical inside a log window, else warning | "Sam's phone lost its connection and is off the air. The station went back to its log at 7:42:10 pm." |
| `live-silent:<source>` | warning | "'Studio' was silent for 10 seconds, so the station went back to its log." |
| `live-input-lost:<source>` | critical if it was on air | "The sound input 'Line In' for 'Satellite 1' disappeared (unplugged?). Aired keeps trying to reopen it." |
| `live-long:<source>` | warning | "'Sam's phone' has been on air for 3 hours 50 minutes with no end time. It will be taken off at 4 hours." |
| `live-late` | warning | "Live audio is arriving late on this PC (it is busy). Short gaps may be heard in live sources." |
| `live-poor:<source>` | warning | "Sam's phone has a poor connection (12 % of the audio is being patched)." |
| `relay-unreachable` | warning | section 11.3 |
| `record-failed:<name>` | warning | section 12.3 |
| `priority-on:<source>` | warning (information) | "An emergency alert is on air from 'EAS'." |
| `closure-down` | warning | "The closure device 'COM3' is not answering." |
| `stream-…` | | section 13.6 |

---

## 16. AI / MCP tools this project adds

On the main design's three levels; every action carries a reason and is audited; these tools
are thin clients of the control API like all the others.

**Level 1: reading (always allowed)**

| Tool | Answers |
|---|---|
| `live_status` | which sources exist, which are connected, which is on air, connection quality, the open window |
| `live_history` | sessions, drops and reasons from the record and alarm history |
| `list_remote_devices` | paired phones (names, last used; never keys) |
| `stream_status` | each stream: connected or not, since when, last error |
| `recordings_list`, `closures_recent` | |

No tool gives an LLM the audio itself.

**Level 2: changing what has not aired yet (allowed; a reason is required)**

| Tool | Does |
|---|---|
| `schedule_live_window` / `edit_live_window` | adds or changes a `live` item in a **future** part of a log (never the stretch on air) |
| `schedule_recording` | adds a `record` item in the future |
| `set_source_trim` | for a source that is **not** on air |
| `create_remote_invite` | makes an invite link. The phone that uses it still waits for a **person** to press Allow; an LLM cannot approve a device. |
| `stream_update_settings` | changes a stream's address, quality or titles setting. It restarts that stream (online listeners hear a 1–3 s break), so the tool says so in its answer. |
| `stream_test` | runs the Test |

**Level 3: on-air actions (off by default; when on, each is confirmed by a person)**

| Tool | Does |
|---|---|
| `live_on` | refused unless the source has audio right now |
| `live_off` | always returns to the log |
| `start_break` | |
| `set_source_trim` | for a source that is on air |
| `revoke_remote_device` | when that phone is on air (otherwise level 2) |

**Never offered to an LLM, on any level:** anything that can make a station silent or deaf to
an emergency: no tool turns off the silence rules, changes `live_silence_seconds`, removes or
overrides a priority (EAS) source, deletes or disables a stream (a person can), approves a
pairing, or changes `cover_spots`. `live_on` in cover mode cannot be used to silence a
station because a silent source is refused going on and is taken off by the silence rule
within 10 s. Project 7's "AI runs the station" switch removes the per-action confirmation at
level 3 and nothing else.

---

## 17. Failure table

"Record" is the what-aired record. Times are worst case by design; the tests in section 18
measure them.

| Fault | Listeners hear | Record says | Alarm (plain words) |
|---|---|---|---|
| Phone app killed, or phone battery dies | talent's voice stops; up to 0.5 s hole; then the log. | live row `ended: dropped`, `dropout` fault; items underneath count from the block the log came back | `live-dropped`: "…lost its connection and is off the air. The station went back to its log at …" |
| Mobile data drops for **300 ms** | usually nothing: FEC, copy and concealment cover up to about 60 ms each and the buffer holds 60–250 ms; at worst a short blur | `concealed N ms` | none (counted; `live-poor` if it keeps happening) |
| Mobile data drops for **3 s** | 0.4 s of nothing, the log fades up, about 2.5 s of the log, then the talent fades back in | one live row, `dropout 3000 ms`; the item underneath is credited for the time it was heard | none unless repeated (`live-poor`) |
| Mobile data drops for **30 s** | 0.4 s hole, then the log, and it stays the log | `ended: dropped` | `live-dropped`. On reconnect the phone is in standby: "You are off the air…" |
| Phone moves Wi-Fi → mobile data | as the 3 s case, usually shorter | `dropout` | none |
| Talent mutes for over 10 s | silence for 10 s (their choice), then the log | `ended: silent` | `live-silent` |
| Relay down, remote is direct or on the LAN | nothing | nothing | `relay-unreachable` (warning) after 2 min |
| Relay down, remote was relayed | as "30 s" unless a direct path or second relay is found within 5 s | `dropout` or `dropped` | `live-dropped` and `relay-unreachable` |
| Relay down, nobody on a remote | nothing | nothing | `relay-unreachable` |
| `aired-live` **crashes** | live audio cuts; the log is at full level within 10–40 ms (one-block ramp) | live rows end at the last block the output mixed; `ended: dropped` | `live-down`. Restarted in 100 ms. Card sources inside their log window return by themselves in about a second; phones reconnect and return only if inside the 5 s grace, else standby |
| `aired-live` **freezes** | the same: no new blocks is all the output can see | the same | `live-down` after 2 s; killed at 5 s and restarted |
| `aired-live` slow (busy PC) | 10 ms holes in the live audio where the log peeks through | `late N ms` on the live row | `live-late` |
| Input card unplugged | that source stops; up to 0.5 s hole; the log | `ended: dropped`, fault `input lost` | `live-input-lost` |
| Satellite feed goes quiet | 10 s of quiet (setting), then the log | `ended: silent` | `live-silent` |
| Scheduled source has no audio at its start time | the log, uninterrupted | no live row; a line `{"kind":"live","ended":"missing"}` | `live-missing` (critical) |
| Station clock stepped ≤ 5 s | nothing extra: the output slews; live follows the playhead | nothing | existing behaviour |
| Station clock stepped > 5 s | the output's existing cut; live audio continues across it | existing `replayed` / gap rules; the live row spans it | existing `clock-jump` |
| Phone's clock stepped | nothing | nothing | none |
| Engine A dies while live | nothing (B) | nothing | existing `engine-down:a` |
| **Both engines down while live (cover)** | **the live source, uninterrupted**: it does not depend on the engines. If it then ends or drops: the fallback audio. | live row normal; items underneath `fallback`/not aired as today | existing `on-fallback` (critical): the safety net under the live source is the fallback audio, not the log |
| Both engines down while live (over) | the live source over the fallback audio, lowered | as above | as above |
| Output process dies | the existing output fault (about a third of a second), live or not | existing | existing `output-down` |
| Supervisor dies | nothing. Scheduled live starts and stops on time (`aired-live` reads the log itself); drops still return to the log. Operator and phone commands wait until it is back (seconds) | filled in when it returns, from the output's events | existing |
| Stop pressed while live | silence (deliberate), live included | `stopped` | none |
| Wrong phone tries to connect (not paired, or revoked) | nothing | nothing; audit line | none (rate-limited; `live-unknown-device` warning after 10 tries) |
| EAS closure while a phone is on air (pass-through enabled) | the alert, at once, unaltered | a `priority` row; the phone's row is cut | `priority-on` |
| Disk full during a recording | nothing on air | recording abandoned; yesterday's file kept | `record-failed`, `disk-low` |
| Internet / stream faults | section 13.6 | | |

---

## 18. Test plan

### 18.1 Provable on the headless build server (no sound card, no phone)

**The remote core does no I/O**: it is given packets and a clock, and gives back packets and
audio. So the tests own time and the network.

1. **Simulated network, in-process** (`aired-remote`'s test harness): two cores (a "phone" and
   a "station") and optionally a relay, joined by a model with: random and bursty loss, delay,
   jitter of several shapes, reordering, duplication, a bandwidth cap, blackouts of 300 ms /
   3 s / 30 s, the phone's address changing mid-session, each kind of home and carrier address
   translation (for hole punching), UDP blocked entirely (forcing the TCP path), clock error
   of ±500 ppm and steps. Thousands of seeded runs, each reproducible from its seed.
2. **A marked reference signal**: tones and a speech-like test signal carrying sample-exact
   markers, so every run reports: audio delivered, milliseconds concealed, longest gap,
   mouth-to-ring delay (median and 99th percentile), time from last packet to "log fading
   up", time to recover, bitrate steps taken, final buffer depth (drift held or not).
   Pass marks come from section 8.9's table (for example: stall declared at 400 ± 20 ms; no
   automatic return to air after 5 s; buffer depth within ±20 ms of target after 30 minutes
   at 300 ppm).
3. **Byte-exact vectors** for every packet type and the handshake, checked by both the Rust
   tests and (later) the app's build.
4. **Hostile input**: truncated, oversized, replayed, wrong-key and random packets, by a
   seeded generator of our own (no fuzzing tool to download). The core must never panic,
   allocate without bound, or change state on an unauthenticated packet.
5. **The output's guarantee, the most important test in this project**: with the real
   `aired-output` (null back end, `--tap`), real engines and a scripted live writer:
   - no `live.ring`, or a live ring with no blocks: the tap's block checksums equal the
     reference render **exactly**, as they do today;
   - live on, then the live writer killed (`kill -9`) and, separately, frozen (`SIGSTOP`):
     the first tap block after the last live block is within one block's ramp of the
     reference, and every block after it equals the reference exactly;
   - cover, over and priority classes: the tap equals `programme × gain + live`, computed
     independently, within float rounding;
   - the events file's `live` runs match what was written, block for block.
6. **`aired-live` as a process**, with the null input back end (a known signal at a known
   clock error) and the reference test client over real UDP on 127.0.0.1 through an
   **in-process impairment forwarder** (our own; no root, no `tc`): the scenarios of the
   failure table, each asserting what the tap heard, what the record says and which alarm was
   raised. Includes: scheduled `live` item with the supervisor killed; stop/resume while
   live; `cover_spots` false lifting the cover for a spot; `start_break`; log reload that
   shortens a window.
7. **`aired-relay`** started locally: introduction, forwarding, TCP path, limits, restart
   mid-session, two relays.
8. **Stream**: `aired-stream` → a test stream server of our own inside the test (accepts
   Icecast and SHOUTcast source connections; can refuse, stall, drop, be slow) → the bytes it
   received are **decoded with the decoders Aired already has** (MP3 and Ogg Opus in
   `aired-media`) and compared with the tap: same duration to within the encoder's known
   delay, tones at the right frequency and level, no missing or repeated stretch across an
   hour, steady byte rate. Then every row of section 13.6: reconnect timing, backlog dropped
   not sent, wrong password, metadata requests correct for awkward titles (accents, `&`,
   emoji). Kill the encoder, the helper, the "server".
9. **Soak**: 24 h, four stations, live windows opening and closing, a simulated phone with a
   randomly bad network, streams to a flaky test server, with the existing fault injection
   running. Pass: no audio lost to air that the rules do not explain; memory flat.
10. **CPU**: a phone session and an MP3 stream each measured on the build server; target
    under 2 % of a core each.

A real Icecast server for an end-to-end check is optional (it is GPL software run only as a
test tool, never shipped or linked); it needs Chris's OK as a download.

### 18.2 What cannot be proven without hardware

How a real phone's microphone and system audio behave (delay, Bluetooth, an incoming call);
real carriers' address translation (how often direct works); real card inputs, ASIO sharing,
service-session microphone access; the feel of the return feed. These are the owner's steps.

### 18.3 Steps Chris runs (written as a checklist; each has a "what you should see")

**Step 0: no phone yet.** On the Windows PC: install the test build; open the status page;
a new **Live** panel shows "USB microphone" with a moving meter. Press **Go live**, talk,
hear yourself on the PC speakers about a tenth of a second late, over the music going quiet.
Press **Back to log**. Unplug the mic while live: the music is back within half a second and
an alarm says the input disappeared.

**Step 1: a laptop pretending to be a phone** (the reference test client with a microphone),
on the same network: pair with the code, go live, pull its network cable for 2 s and for
10 s. See: music returns in half a second; after 2 s your voice comes back by itself; after
10 s it does not, and the client says you are off the air.

**Step 2: a real phone on the same Wi-Fi** (the first real slice). Windows will ask once
whether to allow Aired on the network: say yes. Install the bare test app; scan the QR on
the status page; press **Allow** on the PC; put headphones in; hear the station; press **Go
live** on the PC; talk. Then: walk out of Wi-Fi range and back; switch on airplane mode for
3 s and for 20 s; swipe the app away; take a phone call. Write down for each: what you heard
on the PC, what the phone said, what the status page said.

**Step 3: mobile data** (needs the relay rented): Wi-Fi off on the phone. Same list, plus
walking and driving. The status page shows "direct" or "relayed" and the delay.

**Step 4: a break from the phone**: a test log with a `live` window and a break in it; press
**Start break** on the phone mid-sentence; hear the spots, then yourself again.

**Step 5: the stream**: in Streams, paste a stream host's address and password (a free trial
account at any Icecast host, or a host LRN already uses), press **Test**, press Save, listen
on a phone on mobile data; pull the PC's network cable for 30 s and plug it back.

---

## 19. Downloads Chris must approve

Each is a new dependency or tool. "No-dependency alternative" is what happens if the answer
is no. Licences marked † are from memory and are confirmed by the licence script when added.

| # | What | Licence | Why | No-dependency alternative |
|---|---|---|---|---|
| 1 | **`snow`** (Noise protocol) and the cipher crates it uses: `chacha20poly1305`, `x25519-dalek`, `curve25519-dalek`, `blake2`, `subtle`, `zeroize`, `rand_core` | Apache-2.0; MIT/Apache; BSD-3 † | The phone-to-station handshake and packet encryption. Published, widely used designs. | None that is responsible: we must not write our own ciphers. (Hand-writing the Noise handshake on the same cipher crates saves one package and adds risk.) |
| 2 | **LAME** MP3 encoder, as a separate helper program (through a wrapper crate such as `mp3lame-sys`, or built directly) | **LGPL** (not on the approved list: an explicit exception) | MP3 is what stream hosts, directories and players expect; no good permissive encoder is known. | Opus-only streams (Icecast hosts only); MP3 on Windows through the system's encoder if that checks out; external encoder for everyone else. |
| 3 | **The station's TLS client**: either `native-tls` (uses the operating system's own TLS) or `rustls` with a crypto provider and root certificates | MIT/Apache; Apache/MIT/ISC, with a provider (`ring` or `aws-lc-rs`) and a roots package whose licences the script will flag † | The station's connection to the relay, the TCP fallback, HTTPS stream servers. **Shared with Project 2**, which needs it anyway; decide once. Recommendation: `native-tls` (least code shipped, patched by the operating system). | None for those features. Not needed for the first slice (same Wi-Fi) or for plain-HTTP stream servers. |
| 4 | `cpal`'s Android and iOS parts (`ndk`, `jni`, `coreaudio-rs` and friends, pulled in when building for phones) | MIT/Apache † | Phone microphone and headphones from the same Rust core. | Native audio code in Kotlin and Swift behind the same interface (more platform code, no new Rust packages). |
| 5 | Phone build tools on the build machine: **Flutter SDK** (BSD-3), **Android SDK/NDK** (Google's terms), `cargo-ndk` (MIT) †; for iPhone, **Xcode on a Mac** | as stated | Building the bare test app and the core for phones. Project 4 needs the same. | Step 1's laptop test client proves everything but the phone itself. |
| 6 | **Caddy** (Apache-2.0) or nginx (BSD-2) on the relay server | as stated | Holds the relay's TLS certificate (Let's Encrypt, automatic). Server software, not linked into Aired. | TLS inside `aired-relay` (needs item 3's rustls path on the server). |
| 7 | A QR-code generator crate (`qrcode`, MIT/Apache †) | | The pairing code on the status page. | Our own encoder (a few hundred lines; fine), or a link/typed code only. **Recommendation: write our own.** |
| 8 | `serialport` (MPL-2.0 †) | | Serial-line closures. | Our own thin code on the `windows` and `libc` crates already approved. **Recommendation: our own.** |
| 9 | `spake2` (MIT/Apache †) | | Only if pairing by a short typed code is wanted. | QR and link pairing only (the plan). |
| 10 | Icecast (GPL), installed on the build server as a test target only | GPL, not shipped, not linked | An end-to-end check against the real server. | Our own test server only (the plan covers it). |

**No download needed** (already approved, new use): the Opus **encoder** (`opus`,
`audiopus_sys`), `tungstenite` (client side of the WebSocket: may need its client feature
switched on, which changes the lock file and so reruns the licence script), `rtrb`,
`memmap2`, the resampler in `aired-output`, the MP3/Opus decoders used as test oracles.

**Not proposed**: any WebRTC stack, an async runtime, an Ogg library (own code), an HTTP
client library (the Icecast/SHOUTcast source protocols are a dozen lines over a socket).

---

## 20. Claude's calls (each with what it costs if wrong)

| # | Call | If it is wrong |
|---|---|---|
| 1 | The live block carries the log's gain; the output multiplies and ramps. | Contained in `select_block` and the live word. Changing it later means re-proving the output. This is the one call to challenge first. |
| 2 | A custom UDP protocol, not WebRTC. | If our NAT traversal underperforms in the field, more sessions are relayed (cost: bandwidth, some delay), not broken. Swapping transport later touches `aired-remote` and the phone core only; the ring, the rules and the app interface stay. Lost: browser guests until a gateway is added. |
| 3 | Lead of 3 blocks (30 ms); limiter look-ahead 5 ms. | Settings. Too low on a slow PC shows as `live-late`; raise it. |
| 4 | Stall at 400 ms, grace 5 s, after that never back on air automatically. | Settings for the numbers. The "never automatically" rule is deliberate; reversing it is a one-line policy change and a product risk. |
| 5 | Covering sources are taken off after 10 s of silence; the fallback is not forced. | A talk show with long pauses is bounced to music: raise the per-source time. |
| 6 | Spots are never covered unless the log says so; breaks air on schedule during a live show. | A remote gets interrupted by a break the talent did not expect: the app's countdown mitigates; `cover_spots` overrides. |
| 7 | `live` log items take no running time; the log underneath is ordinary items; the log does not wait for talent. | Live-assist style shows need the pause design (section 21) from Project 4 before they feel right. Cut-ins and long-form work now. |
| 8 | `aired-live` reads the published log itself for scheduled sources. | A second reader of logs besides the engines; it uses the same `aired-log` code, so the risk is small. The alternative (supervisor decides) would put the supervisor in the on-air path. |
| 9 | `aired-live` and `aired-stream` talk to the network themselves, not through the link process. | Two more processes with sockets to review. The alternative adds delay and a shared point of failure. |
| 10 | The return feed is taken ahead of air by the trip time. | Rarely the talent hears something that does not air. Switch: off = hears the station late. |
| 11 | No echo canceller; headphones required for the return. | Talent without headphones cannot hear the station while their mic is open. Adding the phone's built-in canceller later is an option flag. |
| 12 | Mono 64 kbps default; libopus stays 1.3.1. | Quality or resilience left on the table; both are changeable without changing the protocol. |
| 13 | The phone core owns phone audio through cpal. | If cpal is weak on phones: replace with native audio behind the same trait (a week, not a redesign). |
| 14 | Plain C interface for the app, no code generator. | More hand-written glue in Dart; no dependency. |
| 15 | No async runtime in any of the new processes; relay included. | The relay tops out at some thousands of sessions per machine; far beyond need. |
| 16 | Relay has no accounts or disk; TLS by a web server in front. | Abuse control is by limits only; adding accounts later is Project 2's relay work. |
| 17 | The stream is an output without a sound card, not a copy made by the transmitter's output. | It selects blocks by itself, so in rare fault moments its choice of engine A/B/fallback can differ from the transmitter's by a block or two. Nobody can hear that. |
| 18 | MP3 through LAME in a helper process; AAC only through operating-system encoders, phase 2. | If Chris declines LGPL: section 13.2's fallback. |
| 19 | Now-playing shows the station name for anything that is not a song or live show. | A setting. |
| 20 | Open-ended live is cut at 4 hours with a warning first. | A marathon broadcast gets a warning and needs an `until`. Setting. |
| 21 | Limits: 4 phones connected, 2 on air, 4 streams per station. | Settings / constants. |
| 22 | A priority (EAS) source overrides a stopped station and cannot be taken off by anyone. | To be confirmed by the engineer and lawyer; ships switched off. |
| 23 | Android first for the bare test app. | If Chris only has an iPhone, step 2 waits for a Mac and an Apple developer account, or uses a borrowed Android phone. |
| 24 | First closures: network and serial lines only. | A station with other hardware waits for its adapter. |
| 25 | The listen link is a page pointing at the station's own stream; Aired carries no listener audio. | Beginners without a stream host still need to buy hosting. Revisit with a lawyer and a budget. |
| 26 | One limiter on the live mix is allowed despite "no air-chain processing". | If Chris objects: remove it and rely on the output's clamp (clipping on shouts). |

---

## 21. Later (designed around, not built)

- **The log waiting for talent** (live assist): a `pause` record the engines obey, valid only
  for a few seconds unless renewed, so that if everything that renews it dies the log starts
  again by itself. Deterministic for both engines like stop and skip. To be designed once,
  jointly with Project 4.
- **Browser guests**: a WebRTC gateway beside the relay that turns a browser call into an
  Aired Remote Link session.
- **SRT / RIST / SIP-RTP inputs**, to take audio from other makers' codecs.
- **Profanity delay** for live sources (a few seconds of buffer and a dump button).
- **Call-in listeners**.
- **Automatic router port mapping** (UPnP / NAT-PMP) to raise the share of direct paths.
- **Playing a feed while it is still recording** (short time-shift).
- **HLS and AAC** (phase 2 of the stream track); **Aired-hosted listening** (section 13.8).
- **Importing the EAS box's log; detecting alert tones in library files.**
- **Operator talkback** to a remote talent's headphones.
- **RDS and website now-playing** from `now-playing.json`.

---

## 22. Needs Chris (only what really blocks something)

1. **The relay server.** OK to rent one small server (about $5–12 a month), at which provider
   and on whose account, and under what name (for example `relay.` on whichever domain Aired
   ends up on: the main design's open question 1). *Blocks: remotes from mobile data (step 3
   onward). Does not block the same-Wi-Fi slice.*
2. **The dependency approvals in section 19**, in particular **item 1** (encryption; blocks
   all phone work), **item 2** (LAME, an LGPL exception; blocks MP3 streaming, not Opus),
   **item 3** (the TLS client, shared with Project 2; blocks the relay connection and HTTPS
   stream servers) and **item 5** (phone build tools).
3. **Which phone you will test with.** Android: we can hand you an app file to install, no
   accounts. iPhone: needs an Apple Developer account ($99 a year) and a Mac to build on,
   neither of which exists yet. *Blocks step 2 on a real phone; not steps 0–1.*
4. **EAS: how your stations' EAS boxes are wired, and an engineer (and a lawyer) to check
   section 12.4.** Until then Aired documents "leave the EAS box in line after Aired" and the
   pass-through ships switched off. *Blocks only the pass-through.*
5. **The listen link.** The plan is a player page that points at the station's own stream
   host, with Aired carrying no listener audio. Say so if you want Aired to carry audio for
   small stations: that needs a budget, separate hosting and a lawyer's view on music
   licensing. *Blocks nothing; the plan proceeds as written.*
6. **A stream host to test against** (step 5): a trial account anywhere, or one LRN already
   uses. *Blocks only the real-world stream check.*

Not blocking, but worth an answer when convenient: which satellite receivers and closure
hardware LRN's affiliates actually have (focuses section 12.2); whether the 5-second grace
and the "never back on air by itself" rule match how you want remotes to feel.

To agree with the sibling design (Project 4), not with Chris: section 9 (the app interface),
section 15.2 (routes and status fields), and who designs the log-waits-for-talent pause.

---

## 23. Build breakdown for an agent team

### 23.1 Interfaces first (one agent, before anything else; documents and empty types only)

| Document / artefact | Fixes |
|---|---|
| `docs/live/live-ring.md` | the live word, the lead, the gain ramp, the output's new events and control field (sections 6.2, 6.3) |
| `docs/live/remote-link.md` | the phone protocol: packets, handshake, state machines, timers, rate ladder, byte-exact vectors (section 8) |
| `docs/live/control-api-live.md` | commands, routes, status fields, settings, alarm keys, `live.jsonl`, `live.events.jsonl`, `now-playing.json`, `streams.json` (sections 7, 13, 15) |
| `docs/live/app-interface.md` | section 9, agreed with the Project 4 design |
| `docs/engine/log-format.md` amendment (text only at this stage) | `live` and `record` kinds |
| crate skeletons with public types, no logic | so tracks compile against each other from day one |
| `aired-remote-testclient` skeleton | the reference client both sides test against |

Nothing else starts until these are reviewed: they are the contracts between tracks.

### 23.2 Tracks (disjoint ownership; a track edits only its own crates and files)

| Track | Owns | Builds | Depends on |
|---|---|---|---|
| **A. Ring and output** | `aired-ring`, `aired-output`, `aired-testsource` | live word read/write; gain ramp in `select_block`; live runs in the events file; control field; the bit-identity proof (18.1 item 5) | interfaces |
| **B. Live process** | `aired-live` (new), `aired-sound` (input side, null input) | mix thread, card inputs, limiter, log and grant rules, silence/stall/drop rules, return mix, recording | interfaces; A's reader/writer API (stubbed until A lands) |
| **C. Remote core** | `aired-remote` (new, no I/O), its simulator, `aired-remote-testclient` (new) | handshake, packets, jitter buffer, drift, rate control, hole-punch logic; the simulated-network suite | interfaces; dependency approval 1 |
| **D. Station integration** | `aired-station`, `aired-log`, `aired-render` (accept and ignore the new kinds), `docs/engine/station.md`, the status page's Live and Streams panels | settings, starting and watching the new processes, commands, routes, alarms, live rows and `covered` in what-aired, silence-watch rule, invites and device list, `now-playing.json` | interfaces |
| **E. Relay** | `aired-relay` (new), `docs/live/relay-deploy.md` | introductions, UDP forwarding, WebSocket path, limits; station-side relay client lives in B but is written against E's spec | interfaces; C's packet header; approval 3 for the station side |
| **F. Phone core and bare test app** | `aired-remote-ffi` (new), `app-test/` (throwaway Flutter app) | C interface, phone audio, Android first | C; approvals 4, 5 |
| **G. Stream** | `aired-stream` (new), `aired-mp3enc` (new helper) | the card-less output, Opus/Ogg, MP3, Icecast/SHOUTcast clients, reconnect, metadata, the test stream server | interfaces; A not required (uses today's `select_block`, picks up the gain ramp when A lands); approval 2 for MP3 |
| **H. Closures** | `aired-gpio` (new) | network closure, serial lines, the mapping table | D's `closure` command |
| **I. MCP tools** | the MCP server crate (arrives with the station runtime's next plan) | section 16 | D; the MCP server existing |

`aired-engine`, `aired-fallback`, `aired-library`, `aired-media`, `aired-proc`, `aired-bakeoff`
are **not touched** by any track (G and the tests *use* `aired-media`'s decoders).

Another agent is building in this worktree today; these tracks start from a fresh worktree
after the station runtime's current work is merged.

### 23.3 Order and slices

1. **Interfaces** (23.1).
2. **In parallel**: A, B (card path), C, D (log kinds, settings, commands), G (Opus to
   Icecast first).
3. **Slice 0 — "a microphone on air"** (owner step 0): A + B + D. A card input goes on air by
   a log item and by a button; unplugging it returns the log. Proven headless with the null
   input first.
4. **Slice 1 — "a laptop as a phone"** (owner step 1): C joins B. Same network, pairing by
   link, drop rules. Entirely provable headless.
5. **Slice 2 — the first thing Chris can really try: "a phone on the same Wi-Fi goes on air
   through the station PC"** (owner step 2): F's bare Android app. No cloud, no relay.
6. **Slice S — "the station on the internet"** (owner step 5): G with D's Streams panel:
   paste, Test, Save. Independent of slices 1–2; can land before them.
7. **Slice 3 — mobile data**: E deployed on the rented server; hole punching and relay; TCP
   fallback.
8. **Slice 4 — the working remote**: return feed ahead of air, `start_break`, breaks on
   schedule, the status digest; hand the core to Project 4's app.
9. **Then, in any order**: recording (B, D); closures (H); MP3 if approved (G); EAS
   pass-through once verified (B, D, H); MCP tools (I); HLS and AAC (G, phase 2).

Each slice ends with its headless tests green, the failure-table rows it covers measured and
written up in `docs/engine/results/`, and the owner's step for it handed over as a checklist.

### 23.4 Left to the builder

Exact file layouts and names beyond what 23.1 fixes; the limiter's implementation; the rate
controller's thresholds (within the rule in 8.2); jitter-buffer statistics; how `aired-live`
persists void grants; thread priorities per operating system; the relay's wire messages for
introductions; whether the control block's version is bumped; the test signal's design; the
QR encoder; the Ogg writer; how the Streams panel detects server type.

---

## 24. Done means

- A station with no live sources and no streams renders **bit-identical** output to today's.
- With a live source on air, killing or freezing `aired-live` puts the log on air within
  50 ms, measured, with nothing lost after it; every row of the failure table is reproduced
  by an automated test with the stated sound, record and alarm.
- The simulated-network suite passes its marks across thousands of seeds; a 24-hour soak with
  live windows, a bad simulated phone and a flaky stream server loses no audio the rules do
  not explain.
- Chris has put a real phone on air over Wi-Fi and over mobile data, heard the station back,
  started a break from it, and seen it fall back to the log and stay off until asked.
- A stream set up by paste, Test, Save plays on a phone and survives the station's internet
  dropping.
- The relay can be stopped at any moment with no station's audio affected.
- An LLM can read live and stream status; its on-air live actions are refused unless switched
  on and confirmed; it cannot silence a station, approve a phone, or touch a priority source.

---

## Glossary

- **Block**: 10 milliseconds of audio; the unit everything in Aired counts in.
- **Ring**: a small shared piece of memory one process writes audio blocks into and others
  read from, without waiting for each other.
- **Callback**: the function the sound card calls every few milliseconds to ask for more
  audio. It must answer instantly, every time.
- **Codec**: a way of squeezing audio so it fits through a network (Opus, MP3, AAC).
- **Cover / Over**: live audio replacing the log on air / live audio on top of the lowered log.
- **Jitter buffer**: a short store of incoming audio that evens out uneven arrival.
- **Concealment**: filling a missing 20 ms with a plausible continuation so it is not heard.
- **FEC**: a spare low-quality copy of each piece of audio sent with the next piece.
- **Mix-minus**: everything on air except your own voice; what a remote talent listens to.
- **NAT / hole punching**: home and mobile networks hide devices behind a shared address;
  hole punching is both ends calling each other at once so each network lets the other in.
- **Relay**: a server both ends can reach that passes packets between them when they cannot
  reach each other.
- **End-to-end encrypted**: only the phone and the station hold the keys; the relay carries
  what it cannot read.
- **Closure**: two contacts shorted by a device to signal "now".
- **Icecast / SHOUTcast**: the common kinds of server that hand an internet stream to
  listeners. **Mount**: the address of one stream on such a server.
- **HLS**: streaming as a series of short files; what phones and apps prefer.
- **ENDEC**: the certified box that receives and sends emergency alerts.
- **Limiter**: turns down only the peaks that would otherwise distort.
- **LGPL**: a licence that lets other software use a library but requires that users can
  replace the library; stricter than the licences Aired has accepted so far.
