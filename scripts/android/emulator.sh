#!/usr/bin/env bash
# emulator.sh [build]
#
# Runs an Android emulator beside a network of one machine with a pretend agent, for join.sh
# and swipes.sh, until it is stopped with Ctrl+C or by stop.sh. Makes the emulator if it is
# missing. With "build" it only compiles the network, which takes minutes the first time.
#
# The network is a test of runtime_server. While this runs, its file is linked into
# crates/runtime_server/tests.
#
# Expects:
#   ANDROID_HOME     the SDK, with emulator 37.1, platform-tools 37.0, cmdline-tools and the
#                    package "system-images;android-34;google_apis;x86_64"
#   JAVA_HOME        a JDK 21, to make the emulator
#   mise             with the tools of mise.toml
#   node             22
#   PYTHON           Python 3.12 with segno 1.6 and pillow 13 (python3)
#   /dev/kvm         that this user may open
#
# Settings, with their defaults:
#   TRIAL_DIR        where the emulator and its files are (target/android_trial)
#   EMULATOR_PORT    5580
#   RELAY_PORT       3490. The slow line to it takes the port two above
#   SWAP_START       80: starts only while less of the swap is used, in percent
#   SWAP_STOP        90: stops the emulator once this much is used
set -euo pipefail
. "$(dirname "$0")/common.sh"
help_if_asked "$@"
: "${ANDROID_HOME:?name the folder of the SDK}"
what=${1:-run}
case $what in
  build | run) ;;
  *) fail "Unknown: $what" ;;
esac

mkdir -p "$work"
work=$(cd "$work" && pwd)
link=$root/crates/runtime_server/tests/android_trial.rs
if [ -e "$link" ]; then
  fail "$link is there already: an emulator of this checkout runs, or ended without cleaning up"
fi

ln -s ../../../scripts/android/network.rs "$link"
network=
emulator=
finish() {
  if [ -n "$emulator" ] && kill -0 "$emulator" 2>/dev/null; then
    device emu kill >/dev/null 2>&1 || kill "$emulator"
    wait "$emulator" || true
  fi

  if [ -n "$network" ] && kill -0 "$network" 2>/dev/null; then
    echo quit >> "$work/orders"
    wait "$network" || true
  fi

  rm -f "$link"
}
trap finish EXIT
trap 'exit 0' INT TERM

cd "$root"
mise exec -- cargo test --jobs 4 -p runtime_server --test android_trial --no-run
for program in acp_mock runtime_keeper; do
  mise exec -- cargo build --jobs 4 -p "$program" --bin "$program"
done
[ "$what" = run ] || exit 0

used=$(swap_used)
[ "$used" -lt "${SWAP_START:-80}" ] || fail "$used% of the swap is used"

export ANDROID_AVD_HOME=$work/avd
if [ ! -e "$ANDROID_AVD_HOME/mycelium_trial.ini" ]; then
  mkdir -p "$ANDROID_AVD_HOME"
  echo no | "$ANDROID_HOME/cmdline-tools/latest/bin/avdmanager" create avd --name mycelium_trial \
    --package 'system-images;android-34;google_apis;x86_64' --device pixel_6
fi

rm -f "$work/said" "$work/orders"
"${PYTHON:-python3}" -I "$root/scripts/android/camera.py" "$work/camera.png"
TRIAL_DIR=$work RELAY_PORT=$relay mise exec -- cargo test --offline -p runtime_server \
  --test android_trial -- --ignored --nocapture > "$work/network.log" 2>&1 &
network=$!
"$ANDROID_HOME/emulator/emulator" -avd mycelium_trial -port "$port" -no-window -no-audio \
  -no-boot-anim -no-snapshot -gpu lavapipe -memory 2048 -cores 4 \
  -camera-back "imagefile:$work/camera.png" > "$work/emulator.log" 2>&1 &
emulator=$!

is_ready=
while kill -0 "$emulator" 2>/dev/null; do
  kill -0 "$network" 2>/dev/null || fail "The network ended. See $work/network.log"
  used=$(swap_used)
  [ "$used" -lt "${SWAP_STOP:-90}" ] || fail "Stopped: $used% of the swap is used"
  if [ -z "$is_ready" ] && [ -e "$work/said" ] &&
    [ "$(WITHIN=5 device shell getprop sys.boot_completed 2>/dev/null)" = 1 ]; then
    is_ready=yes
    echo "ready"
  fi

  sleep 2
done
echo "The emulator ended. See $work/emulator.log"
