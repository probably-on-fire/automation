# Aired log format

A log is one station's schedule for one day, stored at
`<station-dir>/logs/<YYYY-MM-DD>.json`. The `aired-log` crate reads, validates and writes it.

## Example

```json
{
  "aired_log": 1,
  "station": "wxyz-fm",
  "date": "2026-12-05",
  "items": [
    {
      "id": "s0001",
      "kind": "song",
      "audio": "music/artist/title.wav",
      "time": "2026-12-05T10:00:00-05:00",
      "timing": "hard",
      "segue": "cue",
      "droppable": false,
      "hour": 10,
      "title": "Title",
      "artist": "Artist"
    },
    {
      "id": "c0001",
      "kind": "command",
      "time": "2026-12-05T10:03:30-05:00",
      "command": "note-only",
      "hour": 10
    }
  ]
}
```

## Fields

Top level: `aired_log` (version, must be `1`), `station`, `date`, `items`.

- `station`: 1 to 32 characters of `a-z`, `0-9` and `-`.
- `date`: `YYYY-MM-DD`.

Each item:

| Field | Meaning |
|---|---|
| `id` | Required. Unique in the log, 1 to 64 characters of `A-Z a-z 0-9 _ -`. |
| `kind` | Required. `song`, `voice_track`, `spot`, `imaging`, `liner`, `id`, `sweeper`, `bed`, `command`. |
| `audio` | Path relative to `<station-dir>/audio`, forward slashes. Required for every kind except `command`, which must not have it. |
| `time` | Required. Scheduled start, RFC 3339 with a UTC offset (`-05:00`, `+00:00` or `Z`). |
| `timing` | `hard`, `soft` or `none` (default `none`). |
| `segue` | `cue` (default) or `cut`. |
| `droppable` | Default `false`. |
| `hour` | Optional, 0 to 24: the log hour the item belongs to. |
| `break_id`, `title`, `artist` | Optional text. |
| `command` | Optional text, for `command` items. Engines do nothing with it yet (see below). |

Unknown fields are ignored. An unknown `aired_log` version, `kind`, `timing` or `segue` is an
error that names the item.

## Rules

- Times need an offset; a time without one is rejected. Items are ordered by instant, so a
  day with a daylight-saving change simply has 23 or 25 hours between midnights.
- Item times must not go backwards. Equal times are allowed, except that two `hard` items may
  not start at the same instant.
- Every item time must lie within a day of the log's date: from 00:00 UTC the day before
  `date` up to (not including) 00:00 UTC two days after it. (Amended during the build,
  2026-12-04: the first version did not check this; a typo'd day or year now fails the log.)
- Ids must be unique.
- Audio paths must be relative: no leading `/`, no `\`, no `..` segment, no drive letter.
- A log with no items is an error.

## How the engine reads logs

(Added during the build, 2026-12-04. These are the renderer's rules, not `aired-log`'s; a log
writer needs both.)

- **The file name is the date.** `logs/2026-12-05.json` must say `"date": "2026-12-05"`. A file
  whose `date` differs, or that does not parse, is treated as absent and reported once
  (`log_unreadable`).
- **Which logs are read.** For each block the engine reads the logs dated the day before, the
  day of, and the day after the block's UTC date, where they exist. That is why item times
  must lie within a day of their log's date.
- **Overlapping logs interleave.** When two logs (for example the end of one local day and the
  start of the next, near midnight UTC) have items in the same stretch of time, they are merged
  by time into one running order. The merge sorts by time, so the merged order can never go
  backwards, hard items included. (Corrected 2026-12-05: this said hard items "must still not
  go backwards across the merge", a rule the merge makes impossible to break.)
- **A loaded log is not read again.** An engine reads a day's log once. Editing or replacing a
  log that an engine has already loaded is not supported in this plan: the engine reports it
  (`log_changed`) and keeps playing the copy it loaded, while an engine started after the edit
  reads the new one, so the two can disagree. `aired-library import-playlist --replace`
  refuses to replace a log dated within a day of today unless `--force-on-air` is given.
  Reloading a log on air with an agreed changeover is Plan 3.
- **A log must be there before its segment starts.** A log that arrives after the hard item that
  opens its first segment has started is not supported.
- **Hard items anchor segments.** Each stretch from one `hard` item to the next is planned as a
  unit. A segment with no hard item at its start is reported once (`no_hard_anchor`) and
  anchored on its first item. `import-playlist` makes the first item of every day's log hard.
- **`command` items do nothing yet.** They take no time in the running order and are otherwise
  ignored. What commands mean comes with the station runtime (Plan 3).

## Helpers

`Item::start_block()` is the start in 10 ms blocks since the Unix epoch (UTC, rounded down), so
the same instant gives the same block whatever offset it was written with. `Log::fnv()` is the
FNV-1a 64 hash of the canonical JSON from `to_json`, used to tell whether a log changed.
