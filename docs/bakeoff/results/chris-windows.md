# Bake-off results: Chris's Windows PC (first real sound card)

**Read this first.** This is the first bake-off run on a real sound card: the built-in Realtek
output of Chris's Windows PC (host name `Chris` in the result files), through WASAPI in shared
mode, at 48 kHz stereo. It was run on 2026-12-04 with programs cross-built on rvc-125 from commit
364ebe0. One consumer card on one PC is a small sample. It is enough to say both libraries work
here and to compare them on this card. It is not enough to pick one for the product.

What was found, in short:

- Both libraries played the test tone and Chris heard it from both.
- **cpal opens the card faster:** median 75 ms against 171 ms for PortAudio.
- **Engine failures cost nothing on air with either library.** Killing or freezing one engine,
  killing both, or killing the fallback player: 0 ms off air in all 34 cases.
- **After an output crash cpal is back sooner:** about 0.27 s off air against about 0.43 s for
  PortAudio (three crashes each). The 2-second stall seen on the Linux server's pretend speaker
  does not happen on a real card.
- **Dropouts: no proven difference.** PortAudio lost nothing in 28 two-minute runs. cpal lost
  nothing in 24 of 28. Its four lossy runs were all in the first pass under CPU load, the card
  was served on time in each, and a repeat of those rows was clean. See "Dropouts" for why this
  is counted as the stand-in engines falling behind, not as a cpal fault.
- cpal ignored the buffer size it was asked for on WASAPI and always ran 10 ms callbacks.

## The machine

- Host name `Chris`, Windows, 20 CPU threads (the CPU load test starts one busy thread per
  thread). Windows version, CPU model and memory were not recorded.
- Output used for every test: `Speakers (Realtek(R) Audio)`, 2 channels, 48 kHz.
- Also present, not tested: an LG monitor and an NVIDIA output over HDMI/DisplayPort.
- Programs: `aired-bakeoff.exe`, `aired-output.exe`, `aired-testsource.exe`, built for
  `x86_64-pc-windows-gnu` with `cargo zigbuild` on Linux. PortAudio v19.7.0 was built with
  WASAPI, MME, DirectSound and WDM-KS. No ASIO.
- cpal was built without its `realtime` feature, so its audio thread runs at normal priority.
  PortAudio's WASAPI code raises its own thread through MMCSS.

## What was run

| Test | cpal (WASAPI) | PortAudio (Windows WASAPI) |
| --- | --- | --- |
| Device listing | yes | yes, all four sound systems |
| Channels (listening check) | heard | heard |
| Open time, 10 opens | yes | yes |
| Failover, 23 faults over 12 minutes | yes | yes |
| Dropouts, 5 buffer sizes × 4 loads × 120 s | yes | yes |
| Dropouts repeat, 2 buffer sizes × 2 CPU loads × 120 s | yes | yes |

Not run: unplug, shared card, foreground and background probe, exclusive mode, MME, DirectSound,
WDM-KS, ASIO.

The raw result files for the first pass are kept, untracked, in
`bakeoff-results/win-upload/` on rvc-125. The repeat's figures come from the console output Chris
pasted; its two JSON files are still on the PC, so the repeat has lost-block counts and latency
but no callback-gap figures.

## What the numbers show

### Device listing

cpal lists three WASAPI outputs. PortAudio lists the same three under WASAPI, plus MME (4),
DirectSound (4) and WDM-KS (5). PortAudio's MME names are cut off at 31 characters
(`LG FULL HD (NVIDIA High Definit`), and two WDM-KS devices have empty names (`Output ()`,
`Speakers ()`). PortAudio's WASAPI devices report 48 kHz only, because shared mode runs at the
rate set in Windows; cpal reports 44.1 kHz as also supported for the same devices.

The two libraries name the sound system differently: cpal says `WASAPI`, PortAudio says
`Windows WASAPI`. Anything that stores a chosen device must store the library with it.

### Open time

