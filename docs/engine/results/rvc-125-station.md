# Station runtime proof run: rvc-125 (no sound card)

## Read this first

On 2026-12-11 the finished station runtime was put through its proof on rvc-125, the Linux
server with no sound card. The programs are the same as at commit 95cdbd8; Task 13 added only
the test harness and these documents. The supervisor (`aired-station`, the program that starts
and watches all the others) ran two generated stations:

- **Station one** played into the harness's pretend card (the "null" backend), so nothing
  was heard.
- **Station two** did the same, with its pretend card running 300 parts per million fast.

For 12 minutes the harness:

- killed and froze station one's programs;
- killed the supervisor twice and started it again;
- sent commands through the control API;
- dropped logs and overwrote a song;
- stepped station one's clock.

Then it checked everything against the output's own record of every 10 ms block of audio it
played (the "tap").

**All 35 checks passed.** The run file is
`bakeoff-results/rvc-125/station-run-null-default-20261211T125428Z.json`.

| Promised | What the run showed |
|---|---|
| Every engine block equals a reference render made from the same published logs, skips and stops | 71 775 + 71 207 engine blocks compared on the two stations, **0 differ** |
| No fallback except while both engines are down, during the silence test, or 100 ms after an output fault or clock jump | **Station one:** fallback only during the 3-second freeze of both engines (272 blocks, 2.72 s), plus 1 silent block at the −8 s clock jump. Killing both engines at once cost **nothing** (0 blocks). **Station two:** only its own silence test. |
| Every command heard within 500 ms of its request | Skip, play now, stop and resume heard **409.3–426.6 ms** after the request was sent (402.8–410.4 ms after the API answered). The margin to the 500 ms limit is 73 ms. |
| A command sent twice with the same request id is carried out once | Second answer `"duplicate": true`, same block; one skip recorded; audit shows `done` then `duplicate` |
| What-aired record equals the tap; no hole from the supervisor's downtime | 62 + 59 rows checked, **0 wrong, 0 holes, no gap lines**. One row under-credited after the output was killed (allowed; finding 3) |
| Supervisor killed twice (once with an engine down, once while forcing the fallback for silence) | Each time the new one **adopted every running process** (9, then 10) and started only the engine that was down. Counted 6 s later: exactly one process of each kind, and none unaccounted for. Nothing on air changed. The forced fallback was kept across the kill. |
| Each expected alarm raised and cleared; no unexplained critical alarm | All 6 expected alarms seen; no unexplained critical alarm. One unexpected warning: `clock-drift` while the +0.5 s step was being corrected (finding 1) |
| The 300 ppm station stays within 20 ms of the clock after 2 minutes | Worst **0.40 ms** over 600 one-second samples |
| Station two untouched by station one's faults | No fallback, missing or repeated block outside its own silence test |
| A file that crashes both engines is skipped and air goes on (under the supervisor) | Skipped after two crash episodes (4 engine deaths); the air went on; 0 of 7 102 engine blocks differ |

**What this does not show:**

- **No real sound card.** The pretend card keeps perfect time unless told otherwise, and it
  cannot lose a device or glitch like a driver.
- **No Windows run.** The Windows programs are only built. A package script is ready, but no
  zip has been handed over yet (see "What to run next").
- **No long soak.** 12 minutes plus a 70-second crash run, not 72 hours.
- **A forward clock step of 0.5 s, not the planned 2 s** (why: "Task 13's own rulings").
- **Commands came through the API only, not the status page.** The page was tested in Task 12
  with a headless browser.

### Words used here

- **Engine:** one of the two programs (A and B) that make each station's audio.
- **Fallback:** the separate player that fills in when neither engine has audio.
- **Look-ahead:** how far ahead of air the engines keep audio ready: 300 ms. A command takes
  effect just past that, which is why commands are heard about 0.4 s after the press.
- **Stretch:** the part of a log from one timed ("hard") item to the next.
- **Slew:** correcting a clock difference gradually, by playing very slightly fast or slow
  (at most 0.5 %), instead of jumping.
- **Checkpoint:** every 5 s the output notes in its record what it has played. If it is
  killed, the record ends at the last such note.

## The machine

- **Hardware:** rvc-125, Ubuntu 26.04.1, Linux 7.0.0-44, 112 threads, no sound card.
- **Workload:** a production server for another system. Every run was at low priority
  (`nice 15`) and pinned to 4 processor threads (`taskset -c 0-3`), one run at a time.
- **Build:** optimised ("release"), Rust 1.100.1.
- **When:** 2026-12-11 from 12:54:28 to 13:07:44 UTC: the 12-minute run, its checks, then the
  crash run.

