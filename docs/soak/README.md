# The soak: `aired-bakeoff soak`

The long run: generated stations played by the real supervisor for `--hours` (72 by default),
with a fault or a command every 3 to 7 minutes, drawn from `--seed` (the same seed gives the
same timetable). Code: `crates/aired-bakeoff/src/cmd/soak/`.

```
aired-bakeoff soak --hours 72 --stations 4 --seed N --backend B [--device D]
    [--real-card-stations 1] [--allow-clock-steps] [--allow-disk-fill <folder>]
    [--disk-fill-max-gib 2] [--resume]
```

## What it never does to the computer it runs on

The soak runs beside other software, and on rvc-125 (the build server) beside live services.
These limits are in the code and tested (`cmd/soak/faults.rs`):

- **Disk full.** A disk-full fault counts as **done only if the library reported a full
  disk** (its status counted a file refused for lack of room, or the `disk-low` alarm was
  raised). Otherwise it is recorded as skipped: "disk full not reached (cap leaves 20 GiB
  free)". The fault is made in one of two ways:
  - **The library's test flag (preferred).** When `aired-library watch --help` lists
    `--test-pretend-disk-full-file <path>`, each station's settings pass it through
    `library_test_args`, but only if `aired-station --check` accepts that field. The fault
    makes the file for its length, then removes it. While the file is there, the library
    behaves as if its disk were full. It also drops a new audio file in, for the library to
    refuse. If the library does not report a full disk, the fault **fails**.
  - **A ballast file.** Only with `--allow-disk-fill <folder>`, and refused on rvc-125. The
    folder must be on the same disk as the results folder. The fault writes one ballast file,
    **`aired-soak-ballast.bin`**, in the run folder. It writes at most `--disk-fill-max-gib`
    (2 GiB by default), and **never leaves less than 20 GiB free** on that disk, so it cannot
    reach the library's 2 GB floor. It removes the file when the fault ends and when the run
    ends. If the run itself was killed, the next start removes any `aired-soak-ballast.bin`
    left in a run folder of the results folder, but only once no Aired program is running.
    To remove one by hand, delete that file.
- **CPU and disk load.** At most 4 busy threads, at the lowest priority (nice 19 on Linux,
  lowest on Windows), and a 64 MB disk-load file. `AIRED_LOAD_CPU_THREADS` and
  `AIRED_LOAD_DISK_MB` can raise these on a test PC. On rvc-125 they can only lower them;
  asking for more is refused at the start.
- **The clock.** By default only the outputs' test clock files move; the computer's clock is
  untouched. A computer has one clock, so every station's file moves together, and the sum
  of the steps never leaves ±8 s. With `--allow-clock-steps` the real clock is stepped
  instead. That needs administrator rights and time-sync switched off: test PCs only, and it
  is refused on rvc-125. The clock is put back at the end of the run, also after an error or
  Ctrl-C, before anything that can wait. While it is off, its offset in milliseconds is kept
  in **`<results>/soak-clock-offset.txt`** (removed once the clock is right). Only a hard
  kill of the harness can leave the clock off. Then that file is left behind, and the next
  start prints it and says what to do: set the clock right, then delete the file. Until then
  a run with `--allow-clock-steps` is refused.
- **Processes.** It signals only Aired programs its own supervisors started. Those are known
  by pid and start time, a pair that a clock step cannot change. It refuses to start while
  any Aired program is running.

`--test-time-scale K` (hidden) is for rehearsing the harness only. It makes the timetable K
times faster but not the faults themselves, so faults can overlap. At full speed they never
do.

## The hourly checks and the results file

Each hour of the run is judged about 75 s after it ends, on a thread of its own, so a
reference render never holds up a fault's follow-up. The judgement is written at once to
**`<results>/soak-<host>-<start>.jsonl`**, one JSON line each:

- `start`: the arguments, the start time and the run folder;
- `playing`: when every station first played;
- `step`: each fault, follow-up and log handed in, as it happens;
- `verdict`: a disk-full fault's result once it has ended;
- `hour`: each hour's twelve checks per station, with the output faults' time off air;
- `resumed` and `stopped`;
- `end`: the summary.

The twelve checks are in `cmd/soak/checks.rs`, in the plan's order. Each has a passing and a
failing hand-made hour in its tests. A check is `pass`, `fail` or `not_judged`, always with
the reason. A `not_judged` whose reason starts "nothing to judge:" had nothing of its kind
that hour (no output fault, no command, no hard item, no assistant request; check 11 before
the last hour). Any other `not_judged` means it could not be judged.

The run's verdict, in the summary and the `end` line:

- **FAIL**: a check failed in some hour.
- **INCOMPLETE**: nothing failed, but some hour of some station was not judged whole: the
  harness was away, the hour was never written, a station is missing from it, or a check
  could not be judged. The summary lists them. An incomplete run is never a pass, and the
  harness exits with a failure.
