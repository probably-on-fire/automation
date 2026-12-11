# The live ring: how live audio reaches the output

Contract for Project 6 (design: `docs/superpowers/specs/2026-12-11-aired-live-sources-and-phone-remotes-design.md`,
sections 6.2 and 6.3). Written before any code. It fixes what `aired-live` writes, what
`aired-output` and `aired-stream` read, and the one change to proven audio code.

Everything described as "today" was read from the code at commit `791ecb97`
(`crates/aired-ring/src/ring.rs`, `control.rs`, `source.rs`; `crates/aired-output/src/lib.rs`,
`main.rs`). Every addition is marked **NEW**. Lines starting **Call:** are decisions made
while writing this page, each with what it costs if it is wrong.

Words: a **block** is 10 ms of audio (480 stereo frames at 48 kHz, 960 `f32` samples,
interleaved left, right). Block *k* starts at Unix time *k* × 10 ms. The **playhead** an
output publishes is the next block it will fetch.

---

## 1. The ring file today

`<runtime dir>/<station>/live.ring` (`aired_ring::ring_path(.., Role::Live)`) is an ordinary
ring of the same kind as the engines': one writer process, any number of readers, every
shared field an atomic on the mapping. All fields are **little-endian**.

**Header, 64 bytes**

| offset | type | field |
|---|---|---|
| 0 | u64 | magic, the bytes `AIREDRNG` |
| 8 | u32 | version, `1` |
| 12 | u32 | sample rate, `48000` |
| 16 | u32 | channels (`2`) in the low 16 bits; the high 16 bits are zero |
| 20 | u32 | frames per block, `480` |
| 24 | u32 | slots, `64` |
| 28 | u32 | pid of the writer |
| 32 | u64 | writer's heartbeat, wall-clock ms |
| 40 | | 24 bytes, zero |

**Slots.** Block *k* lives in slot *k* mod 64. A slot is 3904 bytes (16 + 4 × 960 = 3856,
rounded up to a multiple of 64), so slot *s* starts at byte 64 + 3904 × *s* and the file is
249,920 bytes.

| offset in slot | type | field today |
|---|---|---|
| 0 | u64 | **stamp**: 0 while the slot is empty or being written; otherwise *k* + 1 in the low 48 bits and, in the top 16, how many times that same block was written again |
| 8 | u64 | zero. Never written and never read today ("Stamp u64, a zero u64, then the samples") |
| 16 | 960 × u32 | the samples, each the bits of an `f32` |
| 3856 | | 48 bytes of padding, zero |

**Writing a block today** (`RingWriter::write_block`): store stamp 0; fence; store the 960
samples; store the new stamp. **Reading** (`RingReader::read_block`): load the stamp (a miss
if it is 0 or names another block); load the samples; fence; load the stamp again and
compare. A block that changed underneath the reader is a miss, never torn audio.
`RingWriter::open` clears all 64 stamps.

Today only `aired-testsource --role live --signal live-tone` writes this file.

## 2. NEW: the live word

The word at slot offset 8 gets a meaning **in `live.ring` only**. In the engines' and the
fallback's rings it stays zero and nobody reads it.

| bits | name | meaning |
|---|---|---|
| 0–15 | attenuation *a* | 0 to 65535. The log's gain under this block is 1 − *a*/65535. **0 = leave the log alone**: a block from today's test tone behaves exactly as today. 65535 = the log is silent. |
| 16–17 | class | 0 none, 1 over, 2 cover, 3 priority. For the record only: the output does not act on it. |
| 18–31 | mix number | 0 to 16383. Which set of sources is in this block; `aired-live` explains each number in its own events file (`control-api-live.md`, section 6). The output copies it into its events and never interprets it. 0 = "not said" (the test tone). |
| 32–63 | reserved | written as zero; a reader ignores them |

As a little-endian u64 the word for "cover, log silent, mix 7" is
`a | class << 16 | mix << 18` = `0x0000_0000_001E_FFFF`, bytes `FF FF 1E 00 00 00 00 00`.
"Over at −15 dB (gain 0.1778, *a* = 53881), mix 3" is `0x0000_0000_000D_D279`.