| Library | Opens | Fastest | Median | Slowest |
| --- | --- | --- | --- | --- |
| cpal | 10 of 10 | 69.8 ms | 75.3 ms | 78.1 ms |
| PortAudio | 10 of 10 | 163.8 ms | 171.3 ms | 257.5 ms |

cpal is about 100 ms faster and steadier. This matters after an output restart, and it shows up
again in the failover figures below.

### Failover

Each run injected 23 faults, 30 seconds apart. Off-air time per fault:

| Fault | Times | cpal | PortAudio |
| --- | --- | --- | --- |
| Kill engine A | 3 | 0 | 0 |
| Kill engine B | 3 | 0 | 0 |
| Kill both engines | 3 | 0 (3 blocks from fallback each) | 0 (4–5 blocks from fallback each) |
| Freeze engine A | 3 | 0 | 0 |
| Freeze engine B | 3 | 0 | 0 |
| Kill fallback player | 2 | 0 | 0 |
| Freeze output for 0.3 s | 3 | 278, 280, 280 ms | 298, 300, 302 ms |
| Kill output | 3 | 260, 261, 275 ms | 392, 393, 512 ms |

No block was played wrong or out of order, and none was left unattributed, in either run.

Reading the last two rows:

- **Freeze output.** The test holds the output still for 0.3 s, so about 0.3 s off air is the
  freeze itself. Both libraries carried on at once when released. On the Linux server the same
  fault cost about 2.25 s because the pretend speaker stalled afterwards. That stall is the
  pretend speaker's, not the libraries'.
- **Kill output.** This is the time for the supervisor to notice, start a new output process and
  open the card again. cpal: about 0.27 s. PortAudio: about 0.43 s, and 0.51 s once. The gap is
  about the same size as the open-time gap plus PortAudio's own start-up.

An output crash is the one fault in this design that reaches the air, so 0.27 s against 0.43 s
is the most useful difference found on this machine. Chris has not yet said what these
interruptions sounded like.

### Dropouts

First pass: five buffer sizes (64, 128, 256, 512, 1024 frames) under four loads (none, disk,
CPU, both), 120 s each, cpal first and then PortAudio.

- **PortAudio:** 0 lost blocks and 0 stalled in all 20 runs. Longest wait between callbacks
  12.6–44.9 ms, growing with the buffer size. Latency it claims: 22 ms at 64–256 frames, 32 ms at
  512, 64 ms at 1024.
- **cpal:** 0 lost and 0 stalled in all 10 runs with no load or disk load. Under CPU load, four
  of ten runs lost audio:

  | Buffer | Load | Lost blocks | Off air | From fallback | Longest callback wait |
  | --- | --- | --- | --- | --- | --- |
  | 64 | cpu | 7 | 70 ms | 0 | 10.8 ms |
  | 64 | both | 82 | 820 ms | 5 | 14.0 ms |
  | 128 | both | 2 | 20 ms | 0 | 10.9 ms |
  | 256 | cpu | 6 | 60 ms | 3 | 10.8 ms |

Repeat: only the CPU-load rows (cpu and both) at 64 and 256 frames, PortAudio first and then
cpal. All eight runs lost nothing: PortAudio 0, 0, 0, 0 and cpal 0, 0, 0, 0.

What the four lossy runs were. In each one the card asked for audio on time (longest wait
10.8–14.0 ms against a normal 10 ms), the output never fell behind (0 stalled blocks, exactly
100 blocks per second), and every callback is in the record. So the output was running and was
given silence: at those moments neither engine had a block ready, and in two runs the fallback
player filled a few blocks. The part that fell behind was upstream of the sound library. The
stand-in engines and the fallback player are separate programs at normal priority with only
100 ms of audio queued ahead, and the load test runs 20 busy threads on 20 CPU threads.

That explanation fits both libraries equally, and the repeat supports it: the same rows that
lost audio with cpal were clean the second time. So the first pass's 4-of-10 against 0-of-10 is
treated as chance, or as something else the PC was doing during the first 40 minutes, and not as
a difference between the libraries. It is not proven either way. Twelve loaded runs per library
is still few.

An earlier reading of these runs, that cpal's audio thread was starved for want of raised
priority, was wrong. Its callbacks were never late. Building cpal with raised priority would not
have changed these numbers, and it was not done.

