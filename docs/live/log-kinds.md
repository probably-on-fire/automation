# Amendment to the Aired log format: the `live` and `record` kinds

**Status: text to be folded into `docs/engine/log-format.md` later.** That file belongs to
another track and is not edited here. Design sections 7.1 and 12.3. Lines starting
**Call:** are decisions made while writing this, each with its cost if wrong.

The two sections below are written as they would read inside `log-format.md`. "What this
means for the code" at the end is for the builders and would not be folded in.

---

## For "Fields": two kinds that are not part of the running order

`kind` may also be **`live`** or **`record`**. Items of these kinds are **side items**: they
sit in the same `items` list, but they are not part of the running order. They take no
time, they are never an anchor, and **engines never see them**. A log plays exactly the
same blocks with its side items as without them.

```json
{ "id": "L0900", "kind": "live",
  "time": "2026-12-12T09:00:00-05:00", "until": "2026-12-12T10:00:00-05:00",
  "source": "sat-1", "mode": "cover", "cover_spots": false, "talent_may_start": false,
  "title": "The Morning Network Show" }

{ "id": "R0900", "kind": "record",
  "time": "2026-12-12T09:00:00-05:00", "until": "2026-12-12T09:05:00-05:00",
  "source": "sat-1", "name": "network-news-0900", "title": "Network News" }
```

**A `live` item** opens a window in which a live source is on air over the log.

| Field | Meaning |
|---|---|
| `id` | Required. Unique among **all** items of the log, side items included. Same rule as every id. |
| `time` | Required. When the window opens, RFC 3339 with an offset. To the block (10 ms). |
| `until` | Required. When it closes. After `time`, and at most 24 hours after it. |
| `source` | Required. A source id from the station's settings (`sat-1`), a paired phone (`phone:` and its 16-character device id), or `phone:any` (any phone paired with this station). 1 to 64 characters of `a-z 0-9 - :`. Whether the source exists is not checked when the log is loaded: a log may be written before a phone is paired. |
| `mode` | `cover` (default: the live source replaces the log on air; the log keeps moving underneath, silent) or `over` (the live source on top of the log, the log lowered). |
| `cover_spots` | Default `false`: **items of kind `spot` are never covered.** When the log underneath reaches a spot, the live audio fades out, the break plays, and the live audio returns after the break's last item. `true` only for a show that carries its own commercials. |
| `talent_may_start` | Default `false`. For a phone: `false` means the window opens with the phone in standby and it goes on air when an operator says so; `true` means the talent's own On Air button works inside the window. Card sources ignore it and go on at `time`. |
| `title` | Optional. What the status page, the stream and the record show. |
| `hour` | Optional, as for any item. |

**A `record` item** records a source to a file for later play.

| Field | Meaning |
|---|---|
| `id`, `time`, `until`, `source`, `title`, `hour` | As for `live`, except: `until` at most 6 hours after `time`; `source` must be a card source id (not a phone). |
| `name` | Required. 1 to 64 characters of `a-z 0-9 -`. The recording becomes `audio/recordings/<name>.wav` when it is complete, replacing the one before of that name. A later item plays it like any file. |

Fields a side item must **not** have: `audio`, `segue`, `droppable`, `break_id`, `artist`,
`command`. `timing` may be written (a scheduler may write `"hard"` to say "exactly then")
and is ignored: a side item is always exact and is never one of the log's hard items.

## For "Rules"

- Side items are **outside** these rules of the running order: "item times must not go
  backwards", "two `hard` items may not start at the same instant", "a log with no hard
  item is read as if its first item were hard". A `live` item at 09:00 and a hard song at
  09:00 are fine together, and a side item written first in the file is not "the first
  item".
- Side items are **inside** these: ids are unique over the whole log; every `time` lies
  within a day of the log's date; a time needs an offset.
