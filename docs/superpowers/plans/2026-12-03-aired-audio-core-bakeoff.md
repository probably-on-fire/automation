# Aired audio core and sound-card bake-off — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the part of the Aired playout engine that touches the sound card: the shared-memory
hand-off between engines and the output process, the output process itself, a sound-card layer
with both cpal and PortAudio behind one interface, stand-in engines, and a bake-off harness that
measures every card we can get, ending with the first bake-off run on Chris's workstation.

**Architecture:** Engines write 10 ms blocks of stereo audio into a shared-memory ring each (one
writer, any number of readers). One output process per output device reads block *k* from engine
A, else engine B, else the fallback source, else plays silence, and hands it to the card through
a `Backend` trait implemented by cpal, PortAudio and a test-only null backend. A harness
(`aired-bakeoff`) starts these processes, injects faults, applies load, and turns the output's
record of every block it played into loss figures and a report.

**Tech Stack:** Rust (edition 2024, stable, MSRV 1.85), cpal 0.18.2, PortAudio v19.7.0 (vendored,
built with the `cmake` crate, bound with `bindgen` 0.73), memmap2 0.9, rtrb 0.4, clap 4.6, serde
/ serde_json 1, windows 0.101 (Windows only), libc 0.2 / nix 0.32 (Unix only), tempfile 3,
gethostname 1.

**Spec:** `docs/superpowers/specs/2026-12-03-aired-design.md`. This plan implements the
"Sound-layer bake-off" and the output side of "Project 1 — the playout engine": Processes
(output process), Live audio and button delay (output side only), Stations, outputs and sound
cards, and the first bake-off run.

**Where this sits in project 1.** Project 1 is four plans, written one at a time because each
depends on what the one before it finds:

1. **This plan:** audio core and bake-off.
2. Engine: log format, library (scan, decode check, cue points, loudness, SQLite index),
   renderer (segues, timed events, back-timing, daylight saving), fallback player.
3. Station runtime: supervisor, several stations, control API, status page, audit log, what
   aired, live-mix process, MCP server and `aired` command-line tool, crash and power-cut resume,
   a feed sent to more than one card.
4. Install and proof: installers, service set-up chosen from the bake-off, the 72-hour soak,
   the low-end PC test, the "Done means" checklist.

## Global Constraints

- Language Rust; one Cargo workspace at the repository root; every crate builds on Windows 10/11
  x64, macOS (Apple silicon and Intel) and Ubuntu 22.04/24.04 x64, even though this plan only
  runs on Windows.
- The output process "reads no files, knows nothing about logs and does no networking." It maps
  its ring and control files once at start; it writes its tap and events files only from a
  non-audio thread.
- Block = 10 ms (`block_frames = sample_rate / 100`); program feed is stereo `f32`. Look-ahead
  "100 ms or less": stand-in engines render 10 blocks ahead by default.
- "cpal and PortAudio behind one small interface ... the winner on each operating system as the
  default and the other built in as a fallback."
- Sound systems to cover: "ASIO and WASAPI on Windows, Core Audio on Mac, ALSA, JACK and PipeWire
  on Linux."
- The licence is undecided (spec open question 2): add no GPL dependency; nothing from Steinberg's
  ASIO SDK is ever committed; ASIO is only built when `AIRED_ASIO_SDK` points at a local copy.
- Nothing runs on, or reads from, any LRN machine; no LRN audio or logs go in this repository.
- Station ids match `^[a-z0-9-]{1,32}$`.

## Review Focus

- **A card disappears mid-run** (USB unplugged, driver reset): the output keeps retrying, never
  exits, and comes back on clock. Test `device_lost_reopens_and_stays_on_clock` in Task 5.
- **A card that cannot do 48 kHz**: the output must report it and keep retrying, never play at
  the wrong speed. Test `unsupported_rate_keeps_retrying_and_reports` in Task 5.
- **A stale ring file from another version or block size**: that source is skipped, the others
  still play. Tests `open_with_different_geometry_fails` (Task 1) and
  `stale_ring_is_skipped_not_fatal` (Task 5).
- **The computer's clock stepped forwards or backwards between output restarts**: never go
  backwards, never stall. Tests `start_block_*` in Task 4.
- **Sound drivers asking for odd buffer sizes** (441, 1000, 1 frame): no sample dropped or
  repeated across block edges. Test `fill_handles_odd_chunk_sizes` in Task 4.

## Before you start

These change the PC, so confirm each with Chris before running it:

- Rust via rustup, stable, MSVC target (`x86_64-pc-windows-msvc`).
- Visual Studio 2022 is installed **without** its C++ compiler: add the "Desktop development with
  C++" workload (MSVC v143 and a Windows 10/11 SDK) in the Visual Studio Installer.
- LLVM (for `bindgen` and cpal's ASIO build): `winget install LLVM.LLVM`, then set
  `LIBCLANG_PATH=C:\Program Files\LLVM\bin`.
- CMake is already installed (`C:\Program Files\CMake\bin\cmake.exe`).
- ASIO (Task 11 only): Chris downloads Steinberg's ASIO SDK himself (it needs its licence
  accepted) to a folder outside the repository, e.g. `E:\sdk\asiosdk`, and sets `AIRED_ASIO_SDK`.

The repository is the private GitHub repository `aired-automation` (branch `main`), cloned on
the build machine. The design, this plan and the build prompt are already committed.

## Files