## The run, fault by fault

All times are seconds after both stations first played an engine block. The steps are evenly
spread between 20 s and the run's end less 40 s.

The test logs have one hard (timed) item every 3 minutes per station. Each is followed by a
chain of untimed tone "songs" (9–14 s) that runs past the next hard item, so every stretch
ends with a cut.

| Time | What was done (station one) | What happened on air (the tap) |
|---|---|---|
| 20.0 | Kill engine A | Nothing. Engine B carried on and A restarted. No alarm (A was back within the 2 s heartbeat limit). |
| 39.8 | Kill engine B | Nothing. |
| 59.6 | Freeze engine A for 3 s | Nothing on air. `engine-down:a` raised at 62.0, cleared at 63.0. |
| 79.4 | Freeze engine B for 3 s | Nothing on air. `engine-down:b` raised at 82.0, cleared at 83.0. |
| 99.2 | Kill both engines | **Nothing on air**: both were back within the 300 ms look-ahead. |
| 119.0 | Freeze both engines for 3 s | 2.72 s of fallback (272 blocks). `on-fallback` (critical) raised at 120.3, cleared at 124.0. Both `engine-down` alarms raised and cleared. |
| 138.8 | Kill the output | 160 ms of programme skipped: the restarted output starts at "now", so 16 blocks never played. No fallback. |
| 158.6 | Freeze the output for 300 ms | Nothing missing (the null output catches up). |
| 178.4 | Kill engine A, then the supervisor; new supervisor 3 s later | The new supervisor adopted the 9 running processes and started engine A. At 187.4: exactly one process of each kind per station. Nothing on air changed. |
| 198.2 | Skip, sent twice with one request id | Next item from block …86783, heard 417.5 ms after the request. Carried out once. |
| 209.2 | Play now (`k001i06`, scheduled 25 s later) | Started at block …87884, heard 409.3 ms after the request. |
| 224.6 | Stop; resume 10 s later | A 50 ms fade, then 10 s of silence written by the engine (not the fallback) until the resume. Heard 424.0 and 426.6 ms after their requests. The two items the stop covered are recorded as not aired. |
| 257.6 | Drop a changed log for the stretch after next | Published as version 2 within 20 s. Took over at the end of that stretch (block …20700, about 6 minutes later). Every block before it is the old log's, every block after it the new log's. |
| 277.4 | Drop an invalid log (`2026-12-16.json`, cut off half-way); delete it 15 s later | `log-invalid:2026-12-16.json` raised 5 s after the drop, cleared on the delete. Nothing was published (2 versions before and after). |
| 317.0 | Overwrite `music/song-4.wav` in place while it plays | What aired did not change: the item played from its old converted copy. The library converted the new file as version 2. |
| 330.2 | Step station one's clock +0.5 s | Slewed. The station was 499 ms off the clock at most, and back within 20 ms for good 98.8 s after the step (the 0.5 % limit allows 160 s). `clock-drift:main` warning raised at 428.2, cleared at 432.2 (finding 1). |
| 561.2 | Step station one's clock −8 s (to 7.5 s behind) | The output jumped 800 blocks (8 s) back at once, as its `clock_jump` event says: 1 silent block (10 ms), no fallback. Back within 20 ms of the clock about 2.8 s after the step. `clock-jump` raised (it clears by itself an hour later). |

Station two:

| Time | What happened |
|---|---|
| 0–720 | Card 300 ppm fast, corrected: 100.0001 blocks played per second, within 0.40 ms of the clock throughout after the first 2 minutes. |
| 357.8 | Its quiet file began: a 0.3 s beep, 12 s of digital silence from 358.1, then a 0.3 s beep. `silence_seconds` was set to 5 for this run. |
| 364.1 | 6.00 s into the silence: fallback forced, `silence` (critical) raised. |
| 365.1 | Supervisor killed (1 s after the harness saw the forced fallback); new one started 2 s later. It adopted all 10 processes and **kept the fallback on** without a break. The alarm was cleared as "supervisor restarted" at 367.1 and raised again at 367.2 (every alarm still true is raised again after a restart). |
| 370.1 | The beep after the silence: the engines are audible again. |
| 372.1 | The fallback ended, 2.04 s after the sound came back (805 blocks of fallback in all); alarm cleared. |

**Crash run** (station three, about 70 s, under the supervisor): both engines were started
through a two-line script adding `--test-abort-on-item crash-item`.

- The item crashed the engines twice each (4 deaths) and was skipped from block …42225.
- `item-skipped:crash-item` was raised.
- After the skip, 3 810 blocks played, all from an engine.
- 2 non-engine blocks in the whole run.
- Both engines were running at the end.

