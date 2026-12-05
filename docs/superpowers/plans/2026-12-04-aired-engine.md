# Aired engine — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the bake-off's stand-in engines with the real thing: Aired's log format, the
library (scan, decode check, cue points, loudness, index), the renderer (segues, timed events,
landing on time, daylight saving), the engine process and the fallback player, proven by playing
a generated day through two engines with faults injected and comparing every block that reached
the output with a fault-free render.

**Architecture:** Block *k* of a station's program feed is the 10 ms of audio that starts at
Unix time *k* × 10 ms. What goes in block *k* is a **pure function** of the log, the library
index and a shared skip list, so two engines started at different moments write identical
samples, and an engine that restarts mid-song rejoins exactly. A library process decodes and
measures every file once and writes an append-only SQLite index. Each engine builds a timeline
(which item plays from which frame at which gain) from the log and the index, decodes with
Symphonia, and writes blocks 300 ms ahead of the output's playhead into its ring from Plan 1.
A separate fallback player, sharing no decoding code with the engines, loops ready-made PCM
files into the fallback ring.

**Tech Stack:** Rust (edition 2024, MSRV 1.87 — amended during the build, 2026-12-04: rubato
5.1 needs 1.87; the first text said 1.85; never built with 1.87 itself, only with 1.100), the
Plan 1 workspace. New dependencies, all
permissive: `symphonia` 0.5 (MPL-2.0; features `mp3`, `aac`, `isomp4`, `flac`, `vorbis`, `ogg`,
`wav`, `pcm`; amended 2026-12-05, Task 13: also `mp1`, `mp2`, `alac`, `adpcm`, `caf`, `aiff`), `opus`
0.3 with `audiopus_sys` 0.2 (MIT OR Apache-2.0 and ISC; libopus 1.3.1 vendored and built from
source, BSD-3-Clause; added 2026-12-05, Task 13), `rubato` (MIT), `ebur128` (MIT), `rusqlite` 0.32 with `bundled` (MIT; SQLite is
public domain), `time` 0.3 with `parsing`, `formatting`, `macros` (MIT/Apache-2.0). Already in
the workspace: `memmap2`, `clap`, `serde`, `serde_json`, `windows`, `libc`, `tempfile`.

**Spec:** `docs/superpowers/specs/2026-12-03-aired-design.md`, sections "Project 1 — the playout
engine": Processes (engines, fallback player, library process), Faults both engines share, Logs,
Library and audio. Read with `docs/bakeoff/results/chris-windows.md`, whose lessons this plan
applies.

**Where this sits in project 1.** Plan 2 of 4. Plan 1 (audio core and bake-off) is done. Plan 3
is the station runtime (supervisor, control API, what aired, alarms, live mix, MCP, several
stations). Plan 4 is install and proof.

## Decisions this plan rests on

Chris, 2026-12-04:

- **Look-ahead is 300 ms, adjustable.** This replaces the spec's "100 ms or less". Commands are
  heard up to 0.3 s later; hot buttons (project 4) go through the live path.
- **Test content is generated**, plus **a simple playlist importer (M3U and CSV)** so any folder
  of music can be played as a log. No importer for another automation system's logs yet.
- **Permissive dependencies only** (MIT, Apache-2.0, BSD, MPL-2.0, public domain). Open or closed
  source stays undecided.

Claude's calls, for Chris to overrule when he reads this plan:

1. **OGG/Opus was left out of this plan at first; it is supported since 2026-12-05 (see the
   amendment below).** Original text: Symphonia 0.5 has no Opus decoder. The permissive route is
   the C library libopus (BSD), which means another vendored C build. Left out until Chris says
   he wants it. OGG/Vorbis is in.
   (Amended 2026-12-05, Task 13: Chris said "yes add opus too". Ogg Opus is now supported,
   mono and stereo (channel mapping family 0); surround and other mapping families are refused
   as unsupported. libopus 1.3.1, vendored by `audiopus_sys`, is built from source and linked
   statically on Linux and in the Windows cross-build; no system libopus is used.)
2. **A file must be in the library 60 seconds before the hard event that starts its segment**
   (usually the top of the hour) to play; later than that, a stand-in plays. This is what lets
   two engines agree without talking to each other. (Amended during the build: the first text
   said 60 seconds before the item's own time, which lies in the future when a segment is
   planned, so the answer could still change.)
3. **An item is skipped as "bad" only after two crashes while it was playing** (both engines, or
   one engine twice), not one as the spec says. With one, killing a single healthy engine would
   make the engines disagree and put a jump on air. (Amended during the build, 2026-12-04: a crash is now
   recorded against the item an engine was *decoding* when it died, which includes decoding
   ahead of air and catching up after a restart; so a supervisor or a person hard-killing an
   engine inside a decoder call records a crash against a healthy item. A skip needs two crash
   *episodes* of one item within 10 minutes: both engines dying in one event (a power cut, both
   killed at once) is one episode and never skips; the restarted engines dying on it again is
   the second. Two separate kills that each land inside a decoder call on the same item still
   skip it.)
4. **Replacing the log of a day already on air waits for Plan 3**, which adds "load or reload a
   log" with an agreed changeover block. In this plan engines read a day's log once.
5. **Engines, fallback player and output run at raised process priority** (best effort; no
   administrator rights are asked for).
6. **When nothing is scheduled (a gap, or no log), engines write no blocks**, so the output takes
   the fallback player. Silence *inside* a file is not detected here; that alarm is Plan 3.
   (Amended during the build, 2026-12-04: a gap inside a segment no longer than the 2 s tolerance is written as
   *silence*, so the fallback player does not burst in for under 2 s; only longer gaps and
   no-log are left unwritten. Up to 2 s of true silence can therefore go out; the spec's "no
   silence beyond the station's threshold" makes that Chris's call, to check by ear. A voice
   that fails — its file will not open, no longer matches its index row, or hits a decode or
   read error — leaves its blocks unwritten too, never silence.)
7. **Card-clock drift is Plan 3.** Here the output's block count is the clock.
8. Stand-in for a missing file: one item from the station's fill category.

Calls made during the build (added 2026-12-04, from the build ledger; Chris to confirm or
overrule each):

9. **Per-segment as-of.** Every item in a segment is looked up in the index as of one instant,
   the segment's anchor (its opening hard item) − 60 s, and no engine builds a segment before
   anchor − 30 s. A file must therefore be in the library 60 s before the hard event that opens
   its segment (call 2 as amended).
10. **Crash episodes.** A skip needs two crash episodes of one item (call 3 as amended).
11. **Silence for short gaps.** Gaps of up to 2 s inside a segment are written as silence (call
    6 as amended).
12. **File check at voice open, and each second.** The timeline depends on index rows only; the
    file's size and modification time are checked when a voice opens it and once per second of
    block time while it plays. A mismatch leaves the item's blocks unwritten (fallback), never
    different audio. A file rewritten in place (same inode) can still be read for up to one
    second before the check stops it; replace-by-rename is safe. Versioned copies, which close
    this, are Plan 3.
13. **Fill seed.** The fill chooser starts from FNV(anchor log date, anchor's scheduled program
    frame), nothing from the closing item, so a log that arrives later cannot re-pick fill
    already played.
14. **Crash record at decode time.** The in-flight record (`inflight-<role>.bin`) names the item
    being decoded at that moment, set and cleared around every decoder call; killing an idle
    engine records nothing. Crashes outside decoder calls (log, index, timeline) are not
    attributed to any item, so such a crash loops on fallback with no skip until Plan 3's alarm.
15. **Deep-seek cost accepted.** A voice always decodes from the file's first frame. Restarting
    110 minutes into a 2-hour 44.1 kHz MP3 took 94.7 s on rvc-125 (a 4-minute song: about 3 s);
    the other engine covers. A faster seek that stays bit-identical is a follow-up for Plan 3/4.
16. **An in-place overwrite of a scheduled file plays fallback**, not a stand-in, until the next
    segment (a stand-in is chosen only from index rows as of the anchor). Versioned copies are
    Plan 3.
17. **Clock and drift depend on Plan 3.** Index rows are stamped with the wall clock while
    engines run on block time; card-clock drift and clock steps erode the 30 s margin of call 9.
    Plan 3's clock work must keep block time minus wall time well under 30 s, or stamp rows in
    block time.

Calls made later in the build (added 2026-12-05 by the harness follow-up, from the build
ledger `progress.md` and the Task 13 report; Chris to confirm or overrule each):