- **PASS**: every hour of every station was judged, and nothing failed.

The last minute before the run stops is never judged, because the stop cuts the rows still
playing.

**Two clocks.** The outputs stamp their taps with their own clock: real time plus the test
clock offset the clock-step faults set. The harness times its faults, its commands and the
hours in real time. Before a check compares the two, the harness's times are turned into
the outputs' clock with the offset in force then. The offset's whole history is in the
`clock-step` and `put-clock-back` steps. A run with `--allow-clock-steps` steps the
computer's own clock, which moves the harness too, so nothing is turned.

**The tap must be whole.** For every station and every hour, the tap must have records from
the hour's first 2 s to its last 2 s, with no stretch of more than 1 s without a record and
no jump in the block numbers. The only exceptions are the output's own restart or freeze and
a clock jump the output reported. A tap that is not whole, or a piece that could not be moved
aside or read, fails checks 1, 2, 5 and 6 for that hour: what is missing proves nothing.

**Check 8, alarms.** Each kind of fault says what the product must raise, from the alarm
table in `docs/engine/station.md`:

- An engine or output down for over 3 s, or frozen for 3 s or more: `engine-down:<a|b>` or
  `output-down:main`, raised and cleared.
- The supervisor held up for over 5 s: `supervisor-stalled`.
- A missing file: `file-missing:<item>`. A damaged one also raises `file-rejected:<path>`.
- A missing log: `no-log` while its hour plays, cleared after it.
- An invalid log: `log-invalid:<file>`, cleared when the log is deleted.
- A disk-full fault the library confirmed: `disk-low`, raised and cleared.
- A clock step over 5 s: `clock-jump`.
- Fallback or silence on the main output for over a second: `on-fallback`, raised and
  cleared. The silence watch's own switch raises `silence` instead.

An alarm of any severity that no fault explains fails the check. An expectation is judged in
the hour by the end of which it can be told (a missing log's `no-log` must clear after its
hour).

**Check 11, growth.** It is judged on the run's last hour against the second hour. Each
process's memory and open files may grow by up to 20 % plus 16 MB and 8 files. The slack is
there because small processes move by more than 20 % with no leak: an engine at 12 open files
has a few audio files open at times. A leak over 72 hours goes far beyond it.

- A process started since the second hour, for example by a fault, is compared from its own
  first hour with 10 samples.
- The folders may grow by up to 50 MB a day.
- Before the last hour, the figures are written in the check's reason for a person to read,
  and nothing is judged.

**`--resume`** carries on the newest unfinished results file in the results folder. It takes
the arguments, the run folder and the timetable from that file; no other argument is needed.

- Supervisor still running: if the harness was killed hard, its supervisor (named by the run
  folder) is stopped, and a new one adopts the stations, which play on.
- Clock: the clock offset is read back, so it is put back at the end.
- Steps: the earlier steps are reloaded. That includes held-back logs and edited songs, so
  later edits do not undo them.
- Missed time: the hours the harness was away for are written as not judged. So are the
  faults that fell in that time. The run's verdict is then at best INCOMPLETE.
- Put right first, each written as a step marked `"repair": true`:
  - a process the killed harness froze is continued, if it is still this run's;
  - a station it stopped is resumed;
  - an invalid log it dropped in is deleted;
  - a disk-full fault it never ended has its file removed and is judged.
- An hour whose judging was interrupted (Ctrl-C) is not written; `--resume` judges it again.
  Its taps are kept until it is. A piece is never moved over another: a second piece for the
  same hour is `h<hour>b.tap`.
- An hour that could not be written leaves a hole that `--resume` fills. A results file
  damaged in the middle is refused, and a new run must be started.

**What the run folder keeps.** `<results>/soak-<host>-<start>/` is kept after the run. It
holds the stations, the record of what aired, the alarms, the supervisor events and the taps.

- Each output's tap grows about 11.5 MB an hour. After each hour it is moved aside into
  `taps/<station>/h<hour>.tap`.
- Only the last 3 pieces per station are kept, plus copies of the pieces around failed hours
  and the start of the live tap after them (in `kept/`). These copies are capped at 512 MiB
  in all, counted on disk, so the cap holds across resumes.
- So the taps of a 72-hour, 4-station run take at most about 140 MB + 512 MB. With the record
  and the state (a few MB a day), the run folder stays under **1 GiB**. The generated audio
  and the library's converted copy are on top of that; the results say how big
  (`generated_audio_bytes`, `run_folder_bytes`).

Memory and open files are sampled every minute on Linux. On other systems that part of
check 11 is not judged (it says "processes not sampled on this system"), but the folder sizes
still are.