```
Cargo.toml                    workspace; members = ["crates/*"]; edition 2024
rust-toolchain.toml           channel = "stable"
.gitignore                    /target  /bakeoff-results/**/run-*
.gitmodules                   third_party/portaudio -> PortAudio v19.7.0
crates/aired-ring/            shared-memory rings and control blocks (lib)
  src/lib.rs                  re-exports, Geometry, Role, paths, wall_ns, RingError
  src/mapfile.rs              open-or-create a mapped file with the init handshake
  src/ring.rs                 RingWriter, RingReader, BlockSource
  src/control.rs              ControlBlock, PlayheadSnapshot, max_playhead
  tests/cross_process.rs
crates/aired-sound/           sound-card layer (lib)
  src/lib.rs                  Backend, OutputStream, DeviceInfo, StreamConfig, events, backend()
  src/null.rs                 NullBackend (always built; test-only behaviour switches)
  src/cpal_backend.rs         feature "cpal" (default)
  src/pa/mod.rs               feature "portaudio" (default)
  src/pa/sys.rs               bindgen output include
  build.rs                    builds third_party/portaudio with cmake when "portaudio" is on
crates/aired-output/          the output process
  src/lib.rs                  Source, select_block, checksum, Cursor, start_block, tap records
  src/main.rs                 arguments, open/reopen loop, callback, tap and event writers
crates/aired-testsource/      stand-in engine
  src/lib.rs                  Signal, render_block
  src/main.rs                 render-ahead loop
crates/aired-bakeoff/         harness
  src/lib.rs                  procs (spawn/locate binaries), faults, analyze, load, report
  src/main.rs                 subcommands
  tests/output_e2e.rs
  tests/failover_null.rs
scripts/probe-service-windows.ps1
scripts/probe-launchd-macos.sh
scripts/probe-systemd-linux.sh
docs/bakeoff/README.md        how to run the bake-off on any machine
docs/bakeoff/results/         one write-up per machine
```

Runtime files, all under `<runtime-dir>/<station>/`: `engine-a.ring`, `engine-b.ring`,
`fallback.ring`, `live.ring`, and per output `output-<name>.ctl`, `output-<name>.tap`,
`output-<name>.events.jsonl`.

---

### Task 1: Shared-memory rings and control blocks (`aired-ring`)

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `.gitignore`, `crates/aired-ring/**`
- Test: `crates/aired-ring/src/*.rs` (unit), `crates/aired-ring/tests/cross_process.rs`

**Interfaces:**
- Produces:
  - `pub struct Geometry { pub sample_rate: u32, pub channels: u16, pub block_frames: u32, pub slots: u32 }`
    with `Geometry::program(sample_rate: u32) -> Geometry` (channels 2, `block_frames =
    sample_rate / 100`, slots 64), `block_samples(&self) -> usize`, `block_ns(&self) -> u64`
    (always 10_000_000).
  - `pub enum Role { EngineA, EngineB, Fallback, Live }` with `file_stem()` →
    `engine-a | engine-b | fallback | live`.
  - `pub fn station_dir(runtime: &Path, station: &str) -> Result<PathBuf, RingError>` (validates
    the id), `ring_path(runtime, station, Role)`, `ctl_path(runtime, station, output: &str)`,
    `tap_path(...)`, `events_path(...)` (same validation).
  - `pub fn wall_ns() -> u64` (ns since the Unix epoch).
  - `pub enum RingError { Io(std::io::Error), BadStationId(String), BadMagic, VersionMismatch { found: u32 }, GeometryMismatch { expected: Geometry, found: Geometry }, SizeMismatch { expected: u64, found: u64 } }`
  - `pub trait BlockSource { fn read_block(&self, index: u64, out: &mut [f32]) -> bool; }`
  - `RingWriter::open(path: &Path, g: Geometry) -> Result<RingWriter, RingError>`,
    `write_block(&mut self, index: u64, samples: &[f32])` (panics if `samples.len() !=
    g.block_samples()`), `heartbeat(&self)`.
  - `RingReader::open(path: &Path, g: Geometry) -> Result<RingReader, RingError>`, implements
    `BlockSource`.
  - `pub struct PlayheadSnapshot { pub playhead_block: u64, pub playhead_wall_ns: u64 }`
  - `ControlBlock::open(path: &Path) -> Result<ControlBlock, RingError>`,
    `publish(&self, playhead_block: u64, playhead_wall_ns: u64)`,
    `snapshot(&self) -> Option<PlayheadSnapshot>` (None until first publish),
    `set_pid(&self, pid: u32)`, `heartbeat(&self)`.
  - `pub struct PlayheadWatcher` with `PlayheadWatcher::new(runtime: &Path, station: &str)` and
    `max_playhead(&mut self) -> Option<PlayheadSnapshot>` (highest `playhead_block` over all
    `output-*.ctl`; re-lists the directory at most every 500 ms and keeps mappings open).

**Layouts (little-endian; every atomic naturally aligned):**

Ring file: header 64 bytes, then `slots` slots.
```
0  u64 magic (atomic): 0 new, 1 initialising, b"AIREDRNG" ready
8  u32 version = 1        12 u32 sample_rate      16 u16 channels, u16 0
20 u32 block_frames       24 u32 slots            28 u32 writer_pid
32 u64 writer_heartbeat_ms (atomic)               40..64 zero
slot: u64 stamp (atomic), u64 0, then block_samples × u32 sample bits (atomic);
      slot size rounded up to a multiple of 64 bytes
```
Control file: 64 bytes.
```
0 u64 magic (atomic) b"AIREDCTL"   8 u32 version = 1   12 u32 pid
16 u64 seq (atomic)   24 u64 playhead_block (atomic)   32 u64 playhead_wall_ns (atomic)
40 u64 heartbeat_ms (atomic)   48..64 zero
```

**Algorithms the tests do not fully pin:**
- *Open-or-create (both files, both sides):* create the station directory and file if missing
  without truncating; if length is 0 set it to the computed size; if length is non-zero and
  different, return `SizeMismatch`. Map it. `magic.compare_exchange(0, 1)`: the winner writes the
  fields then stores the magic with `Release`; others poll every 1 ms until the magic is ready,
  and if it is still 1 after 1 s, initialise it themselves. Then check version and geometry.
- *Slot write (single writer):* `stamp.store(0, Relaxed)`; `fence(Release)`; store each sample's
  bits `Relaxed`; `stamp.store(index + 1, Release)`. Slot = `index % slots`.
