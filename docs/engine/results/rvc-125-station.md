# Station runtime proof run: rvc-125 (no sound card)

## Read this first

**Newest first: the review of the evening's fixes found more, those were fixed the same
night, and the proof was run a fifth time (19:51 UTC): next section, "The review of the
fixes, fixed". After it comes "The open issues, fixed" (the fourth run, 18:38 UTC). The rest
of this document describes the third run and the reviews before it; where they differ, the
newest section is the one that holds.**

On 2026-12-11 the finished station runtime was put through its proof on rvc-125, the Linux
server with no sound card, three times: at 12:54 UTC; at 14:56 UTC after the final review
of the whole plan had found faults and they had been fixed; and at 16:03 UTC after a second
review had found that one of those fixes broke something else, and that was repaired ("The
final review and what it changed", below). **Every figure in this document is from the
third run, on the programs as they now are**, unless it says otherwise. The supervisor (`aired-station`, the program that starts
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
`bakeoff-results/rvc-125/station-run-null-default-20261211T160310Z.json`.

**One thing in the first version of this document was wrong, and matters.** It said the
"midnight UTC" fault could only be reached with abnormal logs. It could be reached with
ordinary ones: a station in the Americas with no fixed-time item before mid-afternoon would
have had a jump on air every day. The first fix for it then broke stations east of UTC
(found by review the same day, before anything ran on a station). Both are fixed, and the
proof of that is a test that sweeps time zones, not the run described here. (The one kind
of log that was still not right that afternoon, a log with no fixed-time item at all, was
fixed in the evening: next section.) See "The final review and what it changed".

## The review of the fixes, fixed (2026-12-11, late evening)

Two reviewers read the evening's fixes. What they found, and what was done:

**What changes on air**

1. **A click no longer takes the fallback off the air.** After a silence the fallback used
   to let go at the first loud block the engines had ready. A single click in a long
   silence was enough, and then came about 3 s of dead air before the fallback was back.
   Now it lets go only when the programme is demonstrably back: a tenth of a second of
   sound in a row, with nothing silent prepared after it, as that sound reaches the air.
   The engines prepare audio 0.3 s ahead, so a click or a short sound is seen to end before
   it is heard, and the fallback plays through it with no dead air at all. A longer stray
   sound can still fool it (nothing can tell it from the programme when it starts); the
   fallback is then back about half a second after the sound ends, not three seconds. The
   price: a programme that pauses for more than half a second in its first two seconds
   back is covered by the fallback until it sounds again.
2. **An edit that has to wait now says so.** Some log edits are not heard where the log
   shows them: they wait for the next fixed-time item (the cases are listed in
   `log-format.md`, "An edit that waits"). The rule itself was left as it is, by ruling.
   The supervisor now raises a warning, `log-edit-waits`, with the time the changed log
   takes over, every time this happens. It never waits silently.

**Behind the scenes**

3. **Windows: "cannot look at the process" is no longer "the process is gone".** On Windows
   a refused look at a process was taken for the process having gone, which could have
   started a second engine beside a live one. Every system now uses one decision: only a
   plain "no such process" means gone; anything else is waited for, with no second copy.
   A hung process the supervisor cannot kill is no longer counted dead: a new critical
   alarm, `hung-not-killed`, asks for a person. Tested on Linux through the one decision
   function; the Windows part is a small table of error codes. **Still not run on Windows.**
4. **The library's "disk is away" guard now holds on every pass.** Before, the first new
   song converted into the empty mount point made the folder look present, and the next
   pass converted the whole library again onto the wrong disk. Now nothing is converted
   while the folder holds none of the files the library knows (ten or more known), so the
   folder can never start to look present; a new critical alarm, `store-away`, says so.
   No marker file is used: the check is the library's own list against the folder.
5. **The planner's two untested branches are tested** (a cut that is kept because its fade
   has begun; a cut that a later version takes back or moves), in single cases and in the
   sweep (6 shapes of log, 8 zones, 4 cases). **No fault was found in either.** The tests
   were checked by breaking each branch on purpose: they fail when it is broken.
6. Smaller: a status that cannot be read for a minute raises `status-unreadable`; a restart
   for a late command no longer waits on a kill it cannot make; a test that could fail on
   a busy machine no longer can, and the proof no longer calls it over-credit when a
   killed output's own tap stops short of what it played.

**The documents** now say what the code does: `log-format.md` (the three rules, where a log
is joined part-way, the 50 ms corner, the edits that wait) and `station.md` (the silence
rule, the new alarms, "cannot tell is never gone").

**The fifth run** (19:51 UTC, the same 12 minutes of faults, the same bounds):
**all 35 checks passed.** File:
`bakeoff-results/rvc-125/station-run-null-default-20261211T195142Z.json`.

| Check | Fourth run | Fifth run |
|---|---|---|
| Engine blocks compared with the reference, two stations | 71 787 + 71 426, 0 differ | 71 778 + 71 417, **0 differ** |
| Fallback after the silent file (allowed: 0.3 s after the sound, 0.12 s before) | ended 0.05 s before | ended **0.07 s before**; one run of 594 fallback blocks, kept across the supervisor kill |
| The item on air when the output was killed | aired; 0.09 s under-credited | aired; 0.09 s under-credited (allowed: 0.15 s) |
| What-aired rows checked | 62 + 59, 0 wrong, 0 holes | 62 + 59, **0 wrong, 0 holes, no gap lines** |
| Commands heard after the request | 400.8–409.2 ms | 401.7–410.8 ms (limit 500 ms) |
| 300 ppm station, worst distance from the clock | 0.42 ms | 0.41 ms |
| Supervisor killed twice | every process adopted (9, 10) | every process adopted (9, 10) |
| Critical alarms nothing explains | none | none |

**Tests:** 987 pass, 0 fail, 11 ignored as before (the long runs), up from 967. The Windows
programs build with no warnings; they have still not been run.

**Not fixed:** the 10 s lag of `log-runs-out` after a log is handed in (by design; the
other half of that finding cannot happen, the planner always opens), and the reviewers'
notes that were for information only.

### A second look at those fixes (same night), and the sixth run

A re-review of the fixes above found two more things that mattered, and they were fixed:

1. **A leftover note from before a power cut could have kept a program from starting.**
   The supervisor notes the process number of each program it starts. After a reboot that
   number can belong to an unrelated system process the supervisor is not allowed to look
   at. The fix above ("cannot look is not gone") would then have waited for it for ever,
   with the station off the air from boot. Now such a process is waited for only while it
   keeps writing this station's heartbeat; with none for 5 seconds the note is dropped and
   the program is started. The alarm no longer tells anyone to end a process by its number
   (it might not be Aired's). The price: a program of ours that is hung **and** cannot be
   looked at gets a second copy started beside it.
2. **The "edit is waiting" warning could be switched off by the next log handed in.** If
   tomorrow's log, or a second edit, arrived while the first edit was still waiting, the
   warning cleared although the edit was still not on air. It now compares what is in
   force with what is actually on air, so it stays up until the edit plays or is taken
   back.

Also: the proof's check after an output kill had been loosened in the fix above (it would
have passed up to half a second of over-credit if the killed output's own record stopped
short). That is undone: **any** over-credit fails again, and the failure says when the
output's record may be what is short, so the run is simply made again. The `store-away`
alarm is now up whenever the store is away (not only when a new file is waiting) and says
what to do if the disk was replaced for good.

**The sixth run** (20:33 UTC, on the final programs): **all 35 checks passed.** File:
`bakeoff-results/rvc-125/station-run-null-default-20261211T203309Z.json`. Engine blocks
71 794 + 71 425, 0 differ; the fallback ended 0.03 s before the sound after the silent
file (one run of 605 blocks, kept across the supervisor kill); what-aired 62 + 59 rows, 0
wrong, 0 holes, nothing credited past a tap; the item on air at the output kill 0.07 s
under-credited (allowed 0.15 s); commands heard 403.1 to 410.6 ms after the request; the
300 ppm station at worst 0.42 ms from the clock.

**Tests:** 989 pass, 0 fail, 11 ignored. Windows build: no warnings, still not run.

**Limits newly written down** (`station.md`, "Known limits"): the switch back from the
fallback needs 0.2 to 0.4 s of unbroken sound in practice, so speech with digital silence
between words could stay under the fallback longer (not measured); the "edit is waiting"
warning is judged once, at hand-in, by a running supervisor.

## The open issues, fixed (2026-12-11, evening)

After the third run you said to fix what was known rather than carry it. This is what was
done, in plain terms, and what the fourth run showed.

**What changed on air**

1. **A station whose logs have no fixed-time item no longer jumps at midnight UTC.** Such a
   log is now read as if its first item had a fixed time. The day starts at that item's
   time; whatever is still playing from the day before is closed there with the usual fade.
   There is nothing left to warn about, so the two warning alarms for such logs are gone.
2. **Tomorrow's log can be handed in at any time today.** Before, a log that arrived while a
   run of items was on air had to wait for that run to end by itself, so a playlist-style
   day could over-run into the next. Now the new log's fixed-time items close what is on
   air at their time, exactly as if the log had been there all along. Only a log that
   arrives after its own fixed-time item's time is too late for that item.
3. **After a silence, the fallback lets go as the real audio comes back.** It used to stay
   2 s longer and cover the start of the next item, which was then recorded "not aired". In
   the fourth run the fallback ended 50 ms before the first sound and the next item played
   whole and is recorded as aired. If the silence returns within 10 s the fallback is back
   after 2 s, and each return makes the next hand-back wait longer, so it cannot go to and
   fro.
4. **A killed output no longer loses up to 5 s of the record.** The output that starts next
   completes the dead one's record from what it left behind. In the fourth run the item on
   air at the kill is recorded as aired, 8.79 s of its 9.01 s: 0.13 s is the time the output
   really was down, and 0.09 s is the margin left uncredited on purpose (it used to be up
   to 5 s, and the item was recorded "not aired").

**What changed behind the scenes** (each was a real fault the reviewers had found and
left for Plan 4): the supervisor no longer starts a second copy of a program when it cannot
tell for a moment whether the first is still there; it no longer kills both engines because
it could not read their status itself; it no longer makes a kill it cannot mark as its own
(which used to count against the song on air); it raises an alarm when it is slow all the
time; the record of what aired no longer leaves an unmarked hole when its place-keeping
file is damaged, can no longer write rows twice when the disk fills, and can no longer
claim audio it never read about; the library no longer converts everything again when its
disk is unmounted; and there is a new warning, `log-runs-out`, 30 minutes before a log
simply ends with nothing after it.

**How the midnight rule was proved this time.** The test that sweeps time zones was
extended first, and run against the old rule to see what it caught, before the rule was
touched. It now covers 38 zones (every whole hour, India, Nepal, Newfoundland, central
Australia, the Chatham Islands, and days on which the clocks go forward or back), eight
shapes of log, and handing in the next day's log at six different moments in eight zones.
The old rule failed exactly where the list of known limits said it would, and in the
hand-in cases; the new rule passes every cell. The full table is in
`.superpowers/sdd/2026-12-10-aired-station-runtime/open-issues-fix-report.md`.

**The fourth run** (18:38 UTC, the same 12 minutes of faults, with two checks made
stricter): **all 35 checks passed.** File:
`bakeoff-results/rvc-125/station-run-null-default-20261211T183800Z.json`.

| Check | Third run | Fourth run |
|---|---|---|
| Engine blocks compared with the reference, two stations | 71 797 + 71 218, 0 differ | 71 787 + 71 426, **0 differ** |
| Fallback after the silent file | stayed 2.04 s into the next item (allowed: 2.5 s) | ended **0.05 s before** the sound (allowed: 0.3 s after, 0.12 s before) |
| The item after the silent file | recorded "not aired" (lost 1.77 s) | **aired, whole** |
| The item on air when the output was killed | recorded "not aired" (allowed: 5 s under-credit) | **aired**; 0.09 s under-credited (allowed: 0.15 s) |
| What-aired rows checked | 62 + 59, 0 wrong, 0 holes | 62 + 59, **0 wrong, 0 holes, no gap lines** |
| Commands heard after the request | 402.6–409.0 ms | 400.8–409.2 ms (limit 500 ms) |
| 300 ppm station, worst distance from the clock | 0.44 ms | 0.42 ms |
| Supervisor killed twice | every process adopted (9, 10) | every process adopted (9, 10) |
| Critical alarms nothing explains | none | none |

One new warning appears in the run's alarm list, and is true: `log-runs-out` (the test's
logs end about 20 minutes after the start, with nothing after them).

