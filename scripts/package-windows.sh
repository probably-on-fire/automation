#!/bin/sh
# Builds the Windows programs from Linux and packs them, with a one-station aired.json for a
# Windows sound card (WASAPI, through cpal) and STEPS.txt, into a zip.
#
#   scripts/package-windows.sh <output folder> [device name]
#
# Run from aired/ (cargo reads aired/.cargo/config.toml only from there). Needs cargo-zigbuild
# and zig on PATH, as docs/engine/building.md says; on rvc-125:
#   PATH=$HOME/.cache/lrn-station-zig/bin:$HOME/.cargo/bin:$PATH scripts/package-windows.sh /some/folder
#
# The zip is written to <output folder>/aired-station-windows.zip (an existing one is replaced).
# Nothing is copied anywhere else. The device defaults to Chris's built-in card,
# "Speakers (Realtek(R) Audio)" (docs/bakeoff/results/chris-windows.md).
set -eu

out=${1:?usage: scripts/package-windows.sh <output folder> [device name]}
device=${2:-"Speakers (Realtek(R) Audio)"}
target=x86_64-pc-windows-gnu
programs="aired-station aired-output aired-engine aired-fallback aired-library aired-render aired-bakeoff"

if [ ! -f Cargo.toml ] || [ ! -d crates/aired-station ]; then
    echo "run this from the aired/ folder" >&2
    exit 2
fi
command -v cargo-zigbuild >/dev/null || { echo "cargo-zigbuild is not on PATH (see docs/engine/building.md)" >&2; exit 2; }
command -v python3 >/dev/null || { echo "python3 is needed to write the zip" >&2; exit 2; }

nice -n 15 cargo zigbuild --locked --offline --release --workspace --target "$target" -j 8

mkdir -p "$out"
stage=$(mktemp -d "$out/.stage-XXXXXX")
trap 'rm -rf "$stage"' EXIT INT TERM
pkg="$stage/aired"
mkdir -p "$pkg"
for p in $programs; do
    cp "target/$target/release/$p.exe" "$pkg/"
done

# The device name goes into JSON: escape backslashes and quotes.
json_device=$(printf '%s' "$device" | sed 's/\\/\\\\/g; s/"/\\"/g')
cat > "$pkg/aired.json" <<EOF
{
  "runtime_dir": "run",
  "api": { "listen": "127.0.0.1", "port": 8787 },
  "stations": [
    {
      "id": "bakeoff",
      "dir": "stations/bakeoff",
      "outputs": [
        { "name": "main", "backend": "cpal", "host_api": "WASAPI", "device": "$json_device", "period_frames": 256 }
      ]
    }
  ]
}
EOF

cat > "$pkg/STEPS.txt" <<EOF
Aired station runtime: first run on a Windows PC
================================================

These programs are the whole station runtime: aired-station.exe (the supervisor) starts and
watches every other program in this folder. Keep them together in one folder.

The settings file aired.json plays one station on:
    $device  (cpal, WASAPI)
If your card has another name, run step 2 and change "device" in aired.json.

Open a Command Prompt in the folder you unzipped (C:\\Aired, say) and type:

1. Check that the programs run:
       aired-station.exe --help
       aired-bakeoff.exe --help

2. List the sound devices (check the name in aired.json is one of them):
       aired-bakeoff.exe devices

3. Make an hour of test content for the station (tone "songs", a log, the library, the
   fallback audio). Put the current time, in UTC, after --start:
       aired-bakeoff.exe make-content --station-dir stations\\bakeoff --start 2026-12-11T15:00:00Z --minutes 60

4. Check the settings, then start the station:
       aired-station.exe --settings aired.json --check
       aired-station.exe --settings aired.json
   You should hear the tones within a few seconds. Leave this window open.

5. Open the status page in a browser on this PC:
       http://127.0.0.1:8787/
   It asks for the token once: open run\\api-token in Notepad and copy what is in it.
   Try Skip, Stop and Resume. Every command is written to stations\\bakeoff\\state\\audit.jsonl.

6. Stop the station: press Ctrl-C in the window of step 4 (everything stops within a few
   seconds). Then check nothing is left: Task Manager, Details, no aired-*.exe.

7. The proof run on the real card (12 minutes, then about 2 minutes of checks; nothing else of
   Aired may be running, so do step 6 first):
       aired-bakeoff.exe station-run --minutes 12 --backend cpal --host-api WASAPI --device "$device" --no-crash-run
   Station one plays on your card (you hear tones, a few short gaps where faults are made on
   purpose, and a 10 s stop); station two plays into nothing. It ends with a list of checks,
   pass or fail. --no-crash-run leaves out the second, crash-item run: it needs a Unix shell
   script, and an intended crash may raise a Windows error-reporting dialog.
   On Windows exactly one check is "not judged", and the result names it as allowed: "crash
   item skipped under the supervisor ..." (left out by --no-crash-run). Every other check is
   judged. The process counts (no second copy after a supervisor restart, nothing left after
   the stop) come from tasklist; this is their first run on Windows.
   Send back the folder bakeoff-results (it holds the result file and the taps).

Notes
- Nothing here installs anything or changes Windows settings. Delete the folder to remove it.
- The library index is SQLite, built into the programs that read it (nothing to install).
- The control API listens on 127.0.0.1 only: no other computer can reach it.
EOF

python3 - "$stage" "$out/aired-station-windows.zip" <<'PY'
import os, sys, zipfile
stage, dest = sys.argv[1], sys.argv[2]
tmp = dest + ".tmp"
with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as z:
    for root, _, files in os.walk(stage):
        for f in sorted(files):
            p = os.path.join(root, f)
            z.write(p, os.path.relpath(p, stage))
os.replace(tmp, dest)
PY
echo "wrote $out/aired-station-windows.zip"
python3 -c 'import sys, zipfile; [print(f"{i.file_size:>12}  {i.filename}") for i in zipfile.ZipFile(sys.argv[1]).infolist()]' "$out/aired-station-windows.zip"