- *Slot read:* `s1 = stamp.load(Acquire)`; if `s1 != index + 1` return false; load samples
  `Relaxed`; `fence(Acquire)`; return `stamp.load(Relaxed) == s1`.
- `RingWriter::open` sets every stamp to 0 and stores its pid. `ControlBlock::publish` uses the
  same pattern on `seq` (odd while writing, even when done; `seq == 0` means never published).
- Never delete or truncate a mapped file (Windows refuses while another process maps it).

- [ ] **Step 1: Create the workspace and commit it**

Workspace `Cargo.toml` with `resolver = "3"`, `[workspace.package] edition = "2024"`,
`rust-version = "1.85"`, and `[workspace.dependencies]` pinning every crate version listed in
Tech Stack. The design and this plan are already committed. Commit the workspace files:
`git commit -m "Aired: Cargo workspace"`.

- [ ] **Step 2: Write the failing tests**

```rust
// src/ring.rs tests
#[test] fn written_block_reads_back_exactly()        // write index 7, read 7 → true, samples equal bit-for-bit
#[test] fn wrong_index_misses()                      // write 7, read 8 → false; read 7+64 → false
#[test] fn overwritten_slot_misses_old_index()       // write 7 then 71 (same slot) → read 7 false, read 71 true
#[test] fn half_written_slot_misses()                // stamp 0 after writer open → read anything false
#[test] fn writer_reopen_clears_stamps()             // write 7, reopen writer → read 7 false
#[test] fn open_with_different_geometry_fails()      // writer 48 kHz, reader 44.1 kHz → Err(SizeMismatch | GeometryMismatch)
#[test] fn bad_station_id_rejected()                 // "WWKZ FM" → Err(BadStationId)
// src/control.rs tests
#[test] fn snapshot_none_until_published()
#[test] fn publish_then_snapshot_roundtrip()         // (123, 456) → Some({123, 456})
#[test] fn watcher_returns_highest_playhead()        // two ctl files at 100 and 140 → 140
// tests/cross_process.rs
#[test] fn concurrent_writer_and_two_readers_never_see_torn_blocks()
// re-executes the test binary as a writer child (env AIRED_RING_CHILD=1) that writes blocks
// 0..20_000 as fast as it can into "<tmp>/run dir with spaces/s1/engine-a.ring"; two reader
// threads in the parent read random recent indexes; every successful read must equal
// test_pattern(index) bit for bit; at least 1_000 reads must succeed.
```

- [ ] **Step 3: Run and see them fail.** `cargo test -p aired-ring` → compile errors (types missing).
- [ ] **Step 4: Implement** `mapfile.rs`, `ring.rs`, `control.rs`, `lib.rs` as specified above
  (memmap2 `MmapMut`; atomics via `AtomicU64::from_ptr` / `AtomicU32::from_ptr` on the mapping).
- [ ] **Step 5: Run.** `cargo test -p aired-ring` → all pass.
- [ ] **Step 6: Commit.** `git commit -m "aired-ring: shared-memory rings and control blocks"`

### Task 2: Sound-card interface and null backend (`aired-sound`)

**Files:**
- Create: `crates/aired-sound/Cargo.toml`, `src/lib.rs`, `src/null.rs`
- Test: unit tests in `src/null.rs`

**Interfaces:**
- Produces:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)] pub enum BackendKind { Cpal, PortAudio, Null }`
    (`FromStr`: `cpal | portaudio | null`).
  - `pub struct DeviceInfo { pub backend: BackendKind, pub host_api: String, pub name: String, pub id: String, pub max_output_channels: u16, pub default_sample_rate: u32, pub supports_44k1: bool, pub supports_48k: bool }` (Serialize).
  - `pub struct StreamConfig { pub sample_rate: u32, pub channels: u16, pub period_frames: u32, pub exclusive: bool }`
  - `pub enum SoundError { NotCompiled(BackendKind), NoSuchDevice(String), UnsupportedConfig(String), Backend(String) }`
  - `pub enum StreamEvent { DeviceLost(String), Error(String) }`
  - `pub type RenderFn = Box<dyn FnMut(&mut [f32]) + Send + 'static>;` — interleaved, `channels` wide.
  - `pub type EventFn = Box<dyn FnMut(StreamEvent) + Send + 'static>;`
  - `pub trait Backend { fn kind(&self) -> BackendKind; fn devices(&self) -> Result<Vec<DeviceInfo>, SoundError>; fn open_output(&self, device_id: &str, cfg: &StreamConfig, render: RenderFn, events: EventFn, xruns: Arc<AtomicU64>) -> Result<Box<dyn OutputStream>, SoundError>; }`
    — `xruns` is incremented from the audio thread whenever the backend reports an underrun.
  - `pub trait OutputStream { fn start(&mut self) -> Result<(), SoundError>; fn stop(&mut self); fn latency_ms(&self) -> Option<f64>; }`
    (no `Send` bound: cpal streams must stay on the thread that opened them).
  - `pub fn backend(kind: BackendKind, null: NullOptions) -> Result<Box<dyn Backend>, SoundError>`
  - `pub fn find_device(devs: &[DeviceInfo], host_api: Option<&str>, name: &str) -> Option<DeviceInfo>`
    — first device whose host API equals `host_api` (case-insensitive, if given) and whose name
    contains `name` (case-insensitive).
  - `#[derive(Clone, Default)] pub struct NullOptions { pub rates: Vec<u32>, pub chunks: Vec<u32>, pub lose_device_after_ms: Option<u64>, pub lose_device_for_ms: u64 }`
    — empty `rates` means `[44100, 48000]`; empty `chunks` means `[period_frames]`, otherwise the
    callback sizes cycle through `chunks`; `lose_device_for_ms` defaults to 1000.

