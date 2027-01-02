#!/usr/bin/env bash
# stop.sh
#
# Stops the emulator that emulator.sh runs. The network ends with it.
#
# Expects ANDROID_HOME, the SDK with platform-tools 37.0. EMULATOR_PORT as for emulator.sh.
set -euo pipefail
. "$(dirname "$0")/common.sh"
help_if_asked "$@"
: "${ANDROID_HOME:?name the folder of the SDK}"
device emu kill
