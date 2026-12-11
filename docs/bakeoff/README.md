# Aired sound-card bake-off: how to run it on one machine

The bake-off tests two ways of talking to a sound card, called **cpal** and **PortAudio**. Each is a
software library that opens the card and hands it audio. We run the same tests through both, on
each operating system and each card we can get, and then pick the better one per system. The
results come out as small text files (JSON) that you send back.

## What has and has not been checked

**Note on look-ahead:** the stand-in engines now render 300 ms ahead of the output. Results
recorded before the commit "Engine groundwork: raised priority, 300 ms look-ahead, spec
amendment" used 100 ms and are not directly comparable.

Please read this first. It tells you how much to trust the tools.

- The bake-off program itself has so far only been run on a machine with **no sound card**,
  using its built-in "null" backend, which pretends to be a card. No real card has been measured yet.
- The **Windows** background script (`scripts/probe-service-windows.ps1`) has **never been run**.
  It was written carefully but could not be tested.
- The **macOS** script and the **Linux** script have **not been run in their real mode** by the
  author. Both were only syntax-checked and run in a "dry run" that prints what they would do.
- Run each script once with `--backend null` (see step 7) before you trust it with a real card.
  If a script misbehaves, that is a finding to report, not something you did wrong.

## 1. What to install

### Windows 10 or 11 (64-bit)

- Rust, from <https://rustup.rs>, with the **MSVC** toolchain (the default on Windows).
- Visual Studio 2022 (or the free "Build Tools") with the workload **Desktop development with C++**
  (this adds the MSVC v143 compiler and a Windows SDK).
- **CMake** (<https://cmake.org/download>, or `winget install Kitware.CMake`). PortAudio is built with it.
- **LLVM** (`winget install LLVM.LLVM`). Then set an environment variable
  `LIBCLANG_PATH` to `C:\Program Files\LLVM\bin` and open a new terminal.
- Git.

### macOS (Apple silicon or Intel)

- Xcode command-line tools: `xcode-select --install`
- Rust, from <https://rustup.rs>
- CMake and LLVM from Homebrew: `brew install cmake llvm`. If the build cannot find libclang, set
  `LIBCLANG_PATH="$(brew --prefix llvm)/lib"`.
- Git (comes with the Xcode tools).

### Ubuntu 22.04 or 24.04 (64-bit)

```
sudo apt install build-essential cmake pkg-config clang libclang-dev \
    libasound2-dev libjack-jackd2-dev libpipewire-0.3-dev git
```

and Rust from <https://rustup.rs>. (`libpipewire-0.3-dev` is only needed for the optional PipeWire
build below, but installing it does no harm on 24.04 or newer.)

## 2. Get the source

```
git clone <the aired-automation repository address> aired-automation
cd aired-automation/aired
git submodule update --init
```

The last line downloads PortAudio into `third_party/portaudio`. Without it the build fails.
Run every command below from this `aired` folder (the "repository root").

## 3. Build

```
cargo build --release --workspace
```