**Earlier runs.**

- A 12-minute run at 12:16 under the first, looser version of the harness also passed all 35
  checks, with nearly the same figures
  (`bakeoff-results/rvc-125/station-run-null-default-20261211T121630Z.json`).
- A 3-minute debug run at 12:11 (`…121144Z.json`) passed 33 checks. 2 were "not judged"
  because the run was too short.
- Debug runs before those found three faults in the harness itself, all fixed:
  - an out-of-order log;
  - a clock check run too early;
  - engine silence between a chain and the next hard item counted as a "hole".

## The what-aired check

For each row in the record, the harness counted the blocks of its range that the tap shows
played from an engine while not stopped. It compared that count with the row's `on_air_ms`
and checked `aired` against the rule. Station one: 62 rows checked (71 written). Station two:
59 of 69. The rest lie in the first 2 s or the last 40 s, where the tap is cut off. Rows not
aired, and why:

- **Station one:**
  - the two items over the 2.72 s freeze of both engines (1.99 s and 0.79 s of fallback);
  - the two items the stop covered;
  - the skipped item;
  - four items dropped to land on a hard time (`dropped: hard_overrun`, by design of the test
    logs);
  - `k000i12`, the item playing when the output was killed (finding 3).
- **Station two:**
  - the quiet file;
  - **the item after it, which lost 1.76 s to the fallback** (finding 2);
  - the overrun drops.

The supervisor's two outages left no hole: every audible block in the reference lies inside a
row, and there are no gap lines.

## Alarms seen (the whole run)

| Station | Raised (s) | Alarm | Severity | Cleared (s) | Why |
|---|---|---|---|---|---|
| one | 62.0 | `engine-down:a` | warning | 63.0 | A frozen 3 s |
| one | 82.0 | `engine-down:b` | warning | 83.0 | B frozen 3 s |
| one | 120.3 | `on-fallback` | critical | 124.0 | both frozen 3 s |
| one | 121.0 | `engine-down:a`, `engine-down:b` | warning | 123.0 | both frozen |
| one | 282.5 | `log-invalid:2026-12-16.json` | warning | 292.5 | invalid log, then deleted |
| one | 428.2 | `clock-drift:main` | warning | 432.2 | **finding 1**: the +0.5 s step, blamed on the card |
| one | 563.3 | `clock-jump` | warning | (an hour later) | −8 s step |
| two | 364.1 | `silence` | critical | 367.1 ("supervisor restarted") | quiet file |
| two | 367.2 | `silence` | critical | 372.1 | raised again by the new supervisor |
| three | — | `item-skipped:crash-item` | warning | (an hour later) | the crash run |

There was no `crash-loop` alarm (no process died three times within a minute) and no
`output-down` (the output was back before the 2 s heartbeat limit).

## Speed and disk

- **Content:** generated in 0.29 s and converted by the library in 0.65 s (both stations: 8
  songs and 2 fills each, 38.9 MB of WAV).
- **Reference render** for each 12-minute station: 1.07 s and 1.19 s.
- **The harness and the supervisors it started:** at most 20 MB of memory (the largest single
  process) and 45 s of processor time over the 13-minute run. This does not include the
  stations' own programs, which the supervisor starts detached.
- **Longest gap between two card callbacks:** station one 511 ms (the 300 ms output freeze
  plus the kill); station two 13.7 ms.
- **Disk at the end of the 12-minute run: 86.8 MB:**
  - station one 38.6 MB (19.6 MB of it the library's converted copies);
  - station two 41.5 MB (20.1 MB converted copies);
  - the runtime folder 6.6 MB.
- The crash run added 43.3 MB. All of it was deleted afterwards.
- **Kept** (not in git), under `bakeoff-results/rvc-125/`: the result files, the console
  output, and for each run the taps, the reference checksums, both stations' state files and
  the supervisors' event lines (5.8 MB for a 12-minute run).

## Tests

- `cargo build --workspace` then `cargo test --workspace -j 8` (low priority), after the
  run: **886 passed, 0 failed, 13 ignored**, no warnings (the bakeoff crate alone: 28 passed).
- That includes the harness's 13 check tests (each with passing and failing cases) and the
  test of the generated logs.
- The Windows cross-build check (`cargo zigbuild --workspace --all-targets --target
  x86_64-pc-windows-gnu`) is clean.
- `scripts/package-windows.sh` ran to completion into a temporary folder, building from the
  local cache only (`--locked --offline`):
  - a 20.4 MB zip with the 7 programs, `aired.json` and `STEPS.txt`;
  - `aired-station --check` accepts its `aired.json`.
  - The folder was deleted afterwards.

## Findings

1. **`clock-drift` is raised by a normal clock correction.**
   - What happens: a clock step corrected at the full 0.5 % for over 60 s raises the warning
     "The sound card of output main runs so far from the computer's clock that it cannot be
     kept in step". Here a +0.5 s step raised it for 4 s near the end of its 99 s correction.
   - Smallest reproduction: one null output with `--test-clock-file`. Write `500000000` to the
     file and wait about 100 s. A bigger step (up to 5 s) takes longer to correct, so it
     raises the warning too.
   - Cost: the operator is told the card is faulty after an ordinary time-sync correction.
     It is only a warning and clears by itself, so the run's checks (which judge critical
     alarms) did not fail. The product was not changed.
   - Fix (for you to decide): do not count time at the limit while a step is being corrected,
     or word the alarm "the computer's clock was corrected; catching up".