18. **A writer far behind resets to the playhead.** "Never write backwards" must not strand a
    writer when the playhead legitimately restarts far behind what it last wrote (an output
    restarted far back): if the next block the writer would write is more than 64 blocks (the
    ring size) past the playhead, the ring no longer holds the playhead's block anyway, so the
    engine and the fallback player start writing again from the playhead
    (`aired_ring::plan_render`). (Ledger, Task 10 ruling, applied to aired-engine and
    aired-fallback.)
19. **Short files' loudness falls back to an RMS measure.** When the gated BS.1770 measure has
    no value (under 400 ms of sound, as in a short jingle), loudness is the plain RMS level in
    dBFS over cue-in to cue-out, never −inf or NaN, so play gain does not push such a file far
    too loud. (Ledger, Task 5 ruling.)
20. **A crashing item can stay on air for up to 1 s after the skip is decided.** The skip
    takes effect `SKIP_DELAY_BLOCKS` (1 s) after the decision so both engines read it before
    any block it changes is written; until then the item is still scheduled, and the
    fallback player covers whatever the crashing engines cannot write. (Ledger, Task 9 fix
    round 1.)
21. **`prepare` may unwrite a block on an I/O error.** Decoding ahead (`prepare`) normally never
    changes what a block holds; the one exception is an I/O error while preparing, which may
    turn a block from written to unwritten for the rest of that block-second (never different
    audio: the other engine or the fallback covers it). (Ledger, fix wave B ruling.)
22. **Decode-ahead is sliced by wall-clock time, never by amount of audio.** One `prepare`
    slice works to a 5 ms deadline (1 024 frames at a time), and `render_block` decodes at
    most 9 600 frames past what prepare reached; a block that would need more is left
    unwritten for the other engine or the fallback. Before this, one decode-ahead call was
    bounded by 2 s of audio, which on a slow machine could outlast the 300 ms look-ahead and
    put fallback on air with an engine running. Time limits only how much is prepared per
    pass, never what a block holds. (Ledger ruling after fix wave C; Task 13 Part 1, c31d6fd.)
23. **A codec panic is a decode error.** Symphonia's probe, packet reader and codec calls run
    under `catch_unwind`; a panic ends that decoder at that frame with an error (the voice's
    blocks go unwritten, the library rejects the file) instead of taking the engine down.
    (Task 13 fix round 1, f21f870.)
24. **A mass removal is never applied automatically while the audio folder is empty or
    missing.** An unmounted share that stays gone longer than one watch interval must not mark
    the library removed; with audio present, a mass removal is applied after two confirming
    passes, and `scan --apply-removals` applies one by hand. (Ledger, fix-wave-B follow-up;
    Task 13 follow-up, d50638f.)
25. **The file is checked after every decoder read.** A voice stats its file after each read and
    stops (blocks unwritten) on a size or modification-time mismatch, so an in-place rewrite is
    never played on a local disk; this narrows call 12's one-second window. A rewrite that keeps
    the size and restores the old modification time is still invisible. (Ledger, fix-wave-B
    follow-up; Task 13 follow-up, bd308a9.)
26. **An Opus file whose first page implies a start trim is refused.** RFC 7845 allows such a
    trim only on an end-of-stream page (libopusfile refuses it otherwise); Aired plays nothing
    trimmed and the library rejects the file. (Ledger, Task 13 review ruling.)