The null backend lists one device (`host_api "null"`, name `"Null Output"`, id `"null:0"`, 8
channels). Its stream runs a thread that calls `render` in real time: it keeps the total frames
rendered equal to `elapsed × sample_rate`, sleeping between calls. When `lose_device_after_ms`
elapses it sends `DeviceLost`, stops calling `render`, and refuses `open_output` with
`Backend("device gone")` until `lose_device_for_ms` more has passed.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn null_renders_in_real_time()        // 48 kHz, 1 s → frames rendered within 48_000 ± 2_400
#[test] fn null_cycles_chunk_sizes()          // chunks [1, 479, 481, 1000] → first four calls have exactly those frame counts
#[test] fn null_rejects_unsupported_rate()    // rates [44100], open at 48000 → Err(UnsupportedConfig)
#[test] fn null_device_loss_then_return()     // lose after 200 ms for 300 ms → DeviceLost seen; open fails at 250 ms; succeeds at 600 ms
#[test] fn find_device_matches_case_insensitively()
// devices: {host "MME", "Speakers (Realtek(R) Audio)"}, {host "WASAPI", "Speakers (Realtek(R) Audio)"}
// find_device(devs, Some("wasapi"), "realtek") → the WASAPI one; find_device(devs, None, "REALTEK") → the MME one (first);
// find_device(devs, Some("ASIO"), "realtek") → None
```

- [ ] **Step 2: Run and see them fail.** `cargo test -p aired-sound` → compile errors.
- [ ] **Step 3: Implement** `lib.rs` and `null.rs`. `backend()` returns `NotCompiled` for cpal
  and PortAudio until Tasks 7 and 8.
- [ ] **Step 4: Run.** `cargo test -p aired-sound` → pass.
- [ ] **Step 5: Commit.** `git commit -m "aired-sound: backend interface and null backend"`

### Task 3: Stand-in engine (`aired-testsource`)

**Files:**
- Create: `crates/aired-testsource/Cargo.toml`, `src/lib.rs`, `src/main.rs`
- Test: unit tests in `src/lib.rs`

**Interfaces:**
- Consumes: `aired_ring::{Geometry, Role, RingWriter, PlayheadWatcher, ring_path}`.
- Produces:
  - `pub enum Signal { Program, Fallback, LiveTone, Silence }` (`FromStr`:
    `program | fallback | live-tone | silence`).
  - `pub fn render_block(signal: Signal, index: u64, g: Geometry, out: &mut [f32])`
    Program: left 440 Hz, right 660 Hz, amplitude 0.25. Fallback: 330 Hz both, 0.25. LiveTone:
    1000 Hz both, 0.05. Silence: zeros. Phase is exact: for absolute sample `n = index ×
    block_frames + i`, `phase = 2π × ((n × hz) mod sample_rate) / sample_rate`, computed in
    `u128` then `f64`, so every process produces the same bits for the same block.
  - Binary: `aired-testsource --runtime-dir <path> --station <id> --role <a|b|fallback|live> --signal <..> [--sample-rate 48000] [--lookahead-blocks 10]`.
    Loop: heartbeat; read `max_playhead()`; render every block from
    `max(playhead, next_unrendered)` up to `playhead + lookahead_blocks` (exclusive); sleep 2 ms.
    Before any output has published, render nothing.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn same_block_same_bits()                 // render(Program, 1_234_567) twice → identical bits
#[test] fn blocks_are_phase_continuous()          // last sample of block k and first of k+1 match sin at n and n+1 (|err| < 1e-6)
#[test] fn left_and_right_differ()                // Program: L != R somewhere in the block
#[test] fn silence_is_zero()
#[test] fn huge_index_still_exact()               // index 179_000_000_000 (≈ now / 10 ms): sample equals reference computed independently with the integer phase formula
```

- [ ] **Step 2: Run and see them fail.** `cargo test -p aired-testsource` → compile errors.
- [ ] **Step 3: Implement** `render_block` and the binary loop.
- [ ] **Step 4: Run.** `cargo test -p aired-testsource` → pass.
- [ ] **Step 5: Commit.** `git commit -m "aired-testsource: deterministic stand-in engine"`

### Task 4: Output core logic (`aired-output` library)

**Files:**
- Create: `crates/aired-output/Cargo.toml`, `src/lib.rs`
- Test: unit tests in `src/lib.rs`

**Interfaces:**
- Consumes: `aired_ring::{BlockSource, Geometry, PlayheadSnapshot}`.
- Produces:
  - `#[repr(u8)] pub enum Source { EngineA = 1, EngineB = 2, Fallback = 3, Silence = 4 }`
  - `pub fn select_block(index: u64, a: Option<&dyn BlockSource>, b: Option<&dyn BlockSource>, fallback: Option<&dyn BlockSource>, live: Option<&dyn BlockSource>, out: &mut [f32], scratch: &mut [f32]) -> Source`
    — fixed order A, B, fallback, else zeros; then, if `live` has block `index`, add it sample by
    sample; then clamp every sample to [-1.0, 1.0]. No allocation.
  - `pub fn checksum(samples: &[f32]) -> u64` — FNV-1a 64 over each sample's `to_bits()` as
    little-endian bytes.
  - `pub struct TapRecord { pub block_index: u64, pub source: Source, pub checksum: u64, pub wall_ns: u64 }`
    with `to_bytes(&self) -> [u8; 32]` (index, source as u8 + 7 zero bytes, checksum, wall_ns)
    and `pub fn read_taps(bytes: &[u8]) -> Vec<TapRecord>` (ignores a trailing partial record).
  - `pub fn start_block(prev: Option<PlayheadSnapshot>, now_ns: u64, block_ns: u64) -> u64`
    — none: `now_ns / block_ns`; some: `prev.playhead_block + now_ns.saturating_sub(prev.playhead_wall_ns) / block_ns`.
  - `pub struct Cursor` with `Cursor::new(first_block: u64, g: Geometry, device_channels: u16, first_channel: u16) -> Cursor`
    (panics unless `first_channel + 2 <= device_channels`),
    `fill(&mut self, out: &mut [f32], next: &mut dyn FnMut(u64, &mut [f32]))` — fills the device
    buffer frame by frame from the current block, calling `next(index, block)` each time it needs
    a new block; writes left/right to `first_channel`/`first_channel + 1` and zero to every other
    channel; no allocation after `new`. `next_unfetched(&self) -> u64` = index the next `next`
    call will ask for.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn prefers_engine_a()                      // A and B both have k → EngineA
