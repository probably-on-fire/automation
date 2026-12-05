#!/usr/bin/env bash
# Regenerates the decoder test fixtures in tests/fixtures/audio/ from our own 2 s test tone (250 ms silence, then the tone)
# (examples/fixture_tone.rs in aired-media). Needs ffmpeg with libmp3lame, flac, aac,
# libvorbis and pcm_u8. Tests never call ffmpeg; they read the committed outputs.
#
# Also makes the two long fixtures the bake-off's generated content plays in every 3-minute
# segment (added 2026-12-04, fix wave C; shortened from 40 s to 25 s on 2026-12-05 so two
# kills of one engine 30 s apart cannot both land in one file): tone-long-44k.mp3 and
# tone-long-44k.m4a, 25 s of our own tone at 44.1 kHz stereo (examples/long_tone.rs in
# aired-bakeoff, with the tone's position marker), at 64 kbit/s so each stays under 400 KB.
#
# Also (added 2026-12-05, Task 13: "support everything we can") one fixture per further format,
# each from the same tone, under 100 KB:
#   tone-48k-stereo-mp2.wav       MPEG layer II inside a WAV file (format tag 0x0050, fact chunk)
#   tone-44k-stereo-mp3.wav       MPEG layer III inside a WAV file (format tag 0x0055, fact chunk)
#   tone-48k-stereo-mp2-cart.wav  the MP2 WAV with an AES46 cart chunk put in by our own
#                                 examples/add_cart.rs (aired-media): SEGs=80000, INTe=24000
#                                 frames at 48 kHz, as broadcast systems store MP2 carts
#   tone-48k-stereo.mp2           a plain MPEG layer II file
#   tone-22k-mono.aiff            AIFF, 16-bit big-endian PCM
#   tone-16k-mono-sowt.aifc       AIFF-C, 16-bit little-endian PCM ('sowt')
#   tone-22k-stereo-alac.m4a      Apple Lossless in MP4
#   tone-22k-mono-alac.caf        Apple Lossless in a Core Audio File
#   tone-22k-stereo-msadpcm.wav   Microsoft ADPCM
#   tone-22k-stereo-imaadpcm.wav  IMA ADPCM
#   tone-48k-stereo.opus          Ogg Opus (libopus, 64 kbit/s)
# The low rates keep the lossless and ADPCM files under the size budget (and test resampling).
# Needs ffmpeg with mp2, libmp3lame, alac, adpcm_ms, adpcm_ima_wav and libopus as well.
#
# Every output but the Ogg files (.ogg, .opus) comes out byte-identical on a rerun with the same ffmpeg; the
# Ogg stream gets a new random serial number each time, so a rerun shows it as changed. Put the
# committed ones back (git restore) unless the tone itself changed.
#
# The 16-bit WAV fixtures (44.1 kHz mono, 96 kHz stereo) are not made here: at 2 s they are
# far over the 100 KB fixture budget, so tests/decode.rs writes them with the same tone and
# the crate's own WAV writer into a temporary directory.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
out="$root/tests/fixtures/audio"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"

cd "$root"
tone() { cargo run -q -p aired-media --example fixture_tone -- "$@"; }
tone "$work/44k-stereo.wav" 44100 2
tone "$work/48k-stereo.wav" 48000 2
tone "$work/44k-mono.wav" 44100 1
tone "$work/22k-stereo.wav" 22050 2
tone "$work/22k-mono.wav" 22050 1
tone "$work/16k-mono.wav" 16000 1
cargo run -q -p aired-bakeoff --example long_tone -- "$work/long-44k.wav" 44100 2

ff=(ffmpeg -hide_banner -loglevel error -y -bitexact)
tags=(-metadata "title=Aired Test Tone" -metadata "artist=Aired")

"${ff[@]}" -i "$work/44k-stereo.wav" "${tags[@]}" -c:a libmp3lame -b:a 128k "$out/tone-44k-stereo.mp3"
"${ff[@]}" -i "$work/48k-stereo.wav" "${tags[@]}" -c:a flac -compression_level 12 "$out/tone-48k-stereo.flac"
"${ff[@]}" -i "$work/44k-stereo.wav" "${tags[@]}" -c:a aac -b:a 128k "$out/tone-44k-stereo.m4a"
"${ff[@]}" -i "$work/48k-stereo.wav" "${tags[@]}" -c:a libvorbis -q:a 4 "$out/tone-48k-stereo.ogg"
"${ff[@]}" -i "$work/44k-mono.wav" -c:a pcm_u8 "$out/tone-8bit.wav"
"${ff[@]}" -i "$work/long-44k.wav" "${tags[@]}" -c:a libmp3lame -b:a 64k "$out/tone-long-44k.mp3"
"${ff[@]}" -i "$work/long-44k.wav" "${tags[@]}" -c:a aac -b:a 64k "$out/tone-long-44k.m4a"

"${ff[@]}" -i "$work/48k-stereo.wav" -c:a mp2 -b:a 128k -f wav "$out/tone-48k-stereo-mp2.wav"
"${ff[@]}" -i "$work/44k-stereo.wav" -c:a libmp3lame -b:a 128k -f wav "$out/tone-44k-stereo-mp3.wav"
cargo run -q -p aired-media --example add_cart -- \
    "$out/tone-48k-stereo-mp2.wav" "$out/tone-48k-stereo-mp2-cart.wav" SEGs=80000 INTe=24000
"${ff[@]}" -i "$work/48k-stereo.wav" -c:a mp2 -b:a 128k "$out/tone-48k-stereo.mp2"
"${ff[@]}" -i "$work/22k-mono.wav" -c:a pcm_s16be "$out/tone-22k-mono.aiff"
"${ff[@]}" -i "$work/16k-mono.wav" -c:a pcm_s16le -f aiff "$out/tone-16k-mono-sowt.aifc"
"${ff[@]}" -i "$work/22k-stereo.wav" -c:a alac "$out/tone-22k-stereo-alac.m4a"
"${ff[@]}" -i "$work/22k-mono.wav" -c:a alac -f caf "$out/tone-22k-mono-alac.caf"
"${ff[@]}" -i "$work/22k-stereo.wav" -c:a adpcm_ms "$out/tone-22k-stereo-msadpcm.wav"
"${ff[@]}" -i "$work/22k-stereo.wav" -c:a adpcm_ima_wav "$out/tone-22k-stereo-imaadpcm.wav"
"${ff[@]}" -i "$work/48k-stereo.wav" -c:a libopus -b:a 64k "$out/tone-48k-stereo.opus"

# The first 60 % of the MP3's bytes: a file cut off mid-frame.
size=$(wc -c < "$out/tone-44k-stereo.mp3")
head -c $((size * 60 / 100)) "$out/tone-44k-stereo.mp3" > "$out/truncated.mp3"

ls -l "$out"
