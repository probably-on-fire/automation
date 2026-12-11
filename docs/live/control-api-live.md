# Live sources and streams: settings, files, commands, routes, status and alarms

Contract for Project 6 (design sections 7, 13, 15, 17). Written before any code. It slots
into the control API as it is today (`docs/engine/station.md`, "The control API") and into
the app's contract (`docs/api/control-api-v2.md`).

**Reconciled 2026-12-11** with `docs/api/control-api-v2.md`: the two were written apart and
are now one set. This page is the authority for everything Project 6 adds (its settings,
files, commands, routes, status fields, what-aired rows and alarms); `control-api-v2.md` is
the authority for keys, rights, the assistant's limits, alarm part names, the capability
list and the example files, and its section 18 repeats nothing from here: it only says
which screen uses what. The index of who decides what is `docs/api/README.md`. Example
files for this page are in `aired/api-examples/` (named in each section; `<name>` is the
file `<name>.json`), in the envelope `control-api-v2.md` section 1 describes, with
`"since": "live"`.

Everything here is **NEW** unless it says "today". Lines starting **Call:** are decisions
made while writing this page, each with its cost if wrong. Parts that exist only for the
relay are marked **deferred, not built now**: phones on the station's own Wi-Fi/LAN come
first (owner, 2026-12-11).

---

## 1. Conventions (the existing ones, unchanged)

- Routes live under `/api/v1/stations/<id>/…`; JSON in and out; `Authorization: Bearer
  <token>`; the `Host` rule; no CORS; `Cache-Control: no-store`; one request per connection;
  bodies at most 64 KB; the server's limits as in `station.md`.
- Errors are `{"error": "<plain words>"}`, at most 300 characters, written to be shown to a
  person as they are. Status codes mean what they mean today: 400 badly formed, 401 no
  token, 404 unknown thing, 405 wrong method, 409 does not fit the state, 413 too large,
  422 cannot be used, 500 failed inside, 503 busy or not taken. A refusal may also carry
  `"code"` (a short fixed word; `control-api-v2.md` 2.3); the codes this page adds are
  `asked_studio` (4.2) and the shared `not_allowed`, `not_for_assistant`, `on_air_off`,
  `not_built`.
- Until a route of section 5 is carried out, it answers 501 with `"code": "not_built"`
  (`error.501.not-built`), and the capability is not listed.
- **Capabilities** (`GET /api/v1/me`, `control-api-v2.md` section 4): an Aired that carries
  out sections 4 to 7 of this page for live sources lists `live`; one that carries out the
  stream routes lists `streams`. A client sends nothing of this page to an Aired that does
  not list the word.
- A command goes to `POST …/commands` with `reason` (required, 1–200 characters), `who`
  (optional), `source` (optional label) and `request_id` (optional; the same id within 10
  minutes is answered with the first answer and not carried out again). The answer is
  `{"from_block", "heard_at", "detail", "duplicate", "unchanged", "date"}`.
- Every command received is one line in `state/audit.jsonl`.
- **Additions to the status only ever add fields. A client ignores fields it does not
  know.** Unknown fields in a request body stay an error (400), as today.
- Ids in a path or query are taken only as written; nothing is decoded.

