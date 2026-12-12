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
  `logs/` and publishes at once (`--replace` overwrites the file in `logs/`; publishing a new
  version is always allowed). Every item's time comes from `--start` alone. The version
  is never in force from a block the station has already played or made ready, and never
  from a moment in the past. One function with no I/O decides the block
  (`aired_library::takeover::take_over`; its doc comment numbers what it guarantees, and its
  tests check each guarantee on 20 000 made-up stations). It is given every record found:
  - **the station's sound outputs**: the control files `output-*.ctl` in the station's
    runtime folder (`--runtime-dir` when given, else the runtime folder the station's `watch`
    was started with, which the watch records, as an absolute path, in
    `state/library-runtime-dir`): the block each plays next, and its sign of life;
  - **the station's engines**: their status records `state/status-a.bin`, `status-b.bin`:
    the first block each has not made ready, and its sign of life;
  - **this computer's clock.**

  A record counts only while its program is alive. That is not told by comparing the time
  written in the record with this computer's clock (the record carries the station
  computer's clock; the import may run on another computer, or one of the clocks may be
  wrong): the import watches the records, and a record whose sign of life changes is alive
  (an output writes it every 50 ms, an engine every 100 ms), as old as its *last* change
  (counted from the look before the one that saw it, so a slow computer makes a record look
  older, never fresher). One that has not changed for 2 s is stale. With the station on air
  the import spends about a tenth of a second on this; 2 s when a record is left from a
  program that has stopped, which costs the live records nothing. The watching is a small
  state machine with no clock of its own (`takeover::Watching`), tested without sleeping.
  A field that is 0 or no time at all (outside the years 2000 to 2200) is left out: an
  engine that has just started says it has made ready up to block 0.

  With `P` the furthest block an output plays, `R` the furthest block an engine has made
  ready, `C` the station computer's clock as the newest sign of life tells it, and
  `now` = the later of `P` and `C`, or this computer's clock when there is neither:

  `from_block = max(P + 250, R + 250, now + 250 if an output is seen playing, else now + 800)`

  - **250 blocks (2.5 s) past what is played or made ready**: the largest look-ahead
    (50 blocks), plus 2 s for the publishing itself.
  - **`now` is the station's own time whenever anything of the station tells it.** An engine
    that is alive but idle (its output away for an hour) still says where its output
    stopped; that is no reason to put the log in force from an hour ago, and its sign of
    life says what time it is on the station's computer. A wrong clock on the importing
    computer never decides while the station tells the time.
  - **800 blocks (8 s) past the clock when no output is seen playing**: an output that plays
    unseen (the runtime folder is not known) follows the station's clock to within 5 s, and
    the engines are at most 0.5 s ahead of it: 5.5 s, plus the same 2 s.
  - **Only when nothing of the station is found running: 8 s past this computer's clock.**

  The command says when the log takes over, as a UTC time, and why, in seconds (never in
  blocks). It warns, on stderr, when this computer's clock and the station computer's clock
  (`C`, never an engine's position) are more than 5 s apart: which way, by how much, when
  the log takes over by the station's clock, and to check both clocks or import on the
  station's own computer. It warns in other words when the station is playing or has made
  ready more than 5.5 s ahead of its own clock (after that clock was set back): then the log
  takes over later, and no clock on either computer is called wrong. What was seen of the
  station is read again if more than 1 s has passed before a log is published with it. The
  version is published through `aired_log::publish_checked` with the floor the same answer
  gives (`max(P + 40, R, now)`, always at least 210 blocks below the block): it answers
  "unchanged" for a log identical to the newest version, and otherwise refuses a
  `from_block` below the floor, writing nothing, with an error that gives times.
  A stale record never says what time it is and never brings the take-over forward. It
  does three things:
  - **Ahead of `now` by up to an hour** (a program played ahead of the clock after the clock
    was set back, then stopped): its position is honoured, the log takes over 250 blocks
    past it, and a warning says so. A record left months ago lies behind `now` and changes
    nothing.
  - **More than an hour ahead**: taken for a leftover and not waited for (one bad value must
    not hold every later import back); a warning says so and when to import again if the
    clock really was set back that far.
  - **No record alive at all, but one written within a minute of this computer's clock**:
    Aired cannot tell whether the station is running. It goes by this computer's clock and
    says exactly that, with what to do.
- **Which logs are read.** For each block the engine uses, for the dates from the day before
  the block's UTC date to two days after it, the newest version of each in force at that
  block. Item times must lie within a day of their log's date, so these four are exactly the
  logs that can hold an item scheduled for the block's UTC day or the next: the hard item
  that ends the stretch on air is known from the stretch's first block, in every time zone.
  **A log published while a stretch is on air** (the stretch being what plays from one hard
  item to the next) is treated as if it had been there all along wherever that can be done
  without changing what is already playing. The engines decide at each *change point* (the
  block a version comes into force, and every UTC midnight, where the dates read move on):
  1. **Nothing is on air there:** the new version plays from that block (a stretch that
     began earlier is joined part-way).
  2. **The new version plays alike:** it gives a stretch with the same start that places
     the same items, the same way, up to that block. Then it takes over at that block with
     nothing to hear: an edit further down the log is played, and a hard item it adds closes
     the stretch on time, with fill before it if there is room.
  3. **Otherwise** (it would have dropped, moved or replaced something that has already
     played or is playing, or it would have started the stretch somewhere else) the stretch
     on air plays on **as it was**, to its end, or to the first hard item of the versions
     now in force if that comes first: there it is cut with the hard fade and the hard item
     starts on time. The new version is heard from that moment. **Its changes to items
     before that moment are not heard** (see "An edit that waits" below).
  Nothing inside the engines' look-ahead ever changes, and the answer does not depend on
  when an engine was started. So tomorrow's log can be handed in at any time today,
  playlist-style logs included.
  What the rule does *not* promise:
  - **Joined part-way.** After rule 3 the new version's stretch is entered where the old
    one ended, which can be part-way through a file. That happens when a version comes into
    force after its own hard item's time (too late: the stretch on air ends by itself), and
    also when the new version no longer has the hard item the old stretch was planned to
    end at (say it changes the item on air and moves the 11:00 hard item to 11:05: the old
    stretch still ends at 11:00, with the ending it had planned, and the new log is joined
    there, mid-item, until 11:05 starts on time). An item on air is never jumped *within*
    a stretch; a join part-way happens only at such a boundary.
  - **A cut already under way is finished.** When rule 3 has cut the stretch on air for a
    hard item and a later version takes that hard item out or moves it, the cut is taken
    back or moved with it, unless its 50 ms fade has already begun (the faded audio may be
    on air): then the stretch ends where it was cut. For the same reason a version that
    comes into force inside those 50 ms with a hard item *before* the cut does not get that
    item on time. A hard item always starts on time when its version is in force more than
    50 ms (the hard fade) before it.
  (Until the second review of 2026-12-11 only three dates were read, and east of UTC the
  evening did not yet read the next local day's log.)
- **An edit that waits.** Rule 3 means some edits are not heard where the log shows them.
  The ordinary cases:
  - the edit changes an item that has already played or is playing in the stretch on air
    (the rest of that version waits with it);
  - **the stretch on air started in a log that is no longer read.** Only four dates are
    read, so a stretch that began the evening before last UTC midnight in a log now outside
    them cannot be planned again from its start, and no new version can "play alike". For a
    station at UTC−8 with one hard item a day at 18:00, that is every edit of today's log
    handed in between 16:00 (UTC midnight) and 18:00 local: the old version plays to 18:00.
    The same edit handed in at 15:55 is played. (At UTC−5 with a 23:00 hard item: 19:00 to
    23:00.) Logs whose first item is hard, and logs with no hard item, are not affected;
  - **the edit gives a log with no hard item its first one, or takes its only one away.**
    A log with no hard item starts at its first item; with a hard item it starts at that
    item instead. Either way the stretch the new version gives starts somewhere else, so it
    cannot play alike: a playlist-style log on air at noon, edited to add a hard item at
    15:00 and to change the 13:00 song, plays as it was until 15:00; the 13:00 change is
    not heard, and the 15:00 item starts on time.
  In all of these both engines agree, and the supervisor **says so**: when a version is
  handed in that is not on air from its first block and changes anything before the moment
  it takes over, it raises the alarm `log-edit-waits` (a warning, one line in the alarms
  file and on the status page) naming that moment, and clears it when the moment comes or
  a newer version is on air at once. An edit never waits silently.
  (`Planner::edit_waits_until`, a pure function of the published files.)
- **At a UTC midnight** the dates read move on by a day, and the same rule applies as for a
  new version: where the dates now read play what is on air alike (nearly always: the
  stretch's own logs are still among them) nothing changes; otherwise the stretch on air
  plays on to its end, or to the next hard item. One rule covers both: *what is on air
  plays on; what is new takes over where it plays alike, and otherwise at the stretch's end
  or at a hard item.* (Before 2026-12-11 the stretch on air was planned again at each UTC
  midnight from the dates then read. A station whose log had no hard item between its local
  midnight and the next UTC midnight, which is 14:00 to 20:00 local time in the Americas,
  lost its anchor at that moment and jumped part-way through a file, every day.) Proven by
  a sweep test (`crates/aired-render/tests/midnight_sweep.rs`) over 38 time zones (every
  whole-hour UTC offset from −12 to +14, five half- and quarter-hour offsets, six with a
  daylight-saving change on a judged day) and 8 shapes of log (first item hard; a hard item
  every hour; one hard item at 18:00 or at 06:00 local; a missing day; a day that runs
  short; and two with no hard item at all, one of them running short): hard items start
  exactly on time, nothing is cut or jumped at a UTC or local midnight, and planners
  started at different moments agree. A second sweep hands the next day's log in at six
  moments of the day before; a third hands in a version that cuts the stretch on air and
  then one that takes the cut back, keeps it (inside its fade) or moves it.
- **A bad version is skipped.** A version whose file is missing, unreadable, or does not
  match the fnv in its list line counts as absent: the version before it is used, and the
  engine reports it once (`log_unreadable`, with the date and version).
- **Every engine applies the same rule to the same list**, so engines started before and
  after a publish play the same blocks, as long as the publish's `from_block` is later than
  anything already rendered (which is why publishing tools set it ahead of now).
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