**Who writes it.** Only `aired-live` (and track A's test writer). **NEW** writer call:
store stamp 0; fence; store the word; store the samples; store the new stamp. The word is
therefore inside the same stamp check as the samples: a block and its word are always from
the same write.

**Who reads it.** `aired-output` and `aired-stream`, through a **NEW** reader call that
loads the word between the two stamp loads and returns it with the samples. The supervisor
never reads the ring's audio for this; it reads the output's control field (section 6).

**Keeping old blocks from lying.**

- `RingWriter::write_block` (what engines, the fallback player and the test tone call) is
  **not changed**: it does not touch the word. This keeps the engines' write path
  byte-for-byte the code that was proven.
- **NEW:** `RingWriter::open` clears each slot's word together with its stamp, so a ring
  that an `aired-live` wrote and a plain writer then reopens has no stale words.
- **NEW:** `RingWriter::write_live_block(index, word, samples)` is the only call that stores
  a non-zero word.

**Covered.** A block is **covered** when its attenuation is at least 58982 (gain below 0.1,
that is below −20 dB). This one number is used by the output's record (section 5) and by
what-aired (`control-api-live.md`).

**Call:** the ring's version stays 1. *Cost if wrong:* a mixed install (section 8) plays
live audio at the wrong log level instead of refusing to open the ring; bumping the version
would instead make an old output refuse **every** ring, engines' included, which is silence.
Wrong level was judged the safer failure. One installer makes mixing impossible anyway.

**Call:** readers ignore the reserved bits rather than treating the block as missing. *Cost
if wrong:* a future field cannot make old outputs drop live audio; it would need the version.

## 3. NEW: the lead

`aired-live` writes ahead of the outputs by `lead_blocks` (setting `live.lead_blocks`,
default 3, allowed 2 to 10):

> With *P* the furthest playhead of the station's outputs (`aired_ring::Playheads::latest`),
> `aired-live` writes every block *k* that it has not written yet with *k* ≤ *P* +
> `lead_blocks`. In the existing helper's terms: `plan_render(P, next_unwritten,
> lead_blocks + 1, 64)`.

So block *k* is written when the output is about to fetch block *k* − `lead_blocks`: 30 ms
before it is needed at the default. This is the only buffering between a mixed live sample
and the output.

- A block that is not in the ring when an output fetches it is simply not there: the log
  plays at its own level for those 10 ms. `aired-live` counts a block as **late** when it
  writes block *k* while *P* > *k*, and reports the count (`live_late`).
- When `plan_render` says `reset_from` (an output restarted far back), `aired-live` starts
  again from the playhead, as every ring writer does.
- With no output publishing a playhead, `aired-live` writes nothing.
- The outputs of one station can differ by a block or two (`aired-stream` runs on the
  computer's clock, a sound card on its own). The furthest one sets the pace; the others
  find their blocks already in the ring, which holds 640 ms.
- An output fetches blocks in bursts when its card takes more than 10 ms at a time. A burst
  of *n* blocks needs `lead_blocks` ≥ *n* + 1 or the last blocks of each burst are late.
  The supervisor's settings check warns when `lead_blocks` < ceil(`period_frames` / 480) + 2
  for any output (track D). **Call:** warn, not refuse. *Cost if wrong:* a station with a
  large card period hears 10 ms holes in live audio and sees `live-late` until the lead is
  raised.

`aired-live` follows the playhead, not the wall clock, so a stepped computer clock moves
live audio with the output.

## 4. NEW: what `select_block` does with it

This is **the only change to proven code on the audio path.**

Today (`aired_output::select_block`): choose the base block (engine A, else B, else the
fallback, else silence; with the force-fallback lease the fallback first); add the live
block if the live ring has block *k*; then one pass that clamps every finite sample to
[−1, 1], turns NaN and ±infinity into 0, and takes the peaks.

**NEW**, between choosing the base and adding the live block:

```
state: g_prev, one f32 kept by the caller, 1.0 when a stream starts