Two smaller findings:

- **cpal ignores the buffer size on WASAPI shared mode.** At every setting from 64 to 1024 frames
  it called back every 10 ms and reported 10 ms latency. PortAudio does change its callback
  spacing with the setting. The two latency columns are each library's own figure and cannot be
  compared with each other.
- **Underruns are invisible in both.** Neither library reports an output underrun on WASAPI, so
  the xruns column is 0 everywhere and means nothing. Lost and stalled blocks are the real
  measure.

## cpal versus PortAudio, on this machine only

| | cpal | PortAudio |
| --- | --- | --- |
| Plays, heard by ear | yes | yes |
| Open time (median) | 75 ms | 171 ms |
| Off air after an output crash | about 0.27 s | about 0.43 s |
| Off air for engine failures | 0 | 0 |
| Dropouts, no load or disk load | none in 10 runs | none in 10 runs |
| Dropouts, CPU load | 4 of 14 runs, none in the repeat | none in 14 runs |
| Honours the buffer size asked for | no (always 10 ms) | yes |
| Sound systems offered | WASAPI | WASAPI, MME, DirectSound, WDM-KS |
| Device names | full | MME names cut off, some WDM-KS names empty |

On this card cpal is quicker to open and quicker to recover, and PortAudio offers more sound
systems and control over buffer size. Neither had a fault that would rule it out. No choice is
made from this run.

## What this means for the engine (Plan 2)

- **The engine process needs raised priority.** The only audio lost in normal running was lost
  because the programs feeding the output fell behind a busy PC. The real engine will also be
  decoding and mixing, so it will be more exposed than the stand-ins, not less.
- **100 ms of look-ahead is thin.** One run lost 820 ms in total with both engines and the
  fallback all short at once. More audio queued ahead costs nothing on air for a playout system,
  where nothing is live, and should be weighed in the engine design.
- **The fallback player needs the same care.** It ran short in two runs, which is exactly when
  it is needed.
- **The output side held up.** With either library the card was served on time under full CPU
  load, and an output crash costs well under a second.

## What this machine has not told us

- Anything about a professional or USB sound card, or more than two channels.
- Exclusive mode, MME, DirectSound and WDM-KS. Only WASAPI shared mode was run.
- ASIO. That needs Steinberg's SDK, which Chris has to download himself.
- Running as a Windows service with nobody logged in. `scripts/probe-service-windows.ps1` has
  never been run.
- Two stations on one card, and unplugging the card (this card cannot be unplugged).
- macOS.
- Runs longer than two minutes. A station runs for months.

## What to run next

1. The background probe on this PC, to learn whether a Windows service can open the card.
2. The same set on a USB or professional card, with the unplug test.
3. A long dropout run (hours) with each library, once the engine exists and has raised priority.

## The summary tables (summary.md as generated by `aired-bakeoff report`, first pass)

### Bake-off summary

Hosts: Chris

9 result files read. Per row (machine × backend × host API × device opened × exclusive × setting × outcome) the latest complete result is shown; a failed row never hides a measured one or the other way round.

How to read the columns: **Lost blocks** are 10 ms blocks of program that never reached the card; **Stalled blocks** are how far the output fell behind real time, in 10 ms blocks, counted cumulatively (frozen, not called back, opening a device, or running steadily slow); **Off air ms** is the wall-clock time with nothing on air, each moment counted once: the stalled time plus the air time the lost blocks took. It is not lost + stalled, which counts a freeze and the catch-up burst after it twice; blocks skipped or fetched to catch up are lost program but no air time. **Max gap ms** is the longest wait between two callbacks that fetched a block; **Blocks/s** is blocks played per second of wall clock, 100 at real time (well below: slow or stopped; above: a device running faster than real time). A dash means the result file predates the figure. **Xruns** are whatever the backend reports: cpal reports none for WASAPI output and PortAudio's WASAPI host never flags an output underflow, so 0 xruns on WASAPI means nothing (the stalled column still sees a device that stops calling back). **Latency** is as each backend defines it (cpal: one callback; PortAudio: the host API's claimed output latency; null: one period) and is not comparable between backends.

