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
failing hand-made hour in its tests. A check is `pass`, `fail` or `not_judged` (with the
reason, for example "no output fault this hour"). The run fails if any check fails in any
hour. The last minute before the run stops is never judged, because the stop cuts the rows
still playing.

**`--resume`** carries on the newest unfinished results file in the results folder. It takes
the arguments, the run folder and the timetable from that file; no other argument is needed.

- Supervisor still running: if the harness was killed hard, its supervisor (named by the run
  folder) is stopped, and a new one adopts the stations, which play on.
- Clock: the clock offset is read back, so it is put back at the end.
- Steps: the earlier steps are reloaded. That includes held-back logs and edited songs, so
  later edits do not undo them.
- Missed time: the hours the harness was away for are written as not judged. So are the
  faults that fell in that time.

**What the run folder keeps.** `<results>/soak-<host>-<start>/` is kept after the run. It
holds the stations, the record of what aired, the alarms, the supervisor events and the taps.

- Each output's tap grows about 11.5 MB an hour. After each hour it is moved aside into
  `taps/<station>/h<hour>.tap`.
- Only the last 3 pieces per station are kept, plus copies of the pieces around failed hours
  (in `kept/`) up to 512 MiB in all.
- So the taps of a 72-hour, 4-station run take at most about 140 MB + 512 MB. With the record
  and the state (a few MB a day), the run folder stays under **1 GiB**. The generated audio
  and the library's converted copy are on top of that; the results say how big
  (`generated_audio_bytes`, `run_folder_bytes`).

Memory and open files are sampled every minute on Linux. On other systems that part of
check 11 is not judged, but the folder sizes still are.