#[test] fn falls_to_b_then_fallback_then_silence() // A miss → EngineB; A,B miss → Fallback; all miss → Silence and out all 0.0
#[test] fn live_is_added_and_clamped()             // A = 0.9, live = 0.3 → 1.0; A = -0.2, live = 0.3 → 0.1 (± 1e-7)
#[test] fn checksum_known_value()                  // checksum(&[]) == 0xcbf29ce484222325; checksum(&[0.0]) == FNV-1a of [0,0,0,0]
#[test] fn tap_roundtrip_and_partial_tail()        // 3 records + 5 stray bytes → 3 records back, equal
#[test] fn start_block_first_start_uses_wall_clock()     // None, now 1_000_000_000_000 → 100_000
#[test] fn start_block_skips_the_gap()             // prev {500, 1_000_000_000}, now 1_000_000_000 + 350_000_000 → 535
#[test] fn start_block_clock_stepped_back_never_rewinds() // now < prev.playhead_wall_ns → prev.playhead_block
#[test] fn start_block_clock_jumped_an_hour()      // +3_600 s → prev.playhead_block + 360_000
#[test] fn fill_handles_odd_chunk_sizes()          // block source = render_block(Program); fill chunks [1, 479, 481, 1000, 441] into a 4-channel buffer at first_channel 2: concatenated channels 2/3 equal the concatenated blocks exactly, channels 0/1 all zero, next() called with consecutive indexes
#[test] fn next_unfetched_advances_per_block()
```

- [ ] **Step 2: Run and see them fail.** `cargo test -p aired-output --lib` → compile errors.
- [ ] **Step 3: Implement** everything in `src/lib.rs`.
- [ ] **Step 4: Run.** `cargo test -p aired-output --lib` → pass.
- [ ] **Step 5: Commit.** `git commit -m "aired-output: block selection, cursor and start rule"`

### Task 5: The output process (`aired-output` binary)

**Files:**
- Create: `crates/aired-output/src/main.rs`, `crates/aired-bakeoff/Cargo.toml`,
  `crates/aired-bakeoff/src/lib.rs` (module `procs` only), `crates/aired-bakeoff/tests/output_e2e.rs`

**Interfaces:**
- Consumes: Tasks 1, 2, 4.
- Produces:
  - Binary `aired-output --runtime-dir <path> --station <id> --name <output-name> --backend <cpal|portaudio|null> [--backend-fallback <kind>] [--host-api <name>] --device <name-substring> [--first-channel 1] [--sample-rate 48000] [--period-frames 256] [--exclusive] [--null-rates 44100,48000] [--null-chunks 1,479] [--null-lose-device-after-ms N] [--null-lose-device-for-ms N]`.
    `--first-channel` is 1-based; the device is opened with `max(2, first_channel + 1)` channels.
    Exit code 2 for bad arguments; otherwise runs until Ctrl-C / SIGTERM (exit 0). It never exits
    because of a device problem.
  - Events file lines (JSON): `{"wall_ns": u64, "kind": "opened" | "open_failed" | "device_lost" | "xruns" | "backend_fallback" | "source_unavailable" | "tap_overflow" | "stopped", "detail": string}`.
  - `aired_bakeoff::procs`: `bin_dir() -> PathBuf` (the directory of the current executable, or
    `AIRED_BIN_DIR` if set), `spawn(bin: &str, args: &[String]) -> std::io::Result<Child>`,
    `read_events(path) -> Vec<serde_json::Value>`, `wait_for(pred, timeout) -> bool`.

**Behaviour to implement:**
- Start: validate arguments; raise priority (Windows `SetPriorityClass(HIGH_PRIORITY_CLASS)`;
  Unix `setpriority(PRIO_PROCESS, 0, -10)`, ignoring permission errors); open the control block;
  open the four rings with `RingReader::open` — a ring that fails gets one `source_unavailable`
  event and is treated as absent for the life of the process.
- Open loop on the main thread: find the device, open, start. On failure log `open_failed` and
  retry every 1 s. After 3 consecutive failures, if `--backend-fallback` is given, switch backend
  (log `backend_fallback`) and keep alternating every 3 failures.
- Each open creates a fresh `Cursor` at `start_block(control.snapshot(), wall_ns(), 10 ms)`.
- Audio callback (no allocation, no locks, no I/O): `cursor.fill`, where each new block runs
  `select_block`, computes `checksum`, pushes a `TapRecord` into an `rtrb` producer (capacity
  8192; if full, bump an overflow counter), then publishes `control.publish(next_unfetched, wall_ns())`.
- Main thread every 50 ms: drain the tap queue to the tap file (append, flush); turn changes in
  the xrun and overflow counters into events; heartbeat the control block; on `DeviceLost` drop
  the stream and go back to the open loop.

- [ ] **Step 1: Write the failing end-to-end tests** (`crates/aired-bakeoff/tests/output_e2e.rs`;
  each starts testsources A and B with `--signal program` plus the output on the null backend in
  a fresh temp runtime dir, and stops all children at the end)

```rust
#[test] fn plays_program_continuously()             // 5 s: tap indexes consecutive, ≥ 450 records, all EngineA, every checksum == checksum(render_block(Program, index))
#[test] fn device_lost_reopens_and_stays_on_clock()  // --null-lose-device-after-ms 2000 --null-lose-device-for-ms 1500, run 6 s: events has device_lost then a later opened; after the gap, indexes resume on the wall clock (first index after gap − last before in 150..=300, matching the outage); process still running
#[test] fn unsupported_rate_keeps_retrying_and_reports() // --null-rates 44100 at 48000: within 4 s ≥ 3 open_failed events mentioning "unsupported"; process still running; tap empty
#[test] fn stale_ring_is_skipped_not_fatal()         // pre-create engine-a.ring with 44.1 kHz geometry: one source_unavailable event; tap all EngineB with correct checksums
#[test] fn bad_arguments_exit_2()                    // --station "Bad Id" → exit code 2
```

- [ ] **Step 2: Build and run; see them fail.** `cargo build --workspace` then
  `cargo test -p aired-bakeoff --test output_e2e` → fail (no output binary behaviour yet).
- [ ] **Step 3: Implement** `main.rs` and `procs`.
- [ ] **Step 4: Run.** `cargo build --workspace && cargo test -p aired-bakeoff --test output_e2e` → pass.
- [ ] **Step 5: Commit.** `git commit -m "aired-output: output process with reopen loop, tap and events"`

### Task 6: Fault injection and the failover test (`aired-bakeoff`)

**Files:**
- Modify: `crates/aired-bakeoff/src/lib.rs` (add modules `faults`, `analyze`)
- Create: `crates/aired-bakeoff/src/main.rs` (subcommand `failover`), `crates/aired-bakeoff/tests/failover_null.rs`

**Interfaces:**
- Consumes: Tasks 3–5 binaries; `aired_output::{read_taps, TapRecord, Source, checksum}`;
  `aired_testsource::{render_block, Signal}`.
- Produces:
  - `faults::{kill(child: &mut Child), freeze(pid: u32), thaw(pid: u32)}` — Windows: enumerate
    the process's threads with ToolHelp (`CreateToolhelp32Snapshot`) and
    `SuspendThread`/`ResumeThread` each; Unix: `SIGSTOP`/`SIGCONT`.
  - `#[derive(Serialize)] pub enum FaultKind { KillA, KillB, KillBoth, FreezeA, FreezeB, FreezeOutput, KillOutput, KillFallback }`
  - `pub struct FaultEvent { pub kind: FaultKind, pub wall_ns: u64 }`
  - `#[derive(Serialize)] pub struct LossReport { pub kind: FaultKind, pub wall_ns: u64, pub lost_blocks: u64, pub fallback_blocks: u64, pub mismatched_blocks: u64 }`
  - `pub fn analyze(taps: &[TapRecord], faults: &[FaultEvent], expected: &dyn Fn(u64) -> u64) -> (Vec<LossReport>, u64 /* unattributed lost + fallback blocks */)`
    — a lost block is a missing index between consecutive tap records, or a `Silence` record; a
    fallback block is a `Fallback` record (the station stayed on air, but not with its program);
    a mismatched block is an `EngineA`/`EngineB` record whose checksum differs from
    `expected(index)`. Each one belongs to the latest fault at or before the wall time of the
    record that reveals it, if within 10 s; otherwise it is unattributed. Anything before the
    first record is not counted.
  - Subcommand `aired-bakeoff failover --backend <kind> [--host-api ..] --device <name> [--period-frames 256] [--exclusive] [--minutes 12] [--interval-s 30] [--results-dir bakeoff-results/<hostname>]`.
    Acts as the watchdog: starts A, B (`program`), fallback (`fallback`) and the output; polls
    every 20 ms and restarts any child that exited, 100 ms after noticing. Every `interval-s` it
    injects the next fault in the order of `FaultKind` (freeze A/B for 3 s, the output for
    300 ms), cycling. At the end it writes `failover-<backend>-<host-api>-<timestamp>.json` with
    the device, settings, every `LossReport`, totals per kind, unattributed blocks, and event
    counts.

