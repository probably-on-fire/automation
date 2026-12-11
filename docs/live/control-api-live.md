# Live sources and streams: settings, files, commands, routes, status and alarms

Contract for Project 6 (design sections 7, 13, 15, 17). Written before any code. It slots
into the control API as it is today (`docs/engine/station.md`, "The control API") and into
the app's contract that Project 4 is writing (`docs/api/control-api-v2.md`, another
worktree; not seen when this was written).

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
  422 cannot be used, 500 failed inside, 503 busy or not taken.
- A command goes to `POST …/commands` with `reason` (required, 1–200 characters), `who`
  (optional), `source` (optional label) and `request_id` (optional; the same id within 10
  minutes is answered with the first answer and not carried out again). The answer is
  `{"from_block", "heard_at", "detail", "duplicate", "unchanged", "date"}`.
- Every command received is one line in `state/audit.jsonl`.
- **Additions to the status only ever add fields. A client ignores fields it does not
  know.** Unknown fields in a request body stay an error (400), as today.
- Ids in a path or query are taken only as written; nothing is decoded.

New `source` labels for the audit: `phone` (a command that came in over a remote link; `who`
is the phone's name) and `closure` (from `aired-gpio`).

## 2. Settings

### 2.1 `aired.json`, per station

```json
"live": {
  "lead_blocks": 3,
  "ceiling_dbfs": -3.0,
  "over_gain_db": -15.0,
  "fade_on_ms": 30, "log_down_ms": 300, "log_down_hot_ms": 100, "log_up_ms": 200,
  "max_open_hours": 4,
  "sources": [
    { "id": "sat-1", "name": "Satellite 1", "type": "card", "backend": "cpal",
      "host_api": null, "device": "Line In", "first_channel": 1, "channels": 2,
      "gain_db": 0.0, "silence_seconds": 10, "priority": false }
  ],
  "phones": { "enabled": true, "port": 0, "max_connected": 4, "max_on_air": 2,
              "grace_seconds": 5, "delay_mode": "balanced", "silence_seconds": 10,
              "stereo": false }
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
| `phones.grace_seconds` | 5 | 0 to 15. |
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
{"command":"live_on","source":"phone:7f3a9c0b12de4455","mode":"cover","until":"2026-12-12T20:30:00-05:00","reason":"football"}
{"command":"live_on","source":"studio","at":"after_item","item_id":"i004","log_date":"2026-12-12","reason":"interview"}
{"command":"live_off","source":"phone:7f3a9c0b12de4455","reason":"game over"}
{"command":"live_off","source":"all","reason":"wrong feed"}
{"command":"live_level","source":"studio","gain_db":-4.0,"reason":"too hot"}
{"command":"live_may_start","source":"phone:7f3a9c0b12de4455","until":"2026-12-12T22:00:00-05:00","reason":"Sam is at the game"}
{"command":"start_break","break_id":"B1920","reason":"talent"}
{"command":"record_start","source":"sat-1","name":"network-news-0900","max_seconds":3600,"reason":"…"}
{"command":"record_stop","name":"network-news-0900","reason":"…"}
{"command":"closure","input":"sat-break","state":"closed","reason":"closure"}
```

**When a live command is heard.** `from_block` = the furthest playhead + `lead_blocks` + 2:
about 50 ms after the command is taken (not the 0.5 s of commands the engines carry out).
`heard_at` is that block's time. `start_break` is an engine command and keeps the engines'
timing.

### 4.1 `live_on`

| Field | |
|---|---|
| `source` | a source id, or `phone:<device id>` |
| `mode` | `cover` or `over`. Left out: the mode of the log window open for this source, else `cover` |
| `until` | optional RFC 3339 time, at most 24 h ahead; or the text `"next_timed_item"` (the next hard item of the log, resolved when the command is taken). Left out: the open log window's `until`, else now + `max_open_hours` |
| `at` | `"now"` (default) or `"after_item"`: at the planned end of the item on air. With `after_item` the command **names the item it expects** (`item_id`, `log_date`, both required) and is refused 409 if another item is on air by then, exactly as a named skip is |

Refused, with the sentence shown:

- 404 unknown source: "There is no live source called 'x'."
- 409 no audio: "'Sam's phone' is connected but silent, so it was not put on air." /
  "'Sam's phone' is not connected." / "'Satellite 1' has no sound input open."
- 409 "'Studio' is already on air."
- 409 "Two phones are already on air (the most this station allows)."
- 409 "The station is stopped. Press Back to log first."
- 403 (only when it came from a phone): "Ask the studio to put you on air." (4.2)
- 503 "The live-audio part of Aired is not running, so nothing was put on air."

Done: one `on` line in `live.jsonl`; `detail` such as "'Sam's phone' goes on air now, until
8:30 pm." A new grant for a source that has one replaces it (`replaced`).

**Different from the design:** `at` and `"next_timed_item"` are additions, for Project 4's
"Go live after this song" and "a fixed-time item takes the air from a remote" (see
`app-interface.md`, section 6). **Call:** both are resolved to a block once, when the
command is taken; if a skip then moves the item's end, an `after_item` start is planned
again by the supervisor (a newer `on` line for the same grant). *Cost if wrong:* a go-live
that lands a moment before or after the song's real end.

### 4.2 When a phone's talent may put themselves on air

A `request_air` from a phone becomes `live_on` for that phone, `source: "phone"`. It is
carried out only if, at that moment, one of these is true:

1. a `live` item of the log is open for that phone (or for `phone:any`) with
   `talent_may_start: true`; or
2. a `may_start` record is in force for that phone (`live_may_start`, an operator's "this
   phone may put itself on air until …").

Otherwise it is answered 403 and the request is shown to the studio: it appears in
`GET …/live` under `requests` for 60 seconds ("Sam's phone asks to go on air"), where an
operator's own `live_on` answers it. Every phone start has a 3 s count-in the talent hears.

**After a drop** the same rule applies again from the start: nothing is automatic.

### 4.3 `live_off`

`source`: an id, `phone:<device id>`, or `all`. **Always answered 200**, also when nothing
was on air from that source ("'Studio' was not on air."), so the way back to the log can
never fail for a reason of state. It writes an `off` line. It never causes silence. It does
not take away a `may_start`.

### 4.4 `live_level`, `live_may_start`

- `live_level`: `gain_db` −40 to +20. 404 for an unknown source.
- `live_may_start`: a phone source only; `until` required, at most 12 h ahead. With
  `"until": null` it is taken away.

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

### 4.6 Stop and live

A stopped station is silent, live sources included: `aired-live` reads `commands.jsonl`
with the engines' rule and fades to silence and back with the same fade. A stop does not
end a grant: after Back to log a source still inside its grant and still sending audio is
on air again. (`live_on` while stopped is refused: 4.1.)

### 4.7 `record_start`, `record_stop`, `closure`

- `record_start`: `name` `^[a-z0-9-]{1,64}$`; `max_seconds` 1 to 21600; refused 409 while
  `disk-low` is active or that name is already recording.
- `closure`: `input` is a name from the closures settings (track H); `state` `closed` or
  `open`. The supervisor audits it and carries out the action the settings map it to (for
  example `start_break`). 404 for an unknown input.

### 4.8 Priority (emergency pass-through)

Not switched on in this build (2.1). When it is: no command, phone, closure mapping or
assistant can take a priority source off air or lower it; `live_off all` leaves it on.

## 5. Routes

| Route | Answers |
|---|---|
| `GET …/live` | `{"running": true, "age_ms": 120, "sources": [ … 3.5's objects … ], "on_air": ["sat-1"], "window": {"log_item","log_date","source","title","from","until","mode","cover_spots","talent_may_start"} or null, "next_window": the same or null, "grants": [{"grant","source","mode","from","until","by"}], "requests": [{"source","name","asked"}], "phones": {"enabled","port","addresses":["192.168.1.5"]}}`. 404 when the station has no `live` section. `running` false and the last known sources when `aired-live` is down |
| `POST …/live/invites` | body `{"who": "Pat"}`; answers `{"link": "aired://pair?…", "qr_svg": "<svg …>", "expires": "<RFC 3339>"}`. At most 5 invites in force. 409 when phones are off |
| `GET …/live/devices` | `{"devices": [{"id","name","state","paired","by","last_seen","connected","on_air"}]}` |
| `POST …/live/devices/<id>/allow` | body `{"who": "Pat"}`. Allows a `waiting` phone. 404 unknown; 409 not waiting |
| `DELETE …/live/devices/<id>` | body `{"who","reason"}`. Refuses a waiting phone or removes a paired one; if it is on air it is taken off first (`revoked`) |
| `GET …/streams` | `{"streams": [ 2.2's objects without `password`, each with `"status"`: 3.7's object for it ]}` |
| `PUT …/streams/<name>` | a stream (2.2) and `"reason"`. A `password` left out or null keeps the one stored. Restarts `aired-stream`; the answer's `detail` says "Online listeners hear a break of a second or two." 422 with the sentence for a setting that cannot be used |
| `DELETE …/streams/<name>` | body `{"reason"}` |
| `POST …/streams/test` | a stream as for PUT (not saved). Connects, signs in, sends 5 s of the station, and answers `{"ok": true, "text": "It works. Listeners can hear you at http://…", "listen_url": "http://…"}` or `{"ok": false, "text": "The server answered, but refused the password."}`. Takes up to 15 s; one test at a time (503 otherwise) |
| `GET …/status` | gains the fields of section 6 |
| `GET …/aired` | gains live rows and `covered` (section 7) |

Device ids are 16 lowercase hex characters; stream names follow 2.2.

Pairing and device routes are audited (as commands named `invite`, `device_allow`,
`device_remove`, `stream_put`, `stream_delete`, `stream_test`).

**"A person presses Allow."** The API today has one token and cannot tell a person from a
script. Until Project 4's rights exist, `allow` is open to whoever holds the token. When
they exist it needs the `admin` right and is never open to an assistant's token.

## 6. Status fields

Added to `GET …/status` and the live status WebSocket:

```json
"live": { "running": true,
          "on_air": [ { "source": "phone:7f3a9c0b12de4455", "name": "Sam's phone", "type": "phone",
                        "mode": "cover", "title": "Friday Night Football",
                        "since": "2026-12-12T19:00:03-05:00", "until": "2026-12-12T21:30:00-05:00",
                        "state": "on_air", "peak_db": -12.0 } ],
          "window": { "log_item": "L1900", "source": "phone:any", "until": "2026-12-12T21:30:00-05:00" },
          "connected": 2, "requests": 0, "late": false },
"remotes": [ { "source": "phone:7f3a9c0b12de4455", "who": "Sam's phone", "state": "on_air",
               "since": "2026-12-12T19:00:03-05:00", "level_db": -12.0, "path": "direct",
               "quality": "GOOD", "last_event": null } ],
"streams": [ { "name": "website", "title": "Website", "connected": true } ]
```

and each entry of `outputs` gains `"live_class": "none" | "over" | "cover" | "priority"`
(from the output's own control file: what that output really mixed last).

- `live` is null when the station has no `live` section; `streams` is `[]` with none.
- `remotes` is the phones only, in the words Project 4's design asks for: `state` is
  `ready` (our `standby` or `connected`), `on_air` (our `on_air` and `stalled`), `in_break`,
  `lost` (dropped within the last 60 s). `last_event` says in plain words when a drop or a
  timed item took the air ("Dropped at 7:42:10 pm. The station went back to its log.").
  **Call:** both `live` and `remotes` are sent, the second derived from the first, so the
  app's contract and this one each find their own names. *Cost if wrong:* two views of one
  thing; the controller may strike either.
- The status page's headline gains **LIVE** ("Sam's phone is on air", with "The log is at:
  <title>" under it) whenever the main output's `live_class` is `cover` or `priority`.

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

Keys are stable; texts may change. Each alarm has the existing `text` and, for the app
(Project 4, section 12 D), three sentences and one flag: `what` (what happened), `doing`
(what Aired did), `action` (what to do), `needs_person`. Names in quotes are filled in.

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
| `record-failed:<name>` | warning | a recording failed | a recording of that name succeeds, or a day later |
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

**The three sentences.**

| Key | what | doing | action | needs person |
|---|---|---|---|---|
| `live-down` | The live-audio part of Aired stopped. | Aired is starting it again. The station is playing its log. | Nothing, unless this keeps happening: then call for help. | no |
| `live-missing` | The 9:00 show has no audio from 'Satellite 1'. | The log is playing instead. Aired will put the show on if audio appears. | Check that 'Satellite 1' is switched on and connected. | yes |
| `live-dropped` | 'Sam's phone' lost its connection and is off the air. | The station went back to its log at 7:42:10 pm. | The talent can reconnect; then press Put on air (or they press On Air if allowed). | yes |
| `live-silent` | 'Studio' was silent for 10 seconds. | The station went back to its log. | Put it on air again when it has sound. | no |
| `live-input-lost` | The sound input 'Line In' for 'Satellite 1' disappeared. | The station is playing its log. Aired keeps trying to open the input again. | Check the cable or the device. | yes |
| `live-long` | 'Sam's phone' has been on air for 3 hours 50 minutes with no end time. | Aired will take it off the air at 4 hours. | To go on, put it on air again with an end time. | yes |
| `live-late` | Live audio is arriving late because this PC is busy. | Aired plays the log in the gaps. Short gaps may be heard in live sources. | Close other programs on this PC, or raise the live lead in the settings. | no |
| `live-poor` | 'Sam's phone' has a poor connection: 12 % of its audio is being patched. | Aired has lowered its sound quality to keep it connected. | Ask the talent to move closer to the Wi-Fi. | no |
| `live-unknown-device` | A phone that is not paired with this station keeps trying to connect. | Aired is refusing it. | If it is yours, pair it with Add a phone. Otherwise nothing. | no |
| `live-port` | Aired could not open its network port (49152) for phones. | Phones cannot connect. Aired keeps trying. | Close the other program using that port, or restart the PC. | yes |
| `live-plan` | Aired cannot read the log's plan. | 'Sam's phone' stays on air; breaks will not interrupt it until this clears. | Reload today's log. | yes |
| `live-request` | 'Sam's phone' asks to go on air. | Nothing yet. | Press Put on air, or ignore it. | yes |
| `pairing-waiting` | 'Sam's phone' wants to be a remote for WXYZ-FM. | Nothing yet. | Press Allow if you know this phone. Otherwise press Refuse. | yes |
| `record-failed` | Today's 'network-news-0900' did not record. | The last good recording is still there and will play instead. | Check the source, then record again if there is time. | yes |
| `stream-down` | The internet stream 'Website' is not reaching its server. | Aired keeps trying. Listeners online hear nothing. The transmitter is not affected. | Check this PC's internet connection. | no |
| `stream-password` | The stream server refused the password for 'Website'. | Aired tries again once a minute. | Check the password in Streams. | yes |
| `stream-in-use` | Another encoder is already connected to the address of 'Website'. | Aired tries again once a minute. | Stop the other encoder, or check the address in Streams. | yes |
| `stream-slow` | The internet connection is too slow for 'Website' at 128 kbps. | Aired is dropping some audio to keep up. | Try the Saver setting in Streams. | yes |
| `stream-titles` | The stream server for 'Website' is not accepting song titles. | The audio is not affected. Aired keeps trying. | Nothing, or turn titles off for this stream. | no |
| `stream-no-mp3` | The MP3 part of Aired is missing or will not start. | MP3 streams are off. Opus streams and the transmitter are not affected. | Install Aired again. | yes |

`text` (the one-line form today's page shows) is `what` and `doing` joined.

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
| A8 | `live_on` gains `at: "after_item"` and `until: "next_timed_item"` | 4.1 |
| A9 | A talent may start only inside a `talent_may_start` window or a `may_start`; otherwise the studio sees a request | a one-person station must tick "may put itself on air" once per remote |
| A10 | `live_level` survives restarts | a trim set in a hurry stays until changed |
| A11 | A break without `break_id`s is a run of consecutive spots | a log that mixes spots and other items in a break without ids gets a shorter "break" |
| A12 | A stop does not end a grant | pressing Back to log puts a still-talking remote back on air |
| A13 | `remotes` is sent beside `live` | section 6 |
| A14 | The silence watch reads the output's own covered bit | section 8 |
| A15 | `stream-titles`, `stream-no-mp3`, `live-port`, `live-plan`, `live-request`, `pairing-waiting` are alarm keys the design did not list | more keys to translate |