**Tests:** 967 pass, 0 fail, 11 ignored as before (they are the long runs), up from 935.
The Windows programs still build with no warnings; they have still not been run.

**What was not fixed, and why** is under "Carried to Plan 4", further down. In short:
anything that needs Windows, a Mac or a real sound card; the features of the next plan
(service, installer, access levels); recording the time replayed after a clock is set
back; one supervisor thread for all stations; a repeat of a command carried out twice if
the supervisor is killed in the same instant; two library programs run by hand at once.

## The third run (16:03 UTC), as written that afternoon

| Promised | What the run showed |
|---|---|
| Every engine block equals a reference render made from the same published logs, skips and stops | 71 797 + 71 218 engine blocks compared on the two stations, **0 differ** |
| No fallback except while both engines are down, during the silence test, or 100 ms after an output fault or clock jump | **Station one:** fallback only during the 3-second freeze of both engines (271 blocks, 2.71 s), plus 1 silent block (10 ms) at the −8 s clock jump. Killing both engines at once cost **nothing** (0 blocks). **Station two:** only its own silence test. |
| Every command heard within the look-ahead plus 200 ms of its request (500 ms here: the promise as restated, see below) | Skip, play now, stop and resume heard **402.6–409.0 ms** after the request was sent (400.9–405.7 ms after the API answered). The margin to the 500 ms limit is 91 ms (it was 73 ms before the fixes: the supervisor now takes a command the moment it arrives). |
| A command sent twice with the same request id is carried out once | Second answer `"duplicate": true`, same block; one skip recorded; audit shows `done` then `duplicate` |
| What-aired record equals the tap; no hole from the supervisor's downtime | 62 + 59 rows checked, **0 wrong, 0 holes, no gap lines**. One row under-credited after the output was killed (allowed; finding 2) |
| Supervisor killed twice (once with an engine down, once while forcing the fallback for silence) | Each time the new one **adopted every running process** (9, then 10) and started only the engine that was down. Counted 6 s later: exactly one process of each kind, and none unaccounted for. Nothing on air changed. The forced fallback was kept across the kill. |
| Each expected alarm raised and cleared; no unexplained critical alarm | All 6 expected alarms seen; no unexplained critical alarm **and no unexpected warning** (the first run's false `clock-drift` warning is fixed and did not come back) |
| The 300 ppm station stays within 20 ms of the clock after 2 minutes | Worst **0.44 ms** over 600 one-second samples |
| Station two untouched by station one's faults | No fallback, missing or repeated block outside its own silence test |
| A file that crashes both engines is skipped and air goes on (under the supervisor) | Skipped after two crash episodes (4 engine deaths); the air went on; 0 of 7 075 engine blocks differ |

**What this does not show:**

- **No real sound card.** The pretend card keeps perfect time unless told otherwise, and it
  cannot lose a device or glitch like a driver.
- **No Windows run.** The Windows programs are only built. A package script is ready, but no
  zip has been handed over yet (see "What to run next").
- **No long soak.** 12 minutes plus a 70-second crash run, not 72 hours.
- **A forward clock step of 0.5 s, not the planned 2 s** (why: "Task 13's own rulings").
- **Commands came through the API only, not the status page.** The page was tested in Task 12
  with a headless browser, and loaded once more in headless Chromium after the final fixes
  changed it (login, the headline, the Skip question naming the item, a Reload; no script
  error).
- **Nothing the final review fixed was exercised by this run except the false clock warning
  and the command timing.** The run shows the fixes broke nothing it checks; the fixes
  themselves are proved by their own tests (935 in all, see "Tests"). The run did not catch
  the fault the first midnight fix introduced: a review did. In particular the midnight fix is
  proved by tests, not by a run over a real midnight.
- **One sound output per station.** The two-output fault the review found, and its fix, are
  covered by one test with a pretend card.

### Words used here

- **Engine:** one of the two programs (A and B) that make each station's audio.
- **Fallback:** the separate player that fills in when neither engine has audio.
- **Look-ahead:** how far ahead of air the engines keep audio ready: 300 ms unless the
  settings change it. A command takes effect just past that, which is why commands are heard
  about 0.4 s after the press. The promise is "within the look-ahead plus 200 ms".
- **Fixed-time item** (a "hard" item in a log): an item that must start at its time whatever
  is playing. Everything between two of them is timed from the first.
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
- **When:** 2026-12-11 from 16:03:10 to 16:16:25 UTC: the 12-minute run, its checks, then the
  crash run. (The first run, before the fixes: 12:54:28 to 13:07:44; the second, after the
  first round of fixes: 14:56:38 to 15:09:53.)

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
| 119.0 | Freeze both engines for 3 s | 2.71 s of fallback (271 blocks). `on-fallback` (critical) raised at 120.4, cleared at 124.1. Both `engine-down` alarms raised and cleared. |
| 138.8 | Kill the output | 150 ms of programme skipped: the restarted output starts at "now", so 15 blocks never played. No fallback. |
| 158.6 | Freeze the output for 300 ms | Nothing missing (the null output catches up). |
| 178.4 | Kill engine A, then the supervisor; new supervisor 3 s later | The new supervisor adopted the 9 running processes and started engine A. At 187.4: exactly one process of each kind per station. Nothing on air changed. |
| 198.2 | Skip, sent twice with one request id | Next item from block …19000, heard 408.4 ms after the request. Carried out once. |
| 209.2 | Play now (`k001i06`, scheduled 25 s later) | Started at block …20104, heard 409.0 ms after the request. |
| 224.6 | Stop; resume 10 s later | A 50 ms fade, then 10 s of silence written by the engine (not the fallback) until the resume. Heard 407.2 and 402.6 ms after their requests. The two items the stop covered are recorded as not aired. |
| 257.6 | Drop a changed log for the stretch after next | Published as version 2 within 20 s. Took over at the end of that stretch (block …52900, about 6 minutes later). Every block before it is the old log's, every block after it the new log's. |
| 277.4 | Drop an invalid log (`2026-12-16.json`, cut off half-way); delete it 15 s later | `log-invalid:2026-12-16.json` raised 5 s after the drop, cleared on the delete. Nothing was published (2 versions before and after). |
| 317.0 | Overwrite `music/song-4.wav` in place while it plays | What aired did not change: the item played from its old converted copy. The library converted the new file as version 2. |
| 330.2 | Step station one's clock +0.5 s | Slewed. The station was 499 ms off the clock at most, and back within 20 ms for good 98.8 s after the step (the 0.5 % limit allows 160 s). **No alarm** (the first run raised a false `clock-drift` warning here; fixed). |
| 561.2 | Step station one's clock −8 s (to 7.5 s behind) | The output jumped 800 blocks (8 s) back at once, as its `clock_jump` event says: 1 silent block (10 ms), no fallback. Back within 20 ms of the clock about 2.8 s after the step. `clock-jump` raised (it clears by itself an hour later). |

Station two:

| Time | What happened |
|---|---|
| 0–720 | Card 300 ppm fast, corrected: 100.000 blocks played per second, within 0.44 ms of the clock throughout after the first 2 minutes. |
| 357.6 | Its quiet file began: a 0.3 s beep, 12 s of digital silence from 357.9, then a 0.3 s beep. `silence_seconds` was set to 5 for this run. |
| 363.8 | 5.91 s into the silence: fallback forced, `silence` (critical) raised. |
| 364.8 | Supervisor killed (1 s after the harness saw the forced fallback); new one started 2 s later. It adopted all 10 processes and **kept the fallback on** without a break. The alarm was cleared as "supervisor restarted" at 366.9 and raised again at 367.0 (every alarm still true is raised again after a restart). |
| 369.9 | The beep after the silence: the engines are audible again. |
| 372.0 | The fallback ended, 2.06 s after the sound came back (815 blocks of fallback in all); alarm cleared. |

**Crash run** (station three, about 70 s, under the supervisor): both engines were started
through a two-line script adding `--test-abort-on-item crash-item`.

- The item crashed the engines twice each (4 deaths) and was skipped from block …74427.
- `item-skipped:crash-item` was raised.
- After the skip, 3 793 blocks played, all from an engine.
- 4 non-engine blocks in the whole run.
- Both engines were running at the end (seen in the list of running processes; the check no
  longer passes when that cannot be seen).

**Earlier runs.**

- **The first proof run, at 12:54, before the final review's fixes**, passed the same 35
  checks (`…125428Z.json`). Its figures were nearly the same; what differed: commands were
  heard 409.3–426.6 ms after the request (now 402.6–409.0), and the +0.5 s clock step raised
  a false `clock-drift` warning for 4 s (now none).
- **The second, at 14:56, after the first round of fixes** (`…145638Z.json`): 35 of 35, with
  nearly the same figures as the third (commands 401.7–413.0 ms). The only code change
  between the second and the third is which dates' logs the engines read (and one line of
  the live status's address check).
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
  - the two items over the 2.72 s freeze of both engines (1.79 s and 0.98 s of fallback);
  - the two items the stop covered;
  - the skipped item;
  - four items dropped to land on a hard time (`dropped: hard_overrun`, by design of the test
    logs);
  - `k000i12`, the item playing when the output was killed (finding 2);
  - the very first item, which began before the output's record did.
- **Station two:**
  - the quiet file;
  - **the item after it, which lost 1.77 s to the fallback** (finding 1);
  - the overrun drops;
  - the very first item, as on station one.

The supervisor's two outages left no hole: every audible block in the reference lies inside a
row, and there are no gap lines.

## Alarms seen (the whole run)

| Station | Raised (s) | Alarm | Severity | Cleared (s) | Why |
|---|---|---|---|---|---|
| one | 62.0 | `engine-down:a` | warning | 63.0 | A frozen 3 s |
| one | 82.0 | `engine-down:b` | warning | 83.0 | B frozen 3 s |
| one | 120.4 | `on-fallback` | critical | 124.1 | both frozen 3 s |
| one | 121.1 | `engine-down:a`, `engine-down:b` | warning | 123.1 | both frozen |
| one | 282.5 | `log-invalid:2026-12-16.json` | warning | 292.5 | invalid log, then deleted |
| one | 564.1 | `clock-jump` | warning | (an hour later) | −8 s step |
| two | 363.8 | `silence` | critical | 366.9 ("supervisor restarted") | quiet file |
| two | 367.0 | `silence` | critical | 372.0 | raised again by the new supervisor |
| three | — | `item-skipped:crash-item` | warning | (an hour later) | the crash run |

There was no `crash-loop` alarm (no process died three times within a minute) and no
`output-down` (the killed output was playing again within 0.2 s). There was no `clock-drift`
this time, and none of the alarms the final review added (`watch-stalled`,
`log-first-item-not-hard`, `log-unreadable` and the rest): nothing in the run should raise
them, and nothing did.

## Speed and disk

- **Content:** generated in 0.30 s and converted by the library in 0.71 s (both stations: 8
  songs and 2 fills each, 38.9 MB of WAV).
- **Reference render** for each 12-minute station: 1.01 s and 0.93 s.
- **The harness and the supervisors it started:** not measured again in the later runs. In
  the first: at most 20 MB of memory (the largest single process) and 45 s of processor time
  over the 13-minute run, not counting the stations' own programs, which the supervisor
  starts detached.
- **Longest gap between two card callbacks:**
  - station one: 304 ms, caused by one thing: the 300 ms freeze of the output at 158.6 s. The
    next longest is 154 ms, at the output kill at 138.8 s (the time the output was gone).
  - The run file's figure of 511 ms for station one is **not a gap in the audio**: it is the
    +0.5 s step of station one's test clock at 330.2 s, which moves the times written in the
    record forward by half a second between two blocks 10 ms apart. (The first version of
    this document called it "the 300 ms output freeze plus the kill". That was wrong: those
    are two separate events 20 s apart, and neither is 511 ms.)
  - station two: 13.7 ms.
- **Disk at the end of the 12-minute run: 86.8 MB:**
  - station one 38.6 MB (19.6 MB of it the library's converted copies);
  - station two 41.5 MB (20.1 MB converted copies);
  - the runtime folder 6.6 MB.
- The crash run added 43.5 MB. All of it was deleted afterwards.
- **Kept** (not in git), under `bakeoff-results/rvc-125/`: the result files, the console
  output, and for each run the taps, the reference checksums, both stations' state files and
  the supervisors' event lines (5.8 MB for a 12-minute run).

## Tests

- `cargo build --workspace` then `cargo test --workspace -j 8` (low priority), after the
  final review's fixes and the repair after the second review: **935 passed, 0 failed, 11
  ignored**, no warnings. Before the fixes: 886 passed, 13 ignored; the two tests that were
  set aside as "what should happen at a UTC midnight" now run and pass, and 49 tests were
  added, among them the sweep over 27 time zones (7 tests, about half a minute).
- That includes the harness's 13 check tests (each with passing and failing cases) and the
  test of the generated logs.
- The Windows cross-build check (`cargo zigbuild --workspace --all-targets --target
  x86_64-pc-windows-gnu`) is clean, after the fixes.
- The status page, which the fixes changed, was loaded once in headless Chromium against the
  stand-in server: login, the headline, the Skip question naming the item on air, a Reload,
  a station with no status yet. No script error.
- `scripts/package-windows.sh` ran to completion into a temporary folder, building from the
  local cache only (`--locked --offline`):
  - a 20.4 MB zip with the 7 programs, `aired.json` and `STEPS.txt`;
  - `aired-station --check` accepts its `aired.json`.
  - The folder was deleted afterwards.

## Findings

The first proof run found three things. One is fixed; two are left as they are and carried
to Plan 4, the first of them waiting for your decision.

**Fixed: `clock-drift` raised by a normal clock correction.** A clock step corrected at the
full 0.5 % for over a minute raised the warning "The sound card … cannot be kept in step",
blaming a healthy card. The warning now needs a minute at the limit *without getting closer
to the clock*; in the second run the same +0.5 s step raised nothing.

1. **After a silent stretch, the fallback keeps playing over the start of the next item, and
   that item is recorded "not aired" whatever its length.** (Not changed: your decision 7.)
   - The silence watch keeps the fallback on until the engines have been audible for 2 s
     (Claude's call 11). So for about 2 s the listener hears the fallback audio over where the
     next real item has already started.
   - The record allows at most 500 ms missing (less for short items), so that item is
     reported **not aired**, even if it is a 4-minute song that played for 3 min 58 s.
   - Here: the item after the quiet file lost 1.77 s and is recorded not aired.
   - This is call 11 working as written, so it did not fail a check. But it costs a missed
     opening and a false "not aired" in the proof of play every time.
2. **Killing the output hard under-credits** the item on air. (Not changed: Plan 4.)
   - `k000i12` (9.01 s): the tap shows 8.86 s from an engine, only 150 ms missed, which counts
     as aired. The record says 5.36 s and "output down 3 650 ms", so **"not aired"**.
   - Cause: the output's record ends at its last checkpoint (ledger, Task 7). The run allows
     up to 5 s of under-credit in this one case, never over-credit, and none was seen.
   - On a real station: after the output process is killed or crashes, a spot that aired can
     be reported as missed.

No check failed in either run. The first run changed no product code; the final review that
followed it changed a good deal (next section), and the second and third runs were made on the result.

## The final review and what it changed (2026-12-11)

After the first proof run, three reviewers read the whole plan's code (the engines, the
supervisor, the control side). They found one serious fault and 21 smaller ones worth fixing
before anything goes on air. All were fixed in one round, the tests were run again, and the
12-minute proof run above was repeated on the fixed programs. This section says what was
wrong, in plain words.

### The serious one: a daily jump on air at midnight UTC

**What was wrong.** The engines read the logs of three dates (four now: see "The second
fix"): yesterday's, today's and tomorrow's, by UTC (world time). At each UTC midnight that set moves on by a day. The
engines then worked out afresh what should be on air, from the new set, even for the part
of the log already playing. If the log that dropped out of the set held the fixed-time item
that part was timed from, the timing was worked out again from somewhere else, and the
programme jumped: one file stopped part-way and another started part-way, with no fade.
Both engines did the same, so nothing raised an alarm, and the record of what aired
followed the jump.

**Who it would have hit.** An earlier version of this write-up said only abnormal logs
could reach it. **That was wrong.** It would have hit:

- **any station in the Americas whose log has no fixed-time item between its local midnight
  and the next UTC midnight**, every day. UTC midnight is 4 or 5 pm Pacific, 5 or 6 pm
  Mountain, 6 or 7 pm Central, 7 or 8 pm Eastern, 2 pm in Hawaii. A station that plays
  music from midnight with its first fixed-time item at, say, the 6 pm news would have
  jumped every afternoon;
- **any log with no fixed-time item at all**, in any time zone, every day;
- a day with no log at all: the fill that bridges it was cut off at the UTC midnight.

Stations east of UTC with a fixed-time item at least every few hours, and logs made by
`import-playlist` (whose first item is always fixed-time), were not affected by *that* fault.

**The first fix, and what it broke.** One rule was made to cover both a newly loaded log
and the dates moving on: *the part of the log on air never changes; anything new takes
effect when it ends.* The part on air at a UTC midnight plays to its own end. That cured the
Americas. A second review then found that it broke the other half of the world: east of UTC
a day's log starts in the evening of the day before by UTC, when the engines were not yet
reading the *next* day's log, so they did not know the item that ends the day (the next
day's first fixed-time item); the new rule then froze the day in that state. The day's log
was no longer cut at local midnight, and the next day's first item was joined part-way.
That would have hit every `import-playlist` log east of UTC, every day at local midnight.
It never ran on a station: it was found by reading, the day it was written.

**The second fix.** For every moment, the engines now read every log that can hold an item
scheduled for the rest of that UTC day or the whole of the next (four dates instead of
three), so the item that ends a day is known from the day's first moment, wherever the
station is. The first fix's rule stays for what started earlier.

**How this is proven: a sweep, not a single case.** Two rules made by hand had each been
right for one hemisphere only. So the test for this is no longer one example. For every
whole-hour time zone from UTC−12 to UTC+14 (27 zones), on a station with 14 days of logs,
and for each shape of log below, it checks across every UTC midnight and every local
midnight of four days that (1) every fixed-time item starts exactly at its time, from the
beginning of its file, with nothing running on through it; (2) nothing on air is cut or
jumped at a midnight where no fixed-time item is due; (3) an engine started just after the
midnight, and one that has forgotten everything it had worked out, agree with one that ran
through it. Rendered audio blocks are compared as well for shape (a) in three zones
(UTC−5, +1, +10).

| Shape of log | UTC−12 … UTC−1 | UTC+0 | UTC+1 … UTC+14 |
|---|---|---|---|
| (a) one fixed-time item, the first, at local midnight; the day runs 40 s over (what `import-playlist` makes) | clean | clean | clean (was broken by the first fix) |
| (b) a fixed-time item every hour | clean | clean | clean |
| (c) one fixed-time item a day, at 18:00 local | clean (the shape of the original fault) | clean | clean |
| (d) one fixed-time item a day, at 06:00 local | clean | clean | clean |
| (e) as (a), with one day's log missing (fill bridges it) | clean | clean | clean (was broken by the first fix) |
| (f) no fixed-time item at all | **jumps at every UTC midnight** | **jumps** | **jumps at every UTC midnight** |

Run against the first fix, the sweep fails (a) and (e) in all 14 zones east of UTC and
passes the rest. Run against the second fix, it passes (a) to (e) in all 27 zones. (It was
not run against the code from before any fix; the original fault is shown by the
single-case tests written for the first fix, which still pass.) Two candidate rules passed
the whole sweep, reading four dates or five; the smaller was taken.

**All of this rests on tests.** The 12-minute proof run does not cross a midnight and says
nothing about it either way.

**What is left of it: logs with no fixed-time item at all, row (f).** Such a log has
nothing to pin its day to the clock. It is still accepted and played (refusing a log puts
fill on air, and that is your call: open decision 2), and the supervisor raises a warning,
`log-first-item-not-hard:<date>`. **But it is not fixed, and the sweep records exactly what
it does: on a station more than a week old, what is on air jumps at every UTC midnight, in
every time zone** (another item, or the same item at another place in its file). UTC
midnight is mid-afternoon to early evening in the Americas, 1 or 2 am in western Europe,
mid-morning in eastern Asia and Australia. Before any fix such a station jumped daily too;
the fixes moved the moment, east of UTC, from about local midnight to UTC midnight. Both
engines do the same, so the only sign is the warning.

**A second fault found with it.** To decide what is on air, an engine that starts looked
back through every log the station had ever published: about 1 to 3 thousandths of a second
per day of history on this server, more on a slow disk. After some years an engine could
have taken longer to start than the 5 seconds after which the supervisor kills it as hung,
and the station could never have started an engine again. It now looks back 7 days and no
further: at most 20 pieces of planning for a station 120 days old, where the old code did 121 (and one more for every further day).

### The other faults fixed

**Things that would have gone wrong on the first real test:**

- **An output that could not open the sound card raised no alarm.** A wrong device name in
  the settings, or a card in use by another program: everything "running", nothing heard,
  no alarm. The supervisor now judges an output by whether its position in the programme is
  moving, and says "running but is not playing: it cannot open its sound device".
- **One click in the supervisor's window on Windows stopped it supervising.** Clicking in a
  Command Prompt window selects text and holds every program writing to it. The supervisor
  writes its event lines there, so it would have stopped restarting dead programs and taking
  commands until Enter was pressed. The lines are now written in the background and dropped
  (and counted) if nobody reads them.
- **The status page said "ON AIR: <song>" when the song was not on air**: while the fallback
  played, while the station was stopped, and with no sound output running. The headline
  now says NOT PLAYING, STOPPED, FALLBACK or SILENCE, with "The log is at: …" underneath.
- **Skip could cut the wrong item.** The page asks for a name and a reason first; if the song
  ended while the operator typed, the next one was skipped. The page now names the item in
  its question and sends it; if another item is on air by then, nothing is skipped and the
  page says so.
- **A Stop pressed just after "Reload" came up to 2.3 seconds late**, and on a PC with a slow
  disk every Stop would have restarted both engines for nothing.

**Things that protect the record and the station over time:**

- **What aired: a row could be written many times.** If the file that remembers how far the
  record has got could not be saved for a moment (a virus scanner holding it), the same rows
  were written again every second. Anyone counting rows would have counted airings that did
  not happen. A row is now written once.
- **What aired after a wrong clock.** If the PC's clock is ahead and is then set back, what
  plays in the repeated time is not recorded. The record now says so with a gap line and an
  alarm instead of saying nothing. (Recording it properly is carried to Plan 4.)
- **After a power cut a newly loaded log, or a newly converted audio file, could be lost for
  good**, with "Reload" answering "already in use". Both now repair themselves: loading the
  log again makes a new copy, and the library converts a missing copy again within the hour.
- **The silence watch could put the fallback on over a deliberate Stop** if the disk was too
  slow for it to see the Stop. It now acts only on a stop list it read in the last 3 seconds,
  and raises `watch-stalled` when it cannot read.
- **A disk hiccup could have taken a playing station off the air**: the supervisor judged an
  output by a heartbeat written by the part of it that also writes files, and killed it
  after 5 seconds without one, though the sound was fine. A playing output is now given 60
  seconds.
- **A fault inside the supervisor ended it**, leaving the station unsupervised; and a command
  sent again after a supervisor restart could be carried out twice (two songs skipped).
  Faults are now caught and reported, and the supervisor remembers the last 10 minutes of
  commands across a restart.
- **With two sound outputs, one that fell behind played silence for minutes** (1 second
  behind: about 2 minutes). It now jumps back in about 3 seconds.
- **Several engine messages that mean "not playing what was asked" raised no alarm**: a log
  version that cannot be read, a damaged audio copy, a list the engine cannot read. Each now
  raises one.
- **The first proof run's false `clock-drift` warning is fixed**: the warning now needs a
  minute at the limit *without getting closer to the clock*. In this run the same +0.5 s
  step raised no warning.

**Security and smaller points:** an API token file that other users of the PC can read is no
longer trusted (a new one is made); a page left open asks for the token again when it has
changed; "Reload today's log" says which date it reloaded; the `api.allow_lan` setting with
`0.0.0.0` now works when the page is opened by the PC's IP address (the page and, since the
second review, its live status too; covered by unit tests of the rule, not by a run on a
network: the tests here may only listen on this PC).

### The promise about commands, restated

The plan said every command is heard within 500 ms. That is only true at the usual
look-ahead (how far ahead of air the engines keep audio ready, 300 ms). The setting may be
raised to 500 ms on a slow PC, and then a command cannot be heard in under 600 ms. The
promise is now: **a command is heard within the look-ahead plus 200 ms**: 500 ms as shipped,
700 ms at the largest setting. The proof run works the limit out from the station's own
settings. The supervisor also now takes a command the moment it arrives, and keeps its
planning warm, so the time does not grow with the library or the station's age.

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
   removed; ledger ruling, Task 2). **Changed by the final review to 8 days**: the part of a
   log on air can now stay on air for up to 7 days (a station with no fixed-time items), and
   it must still find every file it started with. Unit tests only; a 12-minute run cannot
   show it. Cost: replaced files take disk space for 8 days instead of 2.
4. **The card is kept on the computer's clock by resampling in the output.**
   - Built (Task 6), with one change: how the clock is measured (see "Output and clock"
     below).
   - Run: a card 300 ppm fast stayed within 0.40 ms. The tap is taken before the resampler,
     so the block-for-block proof is unaffected.
   - Not yet seen on a real card.
5. **Steps of 5 s or less are slewed; bigger ones jump.**
   - Run: +0.5 s slewed (499 ms off at most), back in 98.8 s. −8 s jumped at once, with
     10 ms of silence and the `clock-jump` alarm.
   - Side effect in the first run: a false `clock-drift` warning. Fixed.
6. **Commands are heard about 0.4 s after the press.** Run: 402.6–409.0 ms after the
   request. The promise is now stated as "within the look-ahead plus 200 ms" (see "The
   promise about commands, restated").
7. **Stop is silence with the log still moving; Play now skips everything before the item.**
   - Run: 10 s of engine-written silence after a 50 ms fade. Resume rejoined the log where
     the clock said, and the items the stop covered are recorded as not aired.
   - Play now started its item at once, 25 s early.
8. **A dropped log loads itself; the stretch on air finishes under the old log.** Run:
   published within 20 s, and took over exactly at the end of the stretch after next. The
   plan's literal takeover rule was wrong and was replaced in Task 4 (see "Logs" below).
9. **An interrupted spot is recorded as not aired, not replayed.**
   - Run: every row matched the tap, except the item on air when the output was killed hard.
     That one was under-credited by 3.50 s and wrongly recorded not aired (finding 2).
   - The rule was tightened for short items (see "What aired" below).
10. **What aired comes from the first output.** Built. Each run station had one output, so a
    second output was not exercised.
11. **20 s of silence switches to the fallback until 2 s of sound.**
    - Run (with 5 s): fallback 5.91 s into the silence, off 2.06 s after the sound. Kept
      across a supervisor kill.
    - Cost seen: finding 1.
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
- **The midnight-UTC engine finding** (Task 9; **fixed in the final review**).
  - At a UTC midnight the engines planned the part of the log on air again from the new
    three-day set of logs. The ruling recorded here said this needed abnormal logs. **That
    ruling was wrong**: it happened to any station with no fixed-time item between its
    local midnight and the next UTC midnight (mid-afternoon to early evening in the
    Americas), and to any log with no fixed-time item, every day.
  - Fixed: the part on air plays on over the midnight to its own end. The full account is in
    "The final review and what it changed".
  - What is left: logs whose first item has no fixed time are accepted with a warning
    alarm. Open decision 2.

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
  than 2 s ahead, with a `clock-moved-back` alarm. (The false `clock-moved-back` warning that
  could follow a reload is gone: a reload no longer sets that floor.)

**What aired**

- **The short-item rule:** an item is aired if `on_air_ms > 0` and at most 500 ms **or a tenth
  of it, whichever is less** is missing. The plan said "all but half a second", which let
  any item of 500 ms or less count as aired with no audio at all. Cost: a short item needs
  at least 90 % on air; a 2 s liner may miss only 200 ms.
- The output writes a checkpoint every 5 s. After the output is killed hard, the record can
  under-credit by up to 5 s (seen: 3.50 s, finding 2).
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
  library only (no new HTTP client). **Each must be heard within the station's look-ahead
  plus 200 ms of its request** (500 ms here; seen 403–409 ms). The run reads the look-ahead
  from the settings file it wrote, as the supervisor does.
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
    within 5 s of the kill (seen 150 ms). It used to excuse any jump, either way, for 15 s;
    now tightened.
  - **Under-credit after the output kill:** a row may show up to 5 s less than the tap, never
    more, if the kill fell inside it or up to 5.1 s after its end (one checkpoint interval).
    It used to be 6 s; now tightened.
  - **Silence release:** the fallback must end within 2.5 s of the sound returning; the design
    is 2 s and 2.06 s was seen. It was 3 s; now tightened.
  - **Silence start:** the forced fallback must begin 5–7 s into the silence; the design is 5 s
    and 5.91 s was seen. It was 4–8 s; now tightened.
  - **After the −8 s jump:** up to 100 ms of fallback or silence (seen 10 ms). The jump must
    match the step: one `clock_jump` of 800 ± 50 blocks backwards.
  - **The +0.5 s step:** must actually be felt (at least 400 ms off the clock; seen 499 ms)
    and then settle within 160 s.
  - **The "gap in the programme" exemption is gone.** Non-engine audio where the reference
    has none used to be excused; the test logs cover every moment, so it is now a fault.
  - **"Supervisor restarted" alarm re-raises** are excused only for the alarms that restart
    itself cleared, within 30 s.
  - **Not tightened:** the 20 ms clock limit is the brief's own. The command limit was the
    brief's 500 ms and is now the look-ahead plus 200 ms (the same 500 ms in this run).
- **Checks that may be "not judged" in a 12-minute run, each named in the result** under
  `not_judged_allowed`; any other unjudged check fails the run:
  - the crash-item check, when `--no-crash-run` is given or off Unix;
  - on systems other than Linux and Windows, the checks that need a list of the running
    processes.
  - On Windows the processes are listed with `tasklist` and matched to the supervisors'
    events by pid. That code is built but has never run. (Since the final review, a
    `tasklist` that fails or lists nothing is an error, not "nothing is running".)
- **Known-failure mechanism:** a product defect the run finds is named and does not fail the
  run. None was needed.
- **The crash run's engines** are started through a script in a copied program folder,
  because only outputs take test options. Unix only.
- **The scenario is split into four files** (`cmd/station.rs` plus `checks.rs`, `plan.rs` and
  `rig.rs` under `cmd/station/`) instead of the brief's one. This keeps the pure checks unit
  tested apart from the process handling.

## Known limits and what they mean on air

(Rewritten on 2026-12-11, evening, after the open issues were fixed: see "The open issues,
fixed" near the top. What was fixed is no longer listed here.)

- **No real sound card.** Drift correction, device loss and the silence watch have only met
  the pretend card. A card whose clock wanders, or a driver that pauses, is untested.
- **A log handed in after its own fixed-time item's time** cannot start that item on time:
  what is on air ends by itself and the new part is joined part-way. Any log handed in
  before its fixed-time items (even a minute before, even inside the closing fade) is on
  time.
- **A clock set back after running ahead:** what plays in the repeated time is not recorded
  (the record says so with a gap line and an alarm).
- **Deleting published log files** (or the station's `state` folder) while the station runs
  can make the engines disagree for up to a second, and a Stop is then forgotten. These
  files are the station's memory; nothing but Aired should touch them.
- **A forward clock step of 2–5 s** is corrected over up to about 16 minutes. Until then the
  station is up to that far off the clock. Only 0.5 s was tried.
- **Commands are not yet guarded by access levels.** Anyone with the token can Stop; there is
  no on-air confirmation yet. Both come with the MCP server.
- **Nothing restarts the supervisor yet** (the service manager is the next plan's). While it
  is down the stations play on, but nothing restarts a dead process and no alarm is raised.
- **Two sound outputs on one station** have been tried only with pretend cards, in one test.
- **An output killed in the very moment it changes source** (or when no output starts
  again) can still leave up to 5 s of what it played uncredited. Never over-credited.
- **A supervisor killed in the instant between carrying a command out and noting it** can
  carry a repeat of that command out twice (see "Still carried", below).

## Carried to Plan 4

Every line that stood here on the morning of 2026-12-11 was gone through that evening and
either fixed or kept, with the reason. The full table (line by line, with the commit) is in
`.superpowers/sdd/2026-12-10-aired-station-runtime/open-issues-fix-report.md`.

**Fixed that evening (no longer carried)**

- After a silent stretch the fallback now lets go as the real audio comes back; the next
  item plays whole and is recorded as aired.
- A killed output no longer loses up to 5 s of its record (about 0.1 s now).
- Logs with no fixed-time item no longer jump at midnight UTC; the sweep covers half-hour
  and 45-minute zones, daylight-saving change days and under-running days.
- A log handed in while a run of items is on air is no longer too late for its fixed-time
  items: tomorrow's log can be handed in at any time today.
- A record-place file that cannot be read no longer leaves an unmarked hole.
- The record can no longer bridge a part of the output's record it never read.
- A disk that fills in the middle of writing rows no longer leaves rows written twice.
- The children's log files are now moved aside at 8 MB.
- "Cannot tell whether that process is ours" no longer starts a second copy.
- The supervisor being unable to read the engines' status no longer kills both engines.
- A kill that could not be marked as deliberate is no longer made.
- A supervisor that is slow all the time now raises an alarm.
- A fault inside the supervisor no longer prints where a Windows console can hold it up.
- An unmounted folder of converted audio no longer makes the library convert everything.
- `play_now` no longer refuses an item past the next midnight UTC.
- The alarm "the log runs out" now exists (`log-runs-out`, 30 minutes ahead).
- The silence alarm now says so when the fallback has nothing to play.

**Still carried, and why**

*What aired*

- Record properly the time replayed after a clock was set back (today: a gap line and an
  alarm). Kept: it needs a second row for an item and blocks that already have one, which
  changes the record's one-row rule and every reader of it. The record is incomplete there
  and says so; it is not wrong.
- A row for an item cut short still says `aired: true` (true for the part scheduled to
  sound). Kept: this is the definition the plan chose; carrying the item's full length for
  reports is a feature of the reporting work.
- The day files of what aired are never deleted. Kept on purpose: they are the station's
  legal record, and how long to keep them is your decision, not a default.

*The supervisor*

- All stations are looked at in turn on one thread: a hung disk under one station holds up
  the others. Kept: curing it means one thread per station, a restructuring of the main
  loop. What changed: a supervisor slowed this way now raises `supervisor-stalled`.
- A supervisor killed in the instant between carrying a command out and noting it can still
  carry a repeat out twice. Kept: the cure is to carry the request's id in the command
  records themselves, which both engines read; that is a change of file format and belongs
  with the MCP server's work on commands.
- On Windows and Mac a supervisor killed in the middle of starting a program can start it
  twice; on Linux a tiny window remains between checking a process and signalling it.
  Kept: needs Windows and a Mac to build and test.
- The Mac code has never been built. Kept: no Mac here.
- The first command after a supervisor start is planned "cold" (a little slower, inside the
  promise). Kept: speed, not a fault.
- Nothing restarts the supervisor itself yet (the service), and nothing installs it. Kept:
  Plan 4's features.

*The engines and the output*

- The estimator that keeps the card on the clock: one way of spotting a clock step instead
  of three, and ramping the correction (your decision 4). Kept until real cards have been
  measured. With it: whether `clock-drift` comes and goes for a card that truly cannot be
  held, which needs such a card (or a traced model of one) to settle.
- A Stop is forgotten if someone deletes the station's `state` folder while it runs. Kept:
  deleting that folder also deletes the logs in use, the record and the alarms; rewriting
  one file of it would not make that safe. Listed under Known limits.
- Two library programs run at once on one station (a manual scan beside the supervisor's)
  can replace a converted file an engine has open. Kept: needs a lock between the two
  programs that works on all three systems; not done in this round.
- `import-playlist` times its log from the PC clock, which can be a few seconds off the
  programme while a clock step is being caught up. Kept: by design it has no other clock.
- The station's `state` folder must be on a local disk (documented; nothing checks it).
  Kept: no check tells a network disk from a local one on all three systems.
- Test gaps: a converted file cut short on disk, a few error paths of the converter, the
  estimator's tests on more than one random seed. Kept.
- Tidying: long source files, an old way of opening the control file, a rule explained in
  three places. Kept: tidying, at the start of Plan 4.

*The control side and the page*

- Windows: the installer must make the token file readable by the station's user only; and
  where the token lives. Kept: the installer's.
- Reading a whole day's planned log, or a day of what aired, has no overall time limit.
  Kept: the number of connections served at once is already capped, so this is bounded.
- The three access levels, "no LLM can stop a station", TLS, and an on-air confirmation come
  with the MCP server, as planned.
- Old published logs, skips and stops are never pruned from their lists. Kept: both engines
  read these lists and must see the same thing at the same block, so pruning needs its own
  rule and its own sweep; the lists grow by a line per log or command.
- The page is untested in Firefox, Safari and Edge, by keyboard only, and with a screen
  reader.

## Open decisions for you

1. **Should Stop be disabled while the status page is not connected?** Today it stays usable,
   with a warning in its confirmation, because an operator may need Stop exactly when
   something is wrong.
2. *(Settled on 2026-12-11, evening: a log with no fixed-time item no longer needs refusing
   or warning about. It is read as if its first item had a fixed time, so its day starts
   on time and nothing jumps. What you may still want to decide is whether the hard cut this
   gives at each such day's first item is the sound you want; a log that sets its own
   fixed-time items is not touched.)*
3. *(Settled by the final review: the planner keeps the part of the log on air across
   midnight UTC.)*
4. **The drift-measuring code's complexity.** The card-clock estimator has three overlapping
   ways of spotting a clock step; one search over its whole 2-minute window would be
   simpler. The reviewers judged it correct and safely bounded (whatever it works out, the
   correction can never exceed 0.5 % and a 5 s error always ends in a jump), but harder to
   maintain than it needs to be. Their advice: leave it until real cards have been measured,
   then simplify with every existing test as the gate. Carried to Plan 4 unless you say
   otherwise.
5. **Licence and code hosting.** Open or closed source is still undecided. Every dependency
   is permissive (MIT, Apache-2.0, BSD, MPL-2.0); the list is in
   `docs/engine/dependency-licences.md`.
6. *(Settled: the false `clock-drift` warning is fixed.)*
7. *(Settled on 2026-12-11, evening, as you asked: the fallback now lets go as soon as real
   audio is back. The cost named before, a file of short sounds in a long silence going to
   and fro, was designed out: each return to the fallback makes the next hand-back wait
   longer, so such a file goes back once and then stays on the fallback.)*
8. **How long to keep the record of what aired.** The day files are never deleted. They are
   small (one line per item played), but they are the legal record, so the default is to
   keep everything until you say otherwise.

## What to run next

1. The final review is done and its fixes are in. Build and hand over the Windows package:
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
  - `station-run-null-default-20261211T160310Z.json`: this run (after both rounds of
    fixes), with its console output beside it;
  - `…145638Z.json`: the second run, after the first round of fixes;
  - `…125428Z.json`: the first proof run, before those fixes;
  - `…121630Z.json`: the earlier 12-minute run under the looser harness;
  - `…121144Z.json`: the 3-minute debug run.
- **Windows package script:** `scripts/package-windows.sh`.
- **Where this plan changed the design:** the spec's "Where the station runtime build changed
  this design" (`docs/superpowers/specs/2026-12-03-aired-design.md`).
- **The three final reviews and the fix report** (for whoever continues the work):
  `.superpowers/sdd/2026-12-10-aired-station-runtime/final-review-A.md`, `-B.md`, `-C.md` and
  `final-fix-report.md`.