2. **After a silent stretch, the fallback keeps playing over the start of the next item, and
   that item is recorded "not aired" whatever its length.**
   - The silence watch keeps the fallback on until the engines have been audible for 2 s
     (Claude's call 11). So for about 2 s the listener hears the fallback audio over where the
     next real item has already started.
   - The record allows at most 500 ms missing (less for short items), so that item is
     reported **not aired**, even if it is a 4-minute song that played for 3 min 58 s.
   - Here: the item after the quiet file lost 1.76 s and is recorded not aired.
   - This is call 11 working as written, so it did not fail a check. But it costs a missed
     opening and a false "not aired" in the proof of play every time.
3. **Killing the output hard under-credits** the item on air.
   - `k000i12` (9.01 s): the tap shows 8.85 s from an engine, only 160 ms missed, which counts
     as aired. The record says 5.30 s and "output down 3 710 ms", so **"not aired"**.
   - Cause: the output's record ends at its last checkpoint (ledger, Task 7). The run allows
     up to 5 s of under-credit in this one case, never over-credit, and none was seen.
   - On a real station: after the output process is killed or crashes, a spot that aired can
     be reported as missed.

No check failed and no product code was changed in this task.

## What changed from the plan, and why

### Your decisions (2026-12-10)

- **Own copy of every file, converted to cart-chunk WAV.** Done: the converted copies took
  19.6 MB and 20.1 MB for the two stations.
- **No crash dumps unless a setting turns them on.** Done (Task 5; its flaky test was fixed
  in Task 10).
- **Stop at a station run from a browser page.** Done: the status page is Task 12's.

### Claude's calls 1 to 15, and what happened to each

1. **The library's converted copies are 48 kHz, stereo, 16-bit.**
   - Built as planned (Task 1). Files too loud are turned down, never clipped.
   - The run's generated 16-bit files were converted and played bit-exactly against the
     reference. No 24-bit source was tried.
   - Cost if wrong: as planned (the bottom 8 bits of a 24-bit source).
2. **Engines contain no codec.** Built (Task 3). In the run they read only converted copies.
   The crash item is a test hook in the engine (`--test-abort-on-item`), not a bad file, so
   the skip rule still works as the second defence.
3. **Old converted copies are deleted 48 h after they are replaced** (or after the source is
   removed; ledger ruling, Task 2). Unit tests only; a 12-minute run cannot show it. Cost if
   wrong: a log naming a file removed over 48 h ago plays a stand-in.
4. **The card is kept on the computer's clock by resampling in the output.**
   - Built (Task 6), with one change: how the clock is measured (see "Output and clock"
     below).
   - Run: a card 300 ppm fast stayed within 0.40 ms. The tap is taken before the resampler,
     so the block-for-block proof is unaffected.
   - Not yet seen on a real card.
5. **Steps of 5 s or less are slewed; bigger ones jump.**
   - Run: +0.5 s slewed (499 ms off at most), back in 98.8 s. −8 s jumped at once, with a
     10 ms silent block and the `clock-jump` alarm.
   - Side effect: finding 1.
6. **Commands are heard about 0.4 s after the press.** Run: 409.3–426.6 ms after the
   request.
7. **Stop is silence with the log still moving; Play now skips everything before the item.**
   - Run: 10 s of engine-written silence after a 50 ms fade. Resume rejoined the log where
     the clock said, and the items the stop covered are recorded as not aired.
   - Play now started its item at once, 25 s early.
8. **A dropped log loads itself; the stretch on air finishes under the old log.** Run:
   published within 20 s, and took over exactly at the end of the stretch after next. The
   plan's literal takeover rule was wrong and was replaced in Task 4 (see "Logs" below).
9. **An interrupted spot is recorded as not aired, not replayed.**
   - Run: every row matched the tap, except the item on air when the output was killed hard.
     That one was under-credited by 3.55 s and wrongly recorded not aired (finding 3).
   - The rule was tightened for short items (see "What aired" below).
10. **What aired comes from the first output.** Built. Each run station had one output, so a
    second output was not exercised.
11. **20 s of silence switches to the fallback until 2 s of sound.**
    - Run (with 5 s): fallback 6.00 s into the silence, off 2.04 s after the sound. Kept
      across a supervisor kill.
    - Cost seen: finding 2.
12. **A hung engine is killed after 5 s and that counts against the file.** Not in the run:
    the freezes were 3 s, and no engine was killed for hanging, as expected. Process tests
    cover it (Task 8).
13. **Settings are one JSON file.** Used throughout. The run's settings are in its result
    file.
14. **One token, `Authorization: Bearer`, 127.0.0.1 port 8787.** The run used port 0 (any
    free port, written to `api-port`) and read the token from `api-token`.
15. **An index made before this plan is refused.** Unit tests (Task 2); not in the run.

### Every ruling in the build ledger, by area, with its cost if wrong

**Library and converted copies**

- `long_file_memory` made a real test, not a constant. It now counts every memory request
  the conversion makes. Cost: none.
- Free space is injectable so "disk full" can be tested. Cost: none.
- The make-content size test leaves the converted copies out of its 200 MB bound. Cost: a
  proof run writes about twice the content to disk.
- A removed source's last converted copy is deleted 48 h after removal (call 3). Cost: a log
  that names it later plays a stand-in.
- `mid_file_start_is_instant` wall-time bound loosened to 2 s on a busy server. Cost: a
  regression to slow seeks under 2 s would pass.

**Logs and the planner**

- One public planner in `aired-render` is used by the engines, the what-aired record and the
  commands, so there is one rule.
- **Takeover rule** (Task 4): the stretch on air plays to its end, then the new log's stretch
  is used, joined part-way if it started earlier. This replaced the plan's literal rule,
  which failed its own test. Cost: none beyond call 8.
- Deleting `state/` now deletes the published logs, and the engines play nothing until a log
  is published again. Cost: an operator who clears `state/` takes the station to the
  fallback.
- One function publishes logs for both the folder watcher and the Reload command. An
  unchanged reload does nothing (no engine restart). Reload without a date means the
  station's current log date.
- **Published log files deleted from outside** (Task 9, parked):
  - If someone deletes and restores a published version file between the two engines'
    starts, the engines can disagree for up to about a second (a jump on air).
  - Publishing never deletes. This is the same class as hand-editing `skips.jsonl`.
  - Cost: a jump of up to 1 s for someone who does that.
- **The midnight-UTC engine finding** (Task 9, not fixed): at a UTC midnight the engines
  re-plan the stretch on air from the new three-day window.
  - (i) An item of the date that drops out can be cut mid-file with no fade.
  - (ii) A hard item in the newly read date's log, before the old stretch's end, can make
    the programme jump mid-file.
  - Both engines agree, and the record follows them exactly.
  - **When it can happen:** only with abnormal logs:
    - an item still sounding about 12 hours after its own log's last possible moment;
    - 10+ hours with no hard item across UTC midnight;
    - a log carrying items a day outside its date (validation allows from the day before to
      two days after).
  - **When it cannot:** any log whose items lie in their own local day (UTC offsets −12 to
    +14) and that has a hard item at least every few hours. Every real schedule is like
    that.
  - Cost: such a log would get an unfaded cut or a jump at UTC midnight. Pinned by 3
    renderer tests and 2 ignored "wanted" tests. Open decision 2.

**Engines and commands**

- Engine tests compare the engine's own output buffer, not the output's tap. The tap-level
  proof that stopped blocks come from an engine (not the fallback) was moved to this run,
  and it passed.
- Kill records use the engine's current run id. Stop's change starts 5 blocks (the fade)
  before its block.
- The supervisor never deliberately kills an engine unless the other is making audio. It
  gives up after 30 s with a `late-command` warning. Cost: a command can wait.
- Commands carry claim/abandon state and an optional `request_id`, de-duplicated for 10
  minutes. Run: a duplicate was carried out once.
- After a backward clock step, the "first possible block" floor is dropped when it is more
  than 2 s ahead, with a `clock-moved-back` alarm. Cost: a false `clock-moved-back` warning
  can follow a reload (a ledger minor).

**What aired**

- **The short-item rule:** an item is aired if `on_air_ms > 0` and at most 500 ms **or a tenth
  of it, whichever is less** is missing. The plan said "all but half a second", which let
  any item of 500 ms or less count as aired with no audio at all. Cost: a short item needs
  at least 90 % on air; a 2 s liner may miss only 200 ms.
- The output writes a checkpoint every 5 s. After the output is killed hard, the record can
  under-credit by up to 5 s (seen: 3.55 s, finding 3).
- The record waits instead of guessing when a log version, the skips or the commands cannot
  be read. A missing version follows the previous one, as the engines do. The wait is
  bounded at 48 h while running.

**Output and clock**

- **The clock-measurement change** (Task 6):
  - The plan measured the card against the clock from the output's shared playhead. That has
    a built-in bias of 0–10 ms plus up to one period, so the correction would never have
    settled.
  - The audio callback now publishes the exact wall time and programme position of each
    period, and the estimator uses that.
  - Cost: a little more work in the callback, and the estimator's interface differs from the
    plan. The card's own latency stays an unseen constant.
- Once correcting, a card estimated at 20 ppm or more stays corrected inside the 2 ms dead
  band. Cost: cards of 1–20 ppm switch slowly between correcting and not (inaudible).
- **The fallback hold expires by itself (a lease):**
  - The supervisor forces the fallback for silence by writing "until now + 5 s" and renews
    it every second, so a supervisor that dies cannot leave a station on fallback for ever.
  - The output clears the hold when it opens. The hold is capped at 30 s against a backward
    clock step.
  - A restarted supervisor resumes a hold it finds. Run: it did.
  - Cost: the interface differs from the plan.
- The record of which source the output played moved into the shared `aired-ring` library,
  so the supervisor does not have to include the sound-card code. That code is switched on
  by a build option only the output and supervisor use. Cost: a build option to remember.
- No "live" source name (live audio will be mixed on top). The tap is opt-in (`--tap`);
  production writes none.
- The xruns event is limited to 1 line per second. Event-file rotation never deletes the old
  file before a successful rename.

**Supervisor and processes**

- **The supervisor never signals a process it cannot prove is its own** (Task 8).
  - It writes a record of each child: pid plus start time from the operating system.
  - It adopts or kills only a process whose program name and start time both match.
  - A right-named running process without a record is left alone: an `unknown-process`
    alarm, and it waits.
  - Run: 9 and 10 processes adopted, no second copies.
  - Cost: after the runtime folder is lost with processes still running, a person must stop
    the strays.
- It reads the on-air shared files strictly read-only. Settings refuse overlapping folders
  and outputs. Adopted processes on Windows are stopped hard (no console event).
- The fallback player and library watcher have pid files. The **library watcher is never
  killed for hanging** (a long conversion is not a hang). Cost: a truly hung library process
  is not noticed until the next plan.
- For the installer (next plan), on Linux:
  - systemd must be told to stop only the supervisor, not its children (`KillMode=process`).
    Otherwise restarting the supervisor would take the stations off the air.
  - The runtime folder should be in memory (tmpfs), so it is emptied at every boot.

**Alarms and the silence watch**

- The silence watch judges only while the main output is observable (fresh heartbeat,
  moving playhead). Otherwise it releases at once, and after 10 s without a readable engine
  level. Cost: silence during an output outage is covered by `output-down`, not by the
  fallback.
- The live watch does no slow disk work between hold renewals. A crash-loop alarm clears
  after a live-watch restart.
- The silence-watch deadline uses plain wall time while the output uses its test clock. So
  the run tested silence on station two, whose clock is not stepped (Task 13 ruling below).
  On a real station both clocks are the same.

**Control API and status page**

- **`tiny_http` is not used.** You approved it, but version 0.12.0 aborts the whole process on
  one request with a huge `Content-Length` and has no read timeouts or limits. The supervisor
  would have been one hostile request from death. Task 11 wrote a small bounded HTTP/1.1
  server on the standard library instead:
  - one request per connection;
  - limits on headers, body and time;
  - 16 connections, 8 of them kept for clients that send the token promptly.
  - The reviewer attacked it and every parsing attack was refused.
  - Cost: Aired owns an HTTP parser (a few hundred lines). One dependency fewer.
- `getrandom` (the token) and `tungstenite` (WebSocket handshake only; 15 crates, all MIT or
  Apache) were added as approved.
- The page disables Skip and Reload when its display is not live. Stop and Back to log stay
  usable, with a "display is not live" line in the confirmation. Cost: a Stop can be sent
  without seeing the live state. Open decision 1.
- A full grace queue evicts its longest waiter.

**Task 13's own rulings (this run)**

- **The Windows package is a script for now, not a zip in the File Drop** (controller
  ruling). Step 5 of the plan was replaced by `scripts/package-windows.sh` and its
  `STEPS.txt`; the package is built and handed over after the final review. What that leaves
  unproven: the zip has not been run on Windows. The station runtime has never run on
  Windows or on a real card.
- **The forward clock step was 0.5 s, not 2 s** (controller ruling).
  - A slew takes up to 200 s per second of step plus 60 s, so 2 s needs 460 s between the
    two steps. The 12-minute timetable has 231 s; 0.5 s needs 160 s and took 99 s.
  - What that leaves unproven: a 2–5 s step (up to about 16 minutes of correction) and the
    `clock-drift` warning over a longer correction. Only the 0.5 s case and the 8 s jump were
    seen.
- **Null backend only, capped.** 4 threads, one run at a time. The API listened on 127.0.0.1,
  port 0. Generated content only, in a folder deleted afterwards.
- **It refuses to start if any `aired-*` program is running.** Every process the run started
  was killed by a guard that checks the program name and start time. `pgrep -a aired` was
  empty after every run.
- **Test options per output** (`--tap`, `--test-rate-ppm`, `--test-clock-file`) go through
  the hidden `test_args` setting. The tap is the ground truth: the record and the alarms are
  checked against it.
- **Commands go through the real API** with the token from `api-token`, on the standard
  library only (no new HTTP client). **Each must be heard within 500 ms of its request**
  (seen 409–427 ms).
- **The silence test is on station two** (its clock is not stepped; see above), with
  `silence_seconds` 5 and a file of 0.3 s beep, 12 s silence, 0.3 s beep.
- **After a backward jump, blocks are judged in play order** (block numbers repeat); nothing
  is de-duplicated.
- **The allowances the checks make, and how tight they are.** Each is wider than designed by
  a stated margin, so a slow moment on a busy server does not fail the run.
  - **Both engines frozen 3 s:** up to 3.5 s of fallback (seen 2.72 s). It was 4.5 s; now
    tightened.
  - **Output killed or frozen:** up to 100 ms of fallback, starting within 5 s of the fault
    (seen none). The window was 15 s; now tightened.
  - **Output killed, missing blocks:** the restart may skip forward at most 1 s of blocks,
    within 5 s of the kill (seen 160 ms). It used to excuse any jump, either way, for 15 s;
    now tightened.
  - **Under-credit after the output kill:** a row may show up to 5 s less than the tap, never
    more, if the kill fell inside it or up to 5.1 s after its end (one checkpoint interval).
    It used to be 6 s; now tightened.
  - **Silence release:** the fallback must end within 2.5 s of the sound returning; the design
    is 2 s and 2.04 s was seen. It was 3 s; now tightened.
  - **Silence start:** the forced fallback must begin 5–7 s into the silence; the design is 5 s
    and 6.00 s was seen. It was 4–8 s; now tightened.
  - **After the −8 s jump:** up to 100 ms of fallback or silence (seen 10 ms). The jump must
    match the step: one `clock_jump` of 800 ± 50 blocks backwards.
  - **The +0.5 s step:** must actually be felt (at least 400 ms off the clock; seen 499 ms)
    and then settle within 160 s.
  - **The "gap in the programme" exemption is gone.** Non-engine audio where the reference
    has none used to be excused; the test logs cover every moment, so it is now a fault.
  - **"Supervisor restarted" alarm re-raises** are excused only for the alarms that restart
    itself cleared, within 30 s.
  - **Not tightened:** the 20 ms clock limit and the 500 ms command limit are the brief's own.
- **Checks that may be "not judged" in a 12-minute run, each named in the result** under
  `not_judged_allowed`; any other unjudged check fails the run:
  - the crash-item check, when `--no-crash-run` is given or off Unix;
  - on systems other than Linux and Windows, the checks that need a list of the running
    processes.
  - On Windows the processes are listed with `tasklist` and matched to the supervisors'
    events by pid. That code is built but has never run.
- **Known-failure mechanism:** a product defect the run finds is named and does not fail the
  run. None was needed.
- **The crash run's engines** are started through a script in a copied program folder,
  because only outputs take test options. Unix only.
- **The scenario is split into four files** (`cmd/station.rs` plus `checks.rs`, `plan.rs` and
  `rig.rs` under `cmd/station/`) instead of the brief's one. This keeps the pure checks unit
  tested apart from the process handling.

## Known limits and what they mean on air

- **No real sound card.** Drift correction, device loss and the silence watch have only met
  the pretend card. A card whose clock wanders, or a driver that pauses, is untested.
- **After a silent stretch:**
  - the fallback plays for about 2 s over the start of the next real item;
  - that item is recorded "not aired" whatever its length (finding 2).
- **Clock-drift false warning** after a time-sync step (finding 1).
- **Hard output crash:** the item on air can be reported as not aired, by up to 5 s of
  under-credit (finding 3).
- **Midnight UTC with abnormal logs:** an unfaded cut or a jump (above). Normal logs cannot
  reach it.
- **Deleting published log files** while the station runs can make the engines disagree for
  up to a second.
- **A forward clock step of 2–5 s** is corrected over up to about 16 minutes. Until then the
  station is up to that far off the clock. Only 0.5 s was tried.
- **Commands are not yet guarded by access levels.** Anyone with the token can Stop; there is
  no on-air confirmation yet. Both come with the MCP server.
- **Nothing restarts the supervisor yet** (the service manager is the next plan's). While it
  is down the stations play on, but nothing restarts a dead process and no alarm is raised.

## Open decisions for you

1. **Should Stop be disabled while the status page is not connected?** Today it stays usable,
   with a warning in its confirmation, because an operator may need Stop exactly when
   something is wrong.
2. **Midnight UTC:** tighten log validation (items must lie in their own local day, ± a few
   hours), or make the planner keep the stretch on air across midnight. The first is small
   and refuses odd logs; the second is a planner change that keeps them playing.
3. **The drift-measuring code's complexity.** The card-clock estimator has three overlapping
   ways of spotting a clock step; one search over its whole 2-minute window would be
   simpler. The reviewer judged it correct but harder to maintain than it needs to be.
   Simplify now, or leave it until real cards have been measured?
4. **Licence and code hosting.** Open or closed source is still undecided. Every dependency
   is permissive (MIT, Apache-2.0, BSD, MPL-2.0); the list is in
   `docs/engine/dependency-licences.md`.
5. **Finding 1:** silence the drift warning while a step is being corrected, or reword it?
6. **Finding 2:** after silence, end the fallback as soon as the engines are audible again
   (risking flapping on a nearly silent file), or keep it and stop the record from calling
   that item not aired?

## What to run next

1. After the final review of this plan, build and hand over the Windows package:
   ```
   cd aired
   PATH=$HOME/.cache/lrn-station-zig/bin:$HOME/.cargo/bin:$PATH scripts/package-windows.sh <folder>
   ```
   It cross-builds the release programs and zips them as `aired-station-windows.zip` with an
   `aired.json` for one station on "Speakers (Realtek(R) Audio)" (cpal, WASAPI) and a
   `STEPS.txt`. `STEPS.txt` covers:
   - check the programs run;
   - list the devices;
   - make an hour of test content;
   - start the station and listen;
   - open the status page with the token;
   - stop with Ctrl-C;
   - run the proof on the real card: `aired-bakeoff station-run --backend cpal --host-api
     WASAPI --device "Speakers (Realtek(R) Audio)" --no-crash-run`.

   **On Windows exactly one check is not judged:** "crash item skipped under the supervisor
   after two crash episodes; air goes on". `--no-crash-run` leaves it out (it needs a Unix
   script, and an intended crash may raise a Windows error dialog), and the result lists it
   under `not_judged_allowed`. Every other check is judged. That includes the process counts
   ("every running process adopted, no second copy" and "the polite stop left nothing
   running"), which on Windows come from `tasklist`. That listing has never run, so a
   failure there may be the harness's own.
2. On your PC: the real-card `station-run` above (12 minutes); listen during it.
3. The next plan: the MCP server and `aired` command line, the service, the installer, and
   the 72-hour soak.

## Where things are

- **The scenario:**
  - `crates/aired-bakeoff/src/cmd/station.rs` (timetable and rules at the top);
  - `cmd/station/checks.rs` (the checks, unit tested);
  - `cmd/station/plan.rs` (content and logs);
  - `cmd/station/rig.rs` (processes, guards, API client).
- **How to run it:** `docs/bakeoff/README.md`, step 11 and "The proof runs".
- **The result files** (not in git), with `artefacts/` beside them, under
  `bakeoff-results/rvc-125/`:
  - `station-run-null-default-20261211T125428Z.json`: this run;
  - `…121630Z.json`: the earlier 12-minute run under the looser harness;
  - `…121144Z.json`: the 3-minute debug run.
- **Windows package script:** `scripts/package-windows.sh`.
- **Where this plan changed the design:** the spec's "Where the station runtime build changed
  this design" (`docs/superpowers/specs/2026-12-03-aired-design.md`).
