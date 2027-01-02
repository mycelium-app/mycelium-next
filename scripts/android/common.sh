# What the scripts of this folder share. Not to be run.
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
work=${TRIAL_DIR:-$root/target/android_trial}
port=${EMULATOR_PORT:-5580}
relay=${RELAY_PORT:-3490}
slow=$((relay + 2))
app=mycelium.chats

help_if_asked() {
  if [ "${1:-}" = --help ] || [ "${1:-}" = -h ]; then
    sed -n '2,/^[^#]/s/^# \{0,1\}//p' "$0"
    exit 0
  fi
}

fail() { echo "$*" >&2; exit 1; }

device() { timeout "${WITHIN:-30}" "$ANDROID_HOME/platform-tools/adb" -s "emulator-$port" "$@"; }

swap_used() { free -m | awk '/^Swap/ { print $2 ? int($3 * 100 / $2) : 0 }'; }

controls() { device exec-out uiautomator dump /dev/tty | sed 's/></>\n</g'; }

shows() {
  local seen
  seen=$(controls)
  [[ $seen == *"\"$1"* ]]
}

wait_for() {
  for _ in $(seq 30); do
    shows "$1" && return
    sleep 1
  done
  fail "The screen never showed \"$1\""
}

tap() {
  local bounds left top right bottom
  bounds=$(controls | grep -F "\"$1" | tail -1 | sed -n 's/.*bounds="\[\([0-9]*\),\([0-9]*\)\]\[\([0-9]*\),\([0-9]*\)\]".*/\1 \2 \3 \4/p') || true
  [ -n "$bounds" ] || fail "The screen does not show \"$1\""
  read -r left top right bottom <<< "$bounds"
  device shell input tap $(((left + right) / 2)) $(((top + bottom) / 2))
}

order() {
  local before
  before=$(grep -c '^> ' "$work/said") || true
  echo "$*" >> "$work/orders"
  for _ in $(seq 60); do
    [ "$(grep -c '^> ' "$work/said")" -gt "$before" ] && { tail -1 "$work/said"; return; }
    sleep 1
  done
  fail "The network did not answer \"$*\""
}
