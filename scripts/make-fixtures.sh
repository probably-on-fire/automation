#!/usr/bin/env bash
# Regenerates the decoder test fixtures in tests/fixtures/audio/ from our own 2 s test tone
# (examples/fixture_tone.rs in aired-media). Needs ffmpeg with libmp3lame, flac, aac,
# libvorbis and pcm_u8. Tests never call ffmpeg; they read the committed outputs.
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
cargo build -q -p aired-media --example fixture_tone
tone="$root/target/debug/examples/fixture_tone"
"$tone" "$work/44k-stereo.wav" 44100 2
"$tone" "$work/48k-stereo.wav" 48000 2
"$tone" "$work/44k-mono.wav" 44100 1

ff=(ffmpeg -hide_banner -loglevel error -y -bitexact)
tags=(-metadata "title=Aired Test Tone" -metadata "artist=Aired")

"${ff[@]}" -i "$work/44k-stereo.wav" "${tags[@]}" -c:a libmp3lame -b:a 128k "$out/tone-44k-stereo.mp3"
"${ff[@]}" -i "$work/48k-stereo.wav" "${tags[@]}" -c:a flac -compression_level 12 "$out/tone-48k-stereo.flac"
"${ff[@]}" -i "$work/44k-stereo.wav" "${tags[@]}" -c:a aac -b:a 128k "$out/tone-44k-stereo.m4a"
"${ff[@]}" -i "$work/48k-stereo.wav" "${tags[@]}" -c:a libvorbis -q:a 4 "$out/tone-48k-stereo.ogg"
"${ff[@]}" -i "$work/44k-mono.wav" -c:a pcm_u8 "$out/tone-8bit.wav"

# The first 60 % of the MP3's bytes: a file cut off mid-frame.
size=$(wc -c < "$out/tone-44k-stereo.mp3")
head -c $((size * 60 / 100)) "$out/tone-44k-stereo.mp3" > "$out/truncated.mp3"

ls -l "$out"
