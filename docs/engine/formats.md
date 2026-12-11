# Audio formats

What Aired plays, what it reads from each kind of file, and what it refuses. Written
2026-12-05 (Task 13 of the engine plan), when Chris asked for "everything we can".

## Aired's standard format: WAV with a cart chunk

(Decided 2026-12-05. Chris: "lets make the standarad for this wav and cart chunk thouhg".)

- **WAV with an AES46 `cart` chunk is Aired's standard, reference format.** It is the format
  the engine is built and tested around; the bake-off's generated content is all cart-chunk
  WAV (48 kHz and 44.1 kHz, 16-bit), apart from the few fixtures that exist to exercise the
  other decoders.
- **Cue points in the cart chunk are authoritative.** Its `AUDs`, `SEGs`, `AUDe` (or `EOD `)
  and `INTe` timers are used as they are; Aired detects a point from the audio only when the
  file has no timer for it, or the timer is out of range or out of order (see "Cart chunk
  timers" below).
- **Anything Aired itself writes is WAV with a cart chunk**: any file a later plan has Aired
  record, convert or prepare. The one file Aired writes today, the fallback set from
  `aired-library prepare-fallback`, is 48 kHz 16-bit stereo WAV with a cart chunk before
  `data`: its title is the source file's title tag (or its file name without the extension,
  cut to the 64 bytes the field holds), and its timers are `AUDs` = 0 and `AUDe` = `EOD ` =
  the length, in samples at 48 kHz. The fallback player reads only the audio and skips the
  cart chunk like any other chunk before `data`.
- **Engines play Aired's own store files, never the station's source files.** The library
  converts every source once, at import, to a store file (`<station>/store/<2 hex>/<16 hex>.wav`:
  48 kHz stereo 16-bit WAV with a cart chunk, read by `aired-media`'s `StoreReader`), and the
  renderer's voices read those at computed offsets with plain file reads. No codec (Symphonia,
  rubato, libopus) is reachable from `aired-render` or `aired-engine`: a codec only runs when
  the library imports a file. Starting 110 minutes into a 2-hour item is a seek, so a restarted
  engine is on air at once; and a source that is overwritten, replaced or deleted after its
  import changes nothing on air (a changed source is imported as a new version, with its own
  store file). The index's frame numbers and cue points are frames of the store file. The cost
  is disk space: about 45 MB per 4-minute song.

## How files are decoded (at import)

Every source file is decoded, once, when the library imports it, to 48 kHz stereo 32-bit
float the same way every time (see `crates/aired-media/src/decode.rs`): mono goes to both channels, other rates are resampled in
fixed chunks from the file's first frame, and output frame *n* is the same whatever read sizes
were used or where reading started. The decoder goes by what is in the file, not by its name:
Vorbis in a file named `.opus` plays as Vorbis, layer II in a `.mp3` file as layer II.

The library scanner picks up files with these extensions, in any case: `wav`, `mp3`, `mp2`,
`mp1`, `mpa`, `flac`, `m4a`, `aac`, `ogg`, `oga`, `opus`, `aif`, `aiff`, `aifc`, `caf`.

Sample rates from 8 000 to 384 000 Hz are taken; anything else is refused as unsupported.

## Supported

