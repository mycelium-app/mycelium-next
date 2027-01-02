#!/usr/bin/env bash
# test_all.sh [results folder]
#
# Checks the whole workspace, then runs every test program, some of them at a time, and each
# test that failed once more alone. Takes half an hour with a warm compile cache, longer
# without, and 30 GB of disk. Ends with 0 if every test passed, if need be alone.
#
# In the results folder, ./test-results/<commit> if none is named:
#   summary        the steps with their codes, and the counts
#   passed-alone   tests that failed beside others and passed alone
#   still-failing  tests that failed twice
#   out/           what each program printed
# CRATES            only the tests of these crates, such as "runtime_server swarm_app"
# PROGRAMS          how many test programs run at once; 2 if unset
# CARGO_BUILD_JOBS  how many crates compile at once; 4 if unset
# CARGO_TARGET_DIR  as for cargo
# TMPDIR            where the tests make their folders. Keep it short: they make sockets there
#
# needs: mise 2026 or newer, which brings Rust, mold, sccache, restic, OpenBao and nono in the
#        versions of mise.toml (run `mise install` once)
#        jq 1.6 or newer (tried with 1.7), git 2.35 or newer, git-lfs 3, GNU coreutils 9,
#        bubblewrap or user namespaces, and a C compiler
set -uo pipefail

case ${1:-} in
  -h | --help) sed -n '2,/^set /{/^set /d;s/^# \{0,1\}//;p}' "$0"; exit 0 ;;
esac
for tool in mise jq git git-lfs timeout xargs; do
  command -v "$tool" > /dev/null || { echo "$tool is missing. See --help" >&2; exit 2; }
done
cd "$(dirname "$0")/.." || exit 2
commit=$(git rev-parse --short=12 HEAD)
results=$(realpath -m "${1:-test-results/$commit}")
[ ! -e "$results" ] || { echo "$results is there already" >&2; exit 2; }
mkdir -p "$results/out"
export results CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4} CARGO_PROFILE_DEV_DEBUG=0 RUST_BACKTRACE=0

note() {
  echo "$2 $1 $(date -u +%T) UTC" | tee -a "$results/summary"
}

step() {
  local name=$1 code
  shift
  mise exec -- scripts/cached.sh "$@" > "$results/$name.log" 2>&1
  code=$?
  note "$name" "$code"
  return "$code"
}

run() {
  cd "$1" || exit
  CARGO_MANIFEST_DIR=$1 timeout 900 "$2" > "$results/out/$(basename "$2")" 2>&1
  echo "$? $1 $2" >> "$results/programs-ended"
}
export -f run

packages=(--workspace)
if [ -n "${CRATES:-}" ]; then
  read -ra crates <<< "$CRATES"
  packages=("${crates[@]/#/--package=}")
fi

[ -z "$(git status --porcelain --untracked-files=no)" ] || echo "With changes that are not committed" | tee -a "$results/summary"
note "start of $commit" 0
step check cargo check --locked "${packages[@]}" --all-targets --keep-going --message-format=short ||
  { tail -n 20 "$results/check.log"; exit 1; }
step build bash -c 'cargo test --locked "$@" --no-run --message-format=json > "$results/build.json"' \
  _ "${packages[@]}" || { tail -n 20 "$results/build.log"; exit 1; }
jq -r 'select(.executable != null and .profile.test)
  | (.manifest_path | rtrimstr("/Cargo.toml")) + " " + .executable' \
  "$results/build.json" | sort -u > "$results/programs"
[ -s "$results/programs" ] || { echo "There are no tests to run" >&2; exit 1; }
mise exec -- xargs -a "$results/programs" -L1 -P"${PROGRAMS:-2}" bash -c 'run "$@"' _
note "tests" 0

touch "$results/passed-alone" "$results/still-failing"
while read -r code folder program; do
  [ "$code" != 0 ] || continue
  name=$(basename "$program")
  failed=$(sed -n '/^failures:$/,$p' "$results/out/$name" | grep -E '^    [a-z]' | sort -u | tr -d ' ')
  if [ -z "$failed" ]; then
    echo "$name ended with $code" >> "$results/still-failing"
    continue
  fi

  for test in $failed; do
    if (cd "$folder" && CARGO_MANIFEST_DIR=$folder mise exec -- timeout 300 "$program" --exact "$test" \
      > "$results/out/$name.${test//:/_}" 2>&1 < /dev/null); then
      echo "$name $test" >> "$results/passed-alone"
    else
      echo "$name $test" >> "$results/still-failing"
    fi
  done
done < "$results/programs-ended"

while read -r _ _ program; do
  grep -h '^test result' "$results/out/$(basename "$program")"
done < "$results/programs-ended" |
  awk '{ passed += $4; failed += $6; ignored += $8 }
    END { print passed + 0 " passed, " failed + 0 " failed, " ignored + 0 " ignored" }' |
  tee -a "$results/summary"
echo "$(wc -l < "$results/passed-alone") of the failed ones passed alone, $(wc -l < "$results/still-failing") failed again" |
  tee -a "$results/summary"
[ ! -s "$results/still-failing" ] || { cat "$results/still-failing"; exit 1; }
