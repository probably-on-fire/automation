# Aired station runtime — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn the proven engine into a station you can run and control: one supervisor program
that starts and watches every process, Aired's own store of converted audio, the record of what
aired, alarms, on-air commands, log reload while on air, a sound-card clock that stays on the
computer's clock, and a control API with a local status page.

**Architecture:** Nothing changes about the core rule: block *k* is the 10 ms of audio that
starts at Unix time *k* × 10 ms, and what goes in it is a pure function of files both engines
read. This plan adds three more such files (published log versions, a commands list, and the
store of converted audio) and makes every change to them take effect at a block neither engine
has rendered yet. The output process is taught to keep its playhead on the computer's clock by
resampling by a few parts per million, so block time and wall time never drift apart. A new
supervisor process (`aired-station`) starts everything, restarts what dies, works out what
aired from the output's own record of which source it played, raises alarms, and serves the
control API. It is never in the audio path: killing it changes nothing on air.

**Tech Stack:** Rust, the existing workspace (edition 2024, MSRV 1.87). New dependencies, all
permissive and pure Rust, **each needs Chris's OK before the first download**: `tiny_http`
(MIT OR Apache-2.0; the HTTP server), `tungstenite` (MIT OR Apache-2.0; WebSocket, no TLS
features), `getrandom` (MIT OR Apache-2.0; the API token). The builder pins the newest
released version of each, and adds every crate they pull in to
`docs/engine/dependency-licences.md`; anything not permissive stops the task.

**Spec:** `docs/superpowers/specs/2026-12-03-aired-design.md`, "Project 1 — the playout engine":
Processes (supervisor), Faults both engines share, Logs, Library and audio, Stations outputs and
sound cards, After a crash or power cut, What aired, Control API and status page, Clock. Read
with `docs/engine/results/rvc-125.md` ("Known limits", "Other rulings"), whose deferred items
this plan closes.

**Where this sits in project 1.** Plan 3 of 4. Plan 4 is the MCP server and `aired`
command-line tool (with the three access levels and on-air confirmation), running as a service,
the installer, and the 72-hour soak.

## Decisions this plan rests on

Chris, 2026-12-10:

