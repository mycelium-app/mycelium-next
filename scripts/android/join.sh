#!/usr/bin/env bash
# join.sh <Chats as an APK> [name of the phone]
#
# Installs Chats in the emulator of emulator.sh, without what it kept before, and joins it to
# the network there through the camera. The network then starts a chat of 4,000 messages,
# "Count the herons". The name of the phone is willow unless given.
#
# "heavy mise exec -- crates/phone_android/build.sh debug" makes the APK, in
# crates/chats_android/android/build/outputs/apk/debug. A signed APK is for arm64, which this
# emulator translates, so its speed says little.
#
# Expects:
#   ANDROID_HOME     the SDK, with platform-tools 37.0
#   PYTHON           Python 3.12 with segno 1.6 and pillow 13 (python3)
# TRIAL_DIR, EMULATOR_PORT and RELAY_PORT as for emulator.sh.
set -euo pipefail
. "$(dirname "$0")/common.sh"
help_if_asked "$@"
: "${ANDROID_HOME:?name the folder of the SDK}"
apk=${1:?name the APK}
name=${2:-willow}
camera() { "${PYTHON:-python3}" -I "$root/scripts/android/camera.py" "$work/camera.png" "$@"; }

echo "waiting for the emulator"
for _ in $(seq 150); do
  [ -e "$work/said" ] && [ "$(device shell getprop sys.boot_completed 2>/dev/null)" = 1 ] && break
  sleep 2
done
[ "$(device shell getprop sys.boot_completed)" = 1 ] || fail "The emulator does not run"

order say Count the herons
device shell svc power stayon true
device shell input keyevent WAKEUP
device shell wm dismiss-keyguard
device shell settings put global hide_error_dialogs 1
device uninstall "$app" >/dev/null 2>&1 || true
WITHIN=300 device install "$apk" | tail -1
for permission in CAMERA POST_NOTIFICATIONS; do
  device shell pm grant "$app" "android.permission.$permission"
done
device shell dumpsys deviceidle whitelist "+$app" >/dev/null

order invite
camera "$work/code"
device reverse "tcp:$relay" "tcp:$relay" >/dev/null
device shell am start -W -n "$app/.MainActivity" | grep -E 'Status|WaitTime'
wait_for "They match"
camera
tap "They match"
answer=$(order confirm "$name")
echo "$answer"
[[ $answer == Ok* ]] || fail "The network did not take the phone"
wait_for "Count the herons"
echo "joined"
