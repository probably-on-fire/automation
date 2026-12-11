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
  This holds only for a log that was published before that stretch began. A log published
  while a stretch is on air takes over when the stretch ends by itself, so its first hard item
  does not cut the stretch short and may be joined part-way. For a log whose only hard item is
  its first (the import-playlist shape) the stretch is the whole day: publish day N+1's log
  before day N's first hard item, or day N over-runs into day N+1.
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
  unit. A segment with no hard item at its start is reported once (`no_hard_anchor`) and
  anchored on its first item. `import-playlist` makes the first item of every day's log hard.
- **Make the first item of every log hard.** A log is valid without it, and is loaded and
  played, but the supervisor warns (`log-first-item-not-hard:<date>`): a stretch with no hard
  item is timed from the first item of the oldest log the engines still read, and that
  moves on as days pass. A station whose logs have no hard item at all, once it is more than
  a week old, **jumps on air at every UTC midnight, in every time zone** (the same sweep
  records this as what happens; it is not fixed). One hard item anywhere in each day's log
  is enough to avoid it. `aired_log::check_for_air` is the check; whether to refuse such logs outright
  is an open decision.
- **`command` items do nothing yet.** They take no time in the running order and are otherwise
  ignored. What commands mean comes with the station runtime (Plan 3).

## Helpers

`Item::start_block()` is the start in 10 ms blocks since the Unix epoch (UTC, rounded down), so
the same instant gives the same block whatever offset it was written with. `Log::fnv()` is the
FNV-1a 64 hash of the canonical JSON from `to_json`, used to tell whether a log changed and to
check a published version. `read_published`, `in_force` and `load_version` read the published
list the way engines do.
