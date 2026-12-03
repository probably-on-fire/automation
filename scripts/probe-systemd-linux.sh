#!/bin/bash
# Runs one short `aired-bakeoff probe` as a Linux system service (a transient systemd unit with
# no logged-in user), copies the result into the results folder, and removes everything it made.
#
# Run as root:  sudo scripts/probe-systemd-linux.sh --backend cpal --host-api ALSA --device "USB"
# Try it first: scripts/probe-systemd-linux.sh --backend null --device Null --dry-run
#
# It deliberately does NOT give the service a user's PulseAudio/PipeWire socket or an
# XDG_RUNTIME_DIR. A system service has none of those, and finding out what the sound driver does
# then is the whole point of this test.
#
# Not yet run in its real mode by its author (see docs/bakeoff/README.md).

set -u

usage() {
    cat <<'USAGE'
Usage: probe-systemd-linux.sh --backend <cpal|portaudio|null> --device <name-substring>
                              [--host-api <name>] [--results-dir <dir>] [--bin-dir <dir>]
                              [--seconds <n>] [--dry-run]

  --backend      cpal, portaudio or null (null = no sound card, for a self-test)
  --device       part of the sound card's name (as shown by `aired-bakeoff devices`)
  --host-api     sound system name, for example ALSA or JACK (default: the backend's own choice)
  --results-dir  where the result goes (default: bakeoff-results/<hostname> in the repository)
  --bin-dir      folder holding aired-bakeoff, aired-output and aired-testsource
                 (default: target/release in the repository)
  --seconds      length of the probe run (default 20; the script waits this + 60 seconds)
  --dry-run      print what would be run and changed, and change nothing (no root needed)

Must be run as root (sudo), except with --dry-run.
Exit status: 0 = the sound card opened; 1 = it did not open, or something failed; 2 = bad usage.
USAGE
}

die_usage() { echo "probe-systemd-linux.sh: $1" >&2; echo >&2; usage >&2; exit 2; }
fail() { echo "probe-systemd-linux.sh: $1" >&2; exit 1; }

backend=""; host_api=""; device=""; results_dir=""; bin_dir=""; seconds="20"; dry_run=0
while [ $# -gt 0 ]; do
    case "$1" in
        --backend)     [ $# -ge 2 ] || die_usage "--backend needs a value"; backend="$2"; shift 2 ;;
        --host-api)    [ $# -ge 2 ] || die_usage "--host-api needs a value"; host_api="$2"; shift 2 ;;
        --device)      [ $# -ge 2 ] || die_usage "--device needs a value"; device="$2"; shift 2 ;;
        --results-dir) [ $# -ge 2 ] || die_usage "--results-dir needs a value"; results_dir="$2"; shift 2 ;;
        --bin-dir)     [ $# -ge 2 ] || die_usage "--bin-dir needs a value"; bin_dir="$2"; shift 2 ;;
        --seconds)     [ $# -ge 2 ] || die_usage "--seconds needs a value"; seconds="$2"; shift 2 ;;
        --dry-run)     dry_run=1; shift ;;
        -h|--help)     usage; exit 0 ;;
        *)             die_usage "unknown argument: $1" ;;
    esac
done

[ -n "$backend" ] || die_usage "--backend is required"
[ -n "$device" ] || die_usage "--device is required"
case "$backend" in cpal|portaudio|null) ;; *) die_usage "--backend must be cpal, portaudio or null" ;; esac
case "$seconds" in ''|*[!0-9.]*|.|*.*.*) die_usage "--seconds must be a positive number" ;; esac
case "$seconds" in *[1-9]*) ;; *) die_usage "--seconds must be a positive number" ;; esac

# A ".." component could make the directory walk below touch the wrong folder.
has_dotdot() { case "$1" in ..|../*|*/../*|*/..) return 0 ;; esac; return 1; }
if [ -n "$results_dir" ] && has_dotdot "$results_dir"; then die_usage "--results-dir must not contain a .. component"; fi
if [ -n "$bin_dir" ] && has_dotdot "$bin_dir"; then die_usage "--bin-dir must not contain a .. component"; fi

