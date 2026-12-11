# Running a station: `aired-station` and `aired.json`

`aired-station` is the supervisor: one per PC. It starts every process of each station,
starts again whatever dies, kills whatever hangs, and (in later steps) serves the control API.
It is **not in the audio path**: if it is killed, everything on air carries on exactly as it
was, and when it is started again it takes over the processes that are still running instead
of starting second copies.

Per station it runs:

| Process | What it does |
|---|---|
| `aired-output`, one per output | plays the programme on one sound device |
| `aired-engine --role a` and `--role b` | render the programme a little ahead of air |
| `aired-fallback` | loops the fallback audio, for when neither engine has audio |
| `aired-library watch` | keeps the library up to date and converts new audio |

The programs are looked for in the folder `aired-station` itself is in.

## The settings file

All settings are in one JSON file, usually called `aired.json`. Folder names in it may be
relative: they are taken from the folder the settings file is in.

### One station

```json
{
  "runtime_dir": "run",
  "stations": [
    {
      "id": "wxyz-fm",
      "dir": "stations/wxyz-fm",
      "outputs": [
        { "name": "main", "backend": "cpal", "device": "Speakers" }
      ]
    }
  ]
}
```

### Two stations, every field written out

```json
{
  "runtime_dir": "C:/Aired/run",
  "api": { "listen": "127.0.0.1", "port": 8787 },
  "crash_dumps": false,
  "stations": [
    {
      "id": "wxyz-fm",
      "dir": "C:/Aired/stations/wxyz-fm",
      "target_lufs": -18.0,
      "lookahead_blocks": 30,
      "silence_seconds": 20,
      "silence_dbfs": -60.0,
      "outputs": [
        {
          "name": "main",
          "backend": "portaudio",
          "host_api": "ASIO",
          "device": "Focusrite USB ASIO",
          "first_channel": 1,
          "period_frames": 256,
          "exclusive": false
        },
        {
          "name": "stream",
          "backend": "cpal",
          "device": "Line 1",
          "first_channel": 1,
          "period_frames": 512,
          "exclusive": false
        }
      ]
    },
    {
      "id": "kabc-am",
      "dir": "C:/Aired/stations/kabc-am",
      "outputs": [
        { "name": "main", "backend": "portaudio", "host_api": "ASIO", "device": "Focusrite USB ASIO", "first_channel": 3 }
      ]
    }
  ]
}
```

Both stations in the second example play on the same card: `wxyz-fm` on channels 1 and 2,
`kabc-am` on channels 3 and 4.

### Every field

A field that is left out takes the value shown as its default. A field that is not in this
list is an error (so a misspelt name is caught rather than ignored).

**Top level**

| Field | Default | Meaning |
|---|---|---|
| `runtime_dir` | (required) | A folder for the files the processes share while they run: the audio hand-over between them, their pid files, the supervisor's lock and the processes' own log files. It can be emptied whenever nothing is running. |
| `api.listen` | `"127.0.0.1"` | The address the control API listens on. `127.0.0.1` means only this PC can reach it. Any other address is refused at start (the supervisor runs on without the API) unless `api.allow_lan` is `true`. |
| `api.port` | `8787` | The control API's port. `0` takes any free port; the one taken is written to `<runtime dir>/api-port`. |
| `api.allow_lan` | `false` | `true` lets the API listen on an address other computers can reach: the PC's own network address (such as `192.168.1.5`), or `0.0.0.0` for every address it has. Anyone who has the token can then control the stations from the network, over plain HTTP: use it only on a network you trust. |
| `crash_dumps` | `false` | Leave crash dumps on in the output, engines and fallback player. Off, a crashed process is gone at once and restarted at once; on, the system may spend seconds writing a dump first. Turn it on only to collect a dump for a bug report. |
| `stations` | (required) | One to eight stations. |

**Each station**

| Field | Default | Meaning |
|---|---|---|
| `id` | (required) | The station's id: 1 to 32 lowercase letters, digits or `-`. The same id the station's logs carry. No two stations may share one. |
| `dir` | (required) | The station's folder (see "Folders" below). No two stations may share one, one may not be inside another, and none may be the runtime folder, inside it or contain it. |
| `target_lufs` | `-18.0` | How loud every file is made, in LUFS (between -70 and 0). |
| `lookahead_blocks` | `30` | How far ahead of air the engines keep audio ready, in 10 ms steps: 10 to 50 (0.1 to 0.5 s). More is safer on a busy PC; less makes commands take effect sooner: a command is heard within this plus 0.2 s (0.5 s at the default, 0.7 s at 50). |
| `silence_seconds` | `20` | How many seconds of silence on air raise the silence alarm and switch to the fallback audio (see "Alarms"). `0` turns the silence watch off. |
| `silence_dbfs` | `-60.0` | What counts as silence: everything quieter than this, in dBFS (0 or below). |
| `outputs` | (required) | At least one output. The **first is the main output**: what aired is taken from it. |

**Each output**

