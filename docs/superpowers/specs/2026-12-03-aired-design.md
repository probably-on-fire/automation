# Aired — design (2026-12-03)

Status: design for approval. Covers the whole product in outline and **project 1 (the playout
engine) in detail**. Projects 2–7 each get their own design before they are built.

Lines marked **(my call)** are Claude's proposals that Chris has not specifically decided.
Everything under "Decisions" is Chris's: from the "Radio automation for LRN" conversation
(2026-11-29/30) where it still applies, and from this conversation (2026-12-03).

## Why

LRN delivers music logs, voice-tracked breaks and network content to radio stations, and hands
them to whatever automation each station runs. On 2026-11-29 Chris started designing LRN's own
playout system ("LRN Station"). After an LRN team meeting on 2026-12-03 the team was nervous
about LRN building it, so Chris is building the automation himself as a separate product,
**Aired**, on the aired.com domain.

Aired is **free radio automation that any station can use**. Its purpose is to bring stations to
LRN's service: once a station runs Aired, connecting LRN content should take a few clicks.
Success is measured in stations that end up on LRN.

Chris's bar, unchanged from the first conversation: "this needs to be incredibly stable."

Prior art. The free options today are RadioDJ (Windows only) and Rivendell (Linux only and hard
to set up). Paid systems include WideOrbit, ENCO, Zetta, Simian, iMediaTouch and NexGen; LRN
currently writes voice-track metadata for six of them. Aired's edge is running on every
platform, staying up, phone remotes, and one-click LRN content.

## Decisions

**Product**
- Aired is Chris's own product, separate from LRN, using the aired.com domain.
- Free; anyone can use it; aimed at **any station**, not mainly LRN's.
- It must be very easy to connect to LRN, to bring stations to LRN's service.
- A **full music scheduler and a traffic system are built in**. They are **web-based**, hosted
  on aired.com, using the MySQL (MariaDB) already installed there.
- Runs on **Windows, Mac and Linux**.
- **Incredibly stable.**
- Works with **high-end sound cards**, with **multiple audio inputs and outputs**.
- **Phones stream audio directly to the station** for remotes.
- **Controllable by an LLM**, through MCP and other tooling, to **help staff run the station**
  (questions like "what's playing?", tasks like "move the 3 pm spot"), **and to run a station on
  its own if the station wants that**.

**Carried over from the 2026-11-29 conversation**
- Rust audio engine running as a background service, with a redundant audio process.
- Flutter screens acting as remote controls for the engine.
- Unattended first; live assist as an option. It must handle satellite shows, closures, and
  whatever else a professional automation does.
- One control API used by every screen, including a phone.
- Station software is one program and one installer, with separate processes inside it, so a
  stuck download can never touch what is on air.

**Build order** (approved 2026-12-03)
1. Playout engine
2. Aired cloud and music scheduler
3. LRN connection
4. Studio screens and phone control
5. Traffic
6. Live sources: satellite, closures, phone remotes

Added after that order was approved: 7. **AI-run stations**. Putting it last is **my call**; it
mostly uses the LLM tools projects 1–6 each add, so it could move up once the scheduler (2) and
the board's controls (4) exist.

**Project 1**
- **One program feed per station.** The engine mixes everything itself; it does not put each
  player on its own console fader.
- **Several stations on one machine.**
- **Sound-card layer: test both cpal and PortAudio** (see Approaches).

## Amendments (2026-12-04)

Decisions by Chris on 2026-12-04, made while planning the engine (they override anything above
that says otherwise):

- **Look-ahead is 300 ms, adjustable.** This replaces "100 ms or less". Commands are heard up to
  0.3 s later; hot buttons (project 4) go through the live path.
- **Test content is generated**, plus **a simple playlist importer (M3U and CSV)** so any folder
  of music can be played as a log. No importer for another automation system's logs yet.
- **Permissive dependencies only** (MIT, Apache-2.0, BSD, MPL-2.0, public domain). Open or closed
  source stays undecided.

## Amendments (2026-12-10)

Decisions by Chris on 2026-12-10, made while planning the station runtime:

- **Aired keeps its own copy of every audio file, converted to cart-chunk WAV** ("Own copy,
  convert everything"). This answers the open decision under "Library and audio". Engines play
  only these copies.
- **Engines write no crash dumps unless a setting turns them on.**
- **The station runtime plan stops at a station run from a browser page on the PC.** The MCP
  server, the `aired` command line, the installer, the service and the soak follow in the
  plan after it.

The runtime plan's own calls (store format, clock correction by resampling in the output
process, 0.4 s command delay, reload at the next timed event, and the rest) are listed in
`docs/superpowers/plans/2026-12-10-aired-station-runtime.md` for Chris to overrule.