- [ ] **Step 1: Write the failing tests**

```rust
// unit, src/analyze.rs
#[test] fn gap_after_kill_output_is_attributed()   // records 0..10, 13..20; fault KillOutput at the wall time of record 9 → lost 2 attributed to KillOutput
#[test] fn silence_counts_as_lost_fallback_counted_apart() // 2 Silence + 3 Fallback records → lost 2, fallback 3
#[test] fn checksum_mismatch_counted_separately()
#[test] fn loss_without_recent_fault_is_unattributed() // fault 11 s before → unattributed
// unit, src/faults.rs
#[test] fn freeze_and_thaw_a_child()               // child prints a counter every 10 ms; frozen 300 ms → no output during freeze; resumes after thaw
// tests/failover_null.rs  (≈ 50 s)
#[test] fn engine_faults_lose_nothing_on_null_backend()
// failover --backend null --minutes 0.75 --interval-s 5 (≥ 8 faults, one of each kind):
// KillA, KillB, FreezeA, FreezeB, KillFallback → 0 lost, 0 fallback, 0 mismatched;
// KillBoth → 0 lost (the fallback covers the restart), fallback ≤ 50, 0 mismatched;
// FreezeOutput and KillOutput → lost ≤ 100 blocks each (1 s), 0 mismatched; unattributed == 0
```

- [ ] **Step 2: Run and see them fail.** `cargo build --workspace && cargo test -p aired-bakeoff` → fail.
- [ ] **Step 3: Implement** `faults`, `analyze`, and the `failover` subcommand.
- [ ] **Step 4: Run.** `cargo build --workspace && cargo test -p aired-bakeoff` → pass.
- [ ] **Step 5: Commit.** `git commit -m "aired-bakeoff: fault injection and failover analysis"`

### Task 7: cpal backend

**Files:**
- Create: `crates/aired-sound/src/cpal_backend.rs`
- Modify: `crates/aired-sound/Cargo.toml` (feature `cpal` default; cpal features `jack` and
  `pipewire` enabled on Linux only), `src/lib.rs` (wire into `backend()`)

