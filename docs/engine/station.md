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
| `api.listen` | `"127.0.0.1"` | The address the control API will listen on (it arrives in a later step). `127.0.0.1` means only this PC can reach it. |
| `api.port` | `8787` | The control API's port. |
| `crash_dumps` | `false` | Leave crash dumps on in the output, engines and fallback player. Off, a crashed process is gone at once and restarted at once; on, the system may spend seconds writing a dump first. Turn it on only to collect a dump for a bug report. |
| `stations` | (required) | One to eight stations. |

**Each station**

| Field | Default | Meaning |
|---|---|---|
| `id` | (required) | The station's id: 1 to 32 lowercase letters, digits or `-`. The same id the station's logs carry. No two stations may share one. |
| `dir` | (required) | The station's folder (see "Folders" below). No two stations may share one. |
| `target_lufs` | `-18.0` | How loud every file is made, in LUFS (between -70 and 0). |
| `lookahead_blocks` | `30` | How far ahead of air the engines keep audio ready, in 10 ms steps: 10 to 50 (0.1 to 0.5 s). More is safer on a busy PC; less makes commands take effect sooner. |
| `silence_seconds` | `20` | How many seconds of silence on air raise the silence alarm and switch to the fallback audio (arrives in a later step). `0` turns the silence watch off. |
| `silence_dbfs` | `-60.0` | What counts as silence: everything quieter than this, in dBFS (0 or below). |
| `outputs` | (required) | At least one output. The **first is the main output**: what aired is taken from it. |

**Each output**

| Field | Default | Meaning |
|---|---|---|
| `name` | (required) | A name for the output, same rule as a station id; no two outputs of a station may share one. |
| `backend` | (required) | How the card is reached: `cpal` (the system's own sound: WASAPI on Windows, Core Audio on Mac, ALSA on Linux), `portaudio` (needed for ASIO), or `null` (no card; plays into nothing, for tests). |
| `host_api` | none | Which of the backend's systems to use, e.g. `"ASIO"` with `portaudio`. Left out, the backend's default. |
| `device` | (required) | The device's name. An exact match (ignoring case) wins; otherwise the first device whose name contains this. `aired-bakeoff devices` lists them. |
| `first_channel` | `1` | The card channel the left side goes to; the right side goes to the next one. |
| `period_frames` | `256` | How much audio the card takes at a time, in samples per channel (256 is 5.3 ms at 48 kHz). Larger is safer, smaller is quicker. |
| `exclusive` | `false` | Ask for the device to itself (WASAPI exclusive mode). |

One more field exists for the automated tests only and is never used on a station:
`test_args` on an output (extra arguments for that `aired-output`, such as `["--tap"]`, which
makes it record every block it played).

### Checking a settings file

```
aired-station --settings aired.json --check
```

reads the file, says in plain words what it will run (and warns about a station folder that
does not exist), or names the field that is wrong, and exits without starting anything. A
mistake names the field, for example
`stations[0].lookahead_blocks: must be between 10 and 50 (blocks of 10 ms); it is 9`.

A change to the settings takes effect the next time the supervisor starts.

## Folders

```
<station dir>/audio/            what the station drops in (any supported format)
<station dir>/store/            Aired's converted copies
<station dir>/logs/             logs as dropped in by a person or a scheduler
<station dir>/fallback/         the fallback audio (0001.wav, 0002.wav, ...)
<station dir>/library.sqlite    the library index
<station dir>/state/            what the engines read and write: published logs, skips,
                                crashes, deliberate kills (kills.jsonl), status records

<runtime dir>/aired-station.lock          held by the running supervisor; holds its pid
<runtime dir>/logs/<station>-<process>.log each process's own messages (appended)
<runtime dir>/<station>/                  the audio hand-over: rings (engine-a.ring, ...),
                                          each output's control file and events
<runtime dir>/<station>/fallback.pid      the fallback player's pid (while it runs)
<runtime dir>/<station>/library.pid       the library watcher's pid (while it runs)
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
  the fallback player). The library is never killed for a hang: converting a long file can
  take a while. An engine killed for a hang counts as a crash against the file it was
  playing (twice on the same file and that file is skipped); every other stop of an engine
  by the supervisor is recorded as deliberate and never counts.
- **Adopting.** When the supervisor starts, it looks for each process it would start: the
  output's pid in its control file, each engine's in its status record, the fallback
  player's and the library's in their pid files. A process whose pid is alive, is the right
  program, and whose heartbeat moved in the last 2 seconds is adopted (the library: alive and
  the right program).
- **Nothing it does is in the audio path.** Its children write their messages to files, not
  to the supervisor; they are in a session (Mac, Linux) or process group (Windows) of their
  own; nothing ties their life to the supervisor's.

The supervisor writes one JSON line per event to its standard output, for example
`{"event":"died","station":"wxyz-fm","kind":"engine-a","code":null,"wall_ms":...}`. Events:
`supervisor_started`, `adopted`, `started`, `died` (with the exit code when it is known, and
an `error` when a program could not be started), `hang_killed`, `crash_loop`,
`supervisor_stopped`.

### Known limits

- On Windows, a station's processes share the supervisor's console. Closing that console
  window stops them too (they stop cleanly). Run the supervisor without a console window
  (as a service: the installer step) for a supervisor restart that never touches them.
- On Windows a polite stop reaches only processes in the supervisor's own console; one
  adopted from a supervisor in another console is stopped hard (TerminateProcess).
- On Mac and Windows a pid that is alive is taken as the right program; on Linux the
  program's name is checked as well.