#### devices

| Host | Backend | Host API | Device | Channels | Default rate | 44.1 kHz | 48 kHz |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Chris | cpal | WASAPI | LG FULL HD (NVIDIA High Definition Audio) | 2 | 48000 | yes | yes |
| Chris | cpal | WASAPI | NVIDIA Output (NVIDIA High Definition Audio) | 2 | 48000 | yes | yes |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | 2 | 48000 | yes | yes |
| Chris | null | null | Null Output | 8 | 48000 | yes | yes |
| Chris | portaudio | MME | LG FULL HD (NVIDIA High Definit | 2 | 44100 | yes | yes |
| Chris | portaudio | MME | Microsoft Sound Mapper - Output | 2 | 44100 | yes | yes |
| Chris | portaudio | MME | NVIDIA Output (NVIDIA High Defi | 2 | 44100 | yes | yes |
| Chris | portaudio | MME | Speakers (Realtek(R) Audio) | 2 | 44100 | yes | yes |
| Chris | portaudio | Windows DirectSound | LG FULL HD (NVIDIA High Definition Audio) | 2 | 44100 | yes | yes |
| Chris | portaudio | Windows DirectSound | NVIDIA Output (NVIDIA High Definition Audio) | 2 | 44100 | yes | yes |
| Chris | portaudio | Windows DirectSound | Primary Sound Driver | 2 | 44100 | yes | yes |
| Chris | portaudio | Windows DirectSound | Speakers (Realtek(R) Audio) | 2 | 44100 | yes | yes |
| Chris | portaudio | Windows WASAPI | LG FULL HD (NVIDIA High Definition Audio) | 2 | 48000 | no | yes |
| Chris | portaudio | Windows WASAPI | NVIDIA Output (NVIDIA High Definition Audio) | 2 | 48000 | no | yes |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | 2 | 48000 | no | yes |
| Chris | portaudio | Windows WDM-KS | Headphones (Realtek HD Audio 2nd output) | 2 | 44100 | yes | yes |
| Chris | portaudio | Windows WDM-KS | Output () | 2 | 44100 | yes | yes |
| Chris | portaudio | Windows WDM-KS | Output (NVIDIA High Definition Audio) | 2 | 48000 | no | yes |
| Chris | portaudio | Windows WDM-KS | Speakers () | 2 | 44100 | yes | no |
| Chris | portaudio | Windows WDM-KS | Speakers (Realtek HD Audio output) | 2 | 44100 | yes | yes |

#### open-time

| Host | Backend | Host API | Device | Exclusive | Period | Runs | Opened | Min ms | Median ms | Max ms | Interrupted | Note |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 10 | 10 | 69.77 | 75.34 | 78.05 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 10 | 10 | 163.84 | 171.35 | 257.46 | no |  |

#### dropouts

| Host | Backend | Host API | Device | Exclusive | Period | Seconds | Load | Opened | Xruns | Lost blocks | Stalled blocks | Off air ms | Max gap ms | Blocks/s | Fallback blocks | Latency ms (backend's own) | Interrupted | Note |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 64 | 120 | both | yes | 0 | 82 | 0 | 820 | 14.01 | 100 | 5 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 64 | 120 | cpu | yes | 0 | 7 | 0 | 70 | 10.81 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 64 | 120 | disk | yes | 0 | 0 | 0 | 0 | 10.97 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 64 | 120 | none | yes | 0 | 0 | 0 | 0 | 11.6 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 128 | 120 | both | yes | 0 | 2 | 0 | 20 | 10.91 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 128 | 120 | cpu | yes | 0 | 0 | 0 | 0 | 10.95 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 128 | 120 | disk | yes | 0 | 0 | 0 | 0 | 11.07 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 128 | 120 | none | yes | 0 | 0 | 0 | 0 | 11.11 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 120 | both | yes | 0 | 0 | 0 | 0 | 11.16 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 120 | cpu | yes | 0 | 6 | 0 | 60 | 10.81 | 100 | 3 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 120 | disk | yes | 0 | 0 | 0 | 0 | 10.85 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 120 | none | yes | 0 | 0 | 0 | 0 | 11.37 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 512 | 120 | both | yes | 0 | 0 | 0 | 0 | 11.4 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 512 | 120 | cpu | yes | 0 | 0 | 0 | 0 | 10.8 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 512 | 120 | disk | yes | 0 | 0 | 0 | 0 | 10.99 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 512 | 120 | none | yes | 0 | 0 | 0 | 0 | 11.15 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 1024 | 120 | both | yes | 0 | 0 | 0 | 0 | 11.3 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 1024 | 120 | cpu | yes | 0 | 0 | 0 | 0 | 11.01 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 1024 | 120 | disk | yes | 0 | 0 | 0 | 0 | 11.09 | 100 | 0 | 10 | no |  |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 1024 | 120 | none | yes | 0 | 0 | 0 | 0 | 11.55 | 100 | 0 | 10 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 64 | 120 | both | yes | 0 | 0 | 0 | 0 | 12.62 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 64 | 120 | cpu | yes | 0 | 0 | 0 | 0 | 12.59 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 64 | 120 | disk | yes | 0 | 0 | 0 | 0 | 13.33 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 64 | 120 | none | yes | 0 | 0 | 0 | 0 | 13.11 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 128 | 120 | both | yes | 0 | 0 | 0 | 0 | 22.77 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 128 | 120 | cpu | yes | 0 | 0 | 0 | 0 | 23.14 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 128 | 120 | disk | yes | 0 | 0 | 0 | 0 | 23 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 128 | 120 | none | yes | 0 | 0 | 0 | 0 | 23.46 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 120 | both | yes | 0 | 0 | 0 | 0 | 25.64 | 100.01 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 120 | cpu | yes | 0 | 0 | 0 | 0 | 25.79 | 100.01 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 120 | disk | yes | 0 | 0 | 0 | 0 | 25.18 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 120 | none | yes | 0 | 0 | 0 | 0 | 25.71 | 100 | 0 | 22 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 512 | 120 | both | yes | 0 | 0 | 0 | 0 | 22.75 | 100.01 | 0 | 32 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 512 | 120 | cpu | yes | 0 | 0 | 0 | 0 | 22.44 | 100 | 0 | 32 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 512 | 120 | disk | yes | 0 | 0 | 0 | 0 | 30.14 | 100 | 0 | 32 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 512 | 120 | none | yes | 0 | 0 | 0 | 0 | 29.48 | 100.01 | 0 | 32 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 1024 | 120 | both | yes | 0 | 0 | 0 | 0 | 44.24 | 100.02 | 0 | 64 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 1024 | 120 | cpu | yes | 0 | 0 | 0 | 0 | 44.27 | 100.01 | 0 | 64 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 1024 | 120 | disk | yes | 0 | 0 | 0 | 0 | 44.65 | 100.02 | 0 | 64 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 1024 | 120 | none | yes | 0 | 0 | 0 | 0 | 44.88 | 100.02 | 0 | 64 | no |  |

#### channels

| Host | Backend | Host API | Device | Exclusive | Period | Outputs | Opened | Heard | Interrupted | Note |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 1–2 | yes | yes | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 1–2 | yes | yes | no |  |

#### failover

| Host | Backend | Host API | Device | Exclusive | Period | Faults | Lost blocks | Stalled blocks | Off air ms | Fallback blocks | Mismatched | Out of order | Unattributed | Worst fault off air ms | Max gap ms | Blocks/s | Xruns | Interrupted | Note |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Chris | cpal | WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 23 | 83 | 84 | 1633.89 | 9 | 0 | 0 | 0 | 280.39 | 319.72 | 99.79 | 0 | no |  |
| Chris | portaudio | Windows WASAPI | Speakers (Realtek(R) Audio) | no | 256 | 23 | 133 | 90 | 2197.44 | 13 | 0 | 0 | 0 | 512.16 | 496.16 | 99.71 | 0 | no |  |
