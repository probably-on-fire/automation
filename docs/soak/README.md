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

- **Disk full.** Only with `--allow-disk-fill <folder>`, and refused on rvc-125. The folder
  must be on the same disk as the results folder. The fault writes one ballast file,
  **`aired-soak-ballast.bin`**, in the run folder (`<results>/run-<time>-<pid>/`). It writes
  at most `--disk-fill-max-gib` (2 GiB by default), and **never leaves less than 20 GiB
  free** on that disk. It removes the file when the fault ends and when the run ends. If the
  run itself was killed, the next start removes any `aired-soak-ballast.bin` it finds in
  `<results>/run-*/`. To remove one by hand, delete that file. Without the option, the
  disk-full fault is skipped, and the results say so.
- **CPU and disk load.** At most 4 busy threads, at the lowest priority (nice 19 on Linux,
  lowest on Windows), and a 64 MB disk-load file. `AIRED_LOAD_CPU_THREADS` and
  `AIRED_LOAD_DISK_MB` can raise these on a test PC. On rvc-125 they can only lower them;
  asking for more is refused at the start.
- **The clock.** By default only the outputs' test clock files move; the computer's clock is
  untouched. A computer has one clock, so every station's file moves together, and the sum
  of the steps never leaves ±8 s. With `--allow-clock-steps` the real clock is stepped
  instead. That needs administrator rights and time-sync switched off: test PCs only, and it
  is refused on rvc-125. The clock is put back at the end of the run, also after an error or
  Ctrl-C. Only a hard kill of the harness can leave it off; then set it by hand.
- **Processes.** It signals only Aired programs its own supervisors started. Those are known
  by pid and start time, a pair that a clock step cannot change. It refuses to start while
  any Aired program is running.

`--test-time-scale K` (hidden) is for rehearsing the harness only. It makes the timetable K
times faster but not the faults themselves, so faults can overlap. At full speed they never
do.