(Call 10's crash-episode rule is unchanged by these: one engine dying twice on an item is two
episodes, as is a kill landing inside a decoder call twice on one item. The bake-off's long
items are therefore kept shorter than its 30 s fault interval; see Task 11's amendment.)

## Global Constraints

- Everything in Plan 1's Global Constraints still applies: one Cargo workspace, every crate
  builds on Windows 10/11 x64, macOS and Ubuntu 22.04/24.04; block = 10 ms; program feed is
  stereo `f32` at 48 000 Hz; station ids match `^[a-z0-9-]{1,32}$`; the output process is not
  changed except where Task 1 says.
- **Ask Chris before**: downloading any crate for the first time (name it, its licence and
  size), running anything as administrator or root, or adding a dependency this plan does not
  list. Before the first download, the implementer confirms each new crate's current version and
  licence from its `Cargo.toml` metadata and reports them; a crate whose licence is not in the
  permissive list above is not used.
- **No GPL or LGPL dependency.** Nothing from Steinberg's ASIO SDK is committed.
- **Nothing from LRN.** No LRN audio or logs in the repository; nothing is copied from LRN's
  `system/audio-metadata/` library. The cart-chunk reader is written from the public AES46
  layout. Nothing runs on or reads from an LRN service. Tests on rvc-125 are capped as before:
  at most 4 CPU threads of load, 64 MB, short runs.
- **Determinism rule.** `Renderer::render_block(k)` depends only on: the log file contents, the
  index rows selected by the as-of rule (Task 6), the skip list, the audio files those rows
  name, and `k`. It must not depend on when the process started, on wall-clock reads, on thread
  timing, or on how many blocks were rendered before `k`. Floating-point work is done in the
  same order every time (fixed chunk sizes, no parallel summing).
- Look-ahead: engines and the fallback player render `--lookahead-blocks` ahead, default 30,
  allowed 10 to 50 (the ring has 64 slots).
- Audio formats: WAV (including broadcast WAV with a cart chunk), MP3, FLAC, M4A/AAC, OGG/Vorbis.
  (Amended 2026-12-05, Task 13, at Chris's request, "we want to support everything we can": also
  MPEG layer II/III inside WAV (with cart chunks), plain MP1/MP2, AIFF and AIFF-C, Apple
  Lossless in M4A and CAF, CAF with PCM or AAC, Microsoft and IMA ADPCM WAV, and Ogg Opus mono
  and stereo. The list, and what is read from each, is `docs/engine/formats.md`.)
  (Amended 2026-12-05, Chris: "lets make the standarad for this wav and cart chunk thouhg":
  WAV with a cart chunk is Aired's standard, reference format. Cue points in the cart chunk
  are authoritative; anything Aired itself writes is WAV with a cart chunk; files in other
  formats still play as they are, nothing is converted. The bake-off's generated songs and fill
  files are all cart-chunk WAV. Converting other formats on import is an open decision for
  Chris, listed in `docs/engine/formats.md`.)
- Loudness: "measured once (ITU-R BS.1770 / EBU R128) and evened out at play time to a
  station-wide target, -18 LUFS by default and adjustable. Gain is never raised far enough to
  clip; there is no compression."
- Times in logs are "local station time with the UTC offset written in" (RFC 3339 with offset).
- Commit at the end of each task on `feat/aired-automation`. No push, no merge.

## Review Focus

- **An engine restarted in the middle of an MP3** writes the same samples as one that never
  stopped. Test `restart_mid_item_matches_continuous` (Task 8) and the tap comparison in Task 11.
  (Amended during the build, 2026-12-04: until the fix wave the generated content played compressed files only
  as four 2 s items at its start, so the 23-fault run never restarted an engine inside one; now
  every 3-minute segment plays a 40 s 44.1 kHz MP3 and a 40 s M4A, and a third of the songs are
  44.1 kHz WAV, so faults land inside decoder and resampler state. Amended 2026-12-05: the two
  long files are now 25 s each, shorter than the 30 s fault interval, so two kills of one engine
  cannot both land inside one file and skip it.)
- **A file replaced on disk while it is in today's log**: both engines keep agreeing; the old
  row's item becomes a stand-in until the new row takes effect. Test
  `replaced_file_is_standin_until_new_row_effective` (Task 7). (Amended during the build, 2026-12-04: the
  timeline no longer looks at files on disk, so in the segment already planned the item now
  plays *fallback* (its voice finds the file changed and leaves its blocks unwritten), not a
  stand-in; from the next segment the new row applies. Call 16.)
- **Days of 23 and 25 hours**, and a log whose items are out of time order or share an id:
  `dst_spring_day_has_23_hours`, `dst_autumn_day_has_25_hours`, `rejects_out_of_order_times`,
  `rejects_duplicate_ids` (Task 2).
- **A hard event arriving during a segue overlap, and a hard item whose own file is missing**:
  `hard_event_cuts_both_overlapping_items`, `missing_hard_item_plays_standin_on_time` (Task 7).
- **Odd files**: mono, 44.1 kHz, 96 kHz, 8-bit, a 1-frame file, an all-silent file, a truncated
  MP3, a 2-hour file. `decodes_every_fixture_to_48k_stereo`, `truncated_file_is_rejected`,
  `silent_file_is_rejected`, `one_frame_file_is_rejected` (Tasks 4–6), and
  `two_hour_item_seek_is_bounded` (Task 8).

## File structure

```
crates/
  aired-proc/      raise_priority(); nothing else
  aired-log/       log format, validation, time handling, playlist import
  aired-media/     decode to 48 kHz stereo, cue points, cart chunk, loudness
  aired-library/   lib: SQLite index, as-of lookups; bin `aired-library`: scan, watch, list,
                   import-playlist, prepare-fallback
  aired-render/    timeline building and the block renderer; bin `aired-render` (offline render)
  aired-engine/    bin `aired-engine`: ring loop, crash records, skip list, events
  aired-fallback/  bin `aired-fallback`: PCM looper; depends only on aired-ring, aired-proc,
                   memmap2, clap
  aired-bakeoff/   (changed) --engines real, content generator, reference comparison
tests/fixtures/audio/   small generated tone files in each format (Task 4)
docs/engine/            log-format.md, results/
```

A station's files on disk (one root per station, passed as `--station-dir`):

```
<station-dir>/audio/<category>/<file>     category = first folder name; `fill` is the fill category
<station-dir>/logs/<YYYY-MM-DD>.json
<station-dir>/fallback/NNNN.wav           written by `aired-library prepare-fallback`
<station-dir>/library.sqlite
<station-dir>/state/                      skips.jsonl, crashes.jsonl, inflight-<role>.bin,
                                          engine-<role>.events.jsonl, fallback.events.jsonl
                                          (amended during the build, 2026-12-04: the in-flight
                                          record is a memory-mapped .bin, not .json)
```

---

### Task 1: Groundwork — priority, 300 ms look-ahead, spec amendment

**Files:**
- Create: `crates/aired-proc/Cargo.toml`, `crates/aired-proc/src/lib.rs`
- Modify: `crates/aired-testsource/src/main.rs`, `crates/aired-output/src/main.rs`,
  `crates/aired-bakeoff/src/station.rs`, `docs/superpowers/specs/2026-12-03-aired-design.md`,
  `docs/bakeoff/README.md`

**Interfaces:**
- Produces: `aired_proc::raise_priority() -> PriorityOutcome`, where
  `enum PriorityOutcome { Raised(&'static str), Unchanged(String) }`. Windows:
  `SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS)`, falling back to
  `ABOVE_NORMAL_PRIORITY_CLASS`. Unix: `setpriority(PRIO_PROCESS, 0, -10)`; a permission error is
  `Unchanged`, never a failure. Never `REALTIME_PRIORITY_CLASS`, never `SCHED_FIFO`.

- [ ] **Step 1:** Write tests in `aired-proc`: `raise_priority_never_panics_and_reports` (returns
  one of the two variants; `Unchanged` carries a non-empty reason) and, on Windows only,
  `raised_class_is_high_or_above_normal` (reads the class back with `GetPriorityClass`).
- [ ] **Step 2:** Run `cargo test -p aired-proc`; expect a compile failure.
- [ ] **Step 3:** Implement `raise_priority`.
- [ ] **Step 4:** Call it once at start in `aired-testsource` and `aired-output` (after argument
  parsing, before opening anything) and write the outcome as a `priority` event in the output's
  events file and to stderr in the test source.
- [ ] **Step 5:** Change `aired-testsource`'s `--lookahead-blocks` default from 10 to 30 and its
  upper limit to 50. In `station.rs` add `pub const LOOKAHEAD_BLOCKS: u64 = 30` and raise
  `TAIL_ALLOWANCE_BLOCKS` from 10 to 30. Fix every test that assumed 10.
- [ ] **Step 6:** In the spec, add a dated "Amendments (2026-12-04)" section after "Decisions"
  holding the three decisions above, and mark the two "100 ms or less" lines as superseded by it.
  In `docs/bakeoff/README.md` note that results before this commit used 100 ms.
- [ ] **Step 7:** `cargo test --workspace -j 8` passes;
  `AIRED_PORTAUDIO_CHECK_ONLY=1 cargo check --workspace --all-targets --target x86_64-pc-windows-gnu -j 8`
  passes. Commit: `Engine groundwork: raised priority, 300 ms look-ahead, spec amendment`.

### Task 2: `aired-log` — the log format

**Files:**
- Create: `crates/aired-log/Cargo.toml`, `src/lib.rs`, `src/format.rs`, `src/validate.rs`,
  `docs/engine/log-format.md`
- Test: `crates/aired-log/tests/format.rs`

**Interfaces:**
- Produces:
  ```rust
  pub struct Log { pub station: String, pub date: time::Date, pub items: Vec<Item> }
  pub struct Item {
      pub id: String,            // unique within the log, ^[A-Za-z0-9_-]{1,64}$
      pub kind: Kind,            // Song, VoiceTrack, Spot, Imaging, Liner, Id, Sweeper, Bed, Command
      pub audio: Option<String>, // path relative to <station-dir>/audio, forward slashes; None for Command
      pub time: time::OffsetDateTime,   // scheduled start, offset required
      pub timing: Timing,        // Hard, Soft, None
      pub segue: Segue,          // Cue (default) or Cut
      pub droppable: bool,       // default false
      pub hour: Option<u8>,      // 0..=24, the log hour this item belongs to
      pub break_id: Option<String>,
      pub title: Option<String>, pub artist: Option<String>,
      pub command: Option<String>, // Command items only
  }
  pub fn parse(json: &str) -> Result<Log, LogError>;
  pub fn to_json(log: &Log) -> String;          // parse(to_json(l)) == l
  pub fn log_path(station_dir: &Path, date: time::Date) -> PathBuf;
  impl Item { pub fn start_block(&self) -> u64 }  // unix_timestamp_nanos / 10_000_000, rounded down
  impl Log { pub fn fnv(&self) -> u64 }           // FNV-1a 64 of to_json
  ```
- File shape: `{"aired_log": 1, "station": "...", "date": "YYYY-MM-DD", "items": [ {...} ]}`
  with lower-case snake-case field and enum names (`"kind": "voice_track"`). Unknown fields are
  ignored; an unknown `aired_log` version, `kind`, `timing` or `segue` is an error naming the item.
- `LogError` variants each carry the item id or index: `Json`, `Version`, `BadStation`, `BadId`,
  `DuplicateId`, `MissingOffset`, `OutOfOrder`, `HardTimesCollide`, `AudioMissing` (non-command
  item with no audio), `AudioPathEscapes` (absolute, `..`, backslash or drive letter),
  `CommandHasAudio`, `BadHour`, `Empty`.

- [ ] **Step 1:** Write `tests/format.rs`:
  - `round_trips` — a log with one item of every kind survives `parse(to_json(..))`.
  - `time_requires_offset` — `"2026-12-05T10:00:00"` → `MissingOffset`.
  - `start_block_is_utc_based` — `2026-12-05T00:00:00-05:00` gives `unix_timestamp × 100`, and
    the same instant written as `2026-12-05T05:00:00+00:00` gives the same block.
  - `dst_spring_day_has_23_hours` — items hourly from `2026-03-08T00:00:00-05:00` to
    `2026-03-09T00:00:00-04:00` (New York): parse succeeds and last − first start block = 23 × 360 000.
  - `dst_autumn_day_has_25_hours` — `2026-11-01`, offsets `-04:00` then `-05:00`: 25 × 360 000.
  - `rejects_out_of_order_times` (item times must not decrease), `rejects_duplicate_ids`,
    `rejects_two_hard_items_at_one_time`, `rejects_escaping_audio_path` (four cases),
    `rejects_empty_log`, `ignores_unknown_fields`, `rejects_unknown_version`.
- [ ] **Step 2:** Run; expect failure. **Step 3:** Implement. **Step 4:** Run; expect pass.
- [ ] **Step 5:** Write `docs/engine/log-format.md`: every field, one full example, the rules
  above in plain words. Commit: `aired-log: log format and validation`.

### Task 3: Test content generator

**Files:**
- Create: `crates/aired-media/Cargo.toml`, `src/lib.rs`, `src/wav_write.rs`, `src/synth.rs`
- Test: `crates/aired-media/tests/synth.rs`

**Interfaces:**
- Produces:
  ```rust
  pub fn write_wav_i16(path: &Path, rate: u32, channels: u16, samples: &[f32]) -> io::Result<()>;
  pub fn write_wav_with_cart(path: &Path, rate: u32, channels: u16, samples: &[f32],
                             timers: &[([u8; 4], u32)]) -> io::Result<()>;
  pub struct Shape { pub lead_silence_ms: u32, pub body_ms: u32, pub fade_out_ms: u32,
                     pub tail_silence_ms: u32, pub freq_hz: f32, pub level_dbfs: f32 }
  pub fn tone(rate: u32, channels: u16, shape: Shape) -> Vec<f32>;  // deterministic
  ```
  `tone` writes a sine at `freq_hz` with a per-file marker: sample *n* is also amplitude-modulated
  by a sawtooth of period 1.0007 s and depth 10 %, so two positions in a file coincide only
  every 10 007 s and a misplaced block is detectable. (Amended during the build: the first
  text said 1 Hz, which repeats every second.)

- [ ] **Step 1:** Tests: `tone_has_requested_shape` (silence where asked, peak within 0.1 dB of
  `level_dbfs`, linear fade), `wav_header_is_valid_pcm16` (byte-exact header for a 1-frame mono
  file), `cart_chunk_is_at_aes46_offsets` (chunk id `cart`, version `0101`, timers at the
  standard's post-timer offset, each timer four ASCII bytes then a little-endian u32).
- [ ] **Step 2–4:** Fail, implement, pass. No new dependency in this task.
- [ ] **Step 5:** Commit: `aired-media: WAV writer and tone generator for tests`.

### Task 4: `aired-media` — decoding to the program format

**Files:**
- Create: `crates/aired-media/src/decode.rs`, `src/resample.rs`,
  `tests/fixtures/audio/` (generated files), `scripts/make-fixtures.sh`
- Test: `crates/aired-media/tests/decode.rs`

**Interfaces:**
- Produces:
  ```rust
  pub const PROGRAM_RATE: u32 = 48_000;
  pub struct Decoder { /* private */ }
  impl Decoder {
      pub fn open(path: &Path) -> Result<Decoder, MediaError>;
      pub fn source_rate(&self) -> u32;  pub fn source_channels(&self) -> u16;
      /// Appends up to `max_frames` stereo frames at 48 kHz to `out`. Ok(0) = end of file.
      pub fn read(&mut self, out: &mut Vec<f32>, max_frames: usize) -> Result<usize, MediaError>;
      /// Discards frames so the next `read` starts at `frame` (48 kHz, counted from file start).
      /// Always decodes from the start of the file: never uses container seeking.
      pub fn skip_to(&mut self, frame: u64) -> Result<(), MediaError>;
  }
  pub fn decode_all(path: &Path) -> Result<Vec<f32>, MediaError>;   // interleaved stereo 48 kHz
  pub struct Tags { pub title: Option<String>, pub artist: Option<String> }
  pub fn read_tags(path: &Path) -> Tags;
  ```
- Channel rule: mono → both channels; stereo as is; more than two → first two. Resampling to
  48 kHz with `rubato`'s fixed-input-size sinc resampler, fed in chunks of exactly 1024 source
  frames counted from the file's first frame (the last chunk zero-padded), so the output for
  frame *n* never depends on the read sizes asked for. 48 kHz sources bypass the resampler.
  Encoder delay/padding reported by Symphonia (MP3, AAC) is trimmed.

- [ ] **Step 1:** Ask Chris for the `symphonia` and `rubato` downloads (Global Constraints).
- [ ] **Step 2:** Write `scripts/make-fixtures.sh`: from a 2 s tone made by a small
  `cargo run -p aired-media --example fixture_tone`, produce with the `ffmpeg` already on the
  build machine: `tone-44k-stereo.mp3`, `tone-48k-stereo.flac`, `tone-44k-stereo.m4a`,
  `tone-48k-stereo.ogg` (Vorbis), `tone-44k-mono.wav`, `tone-96k-stereo.wav`, `tone-8bit.wav`,
  and `truncated.mp3` (first 60 % of the MP3's bytes). Commit the outputs (each under 100 KB)
  and the script. Our own tone, so no rights question.
- [ ] **Step 3:** Write `tests/decode.rs`:
  - `decodes_every_fixture_to_48k_stereo` — each good fixture: length within 30 ms of 2 s; a
    Goertzel measure at the tone frequency over the middle second is within 1 dB of the source.
  - `read_sizes_do_not_change_output` — `decode_all` equals the concatenation of `read` calls of
    1, 441, 480 and 4096 frames in rotation, bit for bit, for the MP3 and the 44.1 kHz WAV.
  - `skip_to_matches_decode_all` — after `skip_to(n)` for n in {0, 1, 479, 48 000, last − 1}, the
    next 480 frames equal `decode_all()[n..n+480]` bit for bit, for MP3, M4A and 96 kHz WAV.
  - `mono_goes_to_both_channels`.
  - `truncated_file_errors_not_panics` — `decode_all("truncated.mp3")` returns `Err` or a short
    `Ok`; it must not panic or hang (run under a 10 s test timeout).
  - `opus_is_reported_unsupported` — a `.opus` name with Ogg bytes → `MediaError::Unsupported`.
    (Replaced 2026-12-05, Task 13, when Opus came in: `surround_opus_is_unsupported` in
    `tests/decode.rs`, and the Opus tests in `tests/formats.rs`.)
- [ ] **Step 4–5:** Fail, implement. **Step 6:** Pass on Linux; `cargo check` for Windows passes.
- [ ] **Step 7:** Commit: `aired-media: deterministic decoding to 48 kHz stereo`.

### Task 5: `aired-media` — cue points, cart chunk, loudness

**Files:**
- Create: `crates/aired-media/src/cart.rs`, `src/cue.rs`, `src/loudness.rs`, `src/analyze.rs`
- Test: `crates/aired-media/tests/analyze.rs`

**Interfaces:**
- Produces:
  ```rust
  pub struct Analysis {
      pub frames: u64,                 // 48 kHz frames in the whole file
      pub cue_in: u64, pub segue_at: u64, pub cue_out: u64,   // cue_in < segue_at <= cue_out <= frames
      pub intro_end: Option<u64>,
      pub cue_source: CueSource,       // Cart or Detected
      pub loudness_lufs: f64, pub peak: f32,   // integrated loudness; largest absolute sample
      pub tags: Tags,
  }
  pub fn analyze(path: &Path) -> Result<Analysis, MediaError>;   // fully decodes the file
  pub fn play_gain(loudness_lufs: f64, peak: f32, target_lufs: f64) -> f32;
  pub const SILENCE_DBFS: f32 = -60.0;
  pub const SEGUE_BELOW_LOUDNESS_DB: f32 = 15.0;
  pub const SEGUE_MAX_BEFORE_END_MS: u32 = 10_000;
  ```
- Rules. `cue_in` = first frame at or above `SILENCE_DBFS`; `cue_out` = one past the last such
  frame. Detected `segue_at`: over 50 ms RMS windows stepped back from `cue_out`, the start of
  the final run of windows that are all more than `SEGUE_BELOW_LOUDNESS_DB` below the file's
  integrated loudness; never more than `SEGUE_MAX_BEFORE_END_MS` before `cue_out`; equal to
  `cue_out` if there is no such run. Cart chunk (WAV only): timers `AUDs` → `cue_in`, `SEGs` →
  `segue_at`, `AUDe` or `EOD ` → `cue_out`, `INTe` → `intro_end`; positions are in the file's own
  sample rate and are converted to 48 kHz; any timer missing or out of order falls back to the
  detected value for that point alone. `play_gain` = 10^((target − loudness)/20), reduced so
  `peak × gain ≤ 1.0`.
- Rejections (`MediaError::Rejected(reason)`): decode error anywhere in the file; fewer than
  4 800 frames between `cue_in` and `cue_out` (under 100 ms of sound); no frame above
  `SILENCE_DBFS`.

- [ ] **Step 1:** Ask Chris for the `ebur128` download.
- [ ] **Step 2:** Tests, each on a file made with Task 3's generator:
  - `detects_cue_in_and_out` — 500 ms lead silence, 3 s body, 700 ms tail silence → within 1 ms.
  - `detects_segue_in_fade` — 5 s body, 4 s linear fade: `segue_at` falls inside the fade and
    before `cue_out`; with no fade `segue_at == cue_out`.
  - `segue_is_capped_at_ten_seconds` — 30 s fade.
  - `cart_timers_win_over_detection`, `bad_cart_timer_falls_back_for_that_point_only`,
    `cart_positions_scale_from_44k`.
  - `loudness_of_reference_tone` — 1 kHz stereo sine at −23 dBFS reads −23.0 ± 0.2 LUFS (EBU
    Tech 3341, case 1); the measured value goes in the test comment.
  - `play_gain_never_clips` — loudness −30, peak 0.9, target −18 → gain ≤ 1/0.9.
  - `silent_file_is_rejected`, `one_frame_file_is_rejected`, `truncated_file_is_rejected`.
- [ ] **Step 3–5:** Fail, implement, pass. **Step 6:** Commit:
  `aired-media: cue points, cart chunk and loudness`.

### Task 6: `aired-library` — the index and the library process

**Files:**
- Create: `crates/aired-library/Cargo.toml`, `src/lib.rs`, `src/index.rs`, `src/scan.rs`,
  `src/main.rs`
- Test: `crates/aired-library/tests/index.rs`, `tests/scan.rs`, `tests/cli.rs`

**Interfaces:**
- Produces:
  ```rust
  pub struct Row {
      pub path: String,            // relative to <station-dir>/audio, forward slashes
      pub version: u64,            // 1, 2, ... per path
      pub effective_ns: u64,       // wall clock when this row was committed
      pub status: Status,          // Ok or Rejected(String)
      pub size: u64, pub mtime_ns: u64,
      pub category: String,        // first path component, "" if none
      pub analysis: Option<Analysis>,   // None when rejected
  }
  pub struct Index { /* private */ }
  impl Index {
      pub fn open_rw(station_dir: &Path) -> Result<Index, IndexError>;
      pub fn open_ro(station_dir: &Path) -> Result<Index, IndexError>;
      /// The newest row for `path` with effective_ns <= as_of_ns, if any.
      pub fn lookup(&self, path: &str, as_of_ns: u64) -> Result<Option<Row>, IndexError>;
      /// Ok rows in `category` as of `as_of_ns`, sorted by path.
      pub fn category(&self, category: &str, as_of_ns: u64) -> Result<Vec<Row>, IndexError>;
      pub fn append(&mut self, row: &Row) -> Result<(), IndexError>;   // never updates or deletes
      pub fn mark_removed(&mut self, path: &str, now_ns: u64) -> Result<(), IndexError>; // appends a Rejected("removed") row
                                                    // (as built, the time is an Option)
  }
  pub fn scan_once(station_dir: &Path, index: &mut Index, now_ns: u64) -> ScanReport;
  pub struct ScanReport { pub added: u32, pub updated: u32, pub rejected: Vec<(String, String)>,
                          pub removed: u32, pub unchanged: u32 }
  ```
- SQLite: one table `files`, primary key `(path, version)`, rows only ever inserted; WAL mode;
  `user_version = 1`; engines open read-only. A file is re-analysed when its size or mtime
  differs from its newest row. A file modified within the last 5 seconds is left for the next
  scan (it may still be arriving).
- CLI `aired-library --station-dir <dir> <command>`:
  - `scan` — one pass; prints the report; exit 0 even when files were rejected.
  - `watch [--interval-seconds 10]` — `scan` in a loop until stopped. Runs at normal priority.
  - `list [--rejected]` — one line per newest row.
  - `prepare-fallback [--target-lufs -18] <files-or-category>...` — decodes each named file,
    applies its play gain, writes `<station-dir>/fallback/0001.wav`, `0002.wav`… as 48 kHz stereo
    16-bit PCM, into a temporary folder renamed into place.
  - `import-playlist <file.m3u|file.csv> --start <RFC 3339 time with offset> [--station <id>]` —
    writes one log per day touched to `<station-dir>/logs/`. M3U: one path per line (relative to
    the playlist or to `audio/`), `#` lines ignored. CSV: header row, column `path` required,
    `title`, `artist`, `kind` optional. Item 1 is `hard` at `--start`; the rest are `none` with
    `time` = previous time + (segue_at − cue_in) from the index; a path not in the index is an
    error naming the line; an existing log is never overwritten without `--replace`.

- [ ] **Step 1:** Ask Chris for the `rusqlite` (bundled SQLite) download.
- [ ] **Step 2:** Tests:
  - index: `lookup_picks_newest_row_at_or_before_as_of`, `lookup_before_first_row_is_none`,
    `append_never_changes_old_rows`, `read_only_open_cannot_write`,
    `category_lists_only_ok_rows_as_of`.
  - scan: `new_file_is_added`, `changed_file_gets_version_2`, `unchanged_file_is_not_reanalysed`
    (analysis counter stays put), `bad_file_is_rejected_with_reason`,
    `deleted_file_gets_removed_row`, `file_still_arriving_is_left`, `category_is_first_folder`.
  - cli: `import_m3u_writes_valid_log` (parsed by `aired_log::parse`; times add up from the
    index), `import_csv_reads_title_and_kind`, `import_unknown_path_names_the_line`,
    `import_spanning_midnight_writes_two_logs`, `prepare_fallback_writes_pcm16_48k`.
- [ ] **Step 3–5:** Fail, implement, pass. **Step 6:** Commit:
  `aired-library: append-only index, scanner, playlist import, fallback files`.

### Task 7: `aired-render` — the timeline

**Files:**
- Create: `crates/aired-render/Cargo.toml`, `src/lib.rs`, `src/timeline.rs`, `src/skips.rs`
- Test: `crates/aired-render/tests/timeline.rs`

**Interfaces:**
- Consumes: `aired_log::{Log, Item, Timing, Segue}`, `aired_library::{Index, Row}`,
  `aired_media::play_gain`.
- Produces:
  ```rust
  pub const FRAMES_PER_BLOCK: u64 = 480;
  pub struct Settings { pub target_lufs: f64, pub hard_fade_ms: u32, pub tolerance_ms: u32,
                        pub fill_category: String }
  impl Default for Settings   // -18.0, 50, 2000, "fill"
  pub struct Placed {
      pub item_id: String,          // log item id; fill items get "<prev id>+fillN"
      pub log_date: time::Date,
      pub path: String, pub version: u64, pub size: u64, pub mtime_ns: u64,
      pub start_frame: u64,         // program frame (Unix time × 48 000) where file frame cue_in plays
      pub file_from: u64, pub file_to: u64,   // file frames played: [file_from, file_to)
      pub gain: f32,
      pub fade_out: Option<(u64, u32)>,       // program frame the fade starts, length in frames
      pub outcome: Outcome,         // AsScheduled, Cut, Fill, StandIn { for_item: String }
  }
  pub struct Dropped { pub item_id: String, pub reason: DropReason }  // Droppable, SoftOverrun, Missing, Skipped
  pub struct Timeline { pub placed: Vec<Placed>, pub dropped: Vec<Dropped>,
                        pub from_frame: u64, pub to_frame: u64 }
  pub struct Skip { pub log_date: time::Date, pub item_id: String, pub from_block: u64 }
  pub fn read_skips(state_dir: &Path) -> Vec<Skip>;            // skips.jsonl; bad lines ignored
  pub fn append_skip(state_dir: &Path, skip: &Skip) -> io::Result<()>;
  /// The timeline segment that covers `block`: from the last hard item at or before it to the
  /// next hard item (or the end of the last loaded log). `logs` holds yesterday's, today's and
  /// tomorrow's logs where they exist. None when no log covers `block`.
  pub fn segment_for(block: u64, logs: &[Log], index: &Index, skips: &[Skip],
                     settings: &Settings) -> Result<Option<Timeline>, RenderError>;
  ```
- Algorithm (the tests pin the details):
  1. **Segment.** Starts at the last `Hard` item with `start_block ≤ block` in the loaded logs;
     if there is none, at the first item of the earliest loaded log, treated as hard. Ends at the
     next `Hard` item after `block`, or at the natural end of the last item if there is none.
     (Amended during the build, 2026-12-04: the segment of a block is the one holding its *last* frame, so every
     frame is in exactly one segment; `segment_containing(frame, ..)` was added, and the
     renderer walks a block that straddles a hard event not on a 10 ms boundary segment by
     segment. Logs of different dates are merged by frame into one running order.)
  2. **Rows.** Every item in a segment is looked up as of one instant, the segment's anchor
     time − 60 s: `index.lookup(audio, anchor − 60 s)`; fill uses `index.category(.., anchor −
     60 s)`. No row, a rejected row, or a file on disk whose size or mtime no longer matches the
     row → the item is missing. The file check goes through an injectable closure so tests need
     no real files. A caller must not build a segment before anchor − 30 s (the renderer in
     Task 8 enforces this), so every lookup is at least 30 s in the past and its answer final.
     (Amended during the build, 2026-12-04: the on-disk check and its closure were removed again during Task 7's
     review: the timeline depends on index rows only, and missing means no row or a rejected row
     as of anchor − 60 s. The size/mtime check moved to the voice in Task 8, where a mismatch
     leaves blocks unwritten. Claude's calls 9, 12 and 16.)
  3. **Missing.** A missing item is replaced by one stand-in from the fill category (rule 6's
     chooser); with an empty fill category it is dropped.
  4. **Chaining.** The segment's first item starts at its own time. Each next item starts when
     the one before reaches `segue_at` (`Segue::Cue`) or `cue_out` (`Segue::Cut`); the tail up to
     `cue_out` keeps playing underneath. `Command` items take no time.
  5. **Soft items.** A `Soft` item never starts before its time. If the chain reaches it early,
     fill is added before it (rule 6). If the chain would reach it more than `tolerance_ms`
     late, items between the one playing at its time and the soft item are dropped
     (`SoftOverrun`) and it starts when that playing item ends.
  6. **Landing on the closing hard item at time H.** Let E be where the chain ends. While
     E > H + tolerance and a droppable item remains, drop the latest droppable one and re-chain.
     While E < H − tolerance, append the fill-category file whose length best fits H − E
     (longest that fits; ties by path), never the same file twice running; the chooser starts
     from index `fnv(log_date, hour) mod count` so both engines choose alike. (Amended during the build, 2026-12-04: the
     seed is FNV(anchor log date, anchor's scheduled program frame); Claude's call 13.) When no fill fits
     and E < H, append the shortest fill and let it be cut. Whatever is still sounding at H gets
     `fade_out = Some((H − hard_fade, hard_fade))`, `file_to` trimmed, outcome `Cut`; this
     applies to every overlapping item, not only the last.
  7. **Skips.** A skip for an item of this segment ends it with a 20 ms fade at `from_block` and
     re-chains everything after it from that block, then rule 6 runs again.
  8. **Gaps.** Program frames no `Placed` covers are gaps (rule for the engine: no block written).
     (Amended during the build, 2026-12-04: a gap inside a segment of at most `tolerance_ms` is written as
     silence; only longer gaps and no-log leave blocks unwritten. Claude's call 6.)

- [ ] **Step 1:** Write `tests/timeline.rs` with a helper that builds an index from generated
  tones (lengths chosen per test) and a log from a compact table. Tests:
  `chains_on_segue_points`, `cut_segue_waits_for_cue_out`, `gain_comes_from_index`,
  `drops_droppable_items_latest_first_to_land`, `adds_best_fitting_fill_to_land`,
  `fill_choice_is_stable_across_calls_and_start_blocks` (call `segment_for` with every block in
  the segment at 1-minute steps: identical `Timeline`), `final_fill_is_cut_at_hard_time`,
  `hard_event_cuts_both_overlapping_items`, `overrun_within_tolerance_is_only_faded`,
  `soft_item_waits_for_its_time_with_fill`, `soft_item_late_drops_items_before_it`,
  `missing_file_gets_standin`, `missing_hard_item_plays_standin_on_time`,
  `empty_fill_category_leaves_gap`, `file_added_less_than_60s_before_is_missing`,
  `replaced_file_is_standin_until_new_row_effective`, `command_items_take_no_time`,
  `segment_crosses_midnight_into_next_log`, `no_log_returns_none`,
  `no_hard_item_uses_first_item_as_anchor`, `skip_ends_item_and_pulls_rest_forward`,
  `skip_for_other_day_is_ignored`, `dst_25_hour_day_segments_are_continuous`.
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit: `aired-render: timeline building`.

### Task 8: `aired-render` — the block renderer and offline render

**Files:**
- Create: `crates/aired-render/src/voice.rs`, `src/renderer.rs`, `src/main.rs`
- Test: `crates/aired-render/tests/renderer.rs`

**Interfaces:**
- Consumes: Task 7; `aired_media::Decoder`; `aired_output::checksum`. (Amended during the
  build, 2026-12-04: `checksum` moved to `aired_ring::checksum`, re-exported by `aired-output`,
  so the renderer does not link the sound layer.)
- Produces:
  ```rust
  pub struct Renderer { /* private */ }
  impl Renderer {
      pub fn new(station_dir: &Path, settings: Settings) -> Result<Renderer, RenderError>;
      /// Fills `out` (960 samples) with block `block`; Ok(false) = gap or no log, `out` untouched.
      /// (Amended during the build: Ok(false) also when a voice the block needs has failed.)
      pub fn render_block(&mut self, block: u64, out: &mut [f32]) -> Result<bool, RenderError>;
      /// Opens and pre-decodes what blocks `block..block + ahead` will need. Bounded work per call.
      /// (Amended during the build, 2026-12-05, Task 13: bounded by wall-clock time, about 5 ms
      /// per call (`set_prepare_budget`), never by audio; returns true when it has more to do.
      /// A render decodes at most 0.2 s of a voice (`set_render_decode_limit`; None for offline
      /// renders): a voice further behind leaves the block unwritten, `waiting()` true, while
      /// `prepare` catches it up in slices. Written blocks never change.)
      pub fn prepare(&mut self, block: u64, ahead: u64);
      /// Items sounding in `block`: (log_date, item_id).
      pub fn sounding(&self, block: u64) -> Vec<(time::Date, String)>;
      pub fn take_events(&mut self) -> Vec<RenderEvent>;   // NoLog, Gap, ItemStart, ItemEnd, StandIn, DecodeFailed, ...
  }
  ```
- Rules. Mixing is a plain sum of the sounding items' samples × gain × fade, clamped to ±1.0,
  items summed in `start_frame` order. A voice always produces file frame *f* by decoding from
  the file's first frame (`Decoder::skip_to`), so its samples do not depend on where rendering
  began. A decode error ends that voice at the error frame (event `DecodeFailed`); the timeline
  is not moved. (Amended during the build, 2026-12-04: a failing voice — open failure, size/mtime mismatch at open or
  at the once-per-second check, decode error — makes the blocks that need it *unwritten*
  (`Ok(false)`) from the exact failing frame, so the other engine or the fallback player covers;
  it never writes partial audio or silence. An I/O error while reading is retried at the next
  second of block time by reopening and decoding from the file start; decode errors are
  permanent. The renderer reports a changed loaded log (`LogChanged`) without reloading it.) The renderer reloads logs when `block` crosses into a date it has not loaded and
  re-reads `skips.jsonl` when its size changes. `render_block` may be called for any `block` in
  any order; calling it for increasing blocks must not re-open files.
- Offline bin: `aired-render --station-dir <dir> --from <RFC 3339> --seconds <n>
  [--wav out.wav] [--checksums out.bin]` writes the fault-free render; `--checksums` writes one
  little-endian u64 per block (0 for a gap) using `aired_output::checksum` (now
  `aired_ring::checksum`, see above).

- [ ] **Step 1:** Tests:
  - `renders_single_item_sample_exact` — a generated WAV at 48 kHz, gain 1: blocks equal the
    file's frames from `cue_in`.
  - `overlap_is_sum_of_both_items`, `hard_fade_is_linear_and_ends_in_silence`, `gain_is_applied`.
  - `two_renderers_agree_block_for_block` — a 10-minute generated log with MP3 and M4A items, one
    hard cut and fill: every block's checksum equal.
  - `restart_mid_item_matches_continuous` — renderer B starts at block n for n in the middle of
    an MP3 item, in a segue overlap, and 3 blocks before a hard cut: its blocks equal renderer
    A's from n on.
  - `random_access_matches_sequential` — blocks rendered in shuffled order equal sequential.
  - `gap_returns_false_and_leaves_out_untouched`, `no_log_returns_false_and_emits_once`.
  - `decode_failure_ends_voice_without_moving_timeline` — file truncated on disk after scanning,
    with size and mtime restored.
  - `two_hour_item_seek_is_bounded` — `#[ignore]` by default: a 2-hour generated MP3; starting
    110 minutes in produces its first block in under 20 s on the build machine; the measured
    time goes in the test output. (Amended during the build, 2026-12-04: it took 94.7 s, so the
    test is a measurement only, with no limit; Claude's call 15.) (Slow starts deep into very long files are a known cost of
    always decoding from the start; the other engine covers.)
  - `skip_appended_while_running_is_applied`.
  - `full_day_render_speed` — `#[ignore]`: a generated 24-hour day of 456 items rendered through
    `aired-render` with 4 threads' worth of time budget; prints seconds taken. (Amended during
    the build: run single-threaded at nice 15; a measurement, not a gate.)
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit:
  `aired-render: block renderer and offline render`.

### Task 9: `aired-engine` — the engine process

**Files:**
- Create: `crates/aired-engine/Cargo.toml`, `src/main.rs`, `src/lib.rs`, `src/crash.rs`
- Test: `crates/aired-engine/tests/crash.rs`, `tests/engine_proc.rs`

**Interfaces:**
- Consumes: `aired_ring::{RingWriter, PlayheadWatcher, Geometry, Role, ring_path}`,
  `aired_render::Renderer`, `aired_proc::raise_priority`,
  `aired_testsource::blocks_to_render` (move this function into `aired-ring` as
  `aired_ring::blocks_to_render` and re-export it from `aired-testsource`).
- Produces: bin `aired-engine --runtime-dir <dir> --station <id> --role <a|b>
  --station-dir <dir> [--lookahead-blocks 30] [--target-lufs -18]`, and
  ```rust
  pub struct CrashRecord { pub role: String, pub log_date: time::Date, pub item_id: String, pub wall_ns: u64 }
  /// Reads this role's in-flight marker left by a run that did not exit cleanly, appends one
  /// CrashRecord per item in it to crashes.jsonl, and returns the skips now due.
  pub fn record_crash_and_decide(state_dir: &Path, role: &str, now_block: u64) -> io::Result<Vec<Skip>>;
  pub const SKIP_DELAY_BLOCKS: u64 = 100;
  pub const CRASH_WINDOW_NS: u64 = 600_000_000_000;   // 10 minutes
  ```
- Rules. A skip is due for an item when `crashes.jsonl` holds, within `CRASH_WINDOW_NS`, records
  for it from both roles or two from one role, and no skip for it exists; its `from_block` is
  `now_block + SKIP_DELAY_BLOCKS`. Main loop, every 5 ms: heartbeat; read the playhead; render
  and write blocks up to playhead + look-ahead (a `false` from `render_block` writes nothing);
  rewrite `inflight-<role>.json` (write to a temporary file, then rename) whenever the set from
  `sounding` changes; call `prepare(playhead, 1000)` (amended 2026-12-05, Task 13: one ~5 ms
  slice for the window first, then the renders up to the first block still waiting for a
  catch-up, then one decode-ahead slice; 1 ms pauses while there is more); append renderer events to
  `engine-<role>.events.jsonl`. A clean stop (Ctrl-C, SIGTERM, console close) deletes the
  in-flight marker. A `RenderError` on one block is logged and that block is not written; the
  process does not exit. Events file is capped at 10 MB, then rotated once to `.1`.
  (Amended during the build, 2026-12-04: the in-flight record is a memory-mapped `inflight-<role>.bin` naming the
  item being *decoded*, set and cleared around every decoder call through a renderer decode
  observer, not the set of items sounding; `CrashRecord` gained `run_id` and `run_started_ns`,
  and records are deduplicated. A skip needs two crash episodes (Claude's calls 3, 10, 14).
  The control files are found and opened on a helper thread (now the shared playhead reader in
  `aired-ring`, also used by the fallback player and test source) and the main loop only reads
  snapshots, so it never blocks. A hidden `--test-abort-on-item <id>` makes the engine abort
  when it starts decoding that item, to reproduce a file that crashes both engines. Logging goes
  through `aired-proc`'s non-blocking logger; stop handlers and look-ahead limits are shared.)

- [ ] **Step 1:** `tests/crash.rs`: `one_crash_records_but_does_not_skip`,
  `both_roles_crashing_on_item_skips_it`, `same_role_twice_skips_it`,
  `old_crash_outside_window_does_not_count`, `existing_skip_is_not_duplicated`,
  `clean_exit_leaves_no_marker`, `torn_marker_file_is_ignored`.
- [ ] **Step 2:** `tests/engine_proc.rs` (starts real processes against a temp runtime dir, with
  a test reader standing in for the output by publishing a playhead through `ControlBlock`):
  `engine_writes_blocks_ahead_of_playhead` (30 ahead within 2 s),
  `two_engines_write_identical_blocks` (compare ring contents by checksum over 5 s),
  `killed_engine_rejoins_identically` (kill A mid-item, restart, compare with B),
  (amended during the build: `kill_both_twice_on_one_item_skips_it` in Task 11 became an
  abort-on-item test, since a kill while idle no longer records a crash)
  `no_log_writes_nothing_and_reports` (`NoLog` event once, ring stays empty),
  `engine_survives_missing_station_dir` (keeps running, reports, starts playing when it appears).
- [ ] **Step 3–5:** Fail, implement, pass on Linux; Windows `cargo check` passes.
- [ ] **Step 6:** Commit: `aired-engine: engine process, crash records and skips`.

### Task 10: `aired-fallback` — the fallback player

**Files:**
- Create: `crates/aired-fallback/Cargo.toml`, `src/main.rs`, `src/lib.rs`
- Test: `crates/aired-fallback/tests/fallback.rs`

**Interfaces:**
- Consumes only `aired-ring`, `aired-proc`, `memmap2`, `clap` (amended during the build,
  2026-12-04: and `libc` as a Unix dev-dependency for its tests). It must not depend on
  `aired-media`, `aired-render`, `aired-library`, `aired-log`, `symphonia` or `rusqlite`; a test
  reads the crate's `Cargo.toml` as text and fails if any of those names appears in it.
- Produces: bin `aired-fallback --runtime-dir <dir> --station <id> --audio-dir <dir>
  [--lookahead-blocks 30]`, and
  ```rust
  pub struct Loop { /* memory-mapped files */ }
  impl Loop {
      pub fn open(audio_dir: &Path) -> Loop;          // *.wav sorted by name; unusable files skipped and listed
      pub fn total_blocks(&self) -> u64;
      pub fn skipped(&self) -> &[(String, String)];
      /// Block `index` of the endless loop: position = index mod total_blocks. False if empty.
      pub fn block(&self, index: u64, out: &mut [f32]) -> bool;
  }
  ```
- Rules. Accepts only RIFF/WAVE PCM, 16-bit, stereo, 48 000 Hz (what `prepare-fallback` writes);
  its own 40-line header reader. Each file contributes whole blocks only (a ragged end is
  dropped). The folder is read once at start. With nothing usable it writes no blocks, reports
  once, and looks again every 30 s. Raises its priority. Position comes from the block number, so
  a restart continues where the loop would have been.

- [ ] **Step 1:** Tests: `loops_files_in_name_order`, `position_is_index_mod_total`,
  `wrong_format_files_are_skipped_and_listed` (mono, 44.1 kHz, 24-bit, truncated header, zero
  length), `empty_dir_yields_no_blocks`, `shares_no_code_with_engines` (the dependency check),
  `process_writes_ahead_of_playhead`, `process_picks_up_files_added_later`.
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit: `aired-fallback: fallback player`.

### Task 11: Harness — real engines in the failover and dropout tests

**Files:**
- Create: `crates/aired-bakeoff/src/content.rs`
- Modify: `crates/aired-bakeoff/src/station.rs`, `src/analyze.rs`, `src/cmd/failover.rs`,
  `src/cmd/dropouts.rs`, `src/report.rs`, `docs/bakeoff/README.md` (amended during the build,
  2026-12-04: dropouts lives in `src/cmd/measure.rs`; `src/proof.rs` was added in the fix wave)
- Test: `crates/aired-bakeoff/tests/real_engines_null.rs`

**Interfaces:**
- Consumes: `aired-engine`, `aired-fallback`, `aired-library`, `aired-render` binaries.
- Produces:
  - `--engines <stand-in|real>` on `failover` and `dropouts` (default `stand-in`, unchanged).
  - `content::generate(station_dir: &Path, start: OffsetDateTime, minutes: u32, seed: u64)
    -> Result<(), String>`: writes tone "songs" of 20–60 s as WAV (some with cart chunks),
    and copies the Task 4 MP3, FLAC, M4A and OGG fixtures in as 2-second items so every decoder
    is on the air path; ten fill files of 5–30 s; a log from `start` with a hard item every 3 minutes, one soft
    item, droppable items, one item whose file is missing, and one segue of each kind; runs
    `aired-library scan` and `prepare-fallback`; back-dates index rows by 2 minutes so the
    60-second rule is met at once (through a hidden `--effective-ns` option on `scan`).
    (Amended during the build, 2026-12-04: `generate` returns a `Content` description and takes a stop flag;
    `make-content` writes a station on its own. In the fix wave every 3-minute segment gained a
    40 s 44.1 kHz MP3 and a 40 s M4A of our own tone, and a third of the songs became 44.1 kHz.
    Amended 2026-12-05, harness follow-up: the long files are 25 s each, under the 30 s fault
    interval, so KillB and the KillBoth 30 s later can never both land inside one item (two
    crash episodes would skip a healthy file); and, Aired's standard format being WAV with a
    cart chunk (Chris, 2026-12-05), every generated song and fill file now carries a cart chunk
    with AUDs, SEGs and AUDe, every other one an INTe as well.)
  - `analyze`: the expected checksum for an engine block comes from a trait
    `Expected { fn checksum(&self, block: u64) -> Option<u64> }`; the stand-in implementation is
    today's; the real one reads the `--checksums` file written by `aired-render` after the run
    for the run's block range. A played engine block with no expectation (a gap) counts as
    mismatched; a fallback block during a gap is reported in a new figure `gap_fallback_blocks`
    and is not a loss.
  - Report: columns `Engines` and `Gap fallback blocks`.
  - (Amended during the build, 2026-12-04, from the fix rounds and the fix wave: also an
    `Engine blocks matched` column; `--faults` to choose fault kinds; a restart back-off for
    crash loops (250 ms doubling to 2 s) and a cap of 200 restarts per child; a polite stop at
    teardown. With `--engines real` a run fails (exit 1) unless it backs the proof's claim:
    0 mismatched, some engine blocks matched, no fallback during a single-engine fault, no more
    gap fallback than the planted hole, and no skip but the `--test-crash-item` item
    (`src/proof.rs`). Amended 2026-12-05, harness follow-up: the claim is "for engine faults",
    and the fallback rule is now whole-run: no fallback block outside the planted hole except
    while both engines were down (from when both had died until one was back on air with a
    block it wrote after its restart, measured from the processes' lives and the tap), whatever
    fault was or was not near, apart from up to 10 blocks at the edge where an output resuming
    after an output fault catches up with what the writers had ready (the output fault's cost,
    reported as `fallback_at_output_resume`; found in the rehearsal run); no block lost or out of order and no time off air that an output
    fault does not own (killing or freezing the output is off air by design, reported per
    fault); with `--test-crash-item`, exactly one skip, of the crash item, and both engines
    running and writing ahead at the end. The run keeps its tap and reference checksums. Process tests refuse to run
    when a binary they start is missing or older than its sources: run `cargo build
    --workspace` first.)

- [ ] **Step 1:** `tests/real_engines_null.rs` (null backend, capped, 90 s):
  `real_engines_fault_free_run_matches_reference` (0 mismatched, 0 lost, 0 stalled, gap blocks
  come from fallback), `real_engines_survive_engine_kills` (KillA, KillB, FreezeA: 0 off air,
  0 mismatched), `kill_both_twice_on_one_item_skips_it` (two KillBoth inside one 60 s item: a
  skip is appended, both engines carry on in agreement, 0 mismatched against a reference
  rendered with that skip list). (Amended during the build, 2026-12-04: the last became
  `item_that_crashes_both_engines_is_skipped_and_air_continues`, using the engines'
  `--test-abort-on-item`; it and the kill test are `#[ignore]`d (about 50 s each, run one at a
  time). In the fix wave the kill test asserts 0 fallback blocks outside the hole, and the
  crasher test that every fallback block came while both engines were down. Amended
  2026-12-05: both assert, from the result file, the same conditions the command enforces
  (no fallback outside both-engines-down over the whole run, nothing lost, out of order or off
  air for engine faults; the crasher test also exactly one skip of the crash item, crash cycles
  of both engines, and both engines writing ahead at the end); the rules themselves have unit
  tests in `src/proof.rs`.)
- [ ] **Step 2–4:** Fail, implement, pass.
- [ ] **Step 5:** Update `docs/bakeoff/README.md` with the `--engines real` commands.
- [ ] **Step 6:** Commit: `Bake-off harness: real engines, generated content, reference comparison`.

### Task 12: Proof run and write-up

**Files:**
- Create: `docs/engine/results/rvc-125.md`

(Steps 1 to 4 rewritten 2026-12-05 by the harness follow-up so they can be followed
literally. Every command runs from the `aired/` folder, at `nice -n 15`, with `-j 8` for cargo;
`export PATH=$HOME/.cargo/bin:$PATH` first. After every run that starts processes, check that
`pgrep -fa 'aired-(engine|fallback|output|testsource|library|render)'` lists nothing. Run the
long ones one at a time.)

- [ ] **Step 1: Build.** `nice -n 15 cargo build --workspace -j 8` (the process tests refuse
  missing or stale binaries) and `nice -n 15 cargo build --release --workspace -j 8` (the proof
  runs use the release programs). `BIN=target/release/aired-bakeoff`.
- [ ] **Step 2: The proof runs, null backend.** Each real-engine run exits 1 unless it backs
  the claim (`src/proof.rs`; `docs/bakeoff/README.md`, "When a real-engine run fails"); keep
  each result file and its `artefacts/<result name>/` folder (tap and reference checksums).
  1. The standard real-engine failover, 23 faults, 12 minutes (about 13 with start-up and the
     reference render):
     `nice -n 15 $BIN failover --engines real --backend null --device Null`
     Record the exit code, `failures`, `run_counts`, `engine_fault_loss`, `engines_down`,
     `totals` per fault kind (the output faults' off-air time is reported here and not
     judged), `restarts`, `skips` and `crash_records`.
  2. A crash-item failover:
     `nice -n 15 $BIN failover --engines real --backend null --device Null --test-crash-item --minutes 2`
     Record the same, plus `crash_item` (crash cycles per engine, both-engines-down time) and
     `engine_lead_blocks_at_end`.
  3. A real-engine dropouts row set, CPU load capped at 4 threads exactly as in Plan 1's rvc-125
     run:
     `nice -n 15 $BIN dropouts --engines real --backend null --device Null --load none,cpu --periods 256 --load-cpu-threads 4 --seconds 30`
     Record each row's figures and `failures`.
- [ ] **Step 3: The `#[ignore]`d tests, one at a time.**
  1. `nice -n 15 cargo test -p aired-bakeoff --test real_engines_null -j 8 -- --ignored --exact real_engines_survive_engine_kills --nocapture`
  2. `nice -n 15 cargo test -p aired-bakeoff --test real_engines_null -j 8 -- --ignored --exact item_that_crashes_both_engines_is_skipped_and_air_continues --nocapture`
  3. The measurements:
     `nice -n 15 cargo test -p aired-render --test renderer -j 8 -- --ignored --exact full_day_render_speed --nocapture`,
     then the same with `two_hour_item_seek_is_bounded`.
  Record each one's printed figures and wall time.
- [ ] **Step 4: Full suite and Windows.** `nice -n 15 cargo test --workspace -j 8` (record
  passed / failed / ignored and the wall time); the Windows cross-build check
  `PATH=$HOME/.cache/lrn-station-zig/bin:$HOME/.cargo/bin:$PATH nice -n 15 cargo zigbuild --workspace --all-targets --target x86_64-pc-windows-gnu -j 8`;
  then the Windows programs
  `PATH=$HOME/.cache/lrn-station-zig/bin:$HOME/.cargo/bin:$PATH nice -n 15 cargo zigbuild --release --workspace --target x86_64-pc-windows-gnu -j 8`
  and a new zip in File Drop with a `STEPS.txt` giving the two real-engine commands for
  Chris's Realtek card (`failover --engines real` and `dropouts --engines real`, his card's
  backend, host API and device). Tell Chris it is there; do not wait for him. Keep
  `--test-crash-item` out of STEPS.txt (an intended abort may raise a Windows error-reporting
  dialog), and say in the zip notes that the bake-off binary links SQLite through aired-render.
  (The earlier Steps 1 to 4, kept for the record: Step 1 the standard failover and the dropouts
  rows, and from 2026-12-04 the `--test-crash-item` failover; Step 2 the ignored measurement and
  real-engine tests; Step 3 build, full suite and zig cross-check; Step 4 the Windows zip.)
- [ ] **Step 5:** Write `docs/engine/results/rvc-125.md` in plain language: what passed with
  counts; off-air time per fault kind against the stand-in figures; mismatched blocks (must be
  0, or say exactly which and why); render speed for a day; how long a deep restart takes; the
  Claude's-calls list above with what the run showed about each; what was changed from this plan
  and why; what this machine cannot tell us. (Amended during the build, 2026-12-04: say that
  blocks are compared by a 64-bit checksum, not sample by sample; that corrupt MP3 packets are
  dropped by the decoder and a truncated MP3 without a LAME tag is accepted at its shorter
  length, so the spec's "decode every file once to prove it plays" holds only in part; that
  each real-engine run writes about 100 MB of content, over the 64 MB the Global Constraints
  name; that MSRV 1.87 is declared but untested; that rustfmt and clippy are not installed here;
  and the suite's wall time. Amended 2026-12-05: also that renders are bit-identical on one
  machine but not across CPU types (rubato and libopus pick SIMD code at run time; both engines
  and the reference run on the same PC, so the comparison holds); word the claim "for engine
  faults", and say that killing or freezing the output is off air by design for the time it
  takes to restart or thaw, with that time from `totals` per kind; and give each Claude's call
  through 26.)
- [ ] **Step 6:** Commit: `Engine proof run write-up`. Then stop: Plan 3 (station runtime) is
  written only after Chris has read these results.

---

## Not in this plan

- Supervisor, control API, status page, audit log, the record of what aired, alarms, silence
  detection inside program audio, reloading a log that is on air, card-clock drift, several
  stations, live mix, MCP and the `aired` command (Plan 3).
- Installers, running as a service, the 72-hour soak, the low-end PC (Plan 4).
- Importers for other automation systems' logs, tags beyond title
  and artist, cue points stored in MP3 or FLAC tags.