- A log needs at least one item that is **not** a side item ("a log with no items is an
  error" counts only the running order): there must be a log to play underneath.
- Two `live` items for the same `source` must not overlap. Two for different sources may
  (two guests); the station's limits decide how many are on air.
- Two `record` items with the same `name` must not overlap.
- An unknown field on a side item is ignored, as on any item. A bad `mode`, a missing
  `until` or `source`, or a field from the "must not have" list is an error that names the
  item.

## For "How a log gets on air"

- **Who reads side items.** Not the engines. The live-audio process (`aired-live`) reads
  the published versions the same way engines do (`read_published`, `in_force`,
  `load_version`): for each block, the newest version in force of the dates from the day
  before the block's UTC date to two days after.
- **A new version takes effect for side items at its `from_block`**, with no "plays alike"
  test: a `live` window that a new version removes or shortens ends at that block (or at
  its new `until`), and one it adds or lengthens opens. This is the one place where
  something already on air can be changed by a reload, because a wrong live window must be
  fixable at once. Reloads take effect about 0.5 s ahead, as always.
- **A version that changes only side items "plays alike"** for the running order (it
  places the same items the same way), so it takes over at once with nothing to hear from
  the engines, and the supervisor does not raise `log-edit-waits` for it.
- **At `time`**, to the block: if the source has audio (connected, and above the silence
  level within the last 2 s), a card source is faded on; a phone is in standby until an
  operator or (with `talent_may_start`) the talent puts it on. With no audio, nothing
  changes on air, the alarm `live-missing` is raised, and a card source is put on the
  moment audio appears.
- **At `until`** it fades off and the log is heard wherever it is by then. A well-made log
  has a hard item at `until`, so a fresh item starts exactly as the show ends.
- **A card source that goes away and comes back inside its window** (silent for too long,
  unplugged) returns by itself after a second of audio. A phone never does.
- **The log underneath is the scheduler's choice**: normally music or a standby show, so
  that a failed remote sounds like the station.

## For the control API (not folded in; settled with `docs/api/control-api-v2.md`)

- `GET …/log` keeps answering the running order under `items`, exactly as today. Side
  items are answered in a list of their own, **`side_items`**, each exactly as the log file
  has it with `id` renamed `item_id` (`log.get.side-items`). The list is there (empty when
  the log has none) on an Aired that lists the capability `live`.
- **An editor must carry side items through.** A log file made from a `GET …/log` answer
  (`control-api-v2.md` 13.2) is the running items followed by every entry of `side_items`,
  unchanged unless the person edited that window. An app that does not know side items
  still copies them. `PUT …/log` and `POST …/log/check` read the body with `parse_file`, so
  nothing is dropped on the way in.
- An assistant may add or change a `live` or `record` item only in a part of the log that
  is not on air, with a reason (`control-api-v2.md` 3.4 and 13.4): a window that is open
  now can be changed only by a person.

---

## What this means for the code (not folded in)

Checked in the code at `791ecb97`:

- Today a `command` item with `timing: "hard"` **is** an anchor (`Log::fixed_start` and
  `fixed_starts` do not look at the kind; `timeline.rs` only treats `Kind::Command` as
  taking no time). So "treat `live` exactly like `command`" (design 7.1) would let a `live`
  item cut the song on air at 09:00 and would collide with a hard song at the same instant
  (`HardTimesCollide`). The design's own example has `"timing": "hard"` on a `live` item.
- `Item { … }` **and `Log { … }`** are built field by field in `aired-library`,
  `aired-bakeoff` and `aired-engine`'s tests, which no track may edit. A new field on
  either, or a new variant of `Kind` that some `match` there does not cover, would break
  them. So the design's "`aired-log` accepts the new kind and fields" cannot be done by
  adding to those three types.

**Call:** `Log`, `Item` and `Kind` are **not changed at all**. Side items get types of
their own and a log file is read as a pair:

```rust
pub struct LogFile { pub log: Log, pub side: SideItems }                     // NEW
pub struct SideItems { pub live: Vec<LiveItem>, pub record: Vec<RecordItem> } // NEW
```

- `parse_file` reads the pair; today's `parse` returns `parse_file(..)?.log`, so every
  existing caller (the engines among them) gets a `Log` whose `items` is byte-for-byte what
  it would be with the side items deleted from the file.
- The canonical JSON of a `LogFile` is the running items, then the `live` items, then the
  `record` items, each list in time order. With no side items it is exactly today's
  `to_json(&log)`, so **the `fnv` of every existing log is unchanged**.
- `Published.fnv` is the `LogFile`'s. `load_version` (what engines call) checks that and
  returns the `Log`. A version that changes only a live window is therefore a new version
  with a new `fnv`, and is not mistaken for "identical, nothing to publish".
- **`aired-render` needs no change**, and `aired-engine` none: that is how the two engines
  stay bit-identical. Signatures: `tracks.md`, track D.

*Cost if wrong:* anything that goes `parse` → `Log` → `publish(&Log)` silently drops the
side items. Today that is the supervisor's log watcher and `reload_log` (track D must move
both to the `LogFile` calls, with a test that a reloaded log keeps its live windows) and
`aired-library import-playlist` (which writes logs of its own that have none). And if a
later feature wants an engine to react to a live window, it will have to ask for the
`LogFile` on purpose; nothing reaches an engine by accident.

**Call:** `timing` on a side item is ignored rather than refused. *Cost if wrong:* a
scheduler author may believe `"soft"` does something.

**Call:** `aired-live` applies a new version to side items at its `from_block` directly
(no "plays alike"). *Cost if wrong:* an edit to a live window takes effect while the
running-order edits in the same version are still waiting for the stretch to end; the two
are independent, and the status page should say so.

**Not decided here:** how `aired-live` knows when the log underneath reaches a spot (for
`cover_spots: false`). It needs the plan the engines follow, skips and `start_break`
included, so it must use `aired_render::Planner` read-only (`tracks.md`, track B). The
alternative, the supervisor telling it, would put the supervisor in the on-air path.