| Field | Default | Meaning |
|---|---|---|
| `name` | (required) | A name for the output, same rule as a station id; no two outputs of a station may share one. |
| `backend` | (required) | How the card is reached: `cpal` (the system's own sound: WASAPI on Windows, Core Audio on Mac, ALSA on Linux), `portaudio` (needed for ASIO), or `null` (no card; plays into nothing, for tests). |
| `host_api` | none | Which of the backend's systems to use, e.g. `"ASIO"` with `portaudio`. Left out, the backend's default. |
| `device` | (required) | The device's name. An exact match (ignoring case) wins; otherwise the first device whose name contains this. `aired-bakeoff devices` lists them. |
| `first_channel` | `1` | The card channel the left side goes to; the right side goes to the next one. Two outputs (of any stations) on the same backend, host API and device may not share a channel. |
| `period_frames` | `256` | How much audio the card takes at a time, in samples per channel (256 is 5.3 ms at 48 kHz). Larger is safer, smaller is quicker. |
| `exclusive` | `false` | Ask for the device to itself (WASAPI exclusive mode). |

Two more fields exist for the automated tests only and are never used on a station:
`test_args` on an output (extra arguments for that `aired-output`, such as `["--tap"]`, which
makes it record every block it played) and `test_unknown_repeat_ms` at the top level (how
often the `unknown` event is repeated; normally once a minute).

### Checking a settings file

```
aired-station --settings aired.json --check
```

reads the file, says in plain words what it will run (and warns about a station folder that
does not exist), or names the field that is wrong, and exits without starting anything. A
mistake names the field, for example
`stations[0].lookahead_blocks: must be between 10 and 50 (blocks of 10 ms); it is 9`.

Folder names are made absolute and tidied (`.` and `..` worked out, links followed when the
folder exists) before they are compared, so `run` and `./x/../run` are the same folder.

A change to the settings takes effect the next time the supervisor starts.

## Folders

```
<station dir>/audio/            what the station drops in (any supported format)
<station dir>/store/            Aired's converted copies
<station dir>/logs/             logs as dropped in by a person or a scheduler
<station dir>/fallback/         the fallback audio (0001.wav, 0002.wav, ...)
<station dir>/library.sqlite    the library index
<station dir>/state/            what the engines read and write: published logs, skips,
                                crashes, deliberate kills (kills.jsonl), status records;
                                the alarm history (alarms.jsonl) and the active alarms'
                                counts (alarms-active.json); the library watcher's
                                last pass (library-status.json); every command
                                received, carried out or refused (audit.jsonl)

<runtime dir>/aired-station.lock          held by the running supervisor; holds its pid
<runtime dir>/api-token                   the control API's token (made at the first start)
<runtime dir>/api-port                    the port the control API listens on (each start)
<runtime dir>/logs/<station>-<process>.log each process's own messages (appended; over 8 MB
                                          when the process is started, it is first moved
                                          to <name>.log.1, replacing the one before)
<runtime dir>/<station>/                  the audio hand-over: rings (engine-a.ring, ...),
                                          each output's control file and events
<runtime dir>/<station>/fallback.pid      the fallback player's pid (while it runs)
<runtime dir>/<station>/library.pid       the library watcher's pid (while it runs)
<runtime dir>/<station>/<process>.child   the supervisor's record of each process it
                                          started: pid, the system's start time for that
                                          pid, when (removed when the process has gone)
<runtime dir>/<station>/<process>.spawning written just before a process is started and
                                          removed once its .child record is in place
```

`<process>` is `output-<name>`, `engine-a`, `engine-b`, `fallback` or `library`.

## Starting and stopping

```
aired-station --settings aired.json
```

starts every station and keeps running until it is stopped. Only one supervisor can run per
runtime folder: a second one says another is already running and exits. (If a supervisor
crashed, its lock frees itself; the next one starts normally.)

**Stopping.** Ctrl-C in its window (or SIGTERM / closing the terminal on Mac and Linux, or
Ctrl-Break / closing the console on Windows) stops every process of every station cleanly,
outputs first, then exits. A Ctrl-C reaches only the supervisor, never the stations'
processes directly.

**Restarting the supervisor without a break on air.** A supervisor started with
`--leave-running` exits *without* stopping anything when it is stopped. Killing the
supervisor outright has the same effect. Either way, the next `aired-station` adopts every
process that is still running and healthy, and starts only what is missing.

## What the supervisor does while running

- **A process that dies is started again**: after 100 ms the first time, and if it keeps
  dying, after 250 ms, 500 ms, 1 s, 2 s, 5 s and then every 10 s (counting deaths over the
  last minute). Its third death within a minute is reported as a crash loop.
- **A process that hangs is killed and started again.** The output, the engines and the
  fallback player each keep a heartbeat; one that has not moved for 5 seconds is a hang. A
  process just started gets time to start first (15 s for an output, 10 s for an engine or
  the fallback player). One exception: an output that is still playing (its position in the
  programme keeps moving) while its heartbeat stands still is left alone for 60 seconds, not
  5. Its heartbeat is written by the part of it that also writes its files, so a disk that
  stalls for a few seconds stops the heartbeat while the sound goes on undisturbed; killing
  it then would be a certain break on air, and its replacement would wait on the same disk.
  The `output-down` alarm is raised meanwhile (its heartbeat is over 2 s old), and for
  that time the silence watch does not act for this output (it judges an output only while
  its heartbeat is fresh); the output itself still goes to engine B or the fallback when
  engine A has nothing. The library is never killed for a hang: converting a long file can
  take a while. An engine killed for a hang counts as a crash against the file it was
  playing (twice on the same file and that file is skipped); every other stop of an engine
  by the supervisor is recorded as deliberate and never counts.
- **Adopting: never a second copy.** Right after starting a process the supervisor writes its
  child record (`<process>.child`: the pid and the start time the system gives that pid).
  When a supervisor starts, for each process it would start it reads the child record. A
  process is *ours* only if that pid is alive, is the right program (by name) **and** the
  system's start time for it is the one recorded: a pid number reused by some other program
  never matches. Ours is adopted whatever its heartbeat says: if the heartbeat moved in the
  last 2 seconds it counts as running; if not, it gets the starting grace (15 s for an output,
  10 s for an engine or the fallback player) and is then killed for a hang like any other. A
  new process is started only when no process of ours is alive.
- **A process it cannot vouch for is left alone, if it shows it belongs here.** If there is no
  child record (or it does not match), the supervisor looks at the pid the process published
  (the output's control file, the engine's status record, the fallback player's ring, the
  library's pid file). That pid counts only with evidence that it is *this* station's process
  of *this* kind: it is alive, is the right program, and either its command line names this
  runtime folder, this station and this output or engine role (Linux; on Mac and Windows the
  command line is not read), or the record naming it has a heartbeat from the last 2 seconds.
  Such a process is never adopted, signalled or killed (the supervisor cannot know it is the
  process it once started). It is reported as an `unknown` event, again every minute while it
  lasts, and no second copy is started. It is looked at every second: once it has gone, or has
  shown no evidence for 5 seconds, the supervisor starts the process as usual. Stop such a
  process by hand if it is stuck. A published pid *without* that evidence is ignored: a
  status record left in a station folder from before a reboot may name a pid that now belongs
  to another station's engine, and that never holds this station up.
- **"Cannot tell" is not "gone", and it is not "ours" either.** The system can refuse to let
  the supervisor look at a process (on Windows, opening it fails with access denied or a
  passing error; on Linux its `/proc` entries cannot be read). Only the system's plain "no
  such process" (or a start time that differs from the recorded one) means gone, on every
  system. A process that cannot be looked at is judged by what it **publishes**: a process
  of this station writes a heartbeat (its control file, status record or ring) every
  moment, and the supervisor can read those files even when it may not open the process.
  - While the record of its kind names that pid with a heartbeat under 2 s old (for the
    library, which has none: its pid file names it and its last pass ended within 5
    minutes), it is alive and this station's: it is kept, reported as `unknown`, waited for
    however long that lasts, adopted as soon as it can be looked at and is ours, and no
    second copy is started beside it.
  - With no such sign of life for 5 seconds, the pid is taken for some other program's: a
    child record left from before a power cut, whose number the system has since given to
    a process this supervisor may not look at. The record is dropped and the process is
    started. So a stale record delays a start by about 5 seconds and never keeps a station
    off the air. (The price: a process of ours that both cannot be looked at and has
    stopped writing its heartbeat, that is, is hung, gets a second copy started beside it.
    It was not playing or rendering usefully in that state.)
  A process that was adopted, hangs, and then cannot be confirmed is not killed and is
  **not** counted dead: the `hung-not-killed` alarm says a person must look, and tells them
  to check what the process is first. (One decision function for every system, tested on
  Linux; the Windows part only turns error codes into "gone / alive / cannot tell".)
- **A start in progress is waited for.** Just before starting a process the supervisor writes
  `<process>.spawning`, and removes it once the child record is in place. A supervisor that
  finds such a marker less than 30 seconds old and no child record (its predecessor died in
  the middle of a start) waits until the marker is 30 seconds old for that process to show
  itself as above (then `unknown`), and otherwise starts it. An older marker is removed.
- **A record that cannot be written is reported** (`record_failed`, with the error); the
  process is supervised as usual, but a later supervisor could not adopt it.
- **Every signal is checked.** Before the supervisor stops or kills any process it did not
  start itself in this run, it checks again, immediately before, that the pid is alive, is
  the right program and has the recorded start time.
- **Reading, never writing, what is on air.** The supervisor watches heartbeats by reading
  the processes' shared files (control files, rings, status records) read-only; it never
  creates, clears or changes them, and no look at them waits. It keeps them open and opens
  them again when a process has replaced its file.
- **A fault inside the supervisor does not end it.** If one look at a station's processes, or
  carrying out one command, fails inside the supervisor (a programming error), that look or
  command is given up, the `supervisor-error` alarm is raised and the supervisor carries on.
- **The event lines never hold it up.** They are written by a thread of their own from a
  queue of 1,024 lines. If whatever reads the supervisor's output stops reading (on Windows,
  one click in the console window selects text and holds every write until Enter or Esc is
  pressed), the supervisor goes on watching and taking commands; lines that do not fit in
  the queue are dropped, and once the output is read again one line says how many
  (`{"event":"events_dropped","count":N}`). The alarms, the audit and the record of what
  aired are files and lose nothing.
- **A frozen PC is not a hang.** If the supervisor itself was held up for over a second (the
  PC slept, or was frozen), it times every heartbeat afresh from that moment and moves every
  hang check (and what was left of a start-up grace) on by the time it lost, rather than
  killing processes that were held up along with it. It reports this as a `watch_gap` event
  (with `ms` and `gaps_in_last_minute`), at most once a minute, and once more for the third
  such gap within a minute, which also raises `supervisor-stalled`: a supervisor that is
  slow all the time judges no hang, and must say so.
- **"Cannot tell" is never "gone".** Whether a process taken over from an earlier
  supervisor is still the one recorded is asked of the operating system. If that cannot be
  read at some moment (out of file handles or memory), the process is taken to be still
  there: no second copy is started beside it, and it is not signalled. Likewise an engine
  whose status record the supervisor itself could not open is not taken for hung, and a hung
  process is counted dead only once its kill was sent or it is known gone.
- **A kill it cannot mark as its own is not made.** Before it kills an engine on purpose (to
  make it render a late command) it writes that to `kills.jsonl`, so the kill does not count
  as a crash of the item on air. If that cannot be written (a full disk), the kill is not
  made and is tried again until the restart gives up after 30 s (`late-command`). A station
  being stopped is stopped all the same.
- **Nothing it does is in the audio path.** Its children write their messages to files, not
  to the supervisor; they are in a session (Mac, Linux) or process group (Windows) of their
  own; nothing ties their life to the supervisor's.

The supervisor writes one JSON line per event to its standard output, for example
`{"event":"died","station":"wxyz-fm","kind":"engine-a","code":null,"wall_ms":...}`. Events:
`supervisor_started`, `adopted` and `started` (with the pid), `unknown` (with the pid),
`record_failed` (with the pid and `error`), `hang_kill_withheld` (a hung process that could not be killed; see the `hung-not-killed` alarm), `status_unreadable` (with `seconds`), `watch_gap` (with `ms` and `gaps_in_last_minute`, no `kind`), `panic` (a fault caught inside the supervisor: `thread`, `message`, `at`), `died` (with the exit code when it is known, and
an `error` when a program could not be started), `hang_killed`, `crash_loop`, `restarted`
(an engine killed on purpose for a late command), `late_command_gave_up` and `clock_moved_back` (no `kind`), `log_loaded` (a reload loaded a
log: with `date` and `fixed_start`, false when its first item has no fixed time; information only),
`supervisor_error` (with `error`: what failed inside the supervisor and was given up),
`events_dropped` (with `count`),
`api_started` (with `address` and `port`) or `api_refused` (with `error`),
`supervisor_stopped`; from the record of what aired: `aired_gap` (with `from_block` and
`to_block`), `aired_error` (with `error`, once until it works again), `aired_recovered` (it
works again), `aired_missing` (with `item_id` and `title`: an item left out because its file
was missing) and `aired_panic` (with `error`). Alarms are not printed: see "Alarms".

### Logs dropped in the log folder

A log saved as `<station dir>/logs/<YYYY-MM-DD>.json` (by a person or a scheduler) is
loaded by itself: once the file has stayed the same size and time for 5 seconds (so a file
still being copied is never read half-way), the supervisor reads it and checks that it is a
valid log, that it is this station's (its `station` is the station's id) and that its date is
the one in the file name. A valid log is published for the engines, taking effect 2 s after
everything they may already have prepared (the furthest playhead of the station's outputs
that are playing, read once the file has been read and checked, plus the look-ahead, plus
200 blocks; several files dropped at once each get their own); a log that is exactly the
newest version already published for its date changes nothing, unless that version's file
was lost or damaged (a power cut at the wrong moment): then the log is published again as
a new version, so saving the file again, or pressing Reload, repairs it. As with any reload, the new
log is on air at once where it leaves everything that has played and is playing as it was;
where it does not, what is on air plays on as it was to its end or to the new log's next
fixed-time item, and the `log-edit-waits` alarm says until when (see `log-format.md`,
"An edit that waits"). A file that is not valid raises the `log-invalid`
alarm, once (again only if the file changes), and is not loaded; a file larger than 20 MB is
not even read ("too large to be a log").

