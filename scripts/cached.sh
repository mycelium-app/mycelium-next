#!/usr/bin/env bash
# Runs a command with one compile cache for every worktree of this machine:
#   heavy mise exec -- scripts/cached.sh cargo check -p <crate> --all-targets
set -uo pipefail

folder=$(mktemp -d /tmp/rt-sccache.XXXXXX)
export SCCACHE_SERVER_UDS=$folder/socket SCCACHE_IDLE_TIMEOUT=0 SCCACHE_CACHE_SIZE=15G
export SCCACHE_DIR=${XDG_CACHE_HOME:-$HOME/.cache}/rt-sccache CARGO_INCREMENTAL=0

if sccache --start-server >/dev/null; then
  export RUSTC_WRAPPER=sccache
fi

"$@"
code=$?
sccache --stop-server | grep -E 'Cache (hits|misses)  ' || true
rm -rf -- "$folder"
exit "$code"