This makes the programs in `target/release/` (on Windows `target\release\`): `aired-bakeoff`,
`aired-output` and `aired-testsource`, and for `--engines real` also `aired-engine`,
`aired-fallback`, `aired-library` and `aired-render`. They must stay together in one folder.
cpal and PortAudio are both built in by default.

**For developers running the tests:** run `cargo build --workspace` before `cargo test`. The
bake-off's own tests start the other programs from the build folder, and `cargo test -p
aired-bakeoff` does not build them; those tests refuse to run (and say so) when a program they
start is missing or older than its source files. `cargo test --workspace` builds them all, so
from a clean checkout either `cargo build --workspace` then `cargo test --workspace`, or
`cargo test --workspace` alone, works.

Optional extras. They are off by default, and each is a "feature" you add to the build line:

- **PipeWire through cpal (Linux only).** Needs Ubuntu 24.04 or newer, because 22.04 ships a
  PipeWire development package too old to compile. Without this, PipeWire systems are still
  reachable through their ALSA or JACK compatibility layers.
  `cargo build --release --workspace --features aired-sound/pipewire`
- **JACK through PortAudio (Linux only).** The result then needs `libjack.so.0` at run time.
  cpal already reaches JACK without it, so this is only for comparing PortAudio's JACK directly.
  `cargo build --release --workspace --features aired-sound/portaudio-jack`
- **ASIO (Windows).** Not available yet. It needs Steinberg's ASIO SDK, which you must download
  yourself and accept its licence for, and it arrives with a later task. There is no ASIO switch
  in the build today, so do not look for one.

Check what got built: `target/release/aired-bakeoff devices` lists every sound card of every
sound system that was built in.

## 4. Order of runs for one machine

Pick one card, one sound system ("host API", such as WASAPI on Windows, Core Audio on a Mac, ALSA
or JACK on Linux) and run the steps in this order. Use the names exactly as `devices` prints them.
Write `--device` as the card's whole name, or as part of it; capitals do not matter. A whole name
always picks that card. A part that fits more than one card picks the first of them and the run
prints a `WARNING` naming the others (and records it as `device_warning`): give the whole name then. Replace the three values
below, and run the whole list once for **cpal** and once for **portaudio**.

On Windows use `target\release\aired-bakeoff.exe`; the arguments are the same.

```
BIN=target/release/aired-bakeoff
BACKEND=cpal            # or portaudio
HOSTAPI=ALSA            # name as shown by `devices`; leave out --host-api to let the backend choose
DEVICE="USB Audio"      # part of the card's name
```

The same settings in PowerShell, with one worked command (the variables are used the same way
in the commands below, written `$BIN`, `$BACKEND` and so on; PowerShell needs the program called
with `&`):

```
$BIN = "target\release\aired-bakeoff.exe"
$BACKEND = "cpal"            # or portaudio
$HOSTAPI = "WASAPI"          # name as shown by `devices`
$DEVICE = "USB Audio"        # part of the card's name

& $BIN open-time --backend $BACKEND --host-api $HOSTAPI --device $DEVICE
```

Results are written to `bakeoff-results/<computer name>/` unless you give `--results-dir`.
Every run writes a new file; nothing is overwritten.

1. **devices**: lists the cards. Write down which one you test, and which sound systems appear.
   ```
   $BIN devices
   ```
2. **channels**: plays a test tone on each stereo pair of the card in turn and asks you whether you
   heard it. Answer `y` or `n` at each prompt. Needs a terminal.
   ```
   $BIN channels --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE"
   ```
3. **open-time**: starts the output ten times and times how long the card takes to produce sound.
   ```
   $BIN open-time --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE"
   ```
4. **dropouts**: the main test. It plays for 2 minutes at each of five buffer sizes (64, 128, 256,
   512 and 1024 frames), once with the computer idle and once under each kind of load. That is
   20 runs of 2 minutes, about 40 minutes.
   ```
   $BIN dropouts --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE"
   ```
   **Warning:** the "cpu" and "both" loads keep every processor core busy, and the "disk" and "both"
   loads write and read back a 1 GB file. Run this on a test machine, never on a computer that is
   on air. To lighten it: `--load-cpu-threads 2` (fewer busy cores), `--load-low-priority` (the
   busy threads yield to other programs), `--load none` (no load at all), `--seconds 30` (shorter
   runs). `--load-disk-mb 100` only makes the file smaller, **not** the disk traffic: the disk load
   rewrites and rereads its file as fast as it can, so a 64 MB file moved about 72 GB in 30
   seconds on a server. Use `--load cpu` or `--load none` to keep the disk out of it. Only the loaded runs say how the
   card behaves on a busy PC, so please run the full set at least once per machine.
5. **shared-card**: starts two stations on the one card and sees whether the second can open it and
   what each loses. Skip it for a card that cannot be shared and note that.
   ```
   $BIN shared-card --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE"
   ```
6. **failover**: for 12 minutes, kills and freezes the stand-in engines, the fallback player and
   the output on a schedule, and measures what each fault cost on air. One fault every 30
   seconds, none at the very end: a 12-minute run gives 23 faults (3 of each kind, 2 of the last,
   "kill fallback"). A run of 3 minutes or less never reaches the output faults.
   ```
   $BIN failover --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE"
   ```
7. **probe, in the foreground and in the background.** Some sound drivers work for a logged-in
   user but refuse to open when the program runs as a background service, which is how a station
   will run it. First the foreground one (a 20-second run):
   ```
   $BIN probe --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE" --out probe-foreground.json
   ```
   Then the background one, with the script for your system. Each starts a one-off background job,
   waits for it, copies the result into the results folder as
   `probe-background-<backend>-<host-api>-<timestamp>.json`, and removes everything it made.
   It tells you `PASS` or says that the card did not open. Try it first with the null backend,
   which needs no card and should say `PASS`.
   - **Windows**, in a PowerShell opened with "Run as administrator" (this creates a one-off
     scheduled task that runs as `SYSTEM`, in the session services use):
     ```
     scripts\probe-service-windows.ps1 -Backend null -Device Null
     scripts\probe-service-windows.ps1 -Backend cpal -HostApi WASAPI -Device "USB Audio"
     ```
     If PowerShell refuses to run the script, use
     `powershell -ExecutionPolicy Bypass -File scripts\probe-service-windows.ps1 ...`.
   - **macOS** (this installs a temporary LaunchDaemon and deletes it again):
     ```
     sudo scripts/probe-launchd-macos.sh --backend null --device Null
     sudo scripts/probe-launchd-macos.sh --backend $BACKEND --host-api "$HOSTAPI" --device "$DEVICE"
     ```
   - **Linux** (this runs the probe as a temporary systemd service, with `systemd-run`):
     ```
     scripts/probe-systemd-linux.sh --backend null --device Null --dry-run   # shows what it would do
     sudo scripts/probe-systemd-linux.sh --backend null --device Null
     sudo scripts/probe-systemd-linux.sh --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE"
     ```
   These scripts start the programs in the bin folder as root or `SYSTEM`, so only run them on a
   build you made yourself from source you trust.

   All three scripts also accept `--results-dir` / `-ResultsDir` and `--bin-dir` / `-BinDir`.
   If the background run does not open the card, the result is still saved and the script exits
   with an error. That is a real answer. Do not "fix" it, just send it back.

   **What "opened: false" means on Linux.** A systemd service has no logged-in user, so it has no
   per-user PulseAudio or PipeWire sound server and no `XDG_RUNTIME_DIR`. The script does not
   supply them on purpose. So a card that only works through a user's sound server will fail here,
   and that is exactly what we want to know. A card used directly through ALSA should open.
   On macOS the same question is whether Core Audio gives a background job the card; on Windows,
   whether the driver works in session 0.
8. **unplug** (USB cards only): asks you to unplug the card and plug it back in while a station
   plays, and times how long the output takes to recover. Needs a terminal. Follow the prompts.
   ```
   $BIN unplug --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE"
   ```
9. **report**: after all runs, turns every result file in the folder into one `summary.md` table.
   ```
   $BIN report
   ```
10. **The real engines** (optional, after the runs above). `dropouts` and `failover` normally
    play test signals from stand-in engines. With `--engines real` they run the real engines
    (`aired-engine` A and B) and the real fallback player (`aired-fallback`) instead, over test
    content the harness makes itself in the run folder. Each run waits about 30 seconds for
    that content's log to start before it measures anything.
    ```
    $BIN dropouts --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE" --engines real --load none,cpu
    $BIN failover --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE" --engines real
    ```
    `--content-minutes` sets how much content is made (failover: 15 by default, so keep
    `--minutes` below about 14 or give more; dropouts: enough for every row) and `--seed` which
    content (the same seed gives the same audio). To look at the content without playing it:
    ```
    $BIN make-content --station-dir test-station --start 2026-12-04T15:00:00Z --minutes 15
    ```

11. **station-run**: the whole station runtime, under its supervisor (`aired-station`). Nothing
    else of Aired may be running (it refuses to start otherwise). It makes two small stations
    in the run folder: station one plays on your card, station two plays into nothing (the null
    backend, its pretend card running 300 ppm fast). For 12 minutes it kills and freezes
    station one's programs, kills the supervisor twice and starts it again, sends skip, stop,
    resume and play-now through the control API, drops a changed log, a broken log and an
    overwritten song, and steps station one's clock (+0.5 s, then −8 s). Station two plays a
    file with 12 seconds of silence in it. Then it checks every block against a reference
    render, every command's timing (each must be heard within the station's look-ahead plus
    200 ms of the moment it was sent: 500 ms with the usual 300 ms look-ahead; the figure is
    worked out from the settings the run wrote), the what-aired record, the alarms and the
    clock, and prints each check as pass or fail. About 2 minutes more for a second, short run (Unix only) in
    which a file crashes both engines.
    ```
    $BIN station-run --backend $BACKEND --host-api $HOSTAPI --device "$DEVICE" --no-crash-run
    ```
    You hear tones, a few short gaps or the fallback tone where faults are made on purpose, and
    a 10 s silence (the Stop). `--minutes` (3 or more) shortens it; a short run may leave a
    check "not judged". With `--no-crash-run` the crash-item check is the one check not judged
    (named in the result as allowed); every other check is judged. On rvc-125: `--backend
    null` (the default) and no `--no-crash-run`.

If a step reports that the device never opened, it still writes its file and exits with an error.
Keep going with the next step; the failure is part of the answer. Press Ctrl-C to stop a run early.
The result is then saved with `"interrupted": true`.

## 5. What the numbers mean

- **Opened:** whether the card could be started at all with these settings.
- **Open time (ms)** and **First audio (ms):** how long from starting the output until the card
  actually played the first block of program audio. Smaller is better; seconds would be a problem.
- **Xruns:** the number of times the backend reported that the card ran out of audio to play.
  Any xrun can be an audible click. Zero is the goal. This is only what the backend reports:
  on **WASAPI** neither cpal nor PortAudio reports output underruns at all, so 0 xruns there
  means nothing; look at stalled blocks and listen.
- **Lost blocks:** the number of 10 ms pieces of program audio that never reached the card in
  order. This is what listeners would hear as a gap. Zero is the goal.
- **Stalled blocks:** how far, in 10 ms pieces, the output fell behind real time: because it
  was frozen, the card stopped asking for audio, a restarted output was still opening the card,
  or the output ran a little slow at every step. It is added up over the run, so a steadily slow
  output shows here too. The output carries on with the next piece after a pause, so this time
  shows up here and not under lost blocks. Zero is the goal.
- **Off air (ms):** the time in which nothing was on air (neither program nor fallback), each
  moment counted once: the stalled time plus the time the lost pieces would have filled. It is
  not lost + stalled added up, because after a freeze an output may fetch the pieces it missed
  in one quick burst; those count as lost program, but they are the same moment as the freeze,
  not extra time off air. Zero is the goal.
- **Max gap ms:** the longest wait between two moments the output fetched audio. About one
  buffer is normal; hundreds of milliseconds is a stall.
- **Blocks per second** (the **Blocks/s** column; `played_blocks_per_second` in the files): 100
  is real time. Clearly more means the "card" has no real clock and runs too fast; clearly less
  means it ran slow.
- **Fallback blocks:** pieces the output had to take from the fallback player because both engines
  were late or dead. With stand-in engines a few during `failover` are expected, because that
  test breaks things on purpose. With the real engines, fallback outside the planted hole is
  allowed only while both engines were down (see "When a real-engine run fails").
- **Engines:** `stand-in` (test signals) or `real` (the real engines; see step 10).
- **Mismatched:** with stand-in engines, pieces that were not the test signal they should have
  been. With the real engines, every piece the engines played is compared with a "reference":
  the same content played straight through with no faults (by `aired-render --checksums`, after
  the run, with whatever skips the run decided). A piece that differs from the reference, or that
  the reference has no audio for, is mismatched. Zero is the goal.
- **Engine blocks matched:** pieces the engines played that were exactly the reference's (or,
  with stand-in engines, the test signal). With the real engines a run with none fails, whatever
  its other counts say: it proves nothing.
- **Gap fallback blocks:** pieces taken from the fallback player at a moment the reference has no
  audio either: a hole in the program itself, which the fallback player is meant to fill. They
  are not lost and not off air. The generated content has one 5-second hole on purpose, so expect
  about 500 when a run covers it, and 0 with stand-in engines.
- **Latency (ms):** as each backend itself defines it, so **not comparable between cpal and
  PortAudio**: cpal reports the size of one callback, PortAudio the output latency the sound
  system claims, the null backend one period. None of them is the real delay to the speaker.
- **Seconds to reopen / to audio** (unplug): how long the output took to find the card again and
  then to play again.
- **Second opened** (shared-card): whether a second station could use the same card at the same time.

### The generated content (`--engines real`, `make-content`)

The content is made from a start time, a length and a seed; the same three give the same audio.
It has:

- tone "songs" of 20 to 60 seconds as WAV files with a cart chunk (Aired's standard format; see
  `docs/engine/formats.md`), about a third of them at 44.1 kHz (so the resampler is on the
  air) and the rest at 48 kHz, each ending in a short fade; every song's cart chunk carries its
  start (AUDs), segue (SEGs) and end (AUDe) markers, and every other one an intro end (INTe);
- the four compressed test files (MP3, FLAC, M4A, OGG) as 2-second items at the very start, so
  every decoder is on the air within the first seconds;
- in every 3-minute stretch of the log, a 25-second MP3 and a 25-second M4A (our own tone, at
  44.1 kHz), so a fault every 30 seconds often lands inside a compressed, resampled file: an
  engine restarted there must pick up mid-file with exactly the same audio (added 2026-12-04
  at 40 seconds; shortened on 2026-12-05 to stay under the 30-second fault interval, because a
  kill inside a decoder call leaves a crash record, and kill B and the kill-both 30 seconds
  later landing in one item would be two crash episodes and skip a healthy file);
- ten "fill" files of 5 to 30 seconds, also cart-chunk WAV (the `fill` category, used to stand
  in for missing files and to fill short gaps); the first two are also made into the fallback
  player's files;
- a log with a hard-timed item every 3 minutes, soft-timed and droppable items, one `cut` segue
  (the rest are `cue`), one item whose file does not exist (a fill file stands in for it), and
  one 5-second item whose file is indexed and then deleted, which leaves the 5-second hole;
- the library index, back-dated 2 minutes so the engines use it at once.

The 2-second MP3 item is the "crasher" that the failover tests make both engines abort on, to
check that the engines then skip it and the air carries on. 15 minutes of content is about
100 MB.

### When a real-engine run fails

With `--engines real`, a run backs this claim, **for engine faults**: every engine block that
reached the output equalled the fault-free render; nothing was lost and nothing was off air;
the fallback player played only in the planted hole and while both engines were down; a file
that crashes both engines is skipped and air continues. Killing or freezing the **output** is
different: the station is off air by design for the time the output takes to restart (or to
thaw). That time is reported, not judged: per fault in the summary table `failover` prints
(the `freeze-output` and `kill-output` rows) and in the result file (`reports`, `totals`).

`failover` fails (the command exits with an error; the result's `error` and `failures` say
why) on any of these:

- an engine block that differs from the reference, or that the reference has no audio for
  (Mismatched above 0), or no engine block matched at all;
- any fallback block outside the planted hole played while an engine was up, anywhere in the
  run, whatever fault was or was not near it (`run_counts.fallback_outside_engines_down`; the
  first 100 such blocks, each with the latest fault before it, are in
  `fallback_outside_engines_down_records`). "Both engines down" (`engines_down`) runs from
  the moment both engine processes had died (the last time the harness saw each running: the
  moment it killed it, or its last 20 ms check) until one was back on air with a block it
  wrote after its restart (a block beyond what was played by the restart plus the 300 ms
  look-ahead, since a dead engine's ring still holds what it wrote before dying). Only kill
  both, and the hidden crash-item test, can put fallback on air legitimately; kill A, kill B,
  freeze A, freeze B and kill fallback must show none. Freeze output and kill output must show
  none either, with one exception that is the output's doing, not the engines': every program
  (engines and fallback player) writes 300 ms ahead of the output's *playhead*, which stands
  still while the output is frozen or dead. A resumed output fetches what it is behind in one
  burst (or, restarted, skips ahead by the time it was gone) and so reaches the edge of what
  was written within a few milliseconds; at that edge all programs write the next blocks at
  once, and the fallback player, which looks every 2 ms against an idle engine's 5 ms, can be
  first. Fallback blocks within 10 blocks (100 ms) of that edge after an output fault are that
  fault's cost: counted in `run_counts.fallback_at_output_resume` and listed in
  `fallback_at_output_resume_records`, not judged. (On a real card a restarted output can skip
  ahead by seconds, beyond what the engines have decoded; fallback for longer than the 100 ms
  then fails the run. Say so when you send it back.)
- more gap fallback than the planted 5-second hole (500 blocks, plus 6 for where its edges
  fall);
- any block lost or played out of order, or any time off air, that an output fault does not
  account for (`engine_fault_loss`; what the latest freeze-output or kill-output within 10
  seconds before it costs is the output fault's and is reported instead);
- any item skipped as bad;
- with the hidden `--test-crash-item`: unless exactly one item was skipped and it is the crash
  item, both engines were running at the end, and each had at least 10 blocks (100 ms) written
  ahead of the output's playhead at the end (`engine_lead_blocks_at_end`). The result's
  `crash_item` gives each engine's crash cycles on the item and how long both were down.

Each `dropouts` row with `--engines real` fails on the same block rules (mismatched, none
matched, any fallback outside the hole, too much gap fallback, any skip): a row injects no
faults and restarts nothing, so both engines are never down. Lost blocks and off-air time are
what `dropouts` measures under load, so they are reported there, not judged.

Each such run also keeps its tap (the record of every block played) and the reference
checksums in `artefacts/<result name>/` in the results folder, so a mismatch can be looked at
later.

The harness restarts a dead program after 100 ms, but backs off when a program dies within 5
seconds of its start (250 ms, doubling to 2 s). It cannot tell its own kills from crashes, so
deliberate kills of one program less than 5 seconds apart back off too (a short
`--interval-s`, or a fault list that repeats a kind within 5 seconds); both engines then stay
down longer and the fallback covers. At the default 30 seconds this never happens.

### The proof runs (rvc-125, null backend)

The commands the engine plan's proof (its Task 12) runs, from the `aired` folder, one at a
time; each real-engine run exits with an error unless it backs the claim above:

```
cargo build --workspace -j 8
cargo build --release --workspace -j 8
BIN=target/release/aired-bakeoff
# the standard real-engine failover: 23 faults over 12 minutes
nice -n 15 $BIN failover --engines real --backend null --device Null
# a file that crashes both engines: skipped, air continues
nice -n 15 $BIN failover --engines real --backend null --device Null --test-crash-item --minutes 2
# real-engine dropouts rows, CPU load capped at 4 threads
nice -n 15 $BIN dropouts --engines real --backend null --device Null --load none,cpu --periods 256 --load-cpu-threads 4 --seconds 30
# the two long real-engine tests, one at a time
nice -n 15 cargo test -p aired-bakeoff --test real_engines_null -j 8 -- --ignored --exact real_engines_survive_engine_kills --nocapture
nice -n 15 cargo test -p aired-bakeoff --test real_engines_null -j 8 -- --ignored --exact item_that_crashes_both_engines_is_skipped_and_air_continues --nocapture
```

The station runtime's proof (its plan's Task 13), the same way:

```
cargo build --release --workspace -j 8
nice -n 15 taskset -c 0-3 target/release/aired-bakeoff station-run --minutes 12 --backend null
```

It writes `station-run-null-default-<time>.json` (every step, check and figure) and keeps the
taps, the reference checksums, both stations' state files (what aired, alarms, audit, skips,
commands) and the supervisors' event lines under `artefacts/<that name>/`. Each check is
`pass`, `fail`, `known_failure` (a product defect the run found and names, which does not fail
the run) or `not_judged`. A 12-minute run fails on any `not_judged` check but these named
allowances, which the result lists under `not_judged_allowed`: the crash-item check when
`--no-crash-run` is given or off Unix, and, on a system other than Linux or Windows, the
checks that need a list of the running processes. A shorter run may leave others not judged
(the +0.5 s slew needs 160 s). Its timetable and
rules are at the top of `crates/aired-bakeoff/src/cmd/station.rs`; the results are written up
in `docs/engine/results/rvc-125-station.md`.

`--test-crash-item` is a hidden test option: it makes both engines abort when they start
decoding the content's crash item. Do not use it on Windows (an intended abort may raise an
error-reporting dialog).

### How the numbers are made: caveats

- **Audio thread priority differs between the two libraries as built here.** cpal is built
  without its `realtime` option, so its audio threads run at normal priority on every system.
  PortAudio raises its own audio thread on Windows WASAPI (through MMCSS), but not on Linux ALSA.
  Under the CPU-load runs on Windows this tilts the comparison against cpal; that is our build,
  not the library.
- **The reference is judged per block,** by a 64-bit checksum of each 10 ms block. With
  `--engines real` the run's own reference render happens after the run, so a long run spends a
  while on it (it renders every second that was played). A run whose reference could not be
  rendered (other than by Ctrl-C) fails: the command exits with an error, its row says why, and
  every engine block counts as mismatched. For the other ways a real-engine run fails, see
  above.
- **Only crash loops back off.** A child that dies within 5 s of its start is restarted after 250 ms, doubling to 2 s (5 s up resets it; 200 restarts and the run fails); every other restart waits the usual 100 ms. The harness cannot tell a crash from its own kill, so deliberate kills of one program less than 5 s apart (a short `--interval-s`, or a fault list repeating a kind within 5 s) back off too; at the default 30 s they never do.
- **The run ends politely.** At the end the harness asks the output, then the engines and the fallback player, to stop, and gives each 2 s before killing it, so the end of a run is never mistaken for a crash. The faults themselves are hard kills.
- **A card period must stay well under 300 ms.** The engines prepare 300 ms of audio ahead
  (14 400 frames at 48 kHz; results from before the 2026-12-04 engine groundwork commit used
  100 ms). A card that asks for more than they have ready in one go gets silence for the rest,
  and it is counted as lost blocks. The periods the bake-off tries (64 to 1024 frames) are far
  below that. If the events show cpal fell back to the "host's default buffer size", which can be
  much larger than the period asked for, distrust that row's lost blocks. (Amended 2026-12-04:
  this said "keep periods at or below 1024 frames", a rule left from the 100 ms look-ahead.)
- **The engines and the output talk through files on disk** (memory-mapped, in the results
  folder), not through locked memory. The disk load writes to the same disk, so the disk-load
  rows measure that arrangement as well as the sound library. Both libraries are affected alike.
- **"Kill output" in failover is not all the library's.** It includes the harness noticing the
  exit (up to 20 ms), a fixed 100 ms wait before the restart, starting the new process, and up to
  50 ms of audio the killed output had played but not yet recorded. Only opening the card is the
  library's part; compare it with the open-time result.

## 6. Listen while it plays

Your ears catch what the numbers do not. Please note, in a text file in the results folder:

- During `channels`: was the tone clean (no crackle, no buzz), and on the right outputs?
- During `dropouts` under load: any clicks, pops, or short gaps? At which buffer size?
- During `failover`: when an engine was killed, did you hear a gap or only a smooth switch?
- After `unplug`: did the audio come back by itself, and was it clean?
- Anything odd: a level jump, wrong speed or pitch, a hum.

## 7. What to send back

Send the whole `bakeoff-results/<computer name>/` folder (zip it). Before you do, run `report`
again so `summary.md` is current. Add a few lines saying:

- the operating system and version, and the card (make, model, driver version, USB or built in),
- which sound systems you tried (WASAPI, Core Audio, ALSA, JACK, PipeWire ...),
- which build options you used (for example PipeWire on or off),
- your listening notes from step 6,
- anything in this guide that was wrong or unclear.

The `run-*` folders in the results folder are temporary and are deleted by the program; ignore them.