### Where the station runtime build changed this design (notes, 2026-12-11)

Built and proved on rvc-125 with the null backend only; the proof run and every ruling are in
`docs/engine/results/rvc-125-station.md`. Where the sections below say otherwise, this holds
until Chris overrules it:

- **Library and audio.** The library converts every file to its own store (48 kHz, stereo,
  16-bit WAV with a cart chunk); engines play only store files and contain no codec. An old
  store file is deleted 8 days after a newer version replaced it (48 hours until the final
  review: a stretch on air can need its files for up to 7 days). A converted copy that
  goes missing (a power cut) is made again within the hour.
- **Faults both engines share.** Engines now read only files the library has already decoded
  in full and written itself, so a file that does not decode never reaches an engine (the MP3
  caveat under defence 1 still applies to what the library accepts). A hung engine (5 s without a heartbeat) is killed and that
  counts against the file, as a crash does.
- **Logs.** A log dropped in the station's `logs/` folder is loaded by itself once it has been
  still for 5 seconds and is valid (an invalid one raises an alarm and changes nothing). The
  stretch on air finishes under the log it started with; the new log takes over at its end.
- **After a crash or power cut** and **What aired.** Left to the builder, now decided: an
  interrupted spot or voice track is recorded as not aired and is not replayed. What aired is
  taken from the station's first output's own record of what it played. An item counts as
  aired when at most 500 ms, or a tenth of it if shorter, failed to reach the output from an
  engine. After the output itself is killed, the record can under-credit an item by up to 5 s
  (never over-credit).
- **Silence.** 20 seconds of silence (below −60 dBFS) on air raises an alarm and puts the
  fallback audio on until the engines have been audible for 2 seconds; both are settings.
- **Control API and status page.** Commands are heard about 0.4 s after the press (the
  look-ahead plus 0.1 s); the promise is "within the look-ahead plus 0.2 s of the press":
  0.5 s at the default look-ahead, 0.7 s at the largest. A skip from the page names the
  item the operator saw and does nothing if another is on air by then. Stop is silence with the log still moving; Back to the log rejoins
  where the clock says. One token with full access, on 127.0.0.1 port 8787 by default; the
  three access levels and "no LLM can stop a station" come with the MCP server. The HTTP
  server is Aired's own small, bounded one (the planned `tiny_http` was not used: it can abort
  the process on one hostile request).
- **Clock.** The output process keeps the card on the computer's clock by resampling it by at
  most 0.5 % (normally a few parts per million). A clock step of 5 s or less is slewed in, at
  most 200 s per second of step; a bigger one makes the output jump at once, which is heard as
  a cut, and raises the `clock-jump` alarm.
- **Processes.** The supervisor never signals a process it cannot prove it started (program
  name and start time both match its record), and a restarted supervisor takes over the
  running processes instead of starting second copies. What restarts the supervisor itself
  (the service manager) is the next plan's.
- **Found by the proof run, not yet changed** (for Chris to decide):
  - After a silent stretch, the fallback audio keeps playing for about 2 s over the start of
    the next real item. That item is then recorded "not aired" however long it is, because
    the record allows at most 500 ms missing.
  - (Fixed in the final review: a clock step corrected gradually no longer raises the
    `clock-drift` warning; that alarm now needs a minute at the limit *without getting
    closer to the clock*.)
- **UTC midnight (corrected 2026-12-11, final review).** These notes said that at a UTC
  midnight only a log with items far outside its own local day could make the engines cut
  an item or jump mid-file. That was wrong. It hit ordinary logs: any station whose log had
  no fixed-time item between its local midnight and the next UTC midnight (mid-afternoon to
  early evening in the Americas), every day, and any log with no fixed-time item at all.
  It is fixed, in two steps: the stretch on air now plays on over a UTC midnight to its own
  end, by the same rule as a newly published log; and, because that alone broke stations
  east of UTC (a day's log was no longer cut by the next day's first fixed-time item), the
  engines read one more date ahead, so the item that ends a day is always known. A sweep
  test over 27 time zones and five shapes of log proves both hemispheres together; the
  proof run does not cross a midnight. A log with no fixed-time item at all is still
  accepted, with a warning alarm, and **still jumps on air at every UTC midnight in every
  zone**; whether to refuse such logs is an open decision in the write-up.
- **Also changed by the final review** (2026-12-11; details in `docs/engine/station.md`): an
  output that runs but cannot open its sound device now raises `output-down`; the
  supervisor's event lines can no longer block it; a row of what aired is never written
  twice; the silence watch does not act on a stop list it could not read in the last 3 s; a
  playing output is not killed for a stalled heartbeat for 60 s; a published log or a
  converted file lost in a power cut repairs itself; with two outputs, one left behind and
  silent jumps back to the clock.