**A log with no fixed-time item.** A log none of whose items is `"timing": "hard"` is read
as if its first item were: the day starts at that item's time, and whatever of the day
before is still playing is closed there with the usual fade. No alarm is raised for it (the
alarms `log-first-item-not-hard:<date>` and `log-no-fixed-time` no longer exist: such a
station used to jump at every UTC midnight, and no longer does; see `log-format.md`).

Deleting or renaming a bad file clears its alarm
(a renamed file is a new file, checked once it has settled). A folder that cannot be read
for a moment changes nothing (it is read again a second later). The supervisor only reads
the files in `logs/`: it never changes, moves or deletes them.

Every file in `logs/` is checked again each time the supervisor starts: one identical to the
newest version published for its date changes nothing, but any other is published as a new
version. So an older file still in the folder can replace a newer log of the same date that
was published another way (from the status page, say) at the next supervisor start: remove
a file from `logs/` once it has been superseded.

### Alarms

Each station has its own alarms: something that is wrong now, said in plain words for the
station's staff ("The station is playing its fallback audio because both engines
stopped."). Each has a key (a stable identifier; the text may change) and a severity. An
alarm is raised once: while it is active, the same problem happening again only counts it.
The count is of times it happened, not of times it was seen: a condition that lasts (an
output down, a full disk) counts once however long it lasts, and two engines reporting the
same thing count once. Every raise and every clear is one line in
`<station dir>/state/alarms.jsonl`:

```text
{"time":"2026-12-11T10:00:00Z","event":"raised","key":"on-fallback","station":"wxyz-fm","severity":"critical","text":"..."}
{"time":"2026-12-11T10:00:04Z","event":"cleared","key":"on-fallback","station":"wxyz-fm","count":1}
```

