# Aired log format

A log is one station's schedule for one day. A person or a scheduler drops it in
`<station-dir>/logs/<YYYY-MM-DD>.json`; engines play it only once it is **published** into
`<station-dir>/state/` (see "How a log gets on air" below). The `aired-log` crate reads,
validates, writes and publishes it.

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

## How a log gets on air

(Rewritten 2026-12-10 with the station runtime: logs are published as versions, and a log can
be replaced while the station is on air.)

- **Dropped in `logs/`, published into `state/`.** `logs/<date>.json` is the folder people
  and schedulers look at and write; no engine ever reads it. Publishing
  (`aired_log::publish`) checks the log, copies it to `state/logs/<date>.v<N>.json` (version
  N of that date: 1, 2, 3 ..., never rewritten) and appends one line to `state/logs.jsonl`:
  `{"date":"2026-12-05","version":2,"from_block":B,"fnv":"<16 hex digits>"}`. The version is
  in force from block `B` (10 ms blocks since the Unix epoch). Publishing a log identical to
  the newest version of its date does nothing, unless that version's file cannot be read
  (lost or emptied by a power cut): then it is published again as a new version, which
  repairs it. `aired-library import-playlist` writes
  `logs/` and publishes at once, in force 2 s from now (`--replace` overwrites the file in
  `logs/`; publishing a new version is always allowed). Until the supervisor's log watcher
  arrives, something must publish a log for engines to see it.
- **Which logs are read.** For each block the engine uses, for the dates from the day before
  the block's UTC date to two days after it, the newest version of each in force at that
  block. Item times must lie within a day of their log's date, so these four are exactly the
  logs that can hold an item scheduled for the block's UTC day or the next: the hard item
  that ends the stretch on air is known from the stretch's first block, in every time zone.
  **A log published while a stretch is on air** (the stretch being what plays from one hard
  item to the next) is treated as if it had been there all along wherever that can be done
  without changing what is already playing:
  - if the new version plays the same as the old up to the block it comes into force (same
    start, same items so far), it takes over at that block with nothing to hear: an edit
    further down the log is played, and a hard item it adds closes the stretch on time, with
    fill before it if there is room;
  - if it does not (it would have dropped or moved something that has already played or is
    playing), the stretch on air plays on as it is and is cut, with the hard fade, at the new
    version's first hard item, which starts on time;
  - only a version that comes into force after its own hard item's time is too late: the
    stretch ends by itself and the new one is joined part-way.
  Nothing inside the engines' look-ahead ever changes, the item on air is never jumped
  mid-file, and the answer does not depend on when an engine was started. So tomorrow's log
  can be handed in at any time today, playlist-style logs included.
  (Until the second review of 2026-12-11 only three dates were read, and east of UTC the
  evening did not yet read the next local day's log.)
- **At a UTC midnight nothing changes on air.** The dates read move on by a day there, but
  the stretch on air plays to its end as it is, exactly as when a new version is published
  (the rule below): the newly read dates take over when it ends. One rule covers both: *a
  stretch on air never changes; a new version, or the dates moving on, takes effect when it
  ends.* (Before 2026-12-11 the stretch on air was planned again at each UTC midnight from
  the dates then read. A station whose log had no hard item between its local midnight and
  the next UTC midnight, which is 14:00 to 20:00 local time in the Americas, lost its
  anchor at that moment and jumped part-way through a file, every day.) Proven by a sweep
  test over every whole-hour UTC offset from −12 to +14 and five shapes of log with at
  least one hard item a day (`crates/aired-render/tests/midnight_sweep.rs`): hard items
  start exactly on time and nothing is cut or jumped at a UTC or local midnight.
- **A bad version is skipped.** A version whose file is missing, unreadable, or does not
  match the fnv in its list line counts as absent: the version before it is used, and the
  engine reports it once (`log_unreadable`, with the date and version).
- **The takeover rule.** A stretch already on air finishes under the log it started with. The
  new version takes over at the end of that stretch, usually at the old log's next hard
  item (the top of the hour). From there the stretch the new log gives for that moment plays;
  if the new log moved a timed event earlier than the old one's, that stretch is joined
  part-way through. A hard item the new log adds inside the stretch on air is ignored until
  the stretch ends. Every engine applies the same rule to the same list, so engines started
  before and after a publish play the same blocks, as long as the publish's `from_block` is
  later than anything already rendered (which is why publishing tools set it ahead of now).
  The engines follow these changes back for 7 days and no further (a stretch that has been
  on air for longer than that is not kept), so what an engine does at its start does not
  grow with the station's age.
- **Overlapping logs interleave.** When two logs (for example the end of one local day and the
  start of the next, near midnight UTC) have items in the same stretch of time, they are merged
  by time into one running order. The merge sorts by time, so the merged order can never go
  backwards, hard items included.
- **Hard items anchor segments.** Each stretch from one `hard` item to the next is planned as a
  unit. `import-playlist` makes the first item of every day's log hard.
- **A log with no hard item is read as if its first item were hard.** Its day starts at its
  first item's time; what is still playing from the day before is cut there with the hard
  fade. (This is the only rule under which such a day's start does not depend on how far the
  day before over-ran, which is what made such stations jump at every UTC midnight until
  2026-12-11.) A log that has a hard item later in the day is left as it is: what comes
  before that item runs on from the day before. Only a station's very first stretch, when
  the oldest log read starts with soft items before a hard one, has nothing to pin it: it
  is counted from its first item (the engines' event `no_hard_anchor`, information only).
  `aired_log::check_for_air` still says whether a log's first item is hard, as information.
- **`command` items do nothing yet.** They take no time in the running order and are otherwise
  ignored. What commands mean comes with the station runtime (Plan 3).

## Helpers

`Item::start_block()` is the start in 10 ms blocks since the Unix epoch (UTC, rounded down), so
the same instant gives the same block whatever offset it was written with. `Log::fnv()` is the
FNV-1a 64 hash of the canonical JSON from `to_json`, used to tell whether a log changed and to
check a published version. `read_published`, `in_force` and `load_version` read the published
list the way engines do.