- **The open issues, fixed (2026-12-11, evening).** What the notes above call "not yet
  changed", "still jumps" and "for Chris to decide" was changed that evening, on Chris's
  word to fix what was known rather than carry it. Where this design or the notes above say
  otherwise, this is what holds now:
  - **Logs with no fixed-time item.** Such a log is read as if its first item had a fixed
    time: its day starts at that item's time and the day before is closed there with the
    usual fade. It no longer jumps at midnight UTC, in any zone, and is neither refused nor
    warned about. Why this rule: it is the only one under which the start of a day does
    not depend on how far the day before over-ran, and that dependence is what had no
    stable answer.
  - **A log handed in while a run of items is on air** no longer has to wait for that run
    to end by itself. If it plays the same up to the moment it comes into force, it takes
    over there with nothing to hear, as if it had been there all along; if it does not, the
    run on air plays on and is cut at the new log's first fixed-time item, which starts on
    time. So tomorrow's log can be handed in at any time today. Only a log that arrives
    after its own fixed-time item's time is too late for that item.
  - **Silence.** The fallback now lets go as the real audio comes back (it listens a tenth
    of a second ahead of air), instead of 2 s after it; the next item plays whole and is
    recorded as aired. Silence again within 10 s brings the fallback back after 2 s, and
    each return makes the next hand-back wait longer, so it cannot go to and fro.
  - **What aired.** An output that is killed no longer loses up to 5 s of its record: the
    output that starts next completes it from what the dead one left behind, to within a
    tenth of a second, and never claims more than was played.
  - **Processes.** "Cannot tell whether that process is ours" is no longer taken for "it is
    gone"; an engine whose status the supervisor could not read is not taken for hung; a
    kill that cannot be marked as the supervisor's own is not made; a supervisor that is
    slow all the time says so.
  - The test that sweeps time zones now covers 38 of them (half-hour and 45-minute zones
    and days on which the clocks change), eight shapes of log, and handing in the next
    day's log at six moments. Details: `docs/engine/log-format.md`, `docs/engine/station.md`
    and the results write-up.

## Goals

- A station installs and sets up Aired without an engineer.
- Audio keeps playing with the internet down, aired.com down, a screen crashed, or an engine
  crashed or frozen.
- One code base for Windows, Mac and Linux.
- Pro sound cards, and networked audio (Dante, Livewire, AES67) through their makers' drivers.
- Connecting LRN is a few clicks (project 3).

## Non-goals