The file is moved to `alarms.jsonl.1` at 10 MB (replacing the previous `.1`). Alarms clear
themselves: when the problem is gone, or after the time given below. A supervisor that
starts clears every alarm its predecessor left active (`"reason":"supervisor restarted"`,
with the count the alarm had: the active alarms' counts are kept in
`state/alarms-active.json`) and raises again whatever is still wrong, so no alarm is ever
stuck. The status page (a later step) shows the active ones. The history is written by the
supervisor's slow watcher, about once a second, never by the part that keeps the silence
switch: a slow disk can delay the history, never the switch. That part reads no file at
all (another thread reads the stop list, the engines' status and the events files, and
opens the outputs' control files again when they are replaced), so a slow or hung disk can
delay alarms, never the switch.

| Key | Severity | Raised when | Cleared when |
|---|---|---|---|
| `no-log` | critical | an engine reports there is no log for the moment it plays | an item starts |
| `on-fallback` | critical | the main output plays the fallback (or silence) for over 1 s, not counting the fallback the silence watch forced, nor the first 15 s after the station starts | it plays an engine again for 2 s |
| `silence` | critical | the silence watch switched the station to its fallback (below); if no output's control file could be opened the text says the fallback could NOT be switched in | the engines' programme is back (a tenth of a second of sound in a row, with no silence prepared after it), the station is stopped, the main output is no longer seen playing, or the engines' level cannot be read for 10 s |
| `output-down:<name>` | critical for the main output, else warning | an output is not running (its heartbeat is older than 2 s), or it is running but not playing: its position in the programme has not moved for 3 s (it cannot open its sound device, or lost it; the text says which, with the output's own reason when it gave one). Not in the first 15 s. Judged by the position itself, so it holds after a supervisor restart too | it runs and plays again |
| `engine-down:<a\|b>` | warning | an engine's heartbeat is older than 2 s (not in the first 15 s) | it runs again |
| `crash-loop:<process>` | critical | a process died for the third time within a minute | a minute without a death |
| `unknown-process:<process>` | critical | a copy of a process runs that this supervisor cannot vouch for, or the process its own record names cannot be looked at (the system refused, or its details could not be read) and still shows signs of life as this station's, so nothing is started in its place (see "Adopting"). The text never asks for a process to be ended by its number: it may not be Aired's | that process is started or adopted |
| `hung-not-killed:<process>` | critical | a process has stopped answering (its heartbeat is stale) and the supervisor cannot kill it: it cannot confirm the process is the one it started, or the kill failed. It is not counted dead and nothing is started beside it | 150 s after the last time this was seen (it is said again every minute while it lasts) |
| `status-unreadable:<process>` | warning | a process runs but what it writes about itself (its heartbeat) has not been readable for a minute, so a hang would not be noticed | 150 s after the last time this was seen |
| `store-away` | critical | the folder of converted audio (`store/`) holds none of the files the library knows (its disk or share is not there); nothing new is converted meanwhile. Raised whether or not a new file is waiting. The text gives the way out when the disk was replaced for good: stop the station, delete its `library.sqlite`, start it again (everything is converted afresh). A library of fewer than ten converted files is never judged "away" | the next pass of the library that finds it back |
| `log-edit-waits` | warning | a log was handed in that is not on air from its first moment and changes something before the moment it takes over (it changes what has played or is playing, or see `log-format.md`, "An edit that waits"); the text gives the time the changed log takes over | that time comes, or a newer log is handed in that is on air at once |
| `item-skipped:<id>` | warning | the engines decided to skip an item (its file made them crash twice) | an hour later |
| `file-rejected:<path>` | warning | the library cannot use a file in `audio/` (the reason is in the text; at most the 200 newest; a file not converted for lack of room is `disk-low` instead) | the file is taken in, or removed (an index that cannot be read keeps it) |
| `file-missing:<id>` | warning | an item's file is not in the library (a fill file stood in, the item was left out), or the library's converted copy of it is missing or cannot be read (the fallback played; the library converts it again within the hour) | an hour later |
| `file-failed:<id>` | warning | the library's converted copy of an item's file could not be read to its end; the fallback played for the rest of the item | an hour later |
| `log-runs-out` | warning | something is scheduled now, and nothing at all from a moment less than 30 minutes away (the log simply ends and no later log is in); the text gives the time | the schedule goes on again (a log for the time after it is loaded) |
| `log-unreadable:<date>` | critical | the engines cannot read a published version of that date's log (lost or damaged); the version before it plays | that date's log is loaded again (Reload, or save its file again), or an hour later |
| `state-unreadable:<list>` | critical | an engine cannot read the list of loaded logs, of skips or of stops; it plays by the one it read before, so a new log, a skip or a stop may not be heard | an hour later |
| `render-error` | warning | the engines could not look audio up in the library index; the fallback plays for those moments | an hour later |
| `watch-stalled` | warning | the supervisor's file reader has delivered nothing for 10 s (a slow or failing disk): alarms may be late, and the silence watch does not switch to the fallback meanwhile | it reads again |
| `log-invalid:<file>` | warning | a log in `logs/` is not valid, not this station's, not the date of its name, or over 20 MB | a valid one of that name is loaded, or the file is deleted or renamed |
| `disk-low` | critical | the disk of the station's audio store has under 2 GB free, or the library could not convert a file for lack of room | over 3 GB free (however many failed reads came between) |
| `disk-unreadable` | warning | the free space of the store's disk cannot be read (so a full disk would not be noticed) | it can be read again |
| `clock-jump` | warning | an output jumped because the computer's clock changed by more than 5 s | an hour later |
| `clock-drift:<name>` | warning | an output's sound card needs the largest correction allowed (0.5 %) for a minute without getting closer to the clock. (An output catching up after the computer's clock was stepped also runs at 0.5 % for a while, but gets 0.3 s closer every minute: that is not this alarm.) | the correction is below it |
| `late-state` | warning | a change (log, skip, stop or resume) arrived after the engines had prepared that moment | an hour later |
| `library-held-removals` | warning | many audio files vanished at once (or the audio folder is missing) and the library holds their removal back | the next pass without it |
| `record-held` | warning | the record of what aired cannot be written (the reason is in the text) | it works again |
| `record-gap` | warning | the record of what aired had to leave a gap (it was too far behind, or the computer's clock was set back behind what was already recorded) | a day later |
| `record-failed:<process>` | warning | the supervisor could not write a process's child record | that process is next started with one |
| `supervisor-stalled` | warning | the supervisor itself was held up for over 5 s, or for over a second three times within a minute (slow all the time: while that lasts it cannot tell a hung program from one it was slow to look at, so hung programs are not restarted) | 10 minutes later |
| `clock-moved-back` | warning | a command found the computer's clock had moved back more than 2 s; commands sent just before it moved may take effect later than ones sent after it | an hour later |
| `late-command` | warning | a command came too late for what the engines had rendered, and they could not be restarted safely within 30 s (see *The control API*) | 30 minutes later |
| `supervisor-error` | critical | a part of the supervisor (the record of what aired, a watcher, a look at the processes, a command) failed and was restarted or given up | an hour later |

Where the alarms come from: the station's processes as the supervisor sees them; each
output's and engine's events file (`<runtime dir>/<station>/output-<name>.events.jsonl`,
`<station dir>/state/engine-<a|b>.events.jsonl`), read as it grows (a supervisor that starts
reads only their last minute); the outputs' control files (levels, heartbeat, clock); the
library index (read-only; only the files whose newest row is rejected, at most 200 at a
time) and `state/library-status.json`, which `aired-library watch`
rewrites after every pass (`{"held_removals":N,"disk_full":N,"store_away":N,"store_is_away":bool,"last_pass_wall_ms":N}`); and the
free space of the store's disk, every 10 s.

**The silence watch.** About ten times a second the supervisor reads the main output's level
and source. When the loudest peak of every second has been below `silence_dbfs` for
`silence_seconds` while the output plays an engine, it switches every output of the station
to the fallback audio and raises `silence`. **It lets the fallback go only when the
programme has demonstrably come back.** While the fallback plays, it reads the audio the
engines prepare (engine A's, or B's when A is not running) block by block, ahead of the air
(the engines keep `lookahead_blocks` ready, 0.3 s by default). It switches back, and clears
the alarm, when they have at least a tenth of a second of sound in a row (10 blocks above
`silence_dbfs`), with no silent block prepared after it, and the first of those blocks is
about to reach the air: the fallback is gone as the real audio starts (it may end up to a
tenth of a second before it), so the next item plays whole and is recorded as aired. A
single loud block, a click, or any sound whose end the engines have already prepared never
switches back: the fallback simply plays through it. (With `lookahead_blocks` at its
smallest, 10, the engines have less prepared than that, and the switch back comes up to a
tenth of a second after the sound starts instead.)

A sound longer than the look-ahead can still be a stray one in a silent stretch; nothing can
tell it from the programme when it starts. So for 10 s after switching back the watch goes
by the engines' own level at the playhead (not the output's last second, which still holds
the fallback), and silence switches to the fallback again after as long as the programme
had played since the switch back: at least 0.5 s, at most 2 s, never `silence_seconds`. A
stray sound of under half a second therefore costs about half a second of dead air after
it, not three seconds. (The price: a programme that pauses for more than half a second
within its first two seconds back is covered by the fallback until it sounds again.) Each
such return makes the next switch back wait for a longer run of sound (0.25 s, then 0.5 s,
1 s, 2 s at most), so a file of sounds in a long silence does not make the station go
to and fro. If the fallback itself has nothing to play, the alarm's text says so. A stopped
station is silent on purpose: a stop suspends the watch (and switches back at once). The
list of stops is read from disk by another part of the supervisor once a second; the watch
begins a switch only while that list was checked in the last 3 seconds. On a disk too slow
for that (a Stop may have been written that has not been read yet) the silence is still
counted but nothing is switched, the `watch-stalled` alarm says the watch is blind, and the
switch is made at once when the list can be read again and the station is not stopped. A
switch already in place is not ended by this. The
main output is judged only while it is seen playing: its heartbeat under 1 s old and its
playhead moving. An output that stopped or lost its sound device keeps its last level in its
control file; that is never taken for silence, the count starts again, and a switch in
place ends at once (the `output-down` alarm says what is wrong). While switched, if the
engines' own level cannot be read for 10 s the watch switches back and counts again from
there. The switch is a lease the supervisor renews every second; if the supervisor stops or
dies, it runs out by itself within 5 s and the station plays the engines again. A
supervisor that starts while a lease is still in force keeps it (and the `silence` alarm),
so a restart does not put a silent programme back on air for another `silence_seconds`; it
keeps it while the output's heartbeat is fresh and, from half a second after the start, its
playhead is seen moving.

### What aired

The supervisor keeps each station's record of what went to air in
`<station dir>/state/aired/<YYYY-MM-DD>.jsonl`, one file per log date, one JSON line per
item, for example:

```text
{"item_id":"0412","log_date":"2026-12-10","kind":"spot","title":"...","artist":null,
 "path":"spots/acme.wav","start":"2026-12-10T14:12:30Z","end":"2026-12-10T14:13:00Z",
 "start_block":179691195000,"end_block":179691198000,"played_as":"scheduled",
 "ended":"not_aired","on_air_ms":28800,"aired":false,"faults":["fallback 1200 ms"]}
```

- `start` / `end` (and the blocks): the part of the item scheduled to sound.
- `on_air_ms`: how much of that the main output (the first in `outputs`) took from an engine
  while the station was not stopped. Fallback, silence, a stop, and time the output was not
  running do not count. `aired` is true when some of it was on air and no more than 500 ms
  (or a tenth of the item, if that is less) is missing.
- `played_as`: `scheduled`, `fill`, or `stand_in` (with `for_item`: a missing item replaced
  by a fill file). Fill and stand-ins carry no `kind`, `title` or `artist`.
- `ended`: `complete`, `cut` (by a hard item or a skip after it started), `skipped` (before
  it started), `dropped` (for timing, or missing with nothing to stand in: the reason is in
  `faults`), `not_aired`.
- `faults`: `fallback N ms`, `silence N ms`, `stopped`, `output down N ms`, `no record N ms`
  (older than anything the output's events files still hold), `replayed N ms`
  (a clock stepped back played part of it twice; it counts once), `dropped: <reason>`.

A row is written a few seconds after its item ends, once, and never changed afterwards
(when saving the record's place fails after a row went into the file, as when another
program holds the file for a moment, the row is not written a second time). The record
claims nothing it cannot back. When the output is killed hard, the output that starts next
completes the dead one's record from what it left in its control file, up to a tenth of a
second before it stopped (what it had fetched in that last tenth may not have left the
sound card): at most about 0.1 s of what played just before the kill is not credited. (Until
an output starts again, or if the source changed in the dead output's last moments, up to
5 s is not credited: never more than was played.)
A cursor file that cannot be read is not taken for a first start: the record goes on from
the last row in the day files. A write of rows that fails part-way (a full disk) leaves none
of them behind, so none is written twice.

If the computer's clock was ahead and is set back (a wrong clock at start-up, a clock set
by hand), the rows for the time in between were written while it was ahead, mostly as not
aired, and what plays over that time again is **not recorded**: rows are never rewritten.
The record says so with one line `{"gap":true,"from_block":<now>,"to_block":<where the
record had got to>,"clock_moved_back":true,"reason":"the clock moved back: …"}` and the
`record-gap` alarm, and goes on when the clock passes that point. (Recording that time
properly needs a rule for replacing rows: Plan 4.) `state/aired/cursor.json` says how far the record is complete; a
supervisor that was not running fills in the time it was away when it starts again (from
the output's events file, which holds about two days). A record left more than 49 hours
behind restarts 48 hours back with a line `{"gap":true,"from_block":...,"to_block":...,
"reason":"no record kept"}`. A supervisor running for the first time starts the record at
that moment. While the station's library index, the list of published logs, the skip list,
the command file, or a log version in force cannot be read, the record waits (an
`aired_error` event says why) and catches up once it can: the engines may have read what
the supervisor cannot, so a record written without it could name the wrong items. A log
version that is corrupt, or whose file is not there at all, is passed over as the engines
pass it over (the version before it is used), with no wait. Rows written after a wait
reflect what could be read when it ended; that matches what played only when the failure
was the supervisor's alone. A wait never lasts for ever: once the record is more than 49
hours behind, it moves to 48 hours behind with a gap line (and an `aired_gap` event) as at
a start. If the wait goes on, that happens again an hour later, and so on: one gap line an
hour, each starting where the one before it ended, until the cause is gone; then rows go on
from the end of the last gap. The output's events are read all the while, so a rotation of
its events file during the wait loses nothing.

At each UTC midnight the dates whose logs the engines read move on by a day (from the day
before to two days after). What is on air does not change there, exactly as when a log is
reloaded: the newly read logs take over at once where they leave what is on air as it was
(nearly always), and otherwise when the part of the log on air ends or at the next
fixed-time item. An item on air over a UTC midnight has one row,
as anywhere else.

### Known limits

- **The switch back from the fallback asks for more than "a tenth of a second of sound".**
  The run of sound must be unbroken from the block about to reach the air up to the last
  block the engines have prepared. At the usual look-ahead (30) that is about 0.2 s of
  unbroken sound, at the largest (50) about 0.4 s, and after repeated returns to the
  fallback up to 2 s. "Unbroken" means no 10 ms block below `silence_dbfs` (−60 dBFS by
  default). A programme whose level drops below that very often (heavily gated or
  synthetic speech with digital silence between words) can therefore stay under the
  fallback longer than it should after a silence: the fallback plays over it; there is no
  dead air. Not measured on such material. With `lookahead_blocks` under about 20 the
  engines have too little prepared to see a short sound end: sounds of 0.1 to 0.2 s then do
  switch back, followed by about half a second of dead air; "a click never switches back"
  holds from about 20 up.
- **`log-edit-waits` is judged once, when the log is handed in**, by the running
  supervisor. It is not raised for a log handed in while no supervisor ran, nor when the
  supervisor could not open the library index at that moment, nor for versions that
  arrived while its status part was being restarted after a fault. A hand-in exactly at
  UTC midnight is compared across the change of dates read and could be reported as
  waiting when it only left the window. In all of these the engines still play by the
  rule; only the warning is missing (or, in the last case, spare).
- **`hung-not-killed` and `status-unreadable` clear by time only**: up to 150 s after the
  condition has ended.

- A log handed in too late for its own fixed-time item (it comes into force after that
  item's time, or within the 50 ms fade of a cut already being made for another one) cannot
  start that item on time: the stretch on air ends by itself and the new one is joined
  part-way. A new log is also joined part-way where it no longer has the fixed-time item the
  part on air was planned to end at. And some edits wait for the next fixed-time item
  instead of being heard where the log shows them (`log-edit-waits` says so each time):
  `log-format.md` lists the cases. Every other case is on time: a test sweeps 38 time zones (whole
  hours, the half-hour and 45-minute ones, and days on which the clocks change), eight
  shapes of log (with no fixed-time item, one a day, one an hour, a missing day, days that
  under-run) and six moments of handing in the next day's log (a day early, mid-day, a
  minute before midnight, inside the closing fade, at the item's own block, and too late).
- With two or more outputs on one station, an output that falls more than about a third of
  a second behind the others (its process was held up) has nothing to play until it is back
  in step: it now jumps back to the clock within about 3 seconds (a `clock_jump` event with
  `"reason":"silent_behind"`) instead of creeping back for minutes. Not yet tried on real
  sound cards.
- A second sign of life keeps a playing output from being killed for a stalled heartbeat
  (above), but only for 60 seconds: an output whose housekeeping is stuck for longer than
  that is restarted even though it plays.
- A published log version whose file is damaged and then repaired *by hand* (not by loading
  the log again) can leave the two engines on different versions until both have been
  restarted: an engine that found it damaged does not look at it again. Load the log again
  instead (Reload, or save its file again): that makes a new version both engines read.
- Rebuilding or replacing a station's `library.sqlite` while the station runs makes the record
  of earlier stretches read `dropped: missing` if the supervisor restarts before they are
  written (the files they were built from are no longer in the index as it was then).
  `aired-library scan --effective-ns` is a test-only option: never use it on a live station.

- On Windows, a station's processes share the supervisor's console. Closing that console
  window stops them too (they stop cleanly). Run the supervisor without a console window
  (as a service: the installer step) for a supervisor restart that never touches them.
- On Windows a polite stop (Ctrl-Break) is sent only to processes the supervisor started
  itself. A process it adopted is never sent a console event (it may share a console with
  something else): on stop it is checked to be ours and then stopped hard
  (TerminateProcess). On Mac and Linux an adopted process is asked to stop (SIGTERM) after
  the same check.
- A supervisor killed in the middle of a start leaves a spawning marker and no child record.
  On Linux the next one finds the new process by its command line; on Mac and Windows only
  by its heartbeat, so a process that has not written one within the 30 seconds (or a
  library, which has none) can be started a second time there.

## The control API

The supervisor answers HTTP on `api.listen`, `api.port` (127.0.0.1 port 8787 unless the
settings say otherwise), JSON in and out. It says `{"event":"api_started","address":"127.0.0.1","port":8787}`
when it listens, or `{"event":"api_refused","error":"…"}` when it does not (another program
holds the port, an address other computers can reach without `allow_lan`): the stations play
on either way. `GET /` is the status page (below).

**The token.** Every route but `/` needs the header `Authorization: Bearer <token>` (the word
`Bearer` in any case, then one or more spaces); the live status route also takes it as the
`token` query parameter (below), and no other route does. The token
is in `<runtime dir>/api-token`: 64 hex characters (32 random bytes), made at the first start
and kept. On Mac and Linux the file is readable by its user only (mode 0600), and a token
file found there that belongs to another user, or that others can read or write, is not
trusted: it is replaced by a new token. On Windows it
has the runtime folder's permissions: put the runtime folder where only the station's user
(and administrators) can read, such as under that user's profile or `C:\ProgramData\Aired`
with its permissions narrowed by the installer. Delete the file and restart the supervisor
for a new token. A wrong or missing token is answered 401; the token is never written to the
event lines, the audit or any answer. There is no CORS: a web page from elsewhere cannot use
the API from a browser.

**This PC's names only.** A request whose `Host` header is not `127.0.0.1`, `localhost`,
`[::1]` or the address the API listens on (each with no port or the API's own port) is
refused with 421, the page included, before the token is looked at: a web page that reaches
the API through a name of its own (DNS rebinding) cannot use it. A request with no `Host`
(HTTP/1.0, simple scripts) is taken. When the API listens on every address of the PC
(`0.0.0.0`, with `allow_lan`), a `Host` that is an IP address is taken too, whichever of the
PC's addresses it is (an IP address is not a name anyone else can point elsewhere); a name
other than `localhost` still is not: open the page by the PC's IP address.

| Route | Answers |
|---|---|
| `GET /api/v1/stations` | `{"stations": ["wxyz-fm", …]}` |
| `GET /api/v1/stations/<id>/status` | What is on air now (`now`: item id, kind, title, artist, `started`, `ends` with the log's offset, `progress_ms`), what comes `next`, `next_hard` (the next hard item's time and how far off), `stopped`, the `outputs` (name, device, `running`, `playing` (its position in the programme moved in the last 3 s: it has a sound device open), `source`: `a`, `b`, `fallback` or `silence`, peaks in dBFS, clock offset and ppm), the `engines` (role, running, pid, restarts), `fallback_ready`, the active `alarms`, `disk_free_bytes`, and `age_ms` (how old this snapshot is). Made four times a second; 503 until the first is ready, and 503 "status not available" when the newest is over 3 s old (its maker is stuck) rather than an old one served as current. |
| `GET /api/v1/stations/<id>/log?date=YYYY-MM-DD` | The log of that date in force now, every item with where the engines will play it (`planned_start`, `planned_end`, `outcome`, or `dropped` with why) and the `fill` added. It is the newest version that can be read (the one the engines play: a version whose file is lost or damaged is passed over, as they pass it over). While the part of the log on air is still an older version's (a new version takes over at its end), items that part does not hold come back with `planned_start` null until then. 404 when no log of that date is in force. |
| `GET /api/v1/stations/<id>/aired?date=YYYY-MM-DD` | `{"date": …, "rows": [...]}`: that day's record of what aired (see *What aired*). Without `date`: the station's current log date (the rule of a `reload_log` without a date, below). 404 when there is none (or no log was ever published); 413 when the day's file is over 50 MB. |
| `GET /api/v1/stations/<id>/alarms` | `{"alarms": [...]}`: the active alarms. With `?history=1`, `{"history": [...]}`: the last 500 lines of `alarms.jsonl` (and `alarms.jsonl.1` before it). |
| `GET /api/v1/stations/<id>/audit` | `{"audit": [...]}`: the last 500 commands received (`audit.jsonl` and `.1`). |
| `POST /api/v1/stations/<id>/commands` | Carries out one command (below). |
| `GET /api/v1/stations/<id>/events` | The live status, as a WebSocket (below). |

Errors are `{"error": "<plain words>"}` with the status: 400 for a request that is not well
formed (bad JSON, an unknown field, a bad date or item id, a missing reason), 401 without the
token, 403 for a live status request from another site's page (its `Origin`), 426 for a plain
request to the live status route, 404 for an unknown route, station, item or log, 405 for the wrong method (with
`Allow`), 408 when the request line and headers do not arrive within 2 seconds of connecting
or the whole request within 5, 409 when the command does not
fit the state (nothing is playing, already stopped, not stopped, a skip whose named item is
no longer the one on air), 411 for a body without a
`Content-Length`, 413 for a body over 64 KB, 422 for a log file that cannot be played, 431
for headers over 16 KB, 421 for another `Host`, 500 when something failed inside, 503 when
the server is busy (below) or a command was not taken within 2 seconds (it is then not
carried out) or a station already has 8 live status connections (32 over every station).
The error text is at most 300 characters. Every answer has
`Cache-Control: no-store` and `Connection: close`. Station ids, item ids
(`^[A-Za-z0-9_+-]{1,96}$`) and dates (exactly `YYYY-MM-DD`) are taken only as written: nothing
in a path or query is decoded.

### Commands

```text
{"command": "skip", "reason": "wrong song", "who": "Sam"}
{"command": "skip", "item_id": "i004", "log_date": "2026-12-11", "reason": "wrong song"}
{"command": "stop", "reason": "emergency"}
{"command": "resume", "reason": "all clear"}
{"command": "play_now", "item_id": "i004", "log_date": "2026-12-11", "reason": "requested"}
{"command": "reload_log", "date": "2026-12-11", "reason": "fixed the log"}
{"command": "reload_log", "reason": "fixed today's log"}
```

`reason` is required and `who` is optional (`"unnamed"` when left out); each 1 to 200
characters with no control characters (no line breaks). `source` is optional: `"page"` (the
status page sends it) or `"api"` (when left out); it is written to the audit. `source` is a
label the client gives about itself, not proof of where a command came from: anyone with the
token can send `"page"`. The answer is
`{"from_block": …, "heard_at": "<RFC 3339>", "detail": "<what was done>", "duplicate": false,
"unchanged": false, "date": null}`; `unchanged` is true only for a `reload_log` of a file
identical to the version already in use (nothing was changed; `from_block` and `heard_at`
are then the block that version has been in use from, which is in the past); `date` is the
date of the log a `reload_log` loaded (null for every other command).

**Sending again safely.** A 503 for a command means it was not carried out and never will be
(the supervisor's main loop did not take it within 2 seconds; one atomic step decides between
"taken" and "given up"). A client may also give `"request_id": "<1 to 64 letters, digits, _,
- or +>"`: the same id again within 10 minutes is answered with the first answer (the same
`from_block`, `"duplicate": true`; a refusal is answered with the same refusal) and not
carried out again. A refusal answered for an id is answered again for that id for 10 minutes,
even if the station has changed since: to try again, use a new id. A supervisor that starts
reads the ids of the commands *done* in the last 10 minutes back from the audit, so the same
id sent again after a supervisor restart is not carried out a second time either (refusals
are not read back: refusing again is harmless). Once the main loop has taken a command, the
API waits for its result without a time limit (carrying one out takes milliseconds). If the
supervisor fails inside while carrying a command out, the answer is 500 "the supervisor
failed while carrying this out; it may or may not have been done: check the status before
sending it again", and the same id sent again gets that answer again, never a second go.

**When a command is heard.** A command takes effect at `from_block`: the furthest playhead of
the station's outputs, plus the engines' look-ahead (`lookahead_blocks`, 30 unless the
settings say otherwise), plus 10 blocks of margin, whatever the engines had already
rendered. **The promise: a command is heard within the look-ahead plus 200 ms of the moment
it is sent**: 500 ms with the usual look-ahead of 300 ms, 700 ms with the largest (500 ms).
Of the 200 ms, 100 are the margin and 100 are allowed for the supervisor to take the command,
plan it and write it; it takes a command the moment it arrives (it does not wait for its
next look at the processes) and plans with a planner it keeps open, so that time does not
grow with the size of the library or the age of the station. `heard_at` in the answer is the
exact moment. (The plan promised 500 ms outright; that cannot hold at a larger look-ahead,
so the promise is stated in terms of it.)

It is never earlier than the `from_block` of the station's previous skip, stop, resume or
play-now while that is at most 2 s later than this one would be; when it is further ahead,
the computer's clock moved back, so the command takes effect from now rather than waiting the
step out: its `detail` says so, and the station raises the `clock-moved-back` alarm (only
when the command is carried out, not when it is refused). A reload does not hold later
commands back: a Stop sent a moment after a reload is heard as quickly as any other. The
playhead is read again after the command is planned (and the command planned again if it
moved on, up to three times), so the time spent planning does not eat the margin; if a
fourth plan were needed its time would, and the check in the next paragraph is the backstop.
With no output playing, a command is refused ("nothing is playing"), except `reload_log`,
which then counts from the clock (as a log dropped in the folder does).

Right after the command's record is appended (the engines can read it from that moment; the
sync to disk that follows only makes it safe against a power cut, and its time is not
counted, so a slow disk does not matter here) the playhead is read once more. If it has
moved on so far that the engines
may already have rendered past the command, the supervisor restarts the engines one at a time, and
only ever kills one while the *other* is rendering (its status fresh and past the playhead):
engine A first, then engine B once A renders again. An engine with no status record of its
own yet is never killed, only waited for. The answer's `detail` says a restart was started.
A late command while a restart is under way gets one more round after it. When the engines
cannot be restarted safely within 30 seconds, the supervisor gives up, says
`late_command_gave_up` and raises the `late-command` alarm; both engines play on (each reads
the command's record before every block it renders, so only what was rendered before the
record was written can differ, and the engines' own `late-state` alarm reports that).

- **skip** skips the item on air at `from_block`: the item whose start is latest at or before
  that moment and still sounding there. An item already past its segue point when the skip
  takes effect (its tail sounding under the next item) is not the one skipped: the next item
  is. A skip of an item cuts it with a 20 ms fade and the log goes on from the next item.
  A skip may say which item it means, with `item_id` and `log_date` (both, or neither): it
  is then carried out only if that item is the one on air at `from_block`. If another is by
  then (the item ended while the operator was typing a reason, or a fixed-time item took
  over), nothing is skipped and the answer is 409, such as "item i004 (Song) is no longer
  the item on air (it is now item i005 (Other)), so nothing was skipped". The status page
  always sends the item it showed when Skip was pressed. A skip that names nothing skips
  whatever is on air when it lands.
- **stop** fills the air with silence played by the engines (not the fallback) from
  `from_block` (it fades over the 5 blocks before); the log moves on underneath. **resume**
  brings the programme back where the log is by then. A second stop is refused (409), as is a
  resume when not stopped.
- **play_now** plays an item of the stretch on air (the log now playing, up to its next hard
  item) that has not started yet: every item sounding between `from_block` and it is skipped,
  so it starts at `from_block`. An item of another stretch, or one already playing or played,
  is refused (404).
- **reload_log** publishes `logs/<date>.json` now, from `from_block` (the same checks as a log
  dropped in the folder; a log that cannot be played is refused with 422 and why). A file
  identical to the version in use changes nothing: the answer says "that log is already the
  one in use" with its version, `"unchanged": true`, and `from_block` is the block that
  version has been in use from (if that version's file was lost or damaged, the log is
  loaded as a new version instead, which repairs it). The answer's `date` says
  which date was loaded. **Without a `date`** the station's current log date is
  reloaded, decided by Aired (not by the clock of whoever sends it): of the log versions in
  force for yesterday, today and tomorrow (by UTC), the date of the item on air (the item that started last at or before now), so that
  just before local midnight it is still the day on air even when the next day's first item
  is nearer; when none has started yet, the date of the item scheduled nearest to now; if no
  version is in force, today's
  date at the time-zone offset of the newest published log. A station that has never had a
  log published has no current date, and a `reload_log` without a date is refused (400:
  give the date). The audit then shows the date as null in the arguments and the date used in
  `detail`.

**The audit.** Every command received, carried out or refused, is one line in
`<station dir>/state/audit.jsonl`: time, station, who, source (`api`, or `page` for the status
page), command and arguments, reason, `request_id` (or null), and the result (`done` with
`from_block` and `detail`; `refused` with the error, at most 300 characters; `expired` for a
command given up before it was taken, never carried out; `duplicate` for a request id seen
before, with the first `from_block`). Each line is one write followed by a sync; a line left
unfinished by a crash is ended first, so it never runs into the next one. At 10 MB the file is
moved to `audit.jsonl.1` (replacing the one before) and a new one is started.

**Limits of the server.** The API is a small HTTP/1.1 server of its own (on the standard
library), not a library: one request per connection, request line and headers at most 16 KB,
bodies only with a `Content-Length` of at most 64 KB (refused before reading), the request
line and headers within 2 seconds and the whole request within 5, at most 16 requests in
service at once, of which at most 8 that have not shown the token yet. What a client has sent
by the time its connection is taken is looked at first, so a client that sends its request
with the token at once is served even while connections that send nothing hold the other
places. A connection over the 8 waits up to 150 ms (off the accepting thread, holding no
place in service) for the rest of its request line and headers: with the token it is served,
otherwise it gets 503. At most 64 wait at once; one more and the one that has waited longest
gets 503 at once. A panic while answering is answered 500 and the
server goes on. (`tiny_http`, approved for this, was tried and set aside:
a request claiming a huge `Content-Length` made it allocate that much and abort the process,
and it has no read timeouts or limits on header size or threads.)

### Live status (WebSocket)

`GET /api/v1/stations/<id>/events` is upgraded to a WebSocket (version 13). The server then
sends the station's status as JSON text messages: the same object as `GET .../status`, with
the active alarms as they are at that moment and `age_ms` (how old the status was when sent),
four times a second, and at once when an alarm is raised or cleared (and when the client
joins). Before Aired has made the first status the message is
`{"station": "<id>", "time": null, "age_ms": null, "alarms": [...]}`. A status whose `age_ms`
is over 3000 is not current (its maker is stuck), and the status page shows it as not live.

- **The token in the query.** A browser cannot put a header on a WebSocket, so this route,
  and only this route, takes the token as `?token=<token>` (the header works too). It is
  compared as the header is, and the query is never logged, audited or echoed. The `Host`
  rule applies as everywhere, and an `Origin` header, when sent (browsers always send one),
  must be `http://` followed by the request's own `Host`: a page of another site, or the page
  reached under another of this PC's names, is refused 403.
- **Limits.** At most 8 live status connections per station and 32 in all; the next is
  answered 503 before the upgrade. Once upgraded, a connection no longer counts against the
  16 requests in service. One thread per station sends to all of that station's connections
  without waiting on any of them.
- **What a client may send.** Nothing is needed: a ping is answered with a pong, a close is
  answered and the connection ended, anything else is ignored. A message or frame over 4 KB
  ends the connection, and at most 32 messages are read from a connection each quarter
  second.
- **A client that does not read is dropped.** The server pings each connection every second;
  a ping left unanswered for 5 seconds (browsers answer pings by themselves), or data that
  cannot be sent for 5 seconds, ends the connection. A pong answering any ping still
  outstanding counts (and answers the pings before it too), so a slow link whose pongs come
  back 2 or 3 seconds late is kept. The page then connects again by itself.

The WebSocket framing is the `tungstenite` library with every limit set explicitly (incoming
messages and frames at most 4 KB, a 4 KB read buffer, at most 1 MB waiting to be sent to one
connection); the request itself is read and answered by the API's own server.

### The status page

Open `http://127.0.0.1:8787/` (the address and port the API listens on: see `api-port` in the
runtime folder if the settings changed it) in a browser on the station PC. The page asks once
for the token: copy it from the file `api-token` in Aired's runtime folder (`<runtime dir>`
in *Folders* above). The browser keeps it only for this browser session (`sessionStorage`):
it is gone when the browser is closed, and **Forget token** (top right) removes it at once.
The page itself holds no station data and no token, which is why it opens without one; it
fetches everything with the token. It is one file built into the supervisor, loads nothing
from anywhere else (its answer forbids it: `Content-Security-Policy: default-src 'none'; …`),
and puts every title, name and alarm text on screen as plain text, never as HTML.

With more than one station, a button per station at the top shows that station. Each shows:

- **Alarms** (red band at the very top, every station's): what is wrong now, with how long ago
  each was raised. "(last known; not live)" when the page has lost its live status.
- **Not connected to Aired** (amber band): the page has no live status for the station shown
  (no connection, or the newest status is over 3 seconds old). Everything below is greyed out:
  it is the last thing known, not what is on air. The page connects again by itself (after
  1 s, then up to every 10 s). A station button says "(not live)" after the name meanwhile.
- **Aired is starting** (amber band): connected, but the supervisor has not made its first
  status yet; the station button says "(starting)".
- **Aired is not sending live status** (amber band): connected, but the status that comes is
  over 3 seconds old (or has stopped coming): Aired's status maker is stuck.
- **Stopped** (red): the station was stopped and is silent until **Back to log** is pressed.
- **The headline** says what is really going to the main sound output, never just where the
  log is: **ON AIR** with the title and artist, a bar of how much has played and the time
  played and left, only while that output plays the station's programme. Otherwise:
  **NOT PLAYING** ("The sound output is not running", or "…is not playing (no sound device
  open)"), **STOPPED** ("Silent (stopped)"), **FALLBACK** ("Fallback audio is on air") or
  **SILENCE** ("Nothing is reaching the output"), each with "The log is at: <title>" under
  it and no progress bar.
- **Next**: the next three items with the time each starts, as the log writes times (the
  station's own time zone), and **Next timed item**: the countdown to the next item that
  must start on time, and its time.
- **Outputs**: each sound output by name, what it plays ("Engine A", "Engine B", "Fallback
  audio" when the station's own programme is missing, "Silence", or "Not running"), and two
  level meters (left, right; -60 to 0 dB; green, amber above -18 dB, red above -6 dB), each
  with its level in figures.
- **Engines**: whether engine A and engine B are running (and how often each was restarted),
  and whether the fallback audio is ready.
- **Control**: **Skip** (cut what is on air, go on with the next item), **Stop** (silence until
  **Back to log**), **Back to log** (play again from where the log is now), **Reload today's
  log** (read today's log file again and use it from now). Each asks for a reason (required,
  1 to 200 characters) and your name (remembered for the browser session), then "are you
  sure"; **Stop** asks a second time. **Skip** names the item in its question
  ("Skip "<title>"?"): that item is the one meant, and if another is on air by the time the
  question is answered nothing is skipped and the page shows Aired's sentence saying so.
  With no log item on air, Skip is off. Each command is sent with a new random `request_id`, so
  a double click or a **Try again** after a lost answer is never carried out twice. A button
  is off while its command is being sent. **Reload today's log** sends no date: Aired reloads
  the station's own current log (see *reload_log* above).

  **While the display is not live** (not connected, or Aired is starting), **Skip** and
  **Reload today's log** are off, since they act on what the page cannot show, and the page
  says so under the buttons: "Not connected: Skip and Reload are off until the live display
  is back." (or "Aired is starting: …", "Aired is not sending live status: …"), also before
  the first status has come. They come back by themselves when the live status does.
  **Stop** and **Back to log** stay usable (an emergency stop must never wait for the
  display); their questions then add "The display is not live. Aired will still be asked to
  stop the station." (or "to go back to the log"). A question left open follows the display:
  the line appears or goes as the display stops or starts being live, and a Skip or Reload
  confirmed while not live is not sent ("Not sent: the display is not live."). Every way of
  sending (the question, **Try again**) passes the same check.

  The result shows under the button and says whether Aired answered: "Aired answered:
  Skipped. You will hear the next item in under a second.", "Aired answered: Stopped. The
  station is silent until you press Back to log.", "Aired answered: Back on the log.",
  "Aired answered: The log for 2026-12-11 was reloaded: it takes over at the next timed
  item." (or "The log for 2026-12-11 is already the one in use."; the date is the one Aired
  chose, which just after midnight can still be yesterday's), or "Aired answered: " and the
  reason it was refused. When no
  answer came (every call to Aired is given up after 10 seconds, so a button never stays
  off waiting): "Aired did not answer, so it may not have been done.", with **Try again**,
  which sends the same `request_id` again, so a command that did get through is answered
  "(This had been done already.)" and not carried out twice. After a 503 (not carried out),
  **Try again** sends a new `request_id`.
  Commands from the page are audited with `source` `page`.

  **If the token changes** under an open page (Aired makes a new one when its runtime folder
  was emptied, as at a reboot), Aired answers 401 and the page goes back to the token
  question, saying "The token has changed (Aired was started afresh). Copy it again from
  the api-token file." A slow first answer does not make the page forget a token.
- **What aired (last 20)**: the record of the log date on air (before the first status, the
  date Aired gives as the station's current one, never the browser's), newest first: time, title, how it ended (played in
  full, cut short, skipped, dropped, did not air); an item that did not air is in red and
  marked **NOT AIRED**. Read again every 15 seconds.

The page is written for current Chrome, Edge, Firefox and Safari, at 1024×768 and at phone width,
in a light or a dark colour scheme as the computer is set; every control is a real button
(usable from the keyboard; the station buttons say which is shown with `aria-pressed`), the
alarm band is announced by screen readers when it changes (`role="alert"`), and the meters
have text alternatives.

## For the installer

- **systemd (Linux):** the unit must use `KillMode=process`, so that stopping or restarting
  the supervisor's service stops only the supervisor; the default (`control-group`) would kill
  every station process with it. The supervisor stops the stations itself when asked to.
- **The runtime folder** should be on a tmpfs (or another folder emptied at boot), so that
  child records, pid files and rings from before a reboot are never found by the first
  supervisor after it. It must not be under a folder that a temp-file cleaner empties while
  the station runs (the lock and the child records live there). Emptying it at boot also
  makes a new API token (open pages ask for it again); whether the token should live
  elsewhere is a Plan 4 question.
- **The station's `state/` folder** belongs on a local disk: the engines look at small files
  there before every 10 ms of audio.
- **Windows:** the installer must narrow the permissions of the runtime folder so that only
  the station's user (and administrators) can read `api-token`; nothing in Aired enforces
  that on Windows.