# Make a path absolute without needing it to exist.
absolute() { case "$1" in /*) printf '%s\n' "$1" ;; *) printf '%s/%s\n' "$PWD" "$1" ;; esac; }

script_dir=$(cd "$(dirname "$0")" && pwd) || fail "cannot find the script's own folder"
repo_root=$(dirname "$script_dir")

# Same cleaning as the harness's file names: keep letters, digits, - and _; the rest become -.
file_part() { local p; p=$(printf '%s' "$1" | LC_ALL=C tr -c 'A-Za-z0-9_-' '-'); [ -n "$p" ] || p="unknown"; printf '%s' "$p"; }

if [ -z "$bin_dir" ]; then bin_dir="$repo_root/target/release"; fi
bin_dir=$(absolute "$bin_dir")
if [ -z "$results_dir" ]; then results_dir="$repo_root/bakeoff-results/$(file_part "$(hostname)")"; fi
results_dir=$(absolute "$results_dir")

if [ "$dry_run" -eq 0 ]; then
    [ "$(id -u)" -eq 0 ] || fail "must be run as root (use sudo): a system service can only be tested from a root-run script"
    command -v systemd-run >/dev/null 2>&1 || fail "systemd-run not found: this script needs a systemd machine"
fi
for b in aired-bakeoff aired-output aired-testsource; do
    if [ ! -x "$bin_dir/$b" ]; then
        if [ "$dry_run" -eq 1 ]; then echo "# warning: $bin_dir/$b not found (a real run would stop here)" >&2
        else fail "$bin_dir/$b not found; build first (cargo build --release --workspace) or pass --bin-dir"; fi
    fi
done

stamp=$(date -u +%Y%m%dT%H%M%SZ)
base="probe-background-$(file_part "$backend")-$(file_part "${host_api:-default}")-$stamp"
unit="aired-probe-$$-$(date +%s).service"

tmp=""; tmpf=""
cleaned=0; bgpid=""
cleanup() {
    [ "$dry_run" -eq 0 ] || return 0
    [ "$cleaned" -eq 0 ] || return 0
    cleaned=1
    if [ -n "$bgpid" ]; then kill "$bgpid" >/dev/null 2>&1; fi
    systemctl stop "$unit" >/dev/null 2>&1
    systemctl reset-failed "$unit" >/dev/null 2>&1
    if [ -n "$tmpf" ]; then rm -f "$tmpf"; fi
    if [ -n "$tmp" ]; then rm -rf "$tmp"; fi
}
trap cleanup EXIT
trap 'echo "interrupted" >&2; exit 130' INT
trap 'echo "terminated" >&2; exit 143' TERM
trap 'echo "hangup" >&2; exit 129' HUP

if [ "$dry_run" -eq 1 ]; then
    tmp="/tmp/aired-probe.XXXXXX"
else
    tmp=$(mktemp -d /tmp/aired-probe.XXXXXX) || fail "cannot make a temporary folder"
fi
out="$tmp/probe.json"
log="$tmp/service.log"

probe_args=("$bin_dir/aired-bakeoff" probe --backend "$backend")
[ -n "$host_api" ] && probe_args+=(--host-api "$host_api")
probe_args+=(--device "$device" --out "$out" --results-dir "$tmp/run" --seconds "$seconds")

# The timeout is a whole number of seconds: the probe length rounded up, plus 60.
secs_int=${seconds%%.*}; [ -n "$secs_int" ] || secs_int=0
case "$seconds" in *.*) secs_int=$((secs_int + 1)) ;; esac
wait_s=$((secs_int + 60))

run_cmd=(timeout -k 5 "$wait_s" systemd-run --wait --collect --quiet
    --unit="${unit%.service}"
    --property="WorkingDirectory=$tmp"
    --property="StandardOutput=file:$log"
    --property="StandardError=file:$log"
    --setenv="AIRED_BIN_DIR=$bin_dir"
    "${probe_args[@]}")

if [ "$dry_run" -eq 1 ]; then
    echo "DRY RUN: nothing is created, run or removed."
    echo "Would create a temporary folder:   $tmp   (real name chosen by mktemp)"
    echo "Would run, as root, waiting at most $wait_s s:"
    printf '  '; printf '%q ' "${run_cmd[@]}"; echo
    echo "Would then copy $out"
    echo "           to   $results_dir/$base.json   (a -2, -3 ... is added if that name exists)"
    echo "Would finally stop and reset unit $unit if it is still there, and delete $tmp"
    echo "Would exit 0 only if the copied JSON says \"opened\": true."
    exit 0
fi

chmod 755 "$tmp"
echo "Running the probe as system unit $unit (up to $wait_s s)..."
# Run in the background and wait, so Ctrl-C reaches our trap at once (bash would otherwise
# hold the trap until the foreground command ends).
"${run_cmd[@]}" &
bgpid=$!
wait "$bgpid"
rc=$?
bgpid=""
echo "systemd-run finished with status $rc"
if [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; then
    echo "Timed out after $wait_s s; stopping the unit." >&2
    systemctl stop "$unit" >/dev/null 2>&1
fi

[ -s "$log" ] && { echo "--- what the service printed ---"; cat "$log"; echo "--------------------------------"; }

if [ ! -s "$out" ]; then
    fail "the probe wrote no result file (status $rc); nothing copied"
fi

# Directories this script is about to create (outermost first); existing ones are never touched.
created_dirs=(); d="$results_dir"
while [ ! -e "$d" ] && [ "$d" != "/" ] && [ "$d" != "." ]; do
    created_dirs=("$d" ${created_dirs[@]+"${created_dirs[@]}"}); d=$(dirname "$d")
done
mkdir -p "$results_dir" || fail "cannot create $results_dir"
# Hand the directories we created back to the person who ran sudo, at once (never pre-existing ones).
if [ -n "${SUDO_UID:-}" ] && [ -n "${SUDO_GID:-}" ]; then
    for d in ${created_dirs[@]+"${created_dirs[@]}"}; do chown -h "$SUDO_UID:$SUDO_GID" "$d"; done
fi
# Copy to a private temporary file in the results dir, check it, then move it into place without
# overwriting anything: a failed copy leaves no partial result behind (cleanup removes the temp).
tmpf="$results_dir/.$base.tmp.$$"
( set -C; : > "$tmpf" ) 2>/dev/null || { tmpf=""; fail "cannot create a temporary file in $results_dir"; }
cat "$out" > "$tmpf" || fail "cannot copy the result into $results_dir"
if [ -L "$tmpf" ] || [ ! -f "$tmpf" ] || [ ! -s "$tmpf" ]; then fail "the copied result in $results_dir is not a non-empty plain file"; fi
if [ -n "${SUDO_UID:-}" ] && [ -n "${SUDO_GID:-}" ]; then chown -h "$SUDO_UID:$SUDO_GID" "$tmpf" || fail "cannot hand the result file to $SUDO_UID"; fi
dest=""; n=1
while [ "$n" -lt 1000 ]; do
    if [ "$n" -eq 1 ]; then cand="$results_dir/$base.json"; else cand="$results_dir/$base-$n.json"; fi
    if [ ! -e "$cand" ] && [ ! -L "$cand" ]; then
        mv -n "$tmpf" "$cand" 2>/dev/null
        if [ ! -e "$tmpf" ] && [ -f "$cand" ] && [ ! -L "$cand" ]; then dest="$cand"; tmpf=""; break; fi
    fi
    n=$((n + 1))
done
[ -n "$dest" ] || fail "cannot place the result file in $results_dir"
echo "Result copied to $dest"

if grep -q '"opened": *true' "$dest"; then
    echo "PASS: the sound card opened in the background context."
    exit 0
fi
echo "The sound card did NOT open in the background context (\"opened\": false). The result was still saved." >&2
exit 1
