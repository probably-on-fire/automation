#!/bin/bash
# Runs one short `aired-bakeoff probe` as a macOS LaunchDaemon (a background job started by the
# system, with nobody logged in to the screen), copies the result into the results folder, and
# removes everything it made.
#
# Run with sudo:  sudo scripts/probe-launchd-macos.sh --backend cpal --device "MacBook"
#
# Not yet run by its author on a Mac (see docs/bakeoff/README.md).

set -u

usage() {
    cat <<'USAGE'
Usage: probe-launchd-macos.sh --backend <cpal|portaudio|null> --device <name-substring>
                              [--host-api <name>] [--results-dir <dir>] [--bin-dir <dir>]
                              [--seconds <n>] [--dry-run]

  --backend      cpal, portaudio or null (null = no sound card, for a self-test)
  --device       part of the sound card's name (as shown by `aired-bakeoff devices`)
  --host-api     sound system name (default: the backend's own choice)
  --results-dir  where the result goes (default: bakeoff-results/<hostname> in the repository)
  --bin-dir      folder holding aired-bakeoff, aired-output and aired-testsource
                 (default: target/release in the repository)
  --seconds      length of the probe run (default 20; the script waits this + 60 seconds)
  --dry-run      print what would be written and run, and change nothing (no sudo needed)

Must be run with sudo, except with --dry-run.
Exit status: 0 = the sound card opened; 1 = it did not open, or something failed; 2 = bad usage.
USAGE
}

die_usage() { echo "probe-launchd-macos.sh: $1" >&2; echo >&2; usage >&2; exit 2; }
fail() { echo "probe-launchd-macos.sh: $1" >&2; exit 1; }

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

# Make a path absolute without needing it to exist (macOS has no `realpath -m`).
absolute() { case "$1" in /*) printf '%s\n' "$1" ;; *) printf '%s/%s\n' "$PWD" "$1" ;; esac; }
# Text safe inside a property-list <string>.
xml() { printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'; }
# Same cleaning as the harness's file names: keep letters, digits, - and _; the rest become -.
file_part() { local p; p=$(printf '%s' "$1" | LC_ALL=C tr -c 'A-Za-z0-9_-' '-'); [ -n "$p" ] || p="unknown"; printf '%s' "$p"; }

script_dir=$(cd "$(dirname "$0")" && pwd) || fail "cannot find the script's own folder"
repo_root=$(dirname "$script_dir")

if [ -z "$bin_dir" ]; then bin_dir="$repo_root/target/release"; fi
bin_dir=$(absolute "$bin_dir")
if [ -z "$results_dir" ]; then results_dir="$repo_root/bakeoff-results/$(file_part "$(hostname)")"; fi
results_dir=$(absolute "$results_dir")

if [ "$dry_run" -eq 0 ]; then
    [ "$(id -u)" -eq 0 ] || fail "must be run as root (use sudo): a LaunchDaemon can only be installed by root"
    command -v launchctl >/dev/null 2>&1 || fail "launchctl not found: this script is for macOS"
fi
for b in aired-bakeoff aired-output aired-testsource; do
    if [ ! -x "$bin_dir/$b" ]; then
        if [ "$dry_run" -eq 1 ]; then echo "# warning: $bin_dir/$b not found (a real run would stop here)" >&2
        else fail "$bin_dir/$b not found; build first (cargo build --release --workspace) or pass --bin-dir"; fi
    fi
done

stamp=$(date -u +%Y%m%dT%H%M%SZ)
base="probe-background-$(file_part "$backend")-$(file_part "${host_api:-default}")-$stamp"
label="com.aired.probe.$$.$(date +%s)"
plist="/Library/LaunchDaemons/$label.plist"

tmp=""; tmpf=""
loaded=0; cleaned=0
cleanup() {
    [ "$dry_run" -eq 0 ] || return 0
    [ "$cleaned" -eq 0 ] || return 0
    cleaned=1
    if [ "$loaded" -eq 1 ]; then launchctl bootout "system/$label" >/dev/null 2>&1; fi
    rm -f "$plist"
    if [ -n "$tmpf" ]; then rm -f "$tmpf"; fi
    if [ -n "$tmp" ]; then rm -rf "$tmp"; fi
}
trap cleanup EXIT
trap 'echo "interrupted" >&2; exit 130' INT
trap 'echo "terminated" >&2; exit 143' TERM
trap 'echo "hangup" >&2; exit 129' HUP

if [ "$dry_run" -eq 1 ]; then tmp="/private/tmp/aired-probe.XXXXXX"
else tmp=$(mktemp -d /private/tmp/aired-probe.XXXXXX) || fail "cannot make a temporary folder"; fi
out="$tmp/probe.json"
log="$tmp/service.log"

# Seconds, rounded up, plus 60.
secs_int=${seconds%%.*}; [ -n "$secs_int" ] || secs_int=0
case "$seconds" in *.*) secs_int=$((secs_int + 1)) ;; esac
wait_s=$((secs_int + 60))

args_xml="        <string>$(xml "$bin_dir/aired-bakeoff")</string>
        <string>probe</string>
        <string>--backend</string>
        <string>$(xml "$backend")</string>"
if [ -n "$host_api" ]; then
    args_xml="$args_xml
        <string>--host-api</string>
        <string>$(xml "$host_api")</string>"
fi
args_xml="$args_xml
        <string>--device</string>
        <string>$(xml "$device")</string>
        <string>--out</string>
        <string>$(xml "$out")</string>
        <string>--results-dir</string>
        <string>$(xml "$tmp/run")</string>
        <string>--seconds</string>
        <string>$(xml "$seconds")</string>"

plist_text="<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
    <key>Label</key>
    <string>$label</string>
    <key>ProgramArguments</key>
    <array>
$args_xml
    </array>
    <key>WorkingDirectory</key>
    <string>$(xml "$tmp")</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>AIRED_BIN_DIR</key>
        <string>$(xml "$bin_dir")</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>StandardOutPath</key>
    <string>$(xml "$log")</string>
    <key>StandardErrorPath</key>
    <string>$(xml "$log")</string>
</dict>
</plist>"

if [ "$dry_run" -eq 1 ]; then
    echo "DRY RUN: nothing is created, run or removed."
    echo "Would create a temporary folder: $tmp   (real name chosen by mktemp)"
    echo "Would write $plist (owner root:wheel, mode 644) containing:"
    printf '%s\n' "$plist_text" | sed 's/^/    | /'
    echo "Would run:  launchctl bootstrap system $plist"
    echo "Would wait up to $wait_s s for $out to appear and the job to stop."
    echo "Would copy it to $results_dir/$base.json   (a -2, -3 ... is added if that name exists)"
    echo "Would finally run:  launchctl bootout system/$label"
    echo "                    rm -f $plist ; rm -rf $tmp"
    echo "Would exit 0 only if the copied JSON says \"opened\": true."
    exit 0
fi

chmod 755 "$tmp"
printf '%s\n' "$plist_text" > "$plist" || fail "cannot write $plist"
chown root:wheel "$plist" && chmod 644 "$plist" || fail "cannot set owner and mode on $plist"

echo "Starting LaunchDaemon $label (up to $wait_s s)..."
if ! launchctl bootstrap system "$plist"; then
    fail "launchctl bootstrap failed"
fi
loaded=1

# Done when the result file exists and the job is no longer running (it starts at load). Give up
# early only on positive evidence that the job has stopped without a result: launchctl answered
# and reports a state other than "running" (or a last exit code) after we saw it run, or 15 s
# after the start. Any odd or failed answer means: keep waiting until the deadline.
deadline=$((SECONDS + wait_s)); timed_out=1; seen_running=0; start=$SECONDS
while [ "$SECONDS" -lt "$deadline" ]; do
    info=$(launchctl print "system/$label" 2>/dev/null); lrc=$?
    state=""; [ "$lrc" -eq 0 ] && state=$(printf '%s\n' "$info" | sed -n 's/^[[:space:]]*state = //p' | head -n 1)
    if [ "$state" = "running" ]; then
        seen_running=1
    elif [ "$lrc" -eq 0 ] && [ -n "$state" ]; then
        if [ -s "$out" ]; then timed_out=0; break; fi
        if [ "$seen_running" -eq 1 ] || { [ $((SECONDS - start)) -gt 15 ] && printf '%s\n' "$info" | grep -q 'last exit code'; }; then
            echo "The job stopped without writing a result." >&2
            timed_out=0; break
        fi
    fi
    sleep 1
done
[ "$timed_out" -eq 0 ] || echo "Timed out after $wait_s s; stopping the job." >&2

# Stop the job now, so nothing is still running while we read the files.
launchctl bootout "system/$label" >/dev/null 2>&1
loaded=0

[ -s "$log" ] && { echo "--- what the job printed ---"; cat "$log"; echo "----------------------------"; }
[ -s "$out" ] || fail "the probe wrote no result file; nothing copied"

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
