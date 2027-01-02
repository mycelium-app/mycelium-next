#!/usr/bin/env bash
# swipes.sh [single swipes] [runs of 12]
#
# Measures how far quick swipes go in the long chat of the app that join.sh installed: single
# ones, each after the last has come to rest, and runs of 12 without a pause from the newest
# message. 24 single swipes and 3 runs unless given, in about 4 minutes. The app reaches the
# network through a slow line, 100 ms each way and 200 KB a second.
#
# A swipe is 1,300 pixels down in 80 ms and drags about 5 messages by itself. Below zero it
# went the wrong way, and with fewer than 10 messages it stopped at once.
#
# The load of the machine changes the result. Compare two apps in the same hour, and start
# emulator.sh again for each.
#
# Expects:
#   ANDROID_HOME     the SDK, with platform-tools 37.0
#   node             22
# TRIAL_DIR, EMULATOR_PORT and RELAY_PORT as for emulator.sh.
set -euo pipefail
. "$(dirname "$0")/common.sh"
help_if_asked "$@"
: "${ANDROID_HOME:?name the folder of the SDK}"
singles=${1:-24}
runs=${2:-3}

newest_seen() {
  local seen
  seen=$(controls | grep -o 'Count [0-9]* of' | head -1 | grep -o '[0-9]*') || true
  [ -n "$seen" ] || fail "The screen shows no message of the long chat"
  echo "$seen"
}

swipe() { device shell input swipe 540 600 540 1900 80; }

node "$root/scripts/android/slow_line.mjs" "$slow" "$relay" &
line=$!
trap 'kill "$line"' EXIT
device shell am force-stop "$app"
device reverse "tcp:$relay" "tcp:$slow" >/dev/null
device shell am start -W -n "$app/.MainActivity" >/dev/null
wait_for "Count the herons"
sleep 3
tap "Count the herons"
wait_for "Count 4000 of"

was=$(newest_seen)
went=()
for _ in $(seq "$singles"); do
  swipe
  sleep 3
  now=$(newest_seen)
  went+=($((was - now)))
  was=$now
done
echo "single swipes: ${went[*]}"
printf '%s\n' "${went[@]}" | sort -n | awk '
  { all[NR] = $1; if ($1 < 0) wrong++; else if ($1 < 10) stopped++ }
  END { printf "of %d: %d the wrong way, %d stopped at once, median %s messages\n", NR, wrong, stopped, (all[int((NR + 1) / 2)] + all[int(NR / 2) + 1]) / 2 }'

for run in $(seq "$runs"); do
  if shows "Jump to latest"; then
    tap "Jump to latest"
  fi

  sleep 3
  was=$(newest_seen)
  for _ in $(seq 12); do
    swipe
  done
  sleep 8
  now=$(newest_seen)
  echo "12 swipes, run $run: $((was - now)) messages"
done