**Interfaces:**
- Produces: `CpalBackend` implementing `Backend`. `host_api` is cpal's host name (`"WASAPI"`,
  `"ASIO"`, `"CoreAudio"`, `"ALSA"`, `"JACK"`, `"PipeWire"`); `devices()` covers every available
  host; device `id` is `"<host>:<device name>"`. `open_output` builds an `f32` output stream with
  `BufferSize::Fixed(period_frames)` (falls back to `Default` if the host refuses, and says so in
  `latency_ms`/events). `exclusive` → `UnsupportedConfig` unless the host supports it. The cpal
  error callback maps device-not-available errors to `StreamEvent::DeviceLost`, everything else
  to `Error`.

- [ ] **Step 1: Write the failing tests** (`#[ignore]`: they need a real sound device)

```rust
#[test] #[ignore] fn cpal_lists_at_least_one_output()   // devices() non-empty, each with max_output_channels ≥ 1
#[test] #[ignore] fn cpal_plays_one_second_of_silence() // open default device at its default rate, start, sleep 1 s: render called, frames ≥ 0.9 × rate
```

- [ ] **Step 2: Run and see them fail.** `cargo test -p aired-sound -- --ignored` → fail (`NotCompiled`).
- [ ] **Step 3: Implement** `CpalBackend`.
- [ ] **Step 4: Run.** `cargo test -p aired-sound -- --ignored` → pass on this PC; then
  `aired-output --backend cpal --host-api WASAPI --device Realtek ...` with two testsources plays
  an audible 440/660 Hz tone (Chris listens).
- [ ] **Step 5: Commit.** `git commit -m "aired-sound: cpal backend"`

### Task 8: PortAudio backend

**Files:**
- Create: `third_party/portaudio` (git submodule of `https://github.com/PortAudio/portaudio`,
  checked out at tag `v19.7.0`), `crates/aired-sound/build.rs`, `src/pa/mod.rs`, `src/pa/sys.rs`
- Modify: `crates/aired-sound/Cargo.toml` (feature `portaudio` default; build-deps `cmake`,
  `bindgen`), `src/lib.rs`

**Interfaces:**
- Produces: `PortAudioBackend` implementing `Backend`. `host_api` is PortAudio's host API name
  (`"Windows WASAPI"`, `"ASIO"`, `"Windows WDM-KS"`, `"MME"`, `"Windows DirectSound"`,
  `"Core Audio"`, `"ALSA"`, `"JACK Audio Connection Kit"`); device `id` is the PortAudio device
  index as a string, which is only valid for this process. `exclusive = true` on WASAPI passes a
  `PaWasapiStreamInfo` with `paWinWasapiExclusive`; on any other host API it is
  `UnsupportedConfig`. `supports_44k1` / `supports_48k` come from `Pa_IsFormatSupported`.
  Underruns: the callback increments `xruns` when `statusFlags` has `paOutputUnderflow`.
  `Pa_Initialize` once per process; `Pa_Terminate` when the backend is dropped.
- `build.rs` (only with the feature): build PortAudio as a static library with
  `cmake::Config` (`PA_BUILD_SHARED=OFF`, `PA_USE_ASIO=OFF` unless Task 11), link it plus the OS
  libraries it needs (Windows: `winmm ole32 uuid setupapi`; macOS: `CoreAudio AudioToolbox
  AudioUnit CoreFoundation CoreServices` frameworks; Linux: `asound` and `jack` if found), and
  generate `sys.rs` with `bindgen` from `portaudio.h` plus, on Windows, `pa_win_wasapi.h`
  (allowlist `Pa.*`, `PaWasapi.*`, `pa.*`).

- [ ] **Step 1: Write the failing tests** (`#[ignore]`, need a real device)

```rust
#[test] #[ignore] fn portaudio_lists_host_apis_and_devices() // at least "MME" and "Windows WASAPI" present on this PC
#[test] #[ignore] fn portaudio_plays_one_second_of_silence()
#[test] #[ignore] fn portaudio_wasapi_exclusive_opens_or_says_why() // Ok, or Err(UnsupportedConfig | Backend) with a message — never a panic
```

- [ ] **Step 2: Run and see them fail.** `git submodule update --init` then
  `cargo test -p aired-sound -- --ignored` → fail.
- [ ] **Step 3: Implement** `build.rs` and `PortAudioBackend`.
- [ ] **Step 4: Run.** `cargo test -p aired-sound -- --ignored` → pass; `cargo build --workspace
  --release` succeeds; the same audible check as Task 7 with `--backend portaudio`.
- [ ] **Step 5: Commit.** `git commit -m "aired-sound: PortAudio backend (vendored v19.7.0)"`

### Task 9: Bake-off measurements and report

**Files:**
- Modify: `crates/aired-bakeoff/src/lib.rs` (modules `load`, `report`), `src/main.rs`

**Interfaces:**
- Consumes: everything above.
- Produces subcommands (all take `--results-dir`, default `bakeoff-results/<hostname>`, and
  write one JSON file each, named `<subcommand>-<backend>-<host-api>-<timestamp>.json`):
  - `devices` — every device from every compiled backend (`DeviceInfo` list).
  - `open-time --backend .. --device .. [--runs 10]` — per run: spawn time → first tap record's
    wall time (ms); report min/median/max.
  - `dropouts --backend .. --device .. [--periods 64,128,256,512,1024] [--seconds 120] [--load none,cpu,disk,both]`
    — per period × load: xrun count, lost blocks from the tap, and the stream's `latency_ms`
    (from the `opened` event detail). `load::cpu()` runs one busy thread per logical CPU;
    `load::disk()` rewrites and reads back a 1 GB temp file with flushes, in a loop.
  - `channels --backend .. --device .. [--no-prompt]` — the program tone on each stereo pair in
    turn for 3 s, asking "Did you hear the tone on outputs N–N+1? [y/n]"; records open success and
    the answer.
  - `shared-card --backend .. --device ..` — two stations (`s1` on outputs 1–2, `s2` on 3–4, or
    both on 1–2 if the card has 2 channels) on the same device for 60 s; records whether the
    second open succeeded and both stations' xruns and lost blocks.
  - `unplug --backend .. --device ..` — prompts to unplug, then replug; records seconds from
    `device_lost` to the first tap record after reopening.
  - `probe --backend .. --device .. --out <file>` — 20 s run with A, B and output; writes whether
    it opened, first-audio ms, xruns and lost blocks. Used by the background-context scripts.
  - `report` — reads every JSON in the results dir and writes `summary.md`: one table per test,
    one row per backend × host API × device.