| Format | Usual extension | Decoded by | Trimmed so the audio starts and ends where it should | Tags (title, artist) | Cue markers |
|---|---|---|---|---|---|
| WAV, PCM 8/16/24/32-bit integer, 32/64-bit float | `.wav` | Symphonia | nothing to trim | RIFF `LIST/INFO` | `cart` chunk post timers |
| WAV, MPEG layer I/II (format tag 0x0050) | `.wav` | our RIFF walk, then Symphonia's MPEG audio reader over the `data` chunk's bytes, read in place | the MPEG decoder's 481-sample delay; length from the `fact` chunk (see below) | not read | `cart` chunk post timers, at the `fmt` chunk's rate |
| WAV, MPEG layer III (format tag 0x0055) | `.wav` | as above | the decoder's 529-sample delay; the encoder's own delay stays (see below) | not read | `cart` chunk post timers, at the `fmt` chunk's rate |
| WAV, Microsoft ADPCM (0x0002), IMA ADPCM (0x0011) | `.wav` | Symphonia | the last block's padding, by the `fact` chunk | RIFF `LIST/INFO` | `cart` chunk post timers |
| MP3 | `.mp3` | Symphonia | encoder delay and padding, from the LAME/Xing tag when there is one | ID3v1, ID3v2 | none |
| MPEG layer I/II | `.mp2`, `.mp1`, `.mpa` | Symphonia | the decoder's 481-sample delay; the end is the last frame | ID3v2 if present | none |
| FLAC | `.flac` | Symphonia | nothing to trim | Vorbis comments | none |
| AAC in MP4 | `.m4a`, `.aac` | Symphonia, with our reading of the MP4 edit list | encoder delay and padding, from the edit list (`elst`) | MP4 metadata | none |
| Apple Lossless (ALAC) in MP4 | `.m4a` | Symphonia | as for AAC (ALAC has no delay) | MP4 metadata | none |
| CAF with PCM, ALAC or AAC (the fixture is ALAC) | `.caf` | Symphonia, with our reading of the packet table | the packet table's priming frames; length from its valid-frame count | not read | none |
| AIFF (PCM, big-endian) and AIFF-C (PCM either order, µ-law, A-law, float) | `.aif`, `.aiff`, `.aifc` | Symphonia, with our reading of the `SSND` chunk's size | nothing to trim | not read | none |
| Ogg Vorbis | `.ogg`, `.oga` | Symphonia | from the granule positions | Vorbis comments | none |
| Ogg Opus, mono or stereo (channel mapping family 0) | `.opus`, `.ogg` | Symphonia's Ogg reader, then libopus 1.3.1 (vendored, built from source, linked statically) | the `OpusHead` pre-skip; the end from the last page's granule position; the header's output gain is applied | Vorbis comments (`OpusTags`) | none |

### Cue points a file carries

A file's own cue points are read from three places, trusted in this order; the first that
gives a usable set is used alone (the points it does not give are detected from the audio,
and the other places are not mixed in). The index records which one was used
(`cue_source`: `cart`, `cue`, `tags` or `detected`).

1. **Cart chunk timers.** `AUDs` (audio start), `SEGs` (segue), `AUDe` or `EOD ` (audio end)
   and `INTe` (intro end), read from an AES46 `cart` chunk in any WAV file, PCM, ADPCM or
   MPEG. They count frames at the file's own rate (the `fmt` chunk's), and are scaled to
   48 kHz.
2. **A WAV `cue ` chunk** whose points are labelled (`labl`, in a `LIST` chunk of type
   `adtl`) with the same names: `AUDs`, `SEGs`, `AUDe`, `EOD`, `INTe` (case, and trailing
   spaces or NULs, do not matter; the first point of each name counts; other labels are
   passed over). A point's position is its sample offset (`dwSampleOffset`), in frames at the
   file's own rate, scaled to 48 kHz. A point counts only when it names a frame of the audio
   itself: its chunk id (`fccChunk`) is `data` and its chunk start (`dwChunkStart`) and block
   start (`dwBlockStart`) are both 0. A point counted from a block of compressed data, or in a
   playlist or another chunk, is passed over (as if it were not there; with no usable point
   left, the next place is used). At most 4096 points and a 1 MiB label list are read, and
   the chunk list is walked for at most 10 000 chunks.
3. **Tags** `CUE_IN`, `CUE_OUT`, `SEGUE` and `INTRO` (intro end), each a time in seconds
   from the start of the audio (a decimal number, at least 0): ID3v2 `TXXX` frames, Vorbis
   comments (Ogg, Opus, FLAC) and MP4 free-form tags (`----:…:CUE_IN`). A value that is not
   such a number is passed over.

Within the set used, a point that is out of range or out of order falls back to the detected
point; a set that cannot be used at all (say, its start after its end, or nothing in it in
range) gives way to the next place. See `crates/aired-media/src/analyze.rs`. Other broadcast
chunks (`bext`, `mext`, `LIST` of other types, ...) are passed over. AIFF `MARK` chunks are
not read.

### Details by format