g_target = 1.0                                   if the live ring does not have block k
         = 1.0 - (a as f32) / 65535.0            otherwise (a = the word's attenuation)

if g_prev == 1.0 and g_target == 1.0:
    do nothing to the base block                 (no multiply at all)
else:
    for frame i in 0..480:
        g = g_target                             if i == 479
          = g_prev + (g_target - g_prev) * ((i + 1) as f32 / 480.0)   otherwise
        base[2i]   *= g
        base[2i+1] *= g

add the live samples, if the block was there     (as today)
g_prev = g_target                                (the exact target, not the last computed g)
clamp and peaks                                  (as today, the last step)
```

Fixed by this page, so two independent implementations (the output and the tests' checker)
agree to the bit:

- all arithmetic is `f32`, in the order written; both channels of a frame use the same `g`;
- the ramp is linear across the block and reaches the target **on** the block's last frame;
- the gain applies to whichever base was chosen: engine, fallback or silence. A forced
  fallback under an "over" source is lowered like the log would be;
- the comparisons with 1.0 are exact (`==`);
- `g_prev` belongs to one stream of one output. It starts at 1.0 with every new stream (a
  new process, a device opened again) and survives a clock jump unchanged.

A fade is made by `aired-live` writing successive blocks with stepping attenuations; the
output joins them with straight lines. The output never decides a fade's length.

**What must not change:** no allocation, lock, I/O or panic in the callback; the output
reads no files, knows no logs, does no networking or decoding; the clamp stays last.

### 4.1 Bit-identity when no live source is on

Two separate guarantees, each with its test (track A's first tests, `tracks.md`):

1. **The two engines.** Nothing in this project is read by an engine. `aired-engine`,
   `aired-render`'s planner and renderer, and `RingWriter::write_block` are not edited. The
   new log kinds never reach the planner (`log-kinds.md`: they are parsed into their own
   lists, and `Log::items`, which is all an engine reads, never contains them). So for the
   same files engine A and engine B write the same bytes as before, and a log with `live`
   items renders the same blocks as that log with those items deleted.
2. **The output.** With no `live.ring`, or a live ring that does not hold block *k*, or one
   whose block has attenuation 0: `g_target` is 1.0. Once `g_prev` is 1.0 too (it starts
   there; after live audio ends it gets there in one block), the base block is **not
   multiplied**: the bytes that reach the clamp are the bytes of today's code. A station
   with no live sources therefore plays block for block what it plays today, and the tap's
   checksums equal the reference render exactly.

After the last live block, the first block without one is the ramp from `g_prev` back to
1.0 (10 ms); every block after it is identical to the reference. That is the "log back
within 50 ms" of the design: nothing has to notice that `aired-live` died.

## 5. NEW: the output's record of live audio

The callback already hands `SourceChange` records to the main thread through a wait-free
queue. It **NEW** also hands over a change of **live state**: the tuple (class, mix number,
covered) of the block just fetched, where a block with no live block is (none, 0, false).
Attenuation steps during a fade do not make records unless they cross the covered line.

New lines in `<runtime dir>/<station>/output-<name>.events.jsonl` (every line starts with
`"wall_ns"` and `"kind"`, as today):

| line | meaning |
|---|---|
| `{"kind":"live","block":N,"class":"cover","mix":7,"covered":true}` | from block N the output mixed live blocks of this class and mix. `class` is `over`, `cover` or `priority`. |
| `{"kind":"live","block":N,"class":"none"}` | from block N there was no live block. |
| either, with `"after":K` | block N did not follow block K (a clock jump): the state before ended with K. |
| `{"kind":"live_at","block":M,"class":"cover","mix":7,"covered":true}` | checkpoint: block M was still in that state. Written with each `source_at` (every 5 s, and at a stream's end) while the class is not `none`. |
| `{"kind":"live_at","block":M,"class":…,"mix":…,"covered":…,"since":R,"recovered":true}` | written at start for an output that was killed, from what it left in its control file (section 6); M = its playhead − 11, as for `source_at`. Counts only for a live run whose `live` line names block R. |
| `{"kind":"live_unknown","block":N,"lost":n}` | hand-overs were lost (queue full): the live state before N is not known; a `live` line for N follows. |

**Reading rule** (the same shape as the source record's, `main.rs` module docs):

- A stream starts in state `none`: a `source` line with `"start":true` ends any open live
  run at the last block that run's own `live` / `live_at` lines name. A station that never
  has live audio therefore gets **no new lines at all**.
- A live run opened at N lasts until the next `live` line (up to the block before its
  `block`, or up to and including its `after`), or `live_unknown`, or a `source` line with
  `start`, or the end of the file (the last three: up to the last block the run names).
- File order is play order; never sort, merge or deduplicate by block number.
- Blocks in no live run and not in a `live_unknown` hole had no live audio. Blocks in a hole
  are unknown: what-aired credits them to nothing.

`aired_ring::live_runs` (track A, feature `events`) implements this rule, next to
`source_runs`. The frequent-event limits of today's file are unchanged; `aired-live` must
not flap a mix number faster than a real change of sources (at most a few a second).

**Why what-aired needs "unknown" here.** The record must never credit audio that did not
air. An item under a covering live source did not air. So where the live state is not known
for certain, an item underneath is not credited either (`control-api-live.md`, section 7).

## 6. NEW: the output's control file fields

`output-<name>.ctl` today is version 2, 128 bytes, with reserved zero space at offsets 60,
76 and 96–127 (`crates/aired-ring/src/control.rs`). Two reserved places get a meaning. The
version stays 2: zero still means what it meant.

| offset | type | field |
|---|---|---|
| 60 | u32 | **NEW** live state of the last fetched block: bits 0–1 class, bit 2 covered, bits 16–29 mix number, the rest zero. One relaxed store per block, next to `publish_levels`. 0 = no live block (and everything an old output ever wrote). |
| 96 | u64 | **NEW** the live run on air: the block its `live` line names in the top 56 bits, and in the low 8 bits the same class and covered bits as offset 60 (bits 0–2). 0 = none. The twin of the run word at offset 88, for the output that starts after this one was killed. |

Writer: the output's audio callback only. Readers: the supervisor (status field
`outputs[].live_class`, the silence watch's "a cover is on" test) and the next output at
its start. `aired-live` does not read them.

**Call:** the control block's version is not bumped. *Cost if wrong:* a new supervisor
beside an old output reads "no live" while live audio is on, and so does not suspend its
silence watch under a silent cover; the watch would then force the fallback after
`silence_seconds`. Only possible in a mixed install.

## 7. NEW: the tap record (tests only)

The 32-byte tap record written with `--tap` has 7 zero bytes after the source byte. Three
get a meaning, so the bit-identity proof can check live blocks too:

| byte | today | NEW |
|---|---|---|
| 8 | source (1–4) | unchanged |
| 9 | zero | bits 0–1 class, bit 2 covered, bit 7 set when a live block was added |
| 10–11 | zero | the block's attenuation, u16 little-endian |
| 12–15 | zero | zero |

`read_taps` today ignores bytes 9–15, so old tools read new taps. The checksum (bytes
16–23) is still of the block as it went on towards the card.

## 8. Old and new together

One installer replaces every program at once, so none of these can happen on a station.
They are written down so that a test rig or a half-finished update fails in a known way.

| Output | Live writer | What is heard |
|---|---|---|
| new | none, or no blocks | today's audio, bit for bit (4.1) |
| new | today's test tone (`write_block`, word 0) | today's behaviour: the tone added, the log at full level |
| new | new `aired-live` | this page |
| **old** | new `aired-live` | The old output ignores the word. It **adds** the live audio and leaves the log at full level: an "over" source is too loud underneath, a "cover" source is heard on top of the log. The clamp stops clipping from becoming distortion beyond full scale. No silence, no crash. Its events have no `live` lines and its control word stays 0, so the supervisor and what-aired see no live audio and items underneath are credited as aired (they were heard). |
| new | an **old** writer reopening a ring a new `aired-live` wrote | The old `open` clears stamps but not words. Slots are unreadable until rewritten, and the old writer does not write words, so a rewritten slot keeps the stale word of whatever `aired-live` left there: the test tone could play with the log lowered. Tests only; delete `live.ring` between such runs. |
| new supervisor | old output | control offset 60 reads 0: see the Call in section 6 |
| old supervisor | new output | ignores the new field and the new event kinds (`source_runs` skips kinds it does not know) |

## 9. `aired-stream` reads the same way

`aired-stream` is an output with no sound card: the same four rings, the same
`select_block`, its own `g_prev`, a control file named `output-stream.ctl` and events in
`output-stream.events.jsonl`. `stream` therefore becomes a **reserved output name** (track D
refuses it in `aired.json`). It is never the main output; what-aired ignores it. In rare
fault moments its choice of engine can differ from the transmitter's by a block or two.

## 10. Who touches what (summary)

| Thing | Written by | Read by |
|---|---|---|
| `live.ring` blocks and live words | `aired-live` | `aired-output` (each), `aired-stream` |
| `live.ring` header heartbeat and pid | `aired-live` (once a second, as engines do) | supervisor (`RingView`), for `live-down` |
| `output-*.ctl` offsets 60 and 96 | that output's callback | supervisor; the next output at start |
| `live` / `live_at` / `live_unknown` event lines | that output's main thread | supervisor (what-aired, status) |
| engine rings, fallback ring | unchanged | unchanged; **never** `aired-live`'s mix thread for air (it reads engine rings read-only for the talent's return feed only) |

## 11. Calls made on this page

| # | Call | Cost if wrong |
|---|---|---|
| R1 | Ring version stays 1; control version stays 2 | section 2 and section 6 |
| R2 | `write_block` untouched; a separate `write_live_block`; `open` clears words | one more call on `RingWriter`; nothing on air |
| R3 | The ramp reaches the target on the last frame of the block; the state stores the exact target | a different shape later means re-proving the output; inaudible either way at 10 ms |
| R4 | "Covered" is attenuation ≥ 58982 (below −20 dB), one constant for output and what-aired | a spot under an "over" source at −19 dB counts as aired; at −21 dB it does not. Moving the line changes affidavits, not audio |
| R5 | Live state changes ride the existing source queue and files; no lines when there is no live audio | a queue shared by two records loses both on overflow (already handled as "unknown") |
| R6 | Killed-output recovery for live runs through a second run word at offset 96 | without it up to 5 s of a covered item could be credited as aired after a hard kill of the output; with it, 0.1 s is left uncredited as for sources |
| R7 | Lead rule `k ≤ P + lead_blocks`; settings check warns on large card periods | section 3 |
| R8 | Tap bytes 9–11 carry the live state | test tooling only |
| R9 | `stream` is a reserved output name | a station that already named an output `stream` must rename it (none exist) |