- **Aired keeps its own copy of every audio file, converted to cart-chunk WAV** ("Own copy,
  convert everything"). About 45 MB per 4-minute song.
- **Engines do not write crash dumps unless a setting turns them on.**
- **This plan stops at a station run and controlled from a browser page on the PC.** MCP, the
  command line, the installer, the service and the soak are Plan 4.

Claude's calls, for Chris to overrule when he reads this plan. Each says what it costs if wrong.

1. **The store is 48 kHz, stereo, 16-bit.** Every source is resampled and converted once, at
   import. A file whose decoded peak is over full scale is turned down to fit, never clipped.
   Cost: a 24-bit source loses its bottom 8 bits (inaudible at broadcast levels); 24-bit would
   cost 69 MB per song.
2. **Engines no longer contain any codec.** They read only store files (plain PCM). A codec bug
   can now crash only the library process, which is not on air. Cost: none known; the
   crash-skip rule stays as a second defence.
3. **Old store files are deleted 48 hours after a newer version replaced them** (or the source
   was removed). Cost: a log that still names a file removed more than 48 hours ago plays a
   stand-in.
4. **The sound card is kept on the computer's clock by resampling inside the output process**,
   by at most 0.5 % and normally a few parts per million. This is how network audio gear does
   it. Cost: about 150 lines of arithmetic in the process that must never crash, and the
   samples sent to the card are no longer bit-identical to the render while a correction is
   running (the comparison with the reference render is made before the resampler, so the
   proof still holds). With a card that keeps perfect time the resampler is bypassed and the
   samples are untouched.
5. **A clock step of 5 seconds or less is slewed in** (at most 200 seconds for 1 second); a
   bigger step makes the output jump to the right place at once and raises an alarm. Cost: a
   big step is heard as a cut.
6. **Commands are heard about 0.4 s after the press, not 0.3 s.** A command takes effect at
   the first block neither engine can have rendered: the playhead plus the look-ahead plus
   100 ms. Cost: 0.1 s more button delay than the spec's "within the look-ahead".
7. **Stop means silence with the log still moving.** "Back to the log" rejoins where the clock
   says the station should be. "Play now" skips everything before the chosen item in the
   stretch on air. Cost: there is no pause-and-resume-from-here; that belongs to live assist
   (project 4).
8. **A log dropped in the folder is loaded by itself** once it has been still for 5 seconds
   and is valid. **A stretch already on air finishes under the log it started with**; the new
   log takes over at the next timed event of the old one (usually the top of the hour). Cost:
   an edit to the hour on air waits for the next hour; if the edit moved timed events, the new
   hour can be joined part-way through an item.
9. **An interrupted spot or voice track is recorded as not aired; it is not replayed.** An item
   counts as aired only if all of it but half a second reached the output from an engine.
   Cost: after an outage a spot is missed (and truthfully reported) instead of pushing the log
   late.
10. **What aired is taken from the station's first output.** Faults on other outputs are
    alarms. Cost: a spot that failed only on the second card still counts as aired.
11. **Silence on air for 20 seconds (below -60 dBFS) raises an alarm and switches to the
    fallback audio** until the engines have been audible for 2 seconds. Both figures are
    settings. Cost: a deliberately silent 20 seconds would be covered by fallback.
12. **A hung engine is killed after 5 seconds without a heartbeat, and that counts against the
    file it was reading** (as a crash does). Every other kill the supervisor makes is marked
    deliberate and never counts. Cost: a PC that freezes for 5 seconds twice in 10 minutes on
    the same file skips it.
13. **Settings are one JSON file** (`aired.json`), because JSON needs no new dependency.
    Cost: JSON is fussier to edit by hand than TOML; the installer (Plan 4) writes it.
14. **One API token with full access in this plan**, sent as `Authorization: Bearer`. The
    three access levels and on-air confirmation arrive with the MCP server in Plan 4. The API
    listens on 127.0.0.1 port 8787 unless the settings say otherwise.
15. **An index made before this plan is refused** with a message to delete `library.sqlite`
    and rescan. Cost: none; nothing but generated test content exists.

## Global Constraints

- Work only in `/home/chris/wt-aired-automation`, branch `feat/aired-automation`. Never touch
  `/var/lrn-system` (live site), `/data/scripts`, or any LRN service. Never push or merge.
- Build and test from inside `aired/`: `export PATH=$HOME/.cargo/bin:$PATH`, then
  `nice -n 15 cargo build --workspace -j 8` **before** `nice -n 15 cargo test --workspace -j 8`
  (process tests run the built programs; a stale binary hides failures).
- Ask Chris before any download (including a crate for the first time), anything as root, or a
  dependency this plan does not list. No GPL. Never commit the ASIO SDK. No LRN audio or logs
  in the repository; nothing copied from LRN's `system/audio-metadata/`.
- rvc-125 has no sound card: null backend only. Load tests capped (4 CPU threads, 64 MB,
  short), one run at a time.
- Programs on air (`aired-output`, `aired-engine`, `aired-fallback`) never print directly and
  never block on a file or lock in the audio path: they log through `aired_proc::say` and
  `EventFile`. The output's audio callback allocates nothing and takes no lock.
- `aired-output` and `aired-fallback` gain no new dependency. `aired-fallback` stays limited to
  `aired-ring`, `aired-proc`, `memmap2`, `clap`, `libc`, `windows`.
- Every file two engines read must give both the same answer for the same block. A record that
  changes what plays carries a `from_block`, is appended (never rewritten), and its
  `from_block` is at least the playhead plus the look-ahead plus 10 blocks when written.
- Files are replaced by writing a temporary file in the same folder, syncing it, and renaming.
- Every `(my call)` and "Claude's call" above is reported to Chris in the write-up with its cost.
- Existing tests keep passing (543 today). A changed behaviour changes its test in the same task.

## Review Focus

1. **Disk full while converting.** Expected: the file is rejected with a clear reason, no
   partial store file is left, an alarm is raised, and what is on air is untouched. (Task 2.)
2. **Supervisor killed and restarted while on air.** Expected: no audio change; the new
   supervisor adopts the running processes and does not start second copies; what aired has no
   hole. (Tasks 8 and 9.)
3. **Computer clock stepped back or forward, and a card 500 ppm fast or slow.** Expected: the
   playhead returns to within 20 ms of the clock; nothing crashes; a step over 5 s jumps and
   alarms. (Task 6.)
4. **A command or a log arriving while an engine is restarting.** Expected: both engines end
   up rendering the same blocks; none is heard twice. (Tasks 4 and 5.)
5. **A malformed, huge or hostile API request** (no token, wrong token, 100 MB body, unknown
   station, item id with path characters). Expected: a 4xx answer, nothing written, the server
   still answering. (Task 11.)

## File structure

```
aired/crates/
  aired-media/src/store.rs        write a standard file; StoreReader (PCM, instant seek)
  aired-library/src/store.rs      convert on scan, store paths, retention sweep, disk guard
  aired-library/src/index.rs      schema 2: store_file column
  aired-log/src/publish.rs        published log versions (state/logs.jsonl, state/logs/)
  aired-render/src/commands.rs    stop / resume list (state/commands.jsonl)
  aired-render/src/voice.rs       plays store files through StoreReader
  aired-render/src/renderer.rs    published logs, stops
  aired-engine/src/lib.rs         reads state files before every block; status record
  aired-engine/src/crash.rs       deliberate kills (state/kills.jsonl)
  aired-proc/src/dumps.rs         disable_crash_dumps()
  aired-ring/src/control.rs       control block version 2: levels, source, clock, force flag
  aired-output/src/clock.rs       drift measurement and the resampler
  aired-output/src/main.rs        source-run events, levels, force-fallback
  aired-station/                  NEW crate: the supervisor
    src/settings.rs               aired.json
    src/procs.rs                  spawn, restart, back-off, hang, adopt, deliberate kills
    src/station.rs                one station's set of processes and watchers
    src/aired.rs                  what-aired recorder
    src/alarms.rs                 alarm set and history; silence watch
    src/logs.rs                   log folder watcher and publisher
    src/commands.rs               on-air commands (shared by API and, later, MCP)
    src/api.rs                    HTTP routes, token, audit
    src/ws.rs                     WebSocket status push
    src/status.rs                 the status snapshot
    web/index.html                the status page (embedded with include_str!)
    src/main.rs
  aired-bakeoff/src/cmd/station.rs  the runtime proof run
aired/docs/engine/station.md      settings, folders, API, alarms: the reference
```

Per station folder after this plan:

```
<station-dir>/audio/      what the station drops in (sources, any format)
<station-dir>/store/      Aired's converted copies: <first 2 hex>/<16 hex>.wav
<station-dir>/logs/       what the station or scheduler drops in
<station-dir>/fallback/   fallback WAVs (unchanged)
<station-dir>/library.sqlite
<station-dir>/state/      skips.jsonl crashes.jsonl kills.jsonl commands.jsonl
                          logs.jsonl logs/<date>.v<N>.json
                          aired/<date>.jsonl aired/cursor.json
                          alarms.jsonl audit.jsonl status-<role>.bin inflight-<role>.bin
```

---

### Task 1: The standard file — writer and reader (aired-media)

**Files:** Create `crates/aired-media/src/store.rs`; modify `crates/aired-media/src/lib.rs`.

**Interfaces — Produces:**

```rust
pub const STORE_RATE: u32 = 48_000;          // stereo, 16-bit, always
pub struct StoreCues { pub cue_in: u64, pub segue_at: u64, pub cue_out: u64, pub intro_end: Option<u64> }
pub struct StoreTags { pub title: Option<String>, pub artist: Option<String> }
pub struct StoreWritten { pub frames: u64, pub scale: f32, pub analysis: Analysis }

/// Decodes `source` (any supported format) and writes `dest` as 48 kHz stereo 16-bit WAV with
/// a cart chunk. Never holds the whole file in memory. Writes `dest` + ".tmp", syncs, renames.
pub fn write_store_file(source: &Path, dest: &Path) -> Result<StoreWritten, MediaError>;

pub struct StoreReader { /* file + data offset + frames */ }
impl StoreReader {
    pub fn open(path: &Path) -> Result<StoreReader, MediaError>;   // refuses anything not 48k/2ch/16-bit PCM
    pub fn frames(&self) -> u64;
    pub fn cues(&self) -> StoreCues;
    /// Interleaved f32 (i16 / 32768.0) from `frame`; returns frames read; a short read at EOF.
    pub fn read_at(&mut self, frame: u64, out: &mut [f32]) -> Result<usize, MediaError>;
}
```

- `scale` is 1.0 unless the decoded peak exceeds 1.0; then `1.0 / peak`, applied before
  rounding. Rounding is round-half-away-from-zero, no dither.
- `analysis` (cue points, loudness, peak) is measured on the **stored** samples, so index and
  file agree. Cue points from a source cart chunk are kept (they are authoritative); otherwise
  the existing detection runs on the stored samples.
- The cart chunk carries title, artist and the cue points as timers (`AUDs` cue-in, `SEGs`
  segue, `AUDe` cue-out, `INTe` intro end), written the way `prepare-fallback` already writes
  its chunk; reuse that code.
- `StoreReader` uses plain `std::fs::File` reads at computed offsets: no Symphonia, no
  resampler, no `unsafe`.

- [ ] **Step 1: Failing tests** in `store.rs`:
  - `round_trip_wav_is_sample_exact`: a generated 48 kHz stereo 16-bit WAV → `write_store_file`
    → `StoreReader::read_at(0, ..)` equals the source samples exactly; `scale == 1.0`.
  - `mp3_is_converted_and_analysed`: a generated MP3 → store file opens, `frames()` equals
    `analysis.frames`, loudness within 0.5 LU of `analyze(source)`.
  - `over_full_scale_is_turned_down`: a float WAV peaking at 1.5 → `scale` ≈ 0.6667, stored
    peak ≤ 32767, no sample clipped flat.
  - `seek_matches_sequential`: `read_at(n, ..)` for n in {0, 1, 479, 480, frames-1} equals the
    same frames from one sequential read.
  - `source_cart_cues_survive`: cart-chunk source with cue-in 4800, segue 96000 → `cues()`
    returns them.
  - `refuses_non_standard`: a 44.1 kHz WAV, a mono WAV, a truncated header, a `data` size
    larger than the file → `Err`, never a panic.
  - `no_partial_file_on_error`: a source that fails mid-decode leaves neither `dest` nor
    `dest.tmp`.
  - `long_file_memory`: converting a 30-minute generated file allocates no buffer over 1 MB
    (assert on the chunk size constant used, 4096 frames).
- [ ] **Step 2:** Run `cargo test -p aired-media store` → fails (module missing).
- [ ] **Step 3:** Implement. Two decode passes (first: peak; second: scale, quantise, write,
  analyse).
- [ ] **Step 4:** Tests pass.
- [ ] **Step 5:** Commit `aired-media: standard store file writer and reader`.

### Task 2: The library converts on import and keeps versions (aired-library)

**Files:** Create `crates/aired-library/src/store.rs`; modify `index.rs`, `scan.rs`, `main.rs`.

**Interfaces — Consumes:** Task 1. **Produces:**

```rust
// index.rs — schema version 2
pub struct Row { /* existing fields */ pub store_file: Option<String> }   // relative to <station-dir>/store; None when rejected
// store.rs
pub const STORE_DIR: &str = "store";
pub const KEEP_OLD_NS: u64 = 48 * 3600 * 1_000_000_000;
pub const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub fn store_name(path: &str, version: u64) -> String;      // "<2 hex>/<16 hex>.wav", FNV-1a 64 of "path\0version"
pub fn free_bytes(dir: &Path) -> io::Result<u64>;
/// Deletes store files of rows superseded or removed more than KEEP_OLD_NS before `now_ns`,
/// and any file in store/ no row names that is older than KEEP_OLD_NS. Returns files deleted.
pub fn sweep(station_dir: &Path, index: &Index, now_ns: u64) -> io::Result<u64>;
```

- Scanning a new or changed source: convert to `store/<store_name>` first; commit the row only
  after the store file is renamed into place. A failed conversion commits a `Rejected` row with
  the reason and leaves no store file.
- Before converting, if `free_bytes(store)` is less than `MIN_FREE_BYTES` plus 12 times the
  source's size, reject with reason `"disk full"` and convert nothing; the watcher retries that file on later
  passes (a `"disk full"` rejection is not final).
- `ScanReport` gains `disk_full: u64` and `converted: u64`. `watch` runs `sweep` once an hour.
- Opening a schema-1 index returns `IndexError::OldSchema` whose message says to delete
  `library.sqlite` and rescan.
- `aired-library list` shows the store file; new subcommand `aired-library sweep`.

- [ ] **Step 1: Failing tests:**
  - `scan_converts_then_commits`: after `scan_once`, each OK row's `store_file` exists and
    opens with `StoreReader`; its frames equal `analysis.frames`.
  - `changed_source_gets_new_store_file`: overwrite the source → version 2 row with a
    different `store_file`; version 1's file still exists.
  - `sweep_keeps_48_hours`: with `now` = supersede time + 47 h nothing is deleted; + 49 h the
    old file is gone and the current one remains; an orphan file older than 48 h is deleted, a
    fresh orphan (a conversion in progress) is kept.
  - `disk_full_rejects_and_retries`: with an injected `free_bytes` of 0 → row rejected
    `"disk full"`, no file in `store/`; with space back, the next pass commits an OK row.
  - `conversion_failure_leaves_nothing`: a corrupt source → rejected, `store/` empty.
  - `old_schema_is_refused`: a schema-1 file → `OldSchema`.
  - `store_name_is_stable`: fixed inputs give fixed names; path and version both matter.
- [ ] **Step 2:** Run → fail. **Step 3:** Implement. **Step 4:** Pass.
- [ ] **Step 5:** Commit `aired-library: own converted copy of every file, versions kept 48 h`.

### Task 3: Engines play from the store (aired-render)

**Files:** Modify `crates/aired-render/src/voice.rs`, `timeline.rs`, `renderer.rs`;
`crates/aired-bakeoff/src/content.rs` and proof code where they assume source playback;
`docs/engine/formats.md`.

**Interfaces — Consumes:** `StoreReader`, `Row::store_file`. **Produces:** `Placed` gains
`pub store_file: String`.

- A voice opens `<station-dir>/store/<store_file>` with `StoreReader` and reads with
  `read_at`; starting mid-file is an offset, not a decode from the start. No call into
  Symphonia, rubato or libopus remains reachable from `aired-render` or `aired-engine` (the
  crates still link `aired-media`).
- The size/modification-time check against the index now applies to nothing: store files are
  never rewritten. `RenderEvent::FileMismatch` is raised only when the store file is missing or
  fails `StoreReader::open`.
- The decode observer and in-flight record stay, named around each store read, so the
  crash-skip rule still works.
- Gain is unchanged: from the row's loudness and the target, limited by the row's peak.

- [ ] **Step 1: Failing tests:**
  - `voice_reads_store_not_source`: delete `audio/x.mp3` after the scan → the item still
    renders, identical to before.
  - `overwritten_source_does_not_disturb_air`: overwrite the source in place mid-render → the
    blocks of the stretch on air are unchanged (this was the "overwrite in place" limit).
  - `mid_file_start_is_instant`: starting a render 110 minutes into a 2-hour item calls
    `read_at` with the right frame and opens the file once; the first block is ready within
    50 ms (was 93.5 s).
  - `missing_store_file_reports_mismatch`: delete the store file → `FileMismatch`, blocks left
    unwritten, retried once per second of block time.
  - The existing renderer, engine and bake-off tests pass with content made through the store.
- [ ] **Step 2–4:** Fail, implement, pass. Re-run the existing 24-hour render and record the
  time in the task report.
- [ ] **Step 5:** Commit `aired-render: voices play Aired's store files; no codec in engines`.

### Task 4: Published log versions and reload on air (aired-log, aired-render)

**Files:** Create `crates/aired-log/src/publish.rs`; modify `aired-log/src/lib.rs`,
`aired-render/src/renderer.rs`, `aired-library/src/main.rs` (import-playlist),
`aired-bakeoff/src/content.rs`, `docs/engine/log-format.md`.

**Interfaces — Produces:**

```rust
pub const LOGS_LIST: &str = "logs.jsonl";               // in <station-dir>/state
pub struct Published { pub date: Date, pub version: u32, pub from_block: u64, pub fnv: u64 }
/// Validates `log`, writes state/logs/<date>.v<N>.json (N = last + 1), then appends the list line.
/// Publishing a log identical (fnv) to the newest version of its date is a no-op returning that version.
pub fn publish(state_dir: &Path, log: &Log, from_block: u64) -> io::Result<Published>;
pub fn read_published(state_dir: &Path) -> io::Result<Vec<Published>>;   // file order; bad or unfinished last line ignored
pub fn load_version(state_dir: &Path, p: &Published) -> Result<Log, LogError>;  // checks fnv
/// The newest version of each date with from_block <= at_block.
pub fn in_force(list: &[Published], at_block: u64) -> Vec<Published>;
```

- Engines read logs **only** through published versions; `logs/<date>.json` is the folder a
  person or scheduler drops files in and is never read by an engine.
- **The rule:** a stretch (segment) is built from the versions in force at its anchor block.
  To find the stretch holding block *b*: build with `in_force(list, b)`; if that stretch's
  anchor block is below the `from_block` of any version used, rebuild with
  `in_force(list, anchor_block)` and use that. A stretch on air therefore never changes; the
  new log is first used by the first block after the old stretch ends.
- `RenderEvent::LogChanged` is removed. `RenderEvent::LogUnreadable` now means a published
  version failed its fnv check or could not be read (that version counts as absent; the one
  before it is used).
- `import-playlist` publishes what it writes (`from_block` = now + 200 blocks) and drops
  `--force-on-air`.

- [ ] **Step 1: Failing tests:**
  - `publish_numbers_versions_and_is_idempotent`.
  - `in_force_picks_newest_at_or_before`.
  - `stretch_on_air_keeps_its_log`: v1 has hard items at 10:00 and 11:00; v2 (different songs)
    published with `from_block` at 10:20 → every block before 11:00 equals the v1-only render;
    every block from 11:00 equals the v2-only render.
  - `two_engines_agree_across_a_publish`: one Renderer created before the publish and one
    after render identical blocks from 09:59 to 11:01.
  - `moved_hard_event_waits`: v2 adds a hard item at 10:30 → ignored until 11:00.
  - `corrupt_version_falls_back`: flip a byte in `v2.json` → `LogUnreadable`, v1 plays on.
  - `unfinished_list_line_ignored`.
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit
  `Logs are published as versions; a reload takes over at the next timed event`.

### Task 5: Stop, back to log, and engines that read state before every block

**Files:** Create `crates/aired-render/src/commands.rs`, `crates/aired-proc/src/dumps.rs`;
modify `aired-render/src/renderer.rs`, `aired-engine/src/lib.rs`, `crash.rs`, `main.rs`,
`aired-fallback/src/main.rs`, `aired-output/src/main.rs`.

**Interfaces — Produces:**

```rust
// aired-render
pub const COMMANDS_FILE: &str = "commands.jsonl";
pub enum Hold { Stop, Resume }
pub struct HoldRecord { pub kind: Hold, pub from_block: u64 }
pub fn append_hold(state_dir: &Path, rec: &HoldRecord) -> io::Result<()>;
pub fn read_holds(state_dir: &Path) -> io::Result<Vec<HoldRecord>>;
pub fn stopped_at(holds: &[HoldRecord], block: u64) -> bool;   // last record with from_block <= block is Stop
impl Renderer { pub fn refresh_state(&mut self) -> bool; }     // re-reads skips, holds, published logs if their length changed
// aired-engine
pub const KILLS_FILE: &str = "kills.jsonl";
pub fn mark_deliberate_kill(state_dir: &Path, role: &str, run_id: u64) -> io::Result<()>;
pub struct EngineStatus { pub run_id: u64, pub pid: u32, pub next_unrendered: u64, pub heartbeat_ms: u64, pub stopped: bool }
pub fn status_path(state_dir: &Path, role: &str) -> PathBuf;   // state/status-<role>.bin, memory-mapped, 64 bytes
pub fn read_status(state_dir: &Path, role: &str) -> Option<EngineStatus>;
// aired-proc
pub fn disable_crash_dumps();   // Linux: RLIMIT_CORE 0 and PR_SET_DUMPABLE 0; other unix: RLIMIT_CORE 0; Windows: nothing beyond the existing SetErrorMode call
```

- While stopped, an engine writes blocks of silence (written, so the output does not go to the
  fallback). The stop begins with the hard fade (`hard_fade_ms`) ending at `from_block`; a
  resume starts at full level at `from_block`, wherever the timeline is by then.
- The engine calls `refresh_state` **before rendering each block** (a length check of three
  files; no read unless one grew). If a record read has `from_block` below the engine's
  `next_unrendered`, the engine logs `late_state`, re-renders from that `from_block`, and
  carries on (the supervisor treats `late_state` as an alarm).
- A crash recorded for a previous run is ignored when `kills.jsonl` names that role and run id.
- `aired-engine`, `aired-fallback` and `aired-output` call `disable_crash_dumps()` at start
  unless given `--crash-dumps`.

- [ ] **Step 1: Failing tests:**
  - `stop_fades_then_silence_then_resume_rejoins`: blocks before the stop equal the plain
    render; the 5 blocks before `from_block` fade; blocks between are all zero and
    `render_block` returns written; blocks after the resume equal the plain render.
  - `stopped_at_follows_last_record`.
  - `engine_sees_a_skip_written_100_ms_ahead` (process test): append a skip with `from_block`
    = playhead + 40 while the engine runs → no `late_state`; tap blocks equal the reference
    render with that skip.
  - `late_record_is_rerendered`: append a record with `from_block` already rendered → one
    `late_state` event; ring blocks from `from_block` match the reference.
  - `deliberate_kill_is_not_a_crash`: kill an engine mid-decode twice with the mark written
    each time → no skip; without the mark → skip (existing behaviour).
  - `status_record_advances`.
  - `dumps_are_off_by_default` (Linux): a child that aborts leaves no core file and is reaped
    within 500 ms; with `--crash-dumps` the limits are untouched.
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit
  `Stop and resume; engines read state before every block; crash dumps off by default`.

### Task 6: The output stays on the computer's clock (aired-output)

**Files:** Create `crates/aired-output/src/clock.rs`; modify `aired-output/src/lib.rs`,
`main.rs`, `crates/aired-sound/src/null.rs` (test rate offset).

**Interfaces — Produces:**

```rust
pub const MAX_PPM: f64 = 5_000.0;                 // 0.5 %
pub const STEP_JUMP_NS: i64 = 5_000_000_000;      // a bigger error jumps
pub const DEADBAND_NS: i64 = 2_000_000;           // under 2 ms: ratio 1.0, resampler bypassed
pub struct DriftEstimator { /* smoothed offset and rate */ }
impl DriftEstimator {
    pub fn new() -> DriftEstimator;
    /// One observation per second: the block the output will fetch next and the wall clock now.
    pub fn observe(&mut self, playhead_block: u64, wall_ns: u64) -> Correction;
}
pub enum Correction { None, Ratio(f64), Jump { to_block: u64 } }   // Ratio = card frames consumed per program frame wanted, 1.0 ± MAX_PPM
pub struct Resampler { /* 32-tap windowed-sinc, fixed table, stereo, no allocation after new() */ }
impl Resampler {
    pub fn new() -> Resampler;
    /// Fills `out` (interleaved stereo) pulling program frames from `pull` as needed.
    pub fn process(&mut self, ratio: f64, out: &mut [f32], pull: &mut dyn FnMut(&mut [f32]));
}
```

- The estimator runs on the main thread, never in the callback; it hands the ratio to the
  callback through an atomic. The callback reads the atomic and calls `Resampler::process`
  around `Cursor::fill`. At `ratio == 1.0` with zero phase the resampler copies through
  bit-exactly.
- The ratio aims to remove the offset over 60 seconds and is clamped to ±`MAX_PPM`. An offset
  over `STEP_JUMP_NS` returns `Jump`; the main thread applies it with `Cursor::restart_at`
  through the existing safe hand-over and logs `clock_jump`.
- Events: `clock` once a minute `{offset_ms, ppm}`; `clock_jump {from_block, to_block}`.
- Tap records are still taken from the blocks fetched (before the resampler).
- The null backend gets a hidden `--test-rate-ppm <n>` (its pretend card runs that much fast
  or slow) and honours a `--test-clock-file` whose number of nanoseconds is added to the wall
  clock the output reads (to step the clock in tests).

- [ ] **Step 1: Failing tests:**
  - `unity_is_bit_exact`: `process(1.0, ..)` output equals input for 10 s of noise.
  - `sine_survives_resampling`: a 1 kHz and a 15 kHz sine at ratio 1.0005 → output frequency
    scaled by the ratio, level within 0.1 dB, no sample over 1.0, signal-to-error over 80 dB.
  - `no_allocation_in_process` (counting allocator in the test).
  - `estimator_locks`: simulated card at +500 ppm and at −500 ppm → after 120 simulated
    seconds the offset stays within ±20 ms and the ratio within 20 ppm of the truth.
  - `small_step_is_slewed`: a +1 s step → `Ratio` at the clamp, offset back under 20 ms within
    210 simulated seconds, never `Jump`.
  - `big_step_jumps`: a +6 s and a −6 s step → one `Jump` to the wall clock's block.
  - `deadband_bypasses`: offsets under 2 ms give `Correction::None`.
  - Process test `output_tracks_a_fast_card`: null backend, `--test-rate-ppm 500`, 60 s → last
    `clock` event `offset_ms` within ±20; with 0 ppm the tap checksums equal the engine's and
    no `clock` event shows a ratio other than 1.
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit
  `aired-output: playhead locked to the computer's clock`.

### Task 7: The output reports levels and sources, and can be told to use the fallback

**Files:** Modify `crates/aired-ring/src/control.rs`, `aired-output/src/lib.rs`, `main.rs`.

**Interfaces — Produces** (control block version 2, 128 bytes; version 1 files are recreated):

```rust
impl ControlBlock {
    pub fn publish_levels(&self, peak_l: f32, peak_r: f32, source: u8);  // from the callback: atomics only
    pub fn levels(&self) -> (f32, f32, u8);                              // peak since last read is NOT reset; it is the last block's peak
    pub fn set_force_fallback(&self, on: bool);                          // written by the supervisor
    pub fn force_fallback(&self) -> bool;
    pub fn publish_clock(&self, offset_ns: i64, ppm: f32);
    pub fn clock(&self) -> (i64, f32);
}
```

- `select_block` takes `force_fallback`: when set and the fallback ring has the block, the
  fallback is chosen ahead of the engines.
- The output writes a `source` event to its events file each time the source of consecutive
  blocks changes: `{"kind":"source","block":N,"source":"a|b|fallback|live|silence"}`, and one at
  start. This run-length record replaces the per-block tap for production; the tap stays a
  test option.
- Events file rotation must keep at least 48 hours of `source` events (raise the size limit
  for the output's events file to 50 MB).

- [ ] **Step 1: Failing tests:** `levels_round_trip`; `v1_control_file_is_recreated`;
  `force_fallback_wins_when_fallback_ready` and `force_fallback_without_fallback_uses_engine`;
  process test `source_events_match_tap` (kill both engines for 1 s: the runs rebuilt from
  `source` events equal the runs in the tap, block for block).
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit
  `aired-output: levels, source runs and a force-fallback flag`.

### Task 8: The supervisor — settings and processes (new crate aired-station)

**Files:** Create `crates/aired-station/{Cargo.toml,src/main.rs,src/lib.rs,src/settings.rs,src/procs.rs,src/station.rs}`,
`docs/engine/station.md`.

**Interfaces — Produces:**

```rust
// settings.rs — aired.json
pub struct Settings { pub runtime_dir: PathBuf, pub api: ApiSettings, pub crash_dumps: bool, pub stations: Vec<StationSettings> }
pub struct ApiSettings { pub listen: String /* "127.0.0.1" */, pub port: u16 /* 8787 */ }
pub struct StationSettings {
    pub id: String,                       // same rule as a log's station
    pub dir: PathBuf,
    pub target_lufs: f64,                 // -18.0
    pub lookahead_blocks: u64,            // 30, 10..=50
    pub silence_seconds: u32,             // 20; 0 switches the watch off
    pub silence_dbfs: f32,                // -60.0
    pub outputs: Vec<OutputSettings>,     // at least one; the first is the main output
}
pub struct OutputSettings { pub name: String, pub backend: String, pub host_api: Option<String>, pub device: String, pub first_channel: u16, pub period_frames: u32, pub exclusive: bool }
pub fn load(path: &Path) -> Result<Settings, SettingsError>;   // every error names the field; at most 8 stations
// procs.rs
pub enum Kind { Output(String), EngineA, EngineB, Fallback, Library }
pub struct Proc { /* child or adopted pid, kind, started, restarts */ }
pub const FIRST_RESTART: Duration = Duration::from_millis(100);
pub const MAX_BACKOFF: Duration = Duration::from_secs(10);
pub const HANG_AFTER: Duration = Duration::from_secs(5);
pub fn backoff(recent_deaths_in_60s: u32) -> Duration;   // 0 or 1 → 100 ms; then 250 ms, 500 ms, 1 s, 2 s, 5 s, 10 s
// station.rs
pub struct Station { /* procs, watchers */ }
impl Station {
    pub fn start(settings: &StationSettings, global: &Settings, exe_dir: &Path) -> Station;
    pub fn tick(&mut self, now: Instant) -> Vec<StationEvent>;   // restarts, hang kills; never blocks over 50 ms
    pub fn stop(&mut self);                                      // polite stop of every process, marked deliberate
}
pub enum StationEvent { Started(Kind), Died { kind: Kind, code: Option<i32> }, HangKilled(Kind), CrashLoop(Kind), Adopted(Kind) }
```

- `aired-station --settings aired.json` runs until stopped. It starts, per station: one
  `aired-output` per output, `aired-engine` a and b, `aired-fallback`, `aired-library watch`.
  Arguments are built from the settings; programs are found next to `aired-station`'s own
  executable.
- **Not in the audio path:** children are started so they outlive the supervisor (no kill on
  parent death, own process group / `CREATE_NEW_PROCESS_GROUP`, standard streams to files
  under `<runtime-dir>/logs/`, never pipes the supervisor must drain).
- **Adoption:** on start, for each process it would start, the supervisor reads the pid the
  process published (engines: status record; outputs: control block; fallback and library:
  `<runtime-dir>/<station>/<kind>.pid`, which this task makes them write). If that pid is
  alive and its heartbeat moved in the last 2 seconds, it is adopted, not started again.
- **Hangs:** a process whose heartbeat has not moved for `HANG_AFTER` is killed. For an engine
  this kill is *not* marked deliberate (call 12). Every other kill of an engine (stop, restart
  after a stale playhead) is preceded by `mark_deliberate_kill`.
- **Single instance:** a lock file in the runtime directory; a second supervisor exits with a
  clear message.
- A settings change is picked up on restart only (reload comes with the installer plan).

- [ ] **Step 1: Failing tests:**
  - `settings_examples_parse`, `settings_errors_name_the_field` (missing outputs, look-ahead
    9, nine stations, duplicate ids, an id with a slash).
  - `backoff_table`.
  - Process tests (null backend): `starts_everything_and_plays` (engine blocks reach the tap
    within 15 s); `dead_engine_is_restarted_in_100_ms`; `crash_loop_backs_off` (an engine made
    to exit at once is restarted at the back-off steps and `CrashLoop` is reported);
    `hung_engine_is_killed` (SIGSTOP an engine: killed after 5 s, restarted);
    `supervisor_death_changes_nothing` (kill -9 the supervisor: 5 s later every tap block is
    still from an engine and none is missing); `restart_adopts` (start a second supervisor
    after that: `Adopted` for every process, no second copies, pids unchanged);
    `second_instance_refuses`; `two_stations_are_separate` (kill everything of station one:
    station two's tap has no fallback block).
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit
  `aired-station: the supervisor starts, watches, restarts and adopts`.

### Task 9: What aired

**Files:** Create `crates/aired-station/src/aired.rs`; modify `station.rs`.

**Interfaces — Consumes:** `source` events (Task 7), `aired_render::segment_containing`,
published logs, the index, skips, holds. **Produces:**

```rust
pub enum Ended { Complete, Cut, Skipped, Dropped, NotAired }
pub enum PlayedAs { Scheduled, Fill, StandIn { for_item: String } }
pub struct AiredRow {
    pub item_id: String, pub log_date: Date, pub kind: Option<Kind>,
    pub title: Option<String>, pub artist: Option<String>, pub path: Option<String>,
    pub start: OffsetDateTime, pub end: OffsetDateTime,        // of the part scheduled to sound
    pub start_block: u64, pub end_block: u64,
    pub played_as: PlayedAs, pub ended: Ended,
    pub on_air_ms: u64,                                         // blocks of it the output took from an engine
    pub aired: bool,                                            // on_air_ms >= scheduled length - 500 ms
    pub faults: Vec<String>,                                    // "fallback 1200 ms", "stopped", "output down 300 ms", "dropped: droppable"
}
pub const COVERED_GRACE_MS: u64 = 500;
pub struct SourceRun { pub from_block: u64, pub source: aired_output::Source }   // until the next run's from_block
/// The main output's `source` events from its events file (and its rotated predecessor), in block order.
pub fn read_source_runs(events_file: &Path, from_block: u64) -> io::Result<Vec<SourceRun>>;
/// Pure: the rows for items ending in [from_block, to_block), given the source runs.
pub fn rows(timelines: &[Timeline], logs: &[Log], runs: &[SourceRun], holds: &[HoldRecord], from_block: u64, to_block: u64) -> Vec<AiredRow>;
pub struct Recorder { /* cursor */ }
impl Recorder { pub fn catch_up(&mut self, now_block: u64) -> io::Result<u64>; }   // appends to state/aired/<local date>.jsonl, then saves cursor.json
```

- A row is written once, when the item's scheduled end is 2 seconds in the past. `catch_up`
  continues from `cursor.json`, so time the supervisor was down is filled in afterwards from
  the output's events. Blocks with no `source` information (output not running) count as not
  on air and add the fault `output down`.
- Dropped and skipped-before-start items get a row with `on_air_ms` 0 and `aired: false`.
- A cut fill item or stand-in keeps `played_as` (this fixes the detail lost in the engine
  plan).
- The file a row goes in is chosen by the log date of the item.

- [ ] **Step 1: Failing tests** (pure `rows` first): `complete_item`; `cut_at_hard_event`;
  `stand_in_keeps_for_item`; `cut_fill_is_still_fill`; `fallback_in_the_middle_marks_not_aired`
  (a 30 s spot with 1.2 s of fallback: `aired == false`, `on_air_ms` 28 800, fault text);
  `400_ms_of_fallback_still_aired`; `stopped_items_not_aired`; `dropped_item_row`;
  `skipped_item_row`. Then `recorder_resumes_from_cursor` (stop the recorder for 60 simulated
  seconds: no row missing, none twice) and the process test `record_matches_tap`: a 3-minute
  run with one KillBoth; every row's `on_air_ms` equals the count of engine-sourced tap blocks
  in its range × 10.
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit `aired-station: what aired`.

### Task 10: Alarms, the silence watch and the log folder

**Files:** Create `crates/aired-station/src/alarms.rs`, `src/logs.rs`; modify `station.rs`.

**Interfaces — Produces:**

```rust
pub enum Severity { Info, Warning, Critical }
pub struct Alarm { pub key: String, pub station: Option<String>, pub severity: Severity, pub text: String, pub raised: OffsetDateTime, pub cleared: Option<OffsetDateTime>, pub count: u32 }
pub struct Alarms { /* active by key; history appended to state/alarms.jsonl */ }
impl Alarms {
    pub fn raise(&mut self, key: &str, severity: Severity, text: &str);   // same key while active: count + 1, no new line
    pub fn clear(&mut self, key: &str);
    pub fn active(&self) -> Vec<Alarm>;
}
pub struct SilenceWatch { /* per station */ }
impl SilenceWatch { pub fn observe(&mut self, peak_db: f32, engine_peak_db: f32, now: Instant) -> SilenceAction; }
pub enum SilenceAction { None, ForceFallback, Release }
pub struct LogFolder { /* settled-file memory */ }
impl LogFolder { pub fn poll(&mut self, now_block: u64, playhead: u64, lookahead: u64) -> Vec<LogFolderEvent>; }
pub enum LogFolderEvent { Published(Published), Invalid { file: String, reason: String }, Unchanged }
```

Alarm keys and what raises them (texts are plain English, no jargon):

| Key | Severity | Raised when | Cleared when |
|---|---|---|---|
| `no-log` | Critical | an engine reports `NoLog` | an item starts |
| `on-fallback` | Critical | the main output's source is fallback or silence for over 1 s | an engine source for 2 s |
| `silence` | Critical | the silence watch forces the fallback | released |
| `output-down:<name>` | Critical (main) / Warning | an output's heartbeat stops or it reports the device lost | it plays again |
| `engine-down:<a\|b>` | Warning | an engine is down over 2 s | it renders again |
| `crash-loop:<kind>` | Critical | `StationEvent::CrashLoop` | 60 s without a death |
| `item-skipped:<id>` | Warning | a skip is appended by an engine | 1 h later |
| `file-rejected:<path>` | Warning | the library rejects a file | the path gets an OK row |
| `file-missing:<id>` | Warning | `FileMismatch`, `StandIn` or a `Missing` drop | 1 h later |
| `log-invalid:<file>` | Warning | a dropped log does not validate | a valid one is published |
| `disk-low` | Critical | free space under 2 GB, or a `disk full` rejection | above 3 GB |
| `clock-jump` | Warning | the output reports `clock_jump` | 1 h later |
| `clock-drift:<name>` | Warning | an output's correction is at the 0.5 % limit for 60 s | below it |
| `late-state` | Warning | an engine reports `late_state` | 1 h later |
| `library-held-removals` | Warning | the scanner holds back a mass removal | the next clean pass |

- The supervisor follows each process's events file from where it last read (position kept in
  memory; on start it reads the last 60 seconds only).
- Silence watch: the main output's peak (Task 7) below `silence_dbfs` for `silence_seconds`
  while its source is an engine → `ForceFallback` (set the flag on every output of the
  station). While forced, the supervisor reads engine A's ring (B's if A is absent) at the
  playhead and releases when its peak has been above the threshold for 2 s. A stop (Task 5)
  suspends the watch: a stopped station is silent on purpose.
- Log folder: a file `logs/<date>.json` unchanged for 5 seconds that parses, validates, has the
  station's id and a date matching its name is published with `from_block` = playhead +
  look-ahead + 200. Otherwise `log-invalid`. A file already published (same fnv) is `Unchanged`.

- [ ] **Step 1: Failing tests:** `raise_twice_counts_once`; `clear_writes_history`;
  `silence_forces_after_20_s_and_releases_after_2_s`; `quiet_but_not_silent_does_nothing`;
  `stopped_station_is_not_silence`; `settled_valid_log_is_published_once`;
  `half_written_log_waits`; `wrong_station_log_is_invalid`; process tests
  `killing_both_engines_raises_and_clears_on_fallback` and `silent_file_goes_to_fallback`
  (a log whose item is 60 s of digital silence: fallback blocks appear in the tap from about
  20 s and stop within 3 s of the next item).
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit
  `aired-station: alarms, silence watch, logs load from the folder`.

### Task 11: Commands and the control API

**Files:** Create `crates/aired-station/src/commands.rs`, `src/status.rs`, `src/api.rs`;
modify `Cargo.toml` (workspace: `tiny_http`, `getrandom`), `main.rs`, `docs/engine/station.md`.

**Before Step 1: ask Chris to approve downloading `tiny_http`, `tungstenite` and `getrandom`.**

**Interfaces — Produces:**

```rust
// commands.rs
pub enum Command { Skip, Stop, Resume, PlayNow { item_id: String, log_date: Date }, ReloadLog { date: Date } }
pub struct Request { pub command: Command, pub who: String, pub source: String /* "page", "api" */, pub reason: String }
pub struct Done { pub from_block: u64, pub heard_at: OffsetDateTime, pub detail: String }
pub const COMMAND_MARGIN_BLOCKS: u64 = 10;
/// Chooses from_block = playhead + look-ahead + COMMAND_MARGIN_BLOCKS, appends the records,
/// re-reads the playhead, and if from_block < playhead + look-ahead + 2 restarts engine A then B
/// (marked deliberate). Always appends one line to state/audit.jsonl.
pub fn run(station: &mut Station, req: &Request) -> Result<Done, CommandError>;
pub enum CommandError { NothingPlaying, UnknownItem, AlreadyStopped, NotStopped, NoSuchLog, InvalidLog(String), Io(String) }
// status.rs
pub struct Status { pub station: String, pub time: OffsetDateTime, pub stopped: bool,
    pub now: Option<NowItem>, pub next: Vec<NowItem> /* 3 */, pub next_hard: Option<(OffsetDateTime, i64 /* ms */)>,
    pub outputs: Vec<OutputStatus>, pub engines: Vec<EngineState>, pub fallback_ready: bool,
    pub alarms: Vec<Alarm>, pub disk_free_bytes: u64 }
pub fn snapshot(station: &Station) -> Status;
```

- `Skip` appends a skip for the item sounding at `from_block`. `PlayNow` appends a skip for
  every item of the stretch on air that would sound between `from_block` and the chosen item
  (which must be in that stretch and not yet started). `Stop`/`Resume` append holds.
  `ReloadLog` publishes `logs/<date>.json` now (same checks as the folder watcher).
- A `reason` is required for every command (1 to 200 characters).

Routes (JSON; every route but `/` needs `Authorization: Bearer <token>`; the token is 32 random
bytes in hex in `<runtime-dir>/api-token`, created on first start, readable by the user only):

| Route | Answer |
|---|---|
| `GET /` | the status page |
| `GET /api/v1/stations` | ids |
| `GET /api/v1/stations/{id}/status` | `Status` |
| `GET /api/v1/stations/{id}/log?date=YYYY-MM-DD` | the version in force now, with each item's planned start from the timeline |
| `GET /api/v1/stations/{id}/aired?date=YYYY-MM-DD` | that day's rows |
| `GET /api/v1/stations/{id}/alarms?history=1` | active alarms, or the last 500 history lines |
| `GET /api/v1/stations/{id}/audit` | the last 500 audit lines |
| `POST /api/v1/stations/{id}/commands` | body `{"command":"skip\|stop\|resume\|play_now\|reload_log","item_id","log_date","date","reason","who"}` → `Done` or an error with a plain-English message |

- Limits: request bodies over 64 KB are refused (413); unknown station 404; bad token 401 with
  a constant-time compare; at most 16 connections served at once, the rest get 503. Any panic
  while serving a request is caught and answered with 500; the server thread is restarted if
  it ends. API threads never touch a process handle: commands go to the supervisor's main loop
  over a channel and wait at most 2 seconds for the answer.

- [ ] **Step 1: Failing tests:** `skip_names_the_item_at_from_block`;
  `play_now_skips_everything_before`; `play_now_refuses_other_stretch`;
  `stop_twice_is_already_stopped`; `reload_refuses_invalid_log`; `every_command_is_audited`
  (also refused ones); `stale_playhead_restarts_engines` (inject a 200 ms stall between
  choosing and appending); API tests over a real socket: `no_token_401`, `wrong_token_401`,
  `unknown_station_404`, `huge_body_413`, `bad_json_400`, `item_id_with_slash_400`,
  `status_has_now_and_next`, `server_survives_a_handler_panic`; process test
  `skip_is_heard_within_half_a_second`: POST a skip → the tap shows the next item's first
  block no later than 500 ms after the request, and every engine block still matches a
  reference render made with the same skip.
- [ ] **Step 2–4:** Fail, implement, pass. **Step 5:** Commit
  `aired-station: on-air commands and the control API`.

### Task 12: Live status and the status page

**Files:** Create `crates/aired-station/src/ws.rs`, `web/index.html`; modify `api.rs`,
`Cargo.toml` (`tungstenite`).

- `GET /api/v1/stations/{id}/events` upgrades to WebSocket (token as the `token` query
  parameter, since browsers cannot set headers there). The server sends the `Status` JSON
  four times a second, and at once when an alarm is raised or cleared. A client that does not
  read is dropped after 5 seconds; at most 8 WebSocket clients per station.
- The page is one self-contained HTML file (no external scripts, fonts or images), embedded
  with `include_str!`. It asks for the token once and keeps it in the browser. It shows, per
  station: on air now with a progress bar, the next three items, time to the next timed event,
  each output's level meters and source, both engines' state, active alarms in red at the
  top, and the last 20 what-aired rows. Buttons: Skip, Stop, Back to log, Reload today's log;
  each asks for a reason and for "are you sure" (Stop twice). It reconnects by itself.
- Wording on the page follows the spec's plain language: "on air", "next", "fallback audio",
  never "segment", "ring" or "block".

- [ ] **Step 1: Failing tests:** `ws_needs_token`; `ws_pushes_status_4_times_a_second`;
  `ws_pushes_at_once_on_alarm`; `slow_client_is_dropped`; `ninth_client_is_refused`;
  `page_is_self_contained` (the HTML has no `http://`, `https://` or `//` resource reference).
- [ ] **Step 2–4:** Fail, implement, pass. Open the page against a running test station and
  check each element by hand; put a screenshot path in the task report if a headless browser
  is already installed (do not install one).
- [ ] **Step 5:** Commit `aired-station: live status over WebSocket and the local status page`.

### Task 13: Proof run, write-up and the Windows package

**Files:** Create `crates/aired-bakeoff/src/cmd/station.rs`,
`docs/engine/results/rvc-125-station.md`; modify `aired-bakeoff/src/main.rs`,
`docs/bakeoff/README.md`, the spec (notes where this plan changed it).

`aired-bakeoff station-run --minutes 12 --backend null` starts `aired-station` with two
generated stations and, on a fixed timetable, does all of: kill and freeze each engine; kill
both; kill and freeze the output; **kill the supervisor (twice, once while an engine is also
down) and start it again**; skip; stop for 10 s and resume; play-now; drop a changed log for
the next stretch; drop an invalid log; overwrite a scheduled source file in place; run one
station's card 300 ppm fast (`--test-rate-ppm`); step the clock +2 s and −8 s through the test
clock file; play a silent file. It fails unless:

- every engine block that reached each main output matches a reference render made from the
  same published logs, skips and holds (`aired-render --checksums`, extended to read them);
- no fallback block lies outside both-engines-down time, the silence test, or 100 ms after an
  output fault or clock jump;
- every command was heard within 500 ms of its request;
- the what-aired file of each station equals the rows computed from the tap, and the supervisor
  being down left no hole in it;
- each expected alarm was raised and cleared, and no unexpected Critical alarm was raised;
- the 300 ppm station's playhead stayed within 20 ms of the clock after the first 2 minutes;
- station two is unaffected by station one's faults (no fallback block not its own).

- [ ] **Step 1:** Unit tests for the new checks in `analyze.rs`/`station.rs` (each fed a tiny
  hand-made tap and expectation, passing and failing cases).
- [ ] **Step 2:** Implement the scenario; run it in debug for 3 minutes until it passes.
- [ ] **Step 3:** Release run, 12 minutes, null backend, capped as the Global Constraints say.
  Then the full test suite. Record both.
- [ ] **Step 4:** Write `docs/engine/results/rvc-125-station.md` for Chris: what was promised
  and what the run showed, each Claude's call 1–15 with what happened to it and every ruling
  made during the build with its cost, known limits, open decisions, and what to run on
  Windows. Plain language; no figure without its run.
- [ ] **Step 5:** Cross-build the Windows programs (`cargo zigbuild`, as
  `docs/engine/building.md` says), package them with a `STEPS.txt` that starts a one-station
  `aired.json` on Chris's Realtek card, opens the status page, and runs `station-run` on the
  real card. Put the zip in `/var/lrn-system/dropbox/` (the one place outside the worktree
  this plan writes to) and name it in the write-up.
- [ ] **Step 6:** Commit `Station runtime proof run and write-up`.

## Left for Plan 4

MCP server and `aired` command line with the three access levels, on-air confirmation and
"no LLM can stop a station"; running as a Windows service / launchd / systemd unit, and what
restarts the supervisor; settings reload without a restart; the installer; several outputs
sharing an ASIO card; the 72-hour soak, power-cut and low-end PC tests; reading broadcast WAV
cue chunks and tag cue points.