- **MPEG audio in WAV.** The `fmt` chunk must agree with the stream: the same layer (0x0050 is
  layer I or II, 0x0055 is layer III), rate and channel count, or the file is refused. The
  `fact` chunk's sample count is the most frames kept (after the decoder's delay): an encoder
  writes the samples it was given, so the file comes out exactly that long; a remuxer or
  broadcast tool often writes whole frames, which keeps everything. A `fact` of 0 counts as no
  `fact`. A `data` chunk size of 0 or 0xFFFFFFFF (unknown when written) reads to the end of the
  file; a size that runs past the end reads to the end too, and the file is reported cut short
  (the library rejects it).
- **MP3 inside WAV** has no LAME tag, so the encoder's own delay (LAME: 576 samples) cannot be
  known and is not trimmed: the audio starts about 13 ms late (627 frames at 48 kHz from
  44.1 kHz). Only the decoder's delay, which is always the same, is dropped. A WAV file whose
  MP3 data does carry a LAME tag is trimmed by it instead.
- **MP1/MP2 files** say nothing of their length: a file cut short plays what is there and is
  accepted, as a tagless MP3 is.
- **AIFF.** Symphonia counts the `SSND` chunk's 8-byte header as sound data; the decoder keeps
  only the frames the chunk really holds (otherwise a chunk after `SSND` would be heard as a
  click).
- **CAF.** The packet table's priming frames (an AAC encoder's delay) are dropped and its valid
  frames kept. A table with neither priming nor remainder frames may count whole packets, the
  last one short (ffmpeg writes ALAC so), so its count is then a limit, not a promise. A CAF
  file whose magic cookie or packet table runs past the end of the file, or whose table lists
  more packets than it has bytes for or more than 4 Mi packets, is refused before Symphonia
  reads it (Symphonia would allocate from those sizes).
- **ALAC.** The magic cookie may come wrapped in `frma` and `alac` atoms (ffmpeg's CAF files);
  they are unwrapped. A frame length over 65 536 is refused (Symphonia allocates it per channel
  before checking).
- **ADPCM.** Symphonia counts whole blocks; the `fact` chunk says how many samples of the last
  block are real. A `fact` saying more than the blocks hold makes the file look cut short.
- **Opus.** Decoded by libopus's float decoder, which gives the same samples for the same
  packets every time on one build. libopus picks its fastest code for the CPU at run time
  (SSE, AVX); two engines on the same machine use the same code. A packet libopus refuses, or
  an empty one, is dropped as damaged (a damaged file is rejected by the library). A page whose
  checksum fails is skipped by the Ogg reader; the stream then comes out shorter than its last
  granule position says, and the library rejects it. A stream without its last page cannot
  say where it ends: it plays, but the library rejects it.

### Files cut short

A file cut short before its index (an MP4 file with `moov` at the end, a CAF file with its
packet table after the audio) fails to open with an I/O error, which the library treats as
transient and retries, as for a file still being copied. Other cut files are rejected once
they are whole enough to read.

## Deliberately not supported

- **Opus with more than two channels**, or any channel mapping family but 0 (surround,
  ambisonics, several streams in one): refused as unsupported. Aired's program feed is stereo.
- **Downmixing.** A file with more than two channels in another format (a 5.1 FLAC or WAV)
  plays its first two channels (normally front left and right) and drops the rest; nothing is
  mixed down. This was so before 2026-12-05 and is unchanged.
- **DRM-protected files** (FairPlay `.m4p`, protected WMA): cannot be decoded by anyone but the
  rights holder's player.
- **WMA, AC-3/E-AC-3, DTS, Musepack, WavPack, APE, TTA, Speex, AMR, RealAudio, MIDI**: no
  permissive decoder in the workspace. WMA, AC-3 and DTS have patent or licensing questions
  beyond the licence of any code.
- **ALAC, FLAC or Opus in Matroska/WebM** (`.mka`, `.webm`): Symphonia's Matroska reader is
  not built in.
- **AIFF with block-aligned sound data** (`SSND` offset or block size not 0): Symphonia refuses
  it; no encoder in use writes it.
- **CAF with Opus or MACE inside**: refused (MACE has no decoder; Opus in CAF keeps its header
  in a form the decoder does not read). Symphonia also maps MPEG audio, FLAC, µ-law, A-law and
  IMA4 in CAF; those may play but have no fixture and are not tested here.
- **Video files' audio tracks** are not looked for.

Dependencies and their licences: `docs/engine/dependency-licences.md`.
