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
      "command": "stop",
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
| `command` | Optional text, for `command` items. |

Unknown fields are ignored. An unknown `aired_log` version, `kind`, `timing` or `segue` is an
error that names the item.

## Rules

- Times need an offset; a time without one is rejected. Items are ordered by instant, so a
  day with a daylight-saving change simply has 23 or 25 hours between midnights.
- Item times must not go backwards. Equal times are allowed, except that two `hard` items may
  not start at the same instant.
- Ids must be unique.
- Audio paths must be relative: no leading `/`, no `\`, no `..` segment, no drive letter.
- A log with no items is an error.

## Helpers

`Item::start_block()` is the start in 10 ms blocks since the Unix epoch (UTC, rounded down), so
the same instant gives the same block whatever offset it was written with. `Log::fnv()` is the
FNV-1a 64 hash of the canonical JSON from `to_json`, used to tell whether a log changed.