- [ ] **Step 1: Write the failing tests** (null backend, short durations)

```rust
#[test] fn dropouts_on_null_reports_zero_xruns()    // --periods 256 --seconds 3 --load none → JSON has one row, xruns 0, lost 0
#[test] fn shared_card_on_null_reports_both_opened()
#[test] fn report_builds_summary_from_results()     // fixture JSONs → summary.md contains a "dropouts" table with their rows
#[test] fn cpu_load_starts_and_stops()              // load::cpu() handle dropped → threads joined within 1 s
```

- [ ] **Step 2: Run and see them fail.** `cargo build --workspace && cargo test -p aired-bakeoff` → fail.
- [ ] **Step 3: Implement** the subcommands, `load` and `report`.
- [ ] **Step 4: Run.** `cargo build --workspace && cargo test -p aired-bakeoff` → pass.
- [ ] **Step 5: Commit.** `git commit -m "aired-bakeoff: measurements and summary report"`

### Task 10: Background-context probes and the bake-off guide

**Files:**
- Create: `scripts/probe-service-windows.ps1`, `scripts/probe-launchd-macos.sh`,
  `scripts/probe-systemd-linux.sh`, `docs/bakeoff/README.md`

**Interfaces:**
- Each script takes the backend, host API and device, runs `aired-bakeoff probe` in that
  system's background context, waits for it, copies the result JSON into the results dir as
  `probe-background-<backend>-<host-api>-<timestamp>.json`, and removes everything it created:
  - Windows (run as administrator): a one-off scheduled task running as `SYSTEM` (service
    session 0), created with `Register-ScheduledTask`, started, polled, then unregistered.
  - macOS (run with sudo): a temporary LaunchDaemon plist in `/Library/LaunchDaemons`,
    bootstrapped with `launchctl bootstrap system`, then booted out and deleted.
  - Linux (run with sudo): `systemd-run --wait --collect` as a system unit.
- `README.md`: what to install on each OS, how to build (`cargo build --release --workspace`,
  with and without ASIO), the order of runs for one machine (devices → channels → open-time →
  dropouts → shared-card → failover → probe in foreground and background → unplug for USB cards →
  report), and what to send back (the results folder).

- [ ] **Step 1: Run the Windows script against the null backend** (as administrator):
  `scripts\probe-service-windows.ps1 -Backend null -Device Null` → a result JSON appears with
  `"opened": true`, and `Get-ScheduledTask` shows no leftover task.
- [ ] **Step 2: Write the macOS and Linux scripts and the README.** They are checked on those
  machines in later runs; note that in the README.
- [ ] **Step 3: Commit.** `git commit -m "Bake-off: background probes and run guide"`

### Task 11: ASIO builds (needs Chris's copy of the ASIO SDK)

**Files:**
- Modify: `crates/aired-sound/Cargo.toml` (feature `asio`), `build.rs`, `src/cpal_backend.rs`,
  `src/pa/mod.rs`, `docs/bakeoff/README.md`

**Interfaces:**
- Feature `asio` (Windows only, off by default). When on, `build.rs` fails with a clear message
  unless `AIRED_ASIO_SDK` points at an SDK folder; it sets `CPAL_ASIO_DIR` for cpal's `asio`
  feature and configures PortAudio with `PA_USE_ASIO=ON` and the SDK path. The SDK is never
  copied into the repository (add `asiosdk*/` to `.gitignore` as a guard).

- [ ] **Step 1:** `cargo build --release --workspace --features aired-sound/asio` with
  `AIRED_ASIO_SDK` unset → fails with the message naming the variable.
- [ ] **Step 2:** With it set → builds; `aired-bakeoff devices` lists a `"ASIO"` host with
  "Realtek ASIO" under both backends.
- [ ] **Step 3:** The Task 7 audible check through Realtek ASIO on both backends.
- [ ] **Step 4: Commit.** `git commit -m "aired-sound: optional ASIO for cpal and PortAudio"`

### Task 12: First bake-off run on Chris's workstation

**Files:**
- Create: `docs/bakeoff/results/<hostname>.md` (results JSON stays out of git under
  `bakeoff-results/`, except `summary.md`, which is copied into the write-up)

Run the README's order on this PC for every combination that exists here: cpal and PortAudio ×
WASAPI shared, WASAPI exclusive (PortAudio), MME, DirectSound, WDM-KS (PortAudio), and ASIO
(Realtek, if Task 11 is done) × the Realtek speakers output. Chris answers the listening prompts.

- [ ] **Step 1:** `aired-bakeoff devices`, `channels`, `open-time` for each combination.
- [ ] **Step 2:** `dropouts` with `--load none,cpu,disk,both` for each combination.
- [ ] **Step 3:** `failover --minutes 12` on the best two combinations (one per backend).
- [ ] **Step 4:** Foreground `probe` and `scripts\probe-service-windows.ps1` for each backend on
  WASAPI and ASIO.
- [ ] **Step 5:** `aired-bakeoff report`; write `docs/bakeoff/results/<hostname>.md`: the summary
  tables, which backend is better on Windows for this hardware and why, what worked from the
  service session, and what this PC cannot tell us (pro cards, Dante, Mac, Linux; spec open
  question 3).
- [ ] **Step 6: Commit.** `git commit -m "Bake-off: first results (Chris's workstation)"`

**Done means (this plan):** every non-ignored test passes on Windows; the ignored hardware tests
pass on this PC; the failover run on real hardware shows no audio lost to a single engine's kill
or freeze, and no silence when both engines are killed (the fallback covers it); and the write-up
exists, with its limits stated.
