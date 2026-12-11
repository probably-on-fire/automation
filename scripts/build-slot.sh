#!/bin/sh
# Runs one command while holding one of two build slots, so that at most two heavy builds run
# at once on this machine across every Aired worktree. The command runs under `nice -n 15`
# with CARGO_BUILD_JOBS=4. Waits (checking every 5 seconds) while both slots are taken.
#
#   scripts/build-slot.sh cargo test --workspace
#
# A slot is the lock file ~/.cache/aired-build-slot.1 or .2. When ~/.aired exists (the build
# team's older script, ~/.aired/build-slot.sh), slot N also takes ~/.aired/build-slot-N.lock,
# so callers of either script share the same two slots.
set -u
export CARGO_BUILD_JOBS=4

if [ "$#" -eq 0 ]; then
  echo "usage: $0 <command> [arguments...]" >&2
  exit 2
fi

slots="$HOME/.cache"
older="$HOME/.aired"
mkdir -p "$slots" || exit 1

while :; do
  for n in 1 2; do
    exec 8>"$slots/aired-build-slot.$n"
    if flock -n 8; then
      if [ ! -d "$older" ]; then
        exec nice -n 15 "$@"
      fi
      exec 9>"$older/build-slot-$n.lock"
      if flock -n 9; then
        exec nice -n 15 "$@"
      fi
      exec 9>&-
    fi
    exec 8>&-
  done
  sleep 5
done