- Changing anything at LRN: its servers, its importers, the transfer scripts (Will's), log
  generation and distribution, or LRN's own traffic design. Aired runs on no LRN machine.
- Charging stations for Aired, or billing of any kind for Aired itself.
- Air-chain audio processing (compression, limiting, EQ) **(my call)**. Stations have their own
  processors; Aired only levels files to a common loudness.
- Aired running or paying for an LLM itself **(my call)**. A station connects its own LLM through
  MCP, which keeps Aired free and works with any model.
- In project 1: live inputs, the on-air board, the link to aired.com, scheduling, traffic, and
  self-update. Each belongs to a later project.

## Anti-goals

- **Dead air caused by Aired.** Any design choice that trades stability for a feature is wrong.
- Needing an engineer, or someone remoting into the PC, to install, set up or update.
- A station having to open a port on its router.
- A fault in one station affecting another station on the same PC.
- Station audio flowing through aired.com in normal running **(my call)**. A free product cannot
  carry every station's audio on its own server; audio stays on the station PC. The only
  exception is phone-remote audio, as a fallback, and not on today's aired.com server.
- Aired depending on LRN's internals. It uses only what LRN offers to outside clients.

## Constraints

- **The aired.com server** (checked 2026-12-03): Ubuntu 22.04, 2 vCPUs, 2 GB memory with
  1.2 GB of swap already in use, 22 GB of free disk; MariaDB 10.6, nginx, PHP 8.1-FPM. It is
  shared with about 20 sites, including the LORE services, robotoad and didactical. The
  aired.com home page is currently the AI Red consultancy site (with the RF Connector AI
  proxies), and `app.aired.com` is already in use. Fine for building and the first stations if
  Aired has its own database and database user; not for live audio relay or thousands of
  stations.
- **Station PCs**: mostly Windows, of unknown age and health, behind NAT, with unknown sound
  cards.
- **Test hardware known today**: Chris's workstation (Windows 11, Xeon W-1290P, 32 GB) has only
  everyday audio: Realtek (including the Realtek ASIO driver), HDMI audio, a Bluetooth speaker and
  a USB mic. There is also the Windows test PC from the LRN conversation. No pro card, Dante
  card, Mac or Linux audio machine has been identified yet.
- **Code signing**: unsigned builds trigger Windows SmartScreen warnings, and macOS will not open
  them normally without an Apple Developer ID and notarisation.
- **ASIO**: building with ASIO support needs Steinberg's ASIO SDK, whose licence terms must be
  checked against how Aired is licensed.
- Rust is not installed on Chris's workstation yet.

## Approaches considered

**Who Aired is for**
- *Any station.* **Chosen.** Reads logs from any source; LRN is one content supplier; nothing
  depends on LRN's internals.
- *Mainly LRN's stations.* Faster to a first station, but tied to LRN's database and portal.

**What Aired leaves for LRN to sell**
- *Full music scheduler built in.* **Chosen** by Chris, together with traffic. Consequence: LRN's
  pull is its content (voice-tracked talent, breaks, network spots, its music logs), not
  scheduling.
- *No scheduler.* Smallest build, strongest pull to LRN, but "free" starts to feel like bait.
- *Simple scheduler.* Claude's recommendation; not chosen.

**Where scheduling and traffic run**
- *Web, on aired.com.* **Chosen** by Chris. Consequence: logs are made in the cloud and sent to
  the station days ahead; the station plays from its own disk and never waits on aired.com.

**Engine language and redundancy** (from 2026-11-29)
- *Rust, two engines always rendering, one tiny output process choosing between them.*
  **Chosen** and tested (below).
- *Python grown from LRN's sync client.* Timing glitches under load hard to rule out.
- *Wrapping Rivendell or Liquidsoap.* Effectively Linux-only.
- *A standby engine that takes the sound card over when the primary dies.* The takeover has to
  reopen the device, which is slow and driver-dependent.

**Station outputs**
- *One program feed per station.* **Chosen.**
- *Each player on its own console fader.* Common in live-assist studios; not chosen.
- *Several stations per PC.* **Chosen**, on top of one feed per station.

**The sound-card layer** (lives only in the output process)
- *cpal* (Rust's standard sound library). All Rust, simple builds on all three systems; covers
  ASIO, WASAPI, Core Audio, ALSA and JACK. Younger, less proven on pro broadcast cards.
- *PortAudio* (the C library behind Audacity and much broadcast software). Two decades of
  driver quirks handled; more Windows driver types, including exclusive WASAPI and WDM-KS. Adds a
  C library to the process that must never crash, and a harder build.
- *Our own thin layer per operating system.* Full control, months of work, and we would
  rediscover bugs the other two already fixed.
- **Chosen: both cpal and PortAudio behind one small interface, a bake-off on real cards, the
  winner on each operating system as the default and the other built in as a fallback.** Our
  own layer only for a card both fail on.

## What the earlier engine test showed

A throwaway Rust test (in `playout-spike/` on LRN's production host rvc-125, untracked; not
product code, do not build on it) played a real LRN log day (HotAC, 2026-11-27, 456 songs, real
segue markers) with two engines and one output process.

- A full day rendered in 108 seconds. Both engines agreed on all 8,640,000 ten-millisecond
  blocks, and every hour cut landed on time.
- In 12 minutes of real time with 24 injected faults, 370 ms of audio was lost: 350 ms from
  killing or freezing the output process, 20 ms at startup. Killing or freezing engines,
  including both at once and 0.3 s before a top-of-hour cut, lost nothing. All audio that
  reached the output matched the fault-free render exactly.
- Never tested: a real sound card, Windows, Mac, a slow or busy PC, a cold disk, and breaks,
  spots and imaging.

## The product

```
Station PC — "Aired Station", one installer
│
├─ supervisor     always on   starts and watches everything; control API; local status page
├─ per station
│   ├─ engine A, engine B     render the station's log from local disk; identical output
│   ├─ fallback player        deliberately simple; feeds the output if both engines fail
│   └─ output × N             one per output device; owns the card; no files, no log logic
├─ library        scans audio, reads tags and cue points, checks and measures every file
├─ mcp, cli       LLM and command-line access, both thin clients of the control API
└─ link           (project 2) the only process that talks to aired.com

aired.com — "Aired Cloud" (project 2 onward)
  web app    accounts, stations, library details, music scheduler, traffic, fleet status
  relay      remote control for screens and phones; connection set-up for phone remotes
  mcp        fleet, scheduler and traffic tools for LLMs, with the same permission levels
  database   MariaDB, Aired's own database and user

Screens (Flutter, project 4): studio board, tablet, phone
```

What moves where: the audio stays on the station PC. Song details go up to aired.com, finished
logs come down days ahead, and what actually aired goes back up.

## Project 1 — the playout engine (detailed)

### What it does

Plays each station's log from the local disk, continuously and unattended, on Windows, Mac and
Linux, with several stations per PC. It handles:

- segues using each file's cue points
- hard timed events (cut what is playing at an exact time, with a short fade) and soft timed
  events (start when the current item ends)
- filling or trimming to land on the top of the hour
- a stand-in when a file is missing
- a fallback when it detects silence
- a record of everything that aired
- starting with the computer and recovering from crashes, freezes and power cuts

Logs and audio arrive by being dropped in folders. Project 2 replaces that with delivery from
aired.com.

**No station goes on air with project 1 alone (my call).** It has no alarms that reach anyone
away from the PC and no way to update itself; both come with project 2. It is proven on test PCs,
then by a shadow run at a willing station: Aired plays that station's real logs into a spare
output, not to air.

**Windows first (my call).** Most station PCs run Windows, and it is the only platform with test
hardware today. Mac and Linux follow as hardware becomes available; "Done means" still covers all
three.

### Processes

- **Supervisor** — one per PC. Starts at boot, starts and restarts every other process, spots
  hangs through heartbeats, and serves the control API and status page. It is not in the audio
  path: the earlier test killed it and then an engine and lost nothing. The operating system's
  service manager restarts the supervisor itself (Windows Service recovery, launchd KeepAlive,
  systemd `Restart=always`).
- **Engines A and B**, per station. Each reads the log and audio from disk on its own and
  renders the station's program audio a little ahead of air into memory shared with the output
  (300 ms in the test). Both produce the same samples for the same moment, so switching between
  them is inaudible. Everything an engine reads (log, library index, settings) must be the same
  version for both at the same log position, or their output will differ.
- **Output process**, one per output device. Every audio period it takes the next block from
  whichever engine has it ready and hands it to the card. It reads no files, knows nothing about
  logs and does no networking. All the audio lost in the earlier test came from this process, so
  it must stay as small as possible.
- **Fallback player** **(my call)**, per station. Deliberately simple and separate from the
  engines (see "Faults both engines share"). If neither engine has audio ready, it feeds the
  output from the station's fallback audio.
- **Library process.** Watches the audio folders, reads tags and cue points, fully decodes every
  new file once to prove it plays, measures loudness, and writes the library index the engines
  read. A file that fails to decode is rejected and reported; it never reaches a log.

### Faults both engines share

Because both engines run the same code on the same input, a bad file or a bug triggered by a
log entry can crash both at the same moment, and again every time they restart. Defences, all
required:

1. Every file is fully decoded once by the library process before any engine may play it.
   (Note from the engine build, 2026-12-04: the decoder drops a corrupt MP3 packet without an
   error, and a truncated MP3 without a LAME tag is accepted at its shorter length, so this
   defence is met only in part for MP3; see the engine plan's write-up.)
2. An engine that restarts after a crash skips the item it was playing and marks it bad, so a
   restart cannot crash on the same item again. (Note from the engine build, 2026-12-04: the
   engine plan's Claude's call 3 overrides this, pending Chris: an item is skipped only after
   two crash episodes, the crash naming the item being decoded rather than the one on air;
   both engines dying in one event is one episode. A restart may therefore crash on the item
   once more before the skip, with the fallback player covering.)
3. If both engines are silent for longer than the output's look-ahead, the fallback player fills
   in until an engine recovers.

### Live audio and button delay

- **Aired mixes live audio itself.** Phones stream straight to the station (decided), and Chris
  asked for multiple inputs. Live sources arrive in project 6, but project 1 fixes the shape they
  must fit.
- Live audio cannot be rendered ahead, so it must not pass through the engines' look-ahead.
  **(my call)** It joins after the engines: a separate live-mix process per station hands the
  output process ready blocks, and the output process only adds them to the engine audio at a set
  gain. That is the one addition to the output process; it still reads no files, knows nothing
  about logs and does no networking.
- Commands (play, skip, and later hot buttons) take effect at the first block not yet handed to
  the output, so they are heard after at most the look-ahead. **(my call)** The look-ahead is
  100 ms or less **(superseded: see Amendments (2026-12-04); it is now 300 ms)**, so a button press is heard within about a third of a second (amended
  2026-12-04: the text said "about a tenth of a second", which went with 100 ms). The bake-off
  measures whether engines reliably stay that far ahead on a low-end PC under load. If they
  cannot, project 4 starts hot buttons through the live path instead.

### Logs

- **Aired's own log format** is defined in this project; the scheduler writes it in project 2.
  One log per station per day. Each item has a type (song, voice track, spot, imaging, liner,
  ID, sweeper, bed, command), the audio it plays, its scheduled time, its timing (hard, soft or
  none), its segue, and whether it may be dropped to land on time. Breaks and hours are marked.
- **Landing on time.** Ahead of each hard event the engine back-times: it drops items marked as
  droppable, or adds fill from a fill category, so the event lands within a set tolerance
  rather than cutting a song mid-way.
- **Times are local station time with the UTC offset written in**, so daylight-saving days of 23
  and 25 hours play correctly **(my call)**.
- **One importer for an existing log format**, so real station logs can be tested from the
  start. Which format depends on what real logs and audio are available for testing (open
  question 6).
- **No log for the current time** means the station plays its fallback audio and raises an
  alarm.

### Library and audio

- **WAV with a cart chunk is Aired's standard, reference format** (added 2026-12-05; Chris:
  "lets make the standarad for this wav and cart chunk thouhg"). Cue points in the cart chunk
  are authoritative; anything Aired itself writes is WAV with a cart chunk; files in other
  formats still play as they are. Whether the library should convert other formats to
  cart-chunk WAV on import (uniform behaviour and instant restarts, against roughly 45 MB per
  4-minute song) is an open decision for Chris, listed in `docs/engine/formats.md`.
- Plays WAV (including broadcast WAV with cart chunks), MP3, FLAC, M4A/AAC, OGG/Vorbis and
  OGG/Opus. (Note, 2026-12-05: OGG/Opus is supported, mono and stereo, through libopus;
  Chris: "yes add opus too". It had been left out on 2026-12-04 by the engine plan's Claude's
  call 1. MPEG layer II/III inside WAV with cart chunks, MP1/MP2, AIFF/AIFF-C, Apple Lossless
  (M4A, CAF), CAF and ADPCM WAV are supported too; see `docs/engine/formats.md`.)
- **Cue points** come from the file's own markers where present (cart chunk, broadcast WAV
  markers, tags). (Note from the engine build, 2026-12-04: only the cart chunk is read so far;
  broadcast WAV cue-chunk markers and tag cue points are not.) Otherwise they are worked out from the audio: start trimmed past leading
  silence, segue point where the level falls near the end **(my call)**.
- **Loudness**: each file's loudness is measured once (ITU-R BS.1770 / EBU R128) and evened out at
  play time to a station-wide target, -18 LUFS by default and adjustable **(my call)**. Gain is
  never raised far enough to clip; there is no compression.
- The library index is a local file the engines read **(my call: SQLite)**.

### Stations, outputs and sound cards

- Each station is fully separate: its own processes, settings, logs, record of what aired, and
  its own part of the control API.
- **Up to eight stations per PC (my call)**, the size of a typical small station group. Both
  engines of a station read the same files at nearly the same moment, so the second read normally
  comes from the operating system's file cache. The low-end PC test checks this on a spinning
  disk.
- **Each station is one program feed, which can go to more than one output at once** (for
  example transmitter, stream encoder and a backup card). Each output device gets its own output
  process, so a failing card cannot silence the others **(my call)**. If one feed goes to two
  cards with separate clocks, they drift apart; keeping them in step must not add complexity to
  the output process.
- **Stations sharing one card.** Most ASIO drivers let only one program open a card. When several
  stations share one card through ASIO, one output process must serve all of them, and a fault in
  it silences all of them. Where a card offers separate Windows outputs per stereo pair, each
  station can use its own instead. The bake-off finds out which works per card. Mac and Linux do
  not have this limit. **(my call)** Setup lets stations share one ASIO card only when the card
  offers no other way, and warns that a fault there takes all of them off the air.
- **A card disappearing** (USB unplugged, driver reset) raises an alarm; the output process keeps
  trying to reopen it, and the station's other outputs carry on.
- Sound systems supported: ASIO and WASAPI on Windows, Core Audio on Mac, ALSA, JACK and
  PipeWire on Linux. Dante, Livewire and AES67 through their makers' virtual sound-card drivers.

### Running in the background

A background service is what Chris asked for, and it is the only way to start with no one logged
in. But some ASIO drivers do not work in the Windows service session, and on Mac a background
daemon cannot get microphone permission (needed for live inputs in project 6). The bake-off tests
each driver type from the service context. If a driver needs a logged-in session, the fallback is
an automatic login with the output processes in that session, while the supervisor stays a
service. The builder settles this per operating system from the bake-off results.

### After a crash or power cut

The engine resumes where the log says the station should be now, not at the top of the hour
**(my call)**. Songs resume mid-way. Spots and voice tracks interrupted part-way are either
replayed from the start or recorded as not aired; the record of what aired must say truthfully
which, because it becomes proof of play in project 5. Which is the default is left to the builder.

### What aired

Per station, a record of every item that went to air: start and end time, how it ended
(complete, cut, skipped, substituted) and any fault. Kept on the station PC; project 2 sends it
to aired.com.

### Control API and status page

- Served by the supervisor over HTTP and WebSocket, per station. **Status**: what is playing, what
  is next, time to the next hard event, output levels, alarms. **Commands**: play, stop, skip,
  go back to the log, load or reload a log.
- Requires a token. Listens only on the PC itself by default; opening it to the local network is
  a setting **(my call)**.
- A small local status page uses the same API, so project 1 can be run and checked on its own.
  Project 4's screens and project 2's relay build on this API.

### LLM and command-line access

- **An MCP server and an `aired` command-line tool** ship with the station software. Both are thin
  clients of the control API, with no other way into the engine, so anything an LLM can do a
  screen can do too, and the other way round **(my call)**. The MCP server runs on the station PC
  for an LLM app on that PC **(my call: stdio)**; reaching stations from elsewhere comes with
  aired.com in project 2.
- **Tools in project 1**: what is playing and next, alarms, what aired, the day's log, and the
  on-air commands below.
- **Three levels of access (my call)**, the pattern Chris already uses for the LORE ops tools:
  1. **Reading** (status, logs, what aired): always allowed.
  2. **Changing what has not aired yet** (in project 1, loading or reloading a log): allowed; every
     action carries a reason.
  3. **On-air actions** (skip, play now, go back to the log): off by default. When switched on,
     each needs a person to confirm it, on the local status page in project 1 and on their phone
     once project 2 exists.
- **No LLM tool can make a station silent.** "Stop" is not offered to LLMs at all.
- **Audit log**: every command through the control API, from any screen, tool or LLM, is recorded
  per station with who sent it, what it was, the reason given and the time.

### Clock

Hour cuts follow the computer's clock, kept by the operating system's time sync. The sound card
runs on its own clock. The engine reconciles the two with small corrections at points no one can
hear, and must survive the system clock being stepped forwards or backwards.

### Install

- Windows 10 and 11 (x64), current macOS (Apple silicon and Intel), Ubuntu 22.04 and 24.04 (x64)
  **(my call)**.
- One installer per operating system. Setup asks only for audio folders, log folder, stations
  and outputs.
- No self-update in project 1; it needs the cloud and comes with project 2.

### Testing

- **Sound-layer bake-off**, cpal against PortAudio, on: this workstation (Realtek through WASAPI
  and ASIO), the Windows test PC, at least one pro multi-channel card, Dante Virtual Soundcard, a
  Mac, and a Linux box with ALSA and PipeWire or JACK. For each, measure: how long it takes to
  reopen the card after the output process dies; dropouts at small buffer sizes under load;
  unplugging and replugging; running from the background service; several processes on one card;
  routing to channels beyond the first pair.
- **Soak test**: 72 hours on each of Windows, Mac and Linux, four stations per PC, with faults
  injected every few minutes: kill and freeze each kind of process, kill both engines at once,
  kill the supervisor, a corrupt file and a missing file in the log, a missing log, a full disk,
  the clock stepped both ways, a daylight-saving change, and heavy CPU and disk load.
- **Power cuts**: hard resets of the PC or VM mid-song and mid-spot.
- **A low-end PC**: an older 4-core machine with 8 GB and a spinning disk, running four stations
  **(my call)**.
- **Button delay**: time from a command to its audio at the output, under load.
- **Reference render**: the fault-free render compared sample for sample with what actually
  reached the output, as in the earlier test. (Note from the engine build, 2026-12-04: the
  bake-off compares a 64-bit checksum of each 10 ms block, not the samples themselves.)

### Done means

- Four stations on one PC played 72 hours unattended with injected faults on each of Windows, Mac
  and Linux, with:
  - no audio lost to an engine crash or freeze;
  - output-process faults measured per card and recorded, aiming for under a second each;
  - every hard event on time;
  - no silence beyond the station's threshold that the fallback did not cover;
  - a record of what aired that matches what actually played;
  - commands heard within the look-ahead (100 ms or less; superseded by Amendments (2026-12-04): 300 ms).
- An LLM connected through the MCP server can answer what is playing and what aired; its on-air
  commands are refused unless switched on and confirmed by a person; every command is in the audit
  log.
- The bake-off written up, with the default and fallback sound layer for each operating system.
- Installed on a clean PC by someone who is not an engineer, using only the installer.

## Projects 2–7 in outline

**2. Aired cloud and music scheduler.** A web app on aired.com with its own MariaDB database and
user. Accounts and stations; linking a station PC with a pairing code (no router ports); song
details up, finished logs down days ahead, what aired back up; fleet status; relaying the control
API for remote screens; signed self-updates rolled out in rings. The music scheduler: categories,
hour clocks, rotation and separation rules, dayparts, log editing. A remote MCP server on
aired.com, signed in per user with per-station permissions, carries the fleet and scheduler tools
and sends on-air approvals to a person's phone. Its design must account for the server's limits
above.

**Every later project adds its own LLM tools** on the same three levels of access: connecting LRN
(3), the board and live assist (4), traffic orders and spot moves (5), live sources (6).

**3. LRN connection.** "Connect LRN" inside Aired, with a pairing code from LRN. LRN content
(voice-tracked shows, breaks, network spots, music logs) drops into the station's Aired schedule
for the dayparts the station chooses, and proof of play goes back to LRN. On LRN's side, the LRN
Station delivery service (pair, sync, download, confirm) merged into LRN's portal on 2026-11-30
is the natural hook. It is LRN's, and LRN decides what it offers.

**4. Studio screens and phone control.** A Flutter app for desktop, tablet and phone on the
control API: on-air board, live assist (manual start, stop, skip, hot buttons, log edits), voice
tracking in place. Phones reach the station through the aired.com relay.

**5. Traffic.** Advertisers, orders, spot placement merged into the log, separation and conflicts,
and affidavits from the record of what aired. Whether it invoices advertisers is for its own
design.

**6. Live sources.** Inputs to air (satellite receiver, studio, phone), relay closures in and out,
recording a feed for delayed play, EAS pass-through and logging. **Phone remotes**: low-delay
audio straight from the phone to the station where possible and relayed where not; the talent
hears the station back; a dropped phone sends the station straight back to the log; the talent
can start breaks from the phone. The relay must not run on today's aired.com server.

**7. AI-run stations.** A per-station switch lets an LLM run the station: building and adjusting
logs through the scheduler tools, handling alarms, and taking on-air actions without a person
approving each one. Everything else stays: it works only through the same tools and API, it
cannot make the station silent, every action is in the audit log, it stays within limits the
station sets (which actions, how often), and one switch hands control straight back to a person.
**(my call)** The station brings its own LLM (see Non-goals). Voicing breaks with AI voices is
for this project's own design; LRN's AI voices are one candidate, which would also lead stations
to LRN.

**Later**: a standby PC; cloud standby; built-in stream encoder with now-playing for RDS, stream
and website; off-air listening; importing an existing station's library and logs from other
automation.

## Earlier work and where it stands

- **`playout-spike/`** on LRN's production host rvc-125: throwaway, untracked. Aired does not
  build on it; its lessons are above. Whether to remove it from LRN's host is Chris's call.
- **LRN Station delivery** (2026-11-29/30): merged into LRN's portal with its database and feeder
  service on rvc-125. It is LRN's. Its future as an LRN feature is LRN's decision; project 3 may
  use it as LRN's side of the connection.
- **The "LRN Station internal pitch" deck** describes the earlier LRN product, not Aired.

## Open questions

1. **The aired.com domain.** Its home page is the AI Red consultancy and `app.aired.com` is in
   use. Does Aired take over the domain, or live on a subdomain? Not blocking project 1.
2. **Open source or closed?** Decides whether the code is public and its licence, and so how ASIO
   gets into the builds (the reviewer understands Steinberg now offers the ASIO SDK under GPLv3 as
   well as its own licence; to be checked) and which audio decoders may be used. Does not block the
   bake-off, but must be settled before dependencies are chosen.
3. **Test hardware and budget.** Which pro multi-channel card, Dante setup, Mac and Linux machine
   will be available for the bake-off and soak tests, and whether there is money to buy them. The
   bake-off comes first and decides the sound layer per system, whether audio can run as a
   background service, and how stations share a card; none of that can be tested on today's
   Realtek hardware.
4. **Code signing.** A Windows code-signing certificate and an Apple Developer account.
5. **Code hosting.** Where the repository lives (for example a private GitHub repository).
6. **Test content.** A real music library and logs, with the right to use them, for testing. The
   LRN HotAC day from the earlier test (logs, audio, segue markers) is the obvious candidate, but
   Aired is separate from LRN, so using it needs LRN's agreement. The answer also decides which
   log importer is built first.

## Left to the builder

- The exact log and settings file formats, within the content listed above.
- How engines, fallback player, live mix and output share audio (shared memory layout), and the
  block size, within the 100 ms look-ahead limit.
- Decoding, resampling and loudness libraries.
- The control API's exact routes and messages, and the MCP tool names and their inputs.
- How a feed sent to two cards with separate clocks is kept in step, as long as the output
  process stays tiny.
- The default for spots interrupted by an outage (replay or record as not aired).
- Silence threshold defaults.
- Whether the supervisor and output processes run as a service or in a logged-in session, per
  operating system, from the bake-off results.