New `source` labels for the audit: `phone` (a command that came in over a remote link; `who`
is the phone's name) and `closure` (from `aired-gpio`). The whole list is then `page`,
`api`, `cli`, `mcp` (Plan 4), `app` (Project 4), `phone`, `closure`. Plan 4 turns a label it
does not know into `api`, so track LIVE-D adds these two words to the accepted list.

**Who is asking.** `aired-live` and `aired-gpio` run on the station PC and find Aired the
way every local program does (`control-api-v2.md` 3.2): they use the **person's key** and
say `source` `phone` or `closure`. What a phone may ask for is decided by 4.2 below, not by
a screen's rights. Rights for screens and the assistant's limits are in 4.9 and 5.1.

## 2. Settings

### 2.1 `aired.json`, per station

```json
"live": {
  "lead_blocks": 3,
  "ceiling_dbfs": -3.0,
  "over_gain_db": -15.0,
  "fade_on_ms": 30, "log_down_ms": 300, "log_down_hot_ms": 100, "log_up_ms": 200,
  "max_open_hours": 4,
  "default_until": "next_timed_item",
  "sources": [
    { "id": "sat-1", "name": "Satellite 1", "type": "card", "backend": "cpal",
      "host_api": null, "device": "Line In", "first_channel": 1, "channels": 2,
      "gain_db": 0.0, "silence_seconds": 10, "priority": false }
  ],
  "phones": { "enabled": true, "port": 0, "max_connected": 4, "max_on_air": 2,
              "grace_seconds": 5, "may_start_themselves": false,
              "delay_mode": "balanced", "silence_seconds": 10, "stereo": false }
}
```

| Field | Default | Meaning and limits |
|---|---|---|
| `live` | absent | A station with no `live` section runs no `aired-live` and behaves exactly as today. |
| `lead_blocks` | 3 | 2 to 10 (`live-ring.md`, section 3). The check warns when it is under ceil(`period_frames`/480) + 2 for any output. |
| `ceiling_dbfs` | −3.0 | The safety limiter's ceiling, −12 to −1. |
| `over_gain_db` | −15.0 | The log's level under an "over" source, −40 to −3. Refused unless 10^(ceiling/20) + 10^(over/20) ≤ 1.0, so "over" cannot clip. |
| `fade_on_ms`, `log_down_ms`, `log_down_hot_ms`, `log_up_ms` | 30, 300, 100, 200 | 10 to 2000 each. `log_down_ms` for a scheduled start, `log_down_hot_ms` for a command. |
| `max_open_hours` | 4 | 1 to 24. A source put on air with no end time is taken off after this (warning 10 minutes before). |
| `default_until` | `next_timed_item` | When a source is put on air by a command with no `until` and no log window is open for it: `next_timed_item` (it comes off at the log's next timed item, so the log stays in charge) or `max_open_hours` (it stays until someone takes it off, or the limit). **Provisional default; the owner is asked** (`docs/api/owner-questions.md`, question 2). A source started by the log always uses its log item's own `until`. |
| `sources[].id` | (required) | `^[a-z0-9-]{1,32}$`, unique, not starting with `phone` and not `all`. |
| `sources[].name` | (required) | What people see. 1 to 64 characters. |
| `sources[].type` | (required) | `card` only. (Phones are not listed here: they are paired.) |
| `backend`, `host_api`, `device`, `first_channel` | as for an output | The input device. |
| `channels` | 2 | 1 or 2. |
| `gain_db` | 0.0 | The source's starting trim, −40 to +20. |
| `silence_seconds` | 10 | 1 to 3600: how long a covering source may be quiet before the station goes back to its log. |
| `priority` | false | `true` is **refused in this build** ("emergency pass-through is not switched on yet"): design 12.4 ships it off until an engineer and a lawyer have checked it. |
| `phones.enabled` | false | Phone remotes on or off. |
| `phones.port` | 0 | The UDP port. 0 = take a free one the first time and keep it in `<station dir>/state/live-port` from then on. A port that is taken at start is an alarm, never a silent move (`remote-link.md`, section 4). |
| `phones.max_connected` / `max_on_air` | 4 / 2 | 1–8 / 1–4. |
| `phones.grace_seconds` | 5 | 0 to 15. How long after a phone's audio stops it is put back on air **by itself** if the audio returns (`remote-link.md` 9.4). **0 means never back on air by itself**: the first stall is a drop, and only a person puts the phone back. **Provisional default; the owner is asked** (`docs/api/owner-questions.md`, question 1). |
| `phones.may_start_themselves` | false | `true`: every phone paired with this station may put itself on air (4.2, rule 3). `false`: only when the log or an operator allows that phone. |
| `phones.delay_mode` | `balanced` | `quickest`, `balanced` or `safest`. |
| `phones.silence_seconds` | 10 | As for a card source; also the mute rule. |
| `phones.stereo` | false | Allow rate step 5. |

Not accepted now (an unknown field is an error): `phones.relays`, `phones.allow_relay`
(**deferred, not built now**), and `closures` (track H writes its own page before it
starts; only the `closure` command is fixed here).

**Call:** `stream` is a reserved output name and `live`, `stream`, `gpio` are reserved
process names. *Cost if wrong:* none known.

**Different from the design:** `port: 0` there meant "any free port, written to the runtime
folder". With no relay a changing port strands every paired phone, so it is kept.

### 2.2 `<station dir>/streams.json`

Written only by the supervisor (through the API), atomically; readable by the station's
user only (mode 0600 on Mac and Linux; the station folder's permissions on Windows).
`aired-stream` reads it at start and is restarted when it changes. A station with no file,
or no stream with `"enabled": true`, runs no `aired-stream`.

```json
{ "aired_streams": 1,
  "streams": [
    { "name": "website", "title": "Website", "enabled": true,
      "codec": "mp3", "bitrate_kbps": 128, "channels": 2, "sample_rate": 44100,
      "titles": true,
      "servers": [
        { "type": "icecast", "url": "http://stream.example.com:8000/live",
          "user": "source", "password": "…" }
      ] } ] }
```

| Field | Meaning and limits |
|---|---|
| `name` | `^[a-z0-9-]{1,32}$`, unique. At most 4 streams. |
| `title` | What people see, 1 to 64 characters. |
| `codec` | `opus` (Icecast only; 48000 Hz) or `mp3` (needs the helper program `aired-mp3enc` beside the others; 44100 Hz by default). `aac` is refused ("not built yet"). |
| `bitrate_kbps` | mp3: 48 to 320; opus: 24 to 256. |
| `channels` | 1 or 2. |
| `sample_rate` | 44100 or 48000 for mp3; 48000 for opus. |
| `titles` | Send now-playing text. Default true for mp3, false for opus (players click at an Ogg chapter change). |
| `servers` | One or two (a main and a backup). `type`: `icecast` or `shoutcast`. `url`: `http://host:port/mount` (Icecast) or `http://host:port` with optional `#<stream id>` (SHOUTcast). `https://` is refused in this build ("secure stream servers are not built yet": the station has no TLS client approved). `user` default `source`. |

The password is never returned by any route, never written to the audit or any log.

## 3. Files

| File | Written by | Read by | What |
|---|---|---|---|
| `<station dir>/state/live.jsonl` | supervisor (append only) | `aired-live` | operator and phone decisions (3.1) |
| `<station dir>/state/live-ended.jsonl` | `aired-live` (append only) | `aired-live`, supervisor | grants that are over for good (3.2) |
| `<station dir>/state/identity.key`, `identity.pub` | `aired-live`, once | `aired-live`; supervisor reads `.pub` | the station's key pair (`remote-link.md`, section 2) |
| `<station dir>/state/live-port` | `aired-live`, once | `aired-live`, supervisor | the kept UDP port, as decimal text |
| `<station dir>/state/remote-devices.json` | supervisor (atomic replace) | `aired-live` (looks 4 times a second) | paired, waiting and removed phones (3.4) |
| `<station dir>/state/remote-invites.json` | supervisor (atomic replace) | `aired-live` | invites in force: secret, expiry (mode 0600) |
| `<station dir>/audio/recordings/<name>.wav` | `aired-live` (rename when complete) | the library, like any dropped file | recorded feeds |
| `<station dir>/streams.json` | supervisor | `aired-stream`, supervisor | 2.2 |
| `<runtime dir>/<station>/live.ring` | `aired-live` | outputs, `aired-stream`; supervisor (heartbeat) | `live-ring.md` |
| `<runtime dir>/<station>/live.events.jsonl` | `aired-live` | supervisor | what happened (3.3) |
| `<runtime dir>/<station>/live-status.json` | `aired-live`, 4 times a second, atomic replace | supervisor | levels and states now (3.5) |
| `<runtime dir>/<station>/now-playing.json` | supervisor, at each change, atomic replace | `aired-stream`; anything else | 3.6 |
| `<runtime dir>/<station>/stream-status.json` | `aired-stream`, once a second, atomic replace | supervisor | each stream's connection (3.7) |
| `<runtime dir>/<station>/output-stream.ctl`, `.events.jsonl` | `aired-stream` | supervisor | it is an output (`live-ring.md`, section 9) |
| `<runtime dir>/logs/<station>-live.log`, `-stream.log` | the processes | people | their own messages |

`aired-live`'s liveness for the supervisor is the heartbeat and pid in `live.ring`'s header
(as an engine's ring; `RingView::writer_heartbeat_ms`); `aired-stream`'s is its control
file's. Both get `.child` records and the 5 s hang rule like every other process.

### 3.1 `live.jsonl`

One JSON object per line. As in `commands.jsonl`: each record sets the state **from its
block on**, and of the records that apply to the same thing the one with the highest
`from_block` wins (of several with that block, the last in the file).

```text
{"kind":"on","grant":"g000123","source":"phone:7f3a9c0b12de4455","mode":"cover","from_block":N,"until_block":M,"log_item":null,"log_date":null,"count_in":true,"by":"Sam (phone)","request_id":"…"}
{"kind":"off","source":"phone:7f3a9c0b12de4455","from_block":N,"by":"Pat"}
{"kind":"off","source":"all","from_block":N,"by":"Pat"}
{"kind":"level","source":"studio","gain_db":-4.0,"from_block":N,"by":"Pat"}
{"kind":"may_start","source":"phone:7f3a9c0b12de4455","from_block":N,"until_block":M,"by":"Pat"}
{"kind":"record_start","name":"network-news-0900","source":"sat-1","from_block":N,"max_blocks":360000,"by":"Pat"}
{"kind":"record_stop","name":"network-news-0900","from_block":N,"by":"Pat"}
```

- `grant`: `g` and a number that only goes up, given by the supervisor. One grant is one
  permission for one source to be on air from `from_block` until `until_block` (never
  null in the file: a command without an end gets `from_block` + `max_open_hours`).
- `mode`: `cover` or `over`. `count_in`: the phone's talent hears a 3-2-1 first
  (`from_block` already includes it).
- `off` ends every grant of that source that is in force at its block. It is not a grant
  and cannot be ended.
- `level` is the source's trim from that block on, until the next `level`. It survives
  restarts; `gain_db` in the settings is only the value before the first one.
- A line `aired-live` cannot read is skipped and reported once (`live_state_unreadable`).

### 3.2 `live-ended.jsonl`

```text
{"grant":"g000123","block":B,"ended":"dropped","why":"no audio from the phone for 5 s","wall_ns":…}
```

`ended` is one of `operator` (an `off`), `talent` (the phone's own `leave_air`),
`dropped`, `silent`, `window_closed` (its `until_block`), `revoked`, `limit` (the 4-hour
rule), `input_lost`, `replaced` (a newer grant for the same source). A stop never ends a
grant (4.6), so it is never written here. **A grant in this file is over for good**,
whatever `live.jsonl` says, across restarts of `aired-live` and of the PC.

**Call:** this small file lives in the station's state folder, not the runtime folder (the
design put the record in `live.events.jsonl`, which is emptied with the runtime folder at a
reboot). *Cost if wrong:* one more file; without it a card source whose grant ended
"silent" could come back on air by itself after a reboot.

### 3.3 `live.events.jsonl`

Appended by `aired-live` through `aired_proc::EventFile`; every line starts with `"wall_ns"`
and `"kind"`; rotated once at 50 MiB like the output's. The supervisor reads it as it
grows. Kinds:

| kind | fields | meaning |
|---|---|---|
| `started` | `version`, `port`, `key_id` | the process is up |
| `mix` | `mix`, `from_block`, `class`, `sources`: [{`source`, `grant` or null, `log_item`, `log_date`}] | defines a mix number from that block (numbers come round again after 16383: the newest definition at or before a block is the one meant) |
| `run_start` | `source`, `grant`, `log_item`, `log_date`, `mode`, `block`, `title`, `by`, `path` | a source went on air |
| `run_end` | the same, plus `block` (the first block without it), `ended`, `faults`: […] | it came off: `ended` as in 3.2 plus `break` (the cover lifted for a spot), `complete` (a log window ended on time) and `stopped` (the station was stopped; a new run starts at Back to log) |
| `missing` | `source`, `log_item`, `log_date`, `block` | a scheduled source had no audio at its time |
| `source` | `source`, `state`, `why` | a source changed state (3.5) |
| `beat` | `block` | once a second while any source is on air (the grace after a restart is counted from this) |
| `late` | `blocks`, `of` | late blocks in the last second (only when not 0) |
| `input_lost` / `input_back` | `source`, `device`, `error` | a card input |
| `pair_request` | `device`, `name`, `invite` (the secret's first 8 hex digits) | a phone used an invite and waits for Allow |
| `unknown_device` | `count` | handshakes refused in the last minute |
| `record` | `name`, `event`: `started`/`done`/`failed`, `seconds`, `error` | a recording |
| `plan_unreadable` | `error` | the log's plan could not be read; breaks cannot lift the cover meanwhile |
| `port_taken` | `port`, `error` | the kept UDP port could not be opened; retried every 5 s |
| `live_state_unreadable` | `line` | 3.1 |

### 3.4 `remote-devices.json`

```json
{ "devices": [
  { "id": "7f3a9c0b12de4455", "key": "<64 hex>", "name": "Sam's phone", "state": "paired",
    "paired": "2026-12-12T18:02:11Z", "by": "Pat", "last_seen": "2026-12-12T23:41:00Z" } ] }
```

`state`: `waiting` (used an invite; needs Allow), `paired`, `revoked` (kept so the phone
can be told why it is refused). `key` is never returned by the API.

### 3.5 `live-status.json`

```json
{ "block": 177000000000, "wall_ms": 1770000000000, "late_blocks_10s": 0,
  "sources": [
    { "source": "sat-1", "name": "Satellite 1", "type": "card", "state": "on_air",
      "peak_l": -14.2, "peak_r": -13.8, "silent_for_ms": 0, "gain_db": 0.0,
      "grant": null, "log_item": "L0900", "log_date": "2026-12-12", "mode": "cover",
      "since_block": 176999640000 },
    { "source": "phone:7f3a9c0b12de4455", "name": "Sam's phone", "type": "phone",
      "state": "standby", "peak_l": -20.5, "peak_r": -20.5, "silent_for_ms": 0, "gain_db": 0.0,
      "grant": null, "log_item": null, "log_date": null, "mode": null, "since_block": null,
      "phone": { "path": "direct", "bars": 4, "loss_pct": 0.2, "round_trip_ms": 38,
                 "delay_to_air_ms": 210, "bitrate_kbps": 64, "step": 3,
                 "headphones": true, "muted": false, "interrupted": false,
                 "battery_pct": 87, "may_start": false } } ] }
```

Source states: `offline` (no session, or the card input is not open), `connected` (a phone
listening; a card input open but quiet), `standby` (audio arriving, not on air), `on_air`,
`in_break` (its window is open, a break is playing), `stalled` (on air, audio stopped, in
the grace). `path` is `card`, `direct`, and later `relayed`, `tcp` (**deferred, not built
now**). The supervisor treats this file as stale when its `wall_ms` is over 2 s old.

### 3.6 `now-playing.json`

```json
{ "block": 177000000000, "since": "2026-12-12T19:20:05-05:00", "kind": "song",
  "title": "Blue Sky Morning", "artist": "The Harbour Lights",
  "text": "The Harbour Lights - Blue Sky Morning", "station": "WXYZ-FM" }
```

Written by the supervisor's status maker when what is on air changes. `kind` is the log
item's kind, or `live`, `fallback`, `stopped`, `silence`. `text` is what a stream shows:
songs "Artist - Title"; a live source the live item's (or grant's) title; everything else
the station's name (never a spot's file title). `aired-stream` sends `text` to each server
that has `titles` on, delayed by its own encoder buffering.

### 3.7 `stream-status.json`

```json
{ "wall_ms": 1770000000000, "streams": [
  { "name": "website", "encoding": true, "servers": [
    { "url": "http://stream.example.com:8000/live", "state": "connected",
      "since": "2026-12-12T12:00:03Z", "bytes": 81234567, "dropped_ms": 0,
      "listeners": null, "error": null, "retry_in_ms": null } ] } ] }
```

`state`: `connecting`, `connected`, `waiting` (between tries), `refused_password`,
`in_use`, `too_slow` (connected, dropping audio). `error` is plain words.

## 4. Commands

All through `POST /api/v1/stations/<id>/commands`, in the existing envelope.

```text
{"command":"live_on","live_source":"phone:7f3a9c0b12de4455","mode":"cover","until":"2026-12-12T20:30:00-05:00","reason":"football"}
{"command":"live_on","live_source":"studio","at":"after_item","item_id":"i004","log_date":"2026-12-12","reason":"interview"}
{"command":"live_off","live_source":"phone:7f3a9c0b12de4455","reason":"game over"}
{"command":"live_off","live_source":"all","reason":"wrong feed"}
{"command":"live_level","live_source":"studio","gain_db":-4.0,"reason":"too hot"}
{"command":"live_may_start","live_source":"phone:7f3a9c0b12de4455","until":"2026-12-12T22:00:00-05:00","reason":"Sam is at the game"}
{"command":"start_break","break_id":"B1920","reason":"talent","who":"Sam's phone","source":"phone"}
{"command":"record_start","live_source":"sat-1","name":"network-news-0900","max_seconds":3600,"reason":"…"}
{"command":"record_stop","name":"network-news-0900","reason":"…"}
{"command":"closure","input":"sat-break","state":"closed","reason":"closure","source":"closure"}
```

**The field that names a live source in a command is `live_source`, not `source`.** Every
command body already has an optional `source` (the audit label: `page`, `api`, `cli`,
`mcp`, `app`, `phone`, `closure`), in the code today, and one JSON object cannot use the
word twice. A first draft of this page used `source` for both; the code's meaning stands
and the new field has the new name. Everywhere else (the status, `GET …/live`, the files
of section 3, what-aired rows, alarm keys) a live source's id is still under `source`:
those objects have no audit label.

**When a live command is heard.** `from_block` = the furthest playhead + `lead_blocks` + 2:
about 50 ms after the command is taken (not the 0.5 s of commands the engines carry out).
`heard_at` is that block's time. `start_break` is an engine command and keeps the engines'
timing.

### 4.1 `live_on`

| Field | |
|---|---|
| `live_source` | a source id, or `phone:<device id>` |
| `mode` | `cover` or `over`. Left out: the mode of the log window open for this source, else `cover` |
| `until` | optional RFC 3339 time, at most 24 h ahead; or the text `"next_timed_item"` (the next hard item of the log, resolved when the command is taken); or the text `"max_open_hours"` (now + that setting). Left out: the open log window's `until`; with no window open for this source, the station's `default_until` (2.1; `next_timed_item` unless changed). `"next_timed_item"` with no timed item left in the logs that are loaded means `max_open_hours` |
| `at` | `"now"` (default) or `"after_item"`: at the planned end of the item on air. With `after_item` the command **names the item it expects** (`item_id`, `log_date`, both required) and is refused 409 if another item is on air by then, exactly as a named skip is |

Refused, with the sentence shown:

- 404 unknown source: "There is no live source called 'x'."
- 409 no audio: "'Sam's phone' is connected but silent, so it was not put on air." /
  "'Sam's phone' is not connected." / "'Satellite 1' has no sound input open."
- 409 "'Studio' is already on air."
- 409 "Two phones are already on air (the most this station allows)."
- 409 "The station is stopped. Press Back to log first."
- 503 "The live-audio part of Aired is not running, so nothing was put on air."

When it came from a phone that may not start itself, it is not refused: it is answered
**202** and shown to the studio (4.2).

Done: one `on` line in `live.jsonl`; `detail` such as "'Sam's phone' goes on air now, until
8:30 pm." A new grant for a source that has one replaces it (`replaced`).

Examples: `commands.live-on`, `commands.live-on.after-item`, `commands.live-on.409-silent`,
`commands.live-on.phone.202-asked`.

**Different from the design:** `at`, `"next_timed_item"` and the setting `default_until`
are additions, for Project 4's "Go live after this song" and "a fixed-time item takes the
air from a remote" (see `app-interface.md`, section 6). **Call:** both are resolved to a block once, when the
command is taken; if a skip then moves the item's end, an `after_item` start is planned
again by the supervisor (a newer `on` line for the same grant). *Cost if wrong:* a go-live
that lands a moment before or after the song's real end.

### 4.2 When a phone's talent may put themselves on air

A `request_air` from a phone becomes `live_on` with that phone as `live_source` and the
audit label `source: "phone"`. It is
carried out only if, at that moment, one of these is true:

1. a `live` item of the log is open for that phone (or for `phone:any`) with
   `talent_may_start: true`; or
2. a `may_start` record is in force for that phone (`live_may_start`, an operator's "this
   phone may put itself on air until …"); or
3. the station's setting `phones.may_start_themselves` is `true` (2.1; off unless a station
   manager turns it on).

Otherwise nothing goes on air and the request is **shown to the studio**. The answer is
**202** `{"asked": true, "expires_at": "<RFC 3339>", "say": "Asked the studio. Waiting for
someone there to put you on air.", "code": "asked_studio"}`
(`commands.live-on.phone.202-asked`). The request appears in `GET …/live` under `requests`
until `expires_at` (60 seconds), with the alarm `live-request:<source>`, and an operator's
own `live_on` for that phone answers it. If nobody does, it lapses and nothing happens. A
second `request_air` while one is showing renews nothing and gets the same answer. The
phone's screen shows "waiting for the studio" from this answer (`app-interface.md`, event
`request`). Every phone start has a 3 s count-in the talent hears.

With rules 2 and 3 there is no log window, so the grant's end is the station's
`default_until` (2.1).

**After a drop** the same rule applies again from the start: nothing is automatic.

### 4.3 `live_off`

`live_source`: an id, `phone:<device id>`, or `all`. **Always answered 200**, also when nothing
was on air from that source ("'Studio' was not on air."), so the way back to the log can
never fail for a reason of state. It writes an `off` line. It never causes silence. It does
not take away a `may_start`. Screens call it **End remote** for a phone. Examples:
`commands.live-off`, `commands.live-off.not-on-air`.

### 4.4 `live_level`, `live_may_start`

- `live_level`: `live_source`, `gain_db` −40 to +20. 404 for an unknown source.
- `live_may_start`: `live_source`, a phone only; `until` required, at most 12 h ahead. With
  `"until": null` it is taken away.

Examples: `commands.live-level`, `commands.live-may-start`.

### 4.5 `start_break`

Starts the next break of the stretch on air early: `play_now` on the break's first item.
A **break** is a run of consecutive items with the same `break_id`, or, where spots have no
`break_id`, a run of consecutive items of kind `spot`.

- `break_id` optional. When given it must be the **next** break: otherwise 409 "The next
  break is B1940, not B1920, so nothing was started."
- 409 "There is no break left before the next timed item."
- It does not need a live source to be on air (a studio button or a closure uses it too).
- While a live source covers the log with `cover_spots: false`, the cover lifts for the
  break's items and returns after the last one.

Examples: `commands.start-break`, `commands.start-break.409-not-next`.

### 4.6 Stop and live

A stopped station is silent, live sources included: `aired-live` reads `commands.jsonl`
with the engines' rule and fades to silence and back with the same fade. A stop does not
end a grant: after Back to log a source still inside its grant and still sending audio is
on air again. (`live_on` while stopped is refused: 4.1.)

### 4.7 `record_start`, `record_stop`, `closure`

- `record_start`: `live_source` (a card source); `name` `^[a-z0-9-]{1,64}$`; `max_seconds` 1 to 21600; refused 409 while
  `disk-low` is active or that name is already recording.
- `closure`: `input` is a name from the closures settings (track H); `state` `closed` or
  `open`. The supervisor audits it and carries out the action the settings map it to (for
  example `start_break`). 404 for an unknown input.

Examples: `commands.record-start`, `commands.record-stop`, `commands.closure`.

### 4.8 Priority (emergency pass-through)

Not switched on in this build (2.1). When it is: no command, phone, closure mapping or
assistant can take a priority source off air or lower it; `live_off all` leaves it on.

### 4.9 Who may send each command

"Right" is what a paired screen needs (`control-api-v2.md` 3.3; the person's key has every
right). "Assistant" is what the assistant's key gets, on the main design's three levels;
"asks a person" means exactly Plan 4's rule for `skip`: only when the station's switch is
on, and then it waits for a person's Allow (`control-api-v2.md` section 12; `Waiting.command`
gains these names).

| Command | Right | Assistant |
|---|---|---|
| `live_on` | `air` | asks a person. Refused anyway unless the source has audio right now |
| `live_off` | `air` | asks a person. (It can only return the station to its log) |
| `start_break` | `air` | asks a person |
| `live_level` | `air` | yes, with a reason, for a source that is not on air; asks a person for one that is |
| `live_may_start` | `air` | **never** (it is a person's permission, like Allow) |
| `record_start`, `record_stop` | `air` | yes, with a reason |
| `closure` | none: the person's key only (`aired-gpio` on the station PC) | **never** |

A phone's own `request_air`, `leave_air` and `start_break` arrive through `aired-live` with
the person's key and are judged by 4.2 and `remote-link.md` 10.3, not by this table.
Nothing in this table can stop or silence a station: `live_on` in cover mode is refused for
a silent source and a quiet one is taken off by the silence rule.

**For Plan 4:** these are new rows of its "Who may do what" table and new arms of
`access::level_of` (`live_on`, `live_off`, `start_break`, `live_level` on air → `OnAir`;
`live_level` off air, `record_start`, `record_stop` → `Plan`; `live_may_start`, `closure` →
`Person`). Track LIVE-D adds them; Plan 4's table test fails to compile until it does.

## 5. Routes

| Route | Answers |
|---|---|
| `GET …/live` | `{"running": true, "age_ms": 120, "sources": [ … 3.5's objects … ], "on_air": ["sat-1"], "window": {"log_item","log_date","source","title","from","until","mode","cover_spots","talent_may_start"} or null, "next_window": the same or null, "grants": [{"grant","source","mode","from","until","by"}], "requests": [{"source","name","asked","expires_at"}], "phones": {"enabled","port","addresses":["192.168.1.5"]}}`. 404 when the station has no `live` section. `running` false and the last known sources when `aired-live` is down |
| `POST …/live/invites` | body `{"who": "Pat", "reason": "…"}` (`reason` optional for a person, required for the assistant); answers `{"link": "aired://pair?…", "qr_svg": "<svg …>", "expires": "<RFC 3339>"}`. At most 5 invites in force. 409 when phones are off. **The link alone is enough**: opened or pasted on the phone it pairs exactly as the QR code does (`app-interface.md`, section 4) |
| `GET …/live/devices` | `{"devices": [{"id","name","state","paired","by","last_seen","connected","on_air"}]}` |
| `POST …/live/devices/<id>/allow` | body `{"who": "Pat"}`. Allows a `waiting` phone. 404 unknown; 409 not waiting |
| `DELETE …/live/devices/<id>` | body `{"who","reason"}`. Refuses a waiting phone or removes a paired one; if it is on air it is taken off first (`revoked`) |
| `GET …/streams` | `{"streams": [ 2.2's objects without `password`, each with `"status"`: 3.7's object for it ]}` |
| `PUT …/streams/<name>` | a stream (2.2) and `"reason"`. A `password` left out or null keeps the one stored. Restarts `aired-stream`; the answer's `detail` says "Online listeners hear a break of a second or two." 422 with the sentence for a setting that cannot be used |
| `DELETE …/streams/<name>` | body `{"reason"}` |
| `POST …/streams/test` | a stream as for PUT (not saved). Connects, signs in, sends 5 s of the station, and answers `{"ok": true, "text": "It works. Listeners can hear you at http://…", "listen_url": "http://…"}` or `{"ok": false, "text": "The server answered, but refused the password."}`. Takes up to 15 s; one test at a time (503 otherwise) |
| `GET …/status` | gains the fields of section 6 |
| `GET …/log` | gains `side_items` (`log-kinds.md`, "For the control API") |
| `GET …/aired` | gains live rows and `covered` (section 7) |

Device ids are 16 lowercase hex characters; stream names follow 2.2. What each changing
route answers: `allow` and `DELETE …/devices/<id>` answer the device (`id`, `name`, `state`,
and `paired`, `by` or a `detail` sentence); `PUT …/streams/<name>` answers `{"stream": the
stream without its password, "detail"}`; `DELETE …/streams/<name>` answers `{"detail"}`.
The bodies of the changing routes take `who`, and `reason` where shown, as a command does.

Pairing and device routes are audited (as commands named `invite`, `device_allow`,
`device_remove`, `stream_put`, `stream_delete`, `stream_test`).

Examples: `live.get`, `live.invites.post`, `live.invites.409-phones-off`,
`live.devices.list`, `live.devices.allow`, `live.devices.allow.409-not-waiting`,
`live.devices.delete`, `streams.get`, `streams.put`, `streams.put.422`, `streams.delete`,
`streams.test.ok`, `streams.test.refused`.

**Two kinds of pairing, kept apart.** A *screen* (a tablet or PC running the app's control
screens) is paired with a six-digit code and gets an API token and rights
(`control-api-v2.md` 3.5). A *phone remote* is paired with an invite from this page and
gets no API token: it talks only to `aired-live`. One phone may be both; the two lists are
separate.

### 5.1 Who may call each route

| Route | Right | Assistant |
|---|---|---|
| `GET …/live` | `look` | yes |
| `POST …/live/invites` | `admin` | yes, with a reason (the phone that uses the invite still waits for a person's Allow) |
| `GET …/live/devices` | `look` | yes (names and times; never keys) |
| `POST …/live/devices/<id>/allow` | `admin` | **never** |
| `DELETE …/live/devices/<id>` | `admin` | yes, with a reason, for a phone that is not on air; for one that is on air, 403 `not_for_assistant` ("That phone is on air. Ask for it to be taken off the air first.") |
| `GET …/streams` | `look` | yes |
| `PUT …/streams/<name>` | `admin` | yes, with a reason |
| `DELETE …/streams/<name>` | `admin` | **never** |
| `POST …/streams/test` | `admin` | yes |

**"A person presses Allow."** With one key (an Aired without Plan 4 or Project 4's rights)
`allow` is open to whoever holds the key. With Plan 4's two keys it is refused to the
assistant's key; with Project 4's rights it needs `admin`.

## 6. Status fields

Added to `GET …/status` and the live status WebSocket:

```json
"live": { "running": true,
          "sources": [ { "source": "phone:7f3a9c0b12de4455", "name": "Sam's phone", "type": "phone",
                         "state": "on_air", "mode": "cover", "title": "Friday Night Football",
                         "since": "2026-12-12T19:00:03-05:00", "until": "2026-12-12T21:30:00-05:00",
                         "peak_db": -12.0, "path": "direct", "quality": "GOOD", "last_event": null },
                       { "source": "sat-1", "name": "Satellite 1", "type": "card",
                         "state": "standby", "mode": null, "title": null, "since": null, "until": null,
                         "peak_db": -18.5, "path": "card", "quality": null, "last_event": null } ],
          "window": { "log_item": "L1900", "source": "phone:any", "until": "2026-12-12T21:30:00-05:00" },
          "requests": 0, "late": false },
"streams": [ { "name": "website", "title": "Website", "connected": true } ]
```

and each entry of `outputs` gains `"live_class": "none" | "over" | "cover" | "priority"`
(from the output's own control file: what that output really mixed last). Example:
`status.live`.

- `live` is null when the station has no `live` section; `streams` is `[]` with none.
- **`live.sources` is the one place a client reads live sources from.** One entry for each
  source that is not `offline`, and for 60 seconds one for a source that was just dropped
  or taken off (state `offline`, with `last_event`). Fields:

  | Field | Meaning |
  |---|---|
  | `source` | The id: a settings id, or `phone:<device id>`. What `live_on`, `live_off` and `live_level` name |
  | `name` | What people see ("Sam's phone") |
  | `type` | `phone` or `card` |
  | `state` | 3.5's words: `offline`, `connected`, `standby`, `on_air`, `in_break`, `stalled`. A client shows a word it does not know as it is and never as on air |
  | `mode` | `cover` or `over` while it has a grant or an open window; else null |
  | `title` | The live item's (or grant's) title, or null |
  | `since`, `until` | Since when it has been on air, and when its grant ends (the station's offset); null when not on air |
  | `peak_db` | Its level now (the louder channel), dBFS, or null. Up to 0.5 s old |
  | `path` | `card`, `direct`; later `relayed`, `tcp` (**deferred, not built now**) |
  | `quality` | For a phone: `GOOD`, `FAIR` or `POOR` (`remote-link.md` section 11); null for a card |
  | `last_event` | Null, or plain words about the last thing that took it off the air ("Dropped at 7:42:10 pm. The station went back to its log.") |

  `GET …/live` answers the same entries with more in each (3.5's fields): a client that
  reads the status needs no second shape.
- **There is no `remotes` field.** A draft of this page sent the phones a second time under
  that name for Project 4's screens; the app reads `live.sources` (entries whose `type` is
  `phone`) and no built client ever read `remotes`, so it was struck (controller's ruling,
  2026-12-11). A screen that wants Project 4's four words maps them itself: `standby` or
  `connected` → ready; `on_air` → on air; `stalled` → on air, connection trouble;
  `in_break` → in a break; `offline` with a `last_event` → lost.
- `window` is the open log window (`log_item`, `source`, `until`) or null; `requests` is
  how many phones are asking to go on air (4.2); `late` is true while `live-late` is
  raised.
- **The headline gains LIVE.** On every screen that works the headline out
  (`control-api-v2.md` 6.2), after STOPPED and before FALLBACK: when the main output's
  `live_class` is `cover` or `priority`, the headline is **LIVE**, the line under it is
  "<name> is on air" for the first entry of `live.sources` whose `state` is `on_air`, and
  "The log is at: <title>" is added.

## 7. What aired

`aired/<date>.jsonl` gains a row for each time a source was on air (one per `run_start` /
`run_end` pair):

```text
{"kind":"live","source":"phone:7f3a9c0b12de4455","title":"Sam at the stadium","grant":"g000123",
 "log_item":"L1900","log_date":"2026-12-12","mode":"cover","start":"…","end":"…",
 "start_block":…,"end_block":…,"on_air_ms":3541200,
 "ended":"complete","path":"direct","faults":["dropout 2300 ms","concealed 480 ms"],"by":"Sam (phone)"}
```

- `on_air_ms` is counted from the **main output's own `live` runs** (`live-ring.md`,
  section 5) whose mix number names this source, not from what `aired-live` intended.
- `ended`: `complete`, `operator`, `talent`, `dropped`, `silent`, `window_closed`, `break`,
  `stopped`, `revoked`, `limit`, `input_lost`.
- A scheduled source with no audio gets one line `{"kind":"live","source":…,"log_item":…,
  "ended":"missing","on_air_ms":0}`.
- A live row has **no `item_id`** (it has `source` and, from the log, `log_item`). A client
  built before Project 6 skips a row with neither `item_id` nor `gap`
  (`control-api-v2.md` section 14), so it shows no live rows and is not broken by them. A
  client that lists `live` shows them: "LIVE: Sam at the stadium, 7:00 to 7:59 pm".

Example: `aired.get.live`.

**Items underneath.** A block counts toward an item's `on_air_ms` only if the main output
took it from an engine **and** the block is not covered (`live-ring.md`, section 2: the
log under −20 dB). An item that fails the existing 500 ms / one-tenth rule because of that
is `"ended":"covered","aired":false,"faults":["covered by live 187000 ms"]`. Under an
"over" source the item counts, with `"faults":["live over 12000 ms"]`. Where the live state
is unknown (a `live_unknown` hole) the block is credited to nothing. Affidavits must treat
`covered` as not aired.

## 8. The silence watch with live sources

- The watch still judges the main output's level after the live mix.
- **NEW:** while the main output's control file says its last block was covered (class
  `cover` or `priority`, covered bit set), the watch does not **start** a switch to the
  fallback: the quiet belongs to the live source and `aired-live` owns that decision (it
  takes a quiet covering source off after its `silence_seconds`). The count starts again
  when the cover ends. This reads the output's own field, so a dead `aired-live` (no
  blocks, so no cover at the output) puts the watch back in force by itself.
- A switch already in place is not ended by a cover starting.

## 9. Alarms

Keys are stable; texts may change. Each alarm is the object `control-api-v2.md` section 11
describes, with the same field names as every other alarm: `text`, and the three parts
`happened` (what happened), `doing` (what Aired is doing about it), `todo` (what a person
should do), plus `needs_person`. Track LIVE-D raises them through Plan 4's `AlarmText`.
Names in quotes are filled in.

| Key | Severity | Raised when | Cleared when |
|---|---|---|---|
| `live-down` | critical if a source should be on air (an open log window or a grant in force), else warning | `live.ring`'s heartbeat is older than 2 s (not in the first 15 s) | it runs again |
| `live-missing:<source>` | critical | a `missing` event | the source goes on air, or its window ends |
| `live-dropped:<source>` | critical inside a log window, else warning | a `run_end` with `dropped` | that source is on air again, or 30 minutes later |
| `live-silent:<source>` | warning | a `run_end` with `silent` | it is on air again, or 30 minutes later |
| `live-input-lost:<source>` | critical if it was on air or its window is open, else warning | `input_lost` | `input_back` |
| `live-long:<source>` | warning | 10 minutes before the open-ended limit | it comes off air |
| `live-late` | warning | late blocks in 3 of the last 10 seconds while a source is on air | 60 s without one |
| `live-poor:<source>` | warning | a phone on air with over 5 % of its audio concealed for 30 s, or 3 stalls in 5 minutes | 2 minutes better, or it comes off air |
| `live-unknown-device` | warning | 10 refused handshakes within a minute | 10 minutes later |
| `live-port` | critical if phones are enabled | `port_taken` | the port opens |
| `live-plan` | warning | `plan_unreadable` while a cover with `cover_spots: false` is on | it reads again |
| `live-request:<source>` | info | a phone asked to go on air and was not allowed to start itself | answered, or 60 s later |
| `pairing-waiting:<device>` | info | a phone waits for Allow | allowed, refused, or the invite runs out |
| `recording-failed:<name>` | warning | a recording failed | a recording of that name succeeds, or a day later |
| `stream-down:<name>` | warning | no server of the stream connected for 15 s | one connects |
| `stream-password:<name>` | warning | a server refused the password | it connects |
| `stream-in-use:<name>` | warning | a server says another source is connected | it connects |
| `stream-slow:<name>` | warning | audio was thrown away for a slow connection in 3 of the last 10 minutes | 10 minutes without |
| `stream-titles:<name>` | warning | sending the title failed 10 times in a row | one is accepted |
| `stream-no-mp3` | warning | an mp3 stream is set up and `aired-mp3enc` is missing or will not start | it starts |
| `closure-down` | warning | (track H) the closure device does not answer | it answers |
| `relay-unreachable` | — | **deferred, not built now** | |
| `priority-on:<source>` | — | not in this build (4.8) | |

`crash-loop:live`, `crash-loop:stream`, `unknown-process:…`, `hung-not-killed:…` and
`status-unreadable:…` apply to the new processes through the existing rules.

**The three sentences.** No sentence names a button, a tab or a menu: each says the action
in words that are true on the built-in page and in the app alike (controller's ruling,
2026-12-11). Where there is nothing to do, `todo` starts with Plan 4's fixed sentence "You
do not need to do anything."

| Key | `happened` | `doing` | `todo` | `needs_person` |
|---|---|---|---|---|
| `live-down` | The live-audio part of Aired stopped. | Aired is starting it again. The station is playing its log. | You do not need to do anything. If this keeps happening, tell whoever looks after Aired. | false |
| `live-missing` | The 9:00 show has no audio from 'Satellite 1'. | The log is playing instead. Aired will put the show on air if audio appears. | Check that 'Satellite 1' is switched on and connected. | true |
| `live-dropped` | 'Sam's phone' lost its connection and is off the air. | The station went back to its log at 7:42:10 pm. | When the talent has reconnected, put them on air again from the studio, or let them do it themselves if this station allows that. | true |
| `live-silent` | 'Studio' was silent for 10 seconds. | The station went back to its log. | Put it on air again when it has sound. | false |
| `live-input-lost` | The sound input 'Line In' for 'Satellite 1' disappeared. | The station is playing its log. Aired keeps trying to open the input again. | Check the cable or the device. | true |
| `live-long` | 'Sam's phone' has been on air for 3 hours 50 minutes with no end time. | Aired will take it off the air at 4 hours. | To go on, put it on air again with an end time. | true |
| `live-late` | Live audio is arriving late because this PC is busy. | Aired plays the log in the gaps. Short gaps may be heard in live sources. | Close other programs on this PC, or raise the live lead in the station's settings. | false |
| `live-poor` | 'Sam's phone' has a poor connection: 12 % of its audio is being patched. | Aired has lowered its sound quality to keep it connected. | Ask the talent to move closer to the Wi-Fi. | false |
| `live-unknown-device` | A phone that is not paired with this station keeps trying to connect. | Aired is refusing it. | You do not need to do anything. If the phone is yours, pair it with this station as a new phone. | false |
| `live-port` | Aired could not open its network port (49152) for phones. | Phones cannot connect. Aired keeps trying. | Close the other program using that port, or restart the PC. | true |
| `live-plan` | Aired cannot read the log's plan. | 'Sam's phone' stays on air; breaks will not interrupt it until this clears. | Load today's log again. | true |
| `live-request` | 'Sam's phone' asks to go on air. | Aired is waiting for someone at the station. Nothing has changed on air. | Put this phone on air if you want it on. If not, you do not need to do anything: the request goes away in a minute. | true |
| `pairing-waiting` | 'Sam's phone' wants to be a remote for WXYZ-FM. | Aired is waiting for someone at the station. The phone cannot do anything yet. | Allow this phone if you know it. If you do not, refuse it. | true |
| `recording-failed` | Today's 'network-news-0900' did not record. | The last good recording is still there and will play instead. | Check the source, then record again if there is time. | true |
| `stream-down` | The internet stream 'Website' is not reaching its server. | Aired keeps trying. Listeners online hear nothing. The transmitter is not affected. | Check this PC's internet connection. | false |
| `stream-password` | The stream server refused the password for 'Website'. | Aired tries again once a minute. | Check the password in this stream's settings. | true |
| `stream-in-use` | Another encoder is already connected to the address of 'Website'. | Aired tries again once a minute. | Stop the other encoder, or check the address in this stream's settings. | true |
| `stream-slow` | The internet connection is too slow for 'Website' at 128 kbps. | Aired is dropping some audio to keep up. | Choose a lower sound quality for this stream. | true |
| `stream-titles` | The stream server for 'Website' is not accepting song titles. | The audio is not affected. Aired keeps trying. | You do not need to do anything. If it goes on, you can turn song titles off for this stream. | false |
| `stream-no-mp3` | The MP3 part of Aired is missing or will not start. | MP3 streams are off. Opus streams and the transmitter are not affected. | Install Aired again. | true |

`text` (the one-line form) is the three parts joined with spaces, as Plan 4's
`AlarmText::one_line` makes it for every alarm.

**`recording-failed`, not `record-failed`.** The design called this key
`record-failed:<name>`. `record-failed:<process>` already exists in the code with another
meaning (the supervisor could not write a process's child record: `docs/engine/station.md`),
so the recording's key has its own stem.

Examples: `alarm.live-dropped`, `alarm.live-request`, `alarm.pairing-waiting`,
`alarm.stream-down`; every stem of this section is in `alarms.catalogue` under `live`.

## 10. Calls made on this page

| # | Call | Cost if wrong |
|---|---|---|
| A1 | `phones.port` is kept across restarts | 2.1 |
| A2 | Relay settings are not accepted yet; `priority: true` and `https://` and `aac` are refused with a sentence | a settings file written for a later build fails the check instead of being half-obeyed |
| A3 | Grants that ended are kept in `state/live-ended.jsonl` | 3.2 |
| A4 | Levels and phone figures go through `live-status.json` (4 a second), not the events file | meters are up to 0.25 s old plus the status maker's 0.25 s |
| A5 | `aired-live` reaches the supervisor only through the control API on 127.0.0.1 (commands) and files (everything else) | when Project 4 adds rights, `aired-live` needs a token of its own |
| A6 | The supervisor is the only writer of the device and invite files | pairing waits while the supervisor is down |
| A7 | `live_off` is always 200 | a client cannot tell "took it off" from "was not on" except by `detail` |
| A8 | `live_on` gains `at: "after_item"` and `until: "next_timed_item"`; with no `until` and no log window the station's `default_until` decides (provisionally `next_timed_item`) | 4.1; changing the default is one word in the settings table |
| A9 | A talent may start only inside a `talent_may_start` window, under a `may_start`, or when the station's `phones.may_start_themselves` is on (off by default); otherwise the studio sees a request and the phone is told it is waiting | a one-person station turns the setting on once |
| A10 | `live_level` survives restarts | a trim set in a hurry stays until changed |
| A11 | A break without `break_id`s is a run of consecutive spots | a log that mixes spots and other items in a break without ids gets a shorter "break" |
| A12 | A stop does not end a grant | pressing Back to log puts a still-talking remote back on air |
| A13 | (struck at the reconciliation) `remotes` is not sent; `live.sources` is the one place | section 6 |
| A14 | The silence watch reads the output's own covered bit | section 8 |
| A15 | `stream-titles`, `stream-no-mp3`, `live-port`, `live-plan`, `live-request`, `pairing-waiting` are alarm keys the design did not list | more keys to translate |
| A16 | A phone's request that needs the studio is answered 202 `asked_studio`, not 403 | 4.2. A client that treats every non-200 as a failure shows "not done" while the studio is in fact being asked |
| A17 | Rights and the assistant's limits for every command and route of this page (4.9, 5.1), on the main design's three levels and its section 16 | loosening is one cell; tightening later would break a promise |
| A18 | An assistant cannot remove a phone that is on air; it asks for `live_off` first (the design let it ask a person for the removal itself) | one more step for an assistant; one waiting mechanism instead of two |
| A19 | The recording alarm's stem is `recording-failed` | section 9 |
| A20 | A command names a live source in `live_source`; `source` stays the audit label | section 4. The files and the status still say `source`, so the supervisor renames the field once, where it writes `live.jsonl` |

## 11. Not in Project 6

**The log waits for the talent** (an item that does not start until a person presses Start) is not built now: it belongs to a later plan written jointly by Project 4 and Project 6, and until that plan exists the capability `live_assist` is never listed and nothing in this contract depends on it.

**Hot buttons (carts)** are not built now: they belong to the same later joint plan, and until it exists the capability `carts` is never listed and nothing in this contract depends on them.

(The same two sentences are in `docs/api/control-api-v2.md`, section 17.)
