#!/usr/bin/env bash
# Runs ordinary coding under the Isolated policy, with and without containers.
#
#   heavy mise exec -- crates/runtime_sandbox/tests/ordinary_work.sh <runtime_sandbox>
#
# Needs `nono`, cargo, node, pnpm, java and gradle on the path, and tries Postgres if
# `initdb` is there. The internet is
# used only to fill the caches first, which Isolated has no access to.
set -euo pipefail

sandbox=$(realpath "$1")
policy=$(cat "$(dirname "$(realpath "$0")")/isolated.json")
root=$(realpath "$(mktemp -d /var/tmp/ordinary-work.XXXXXX)")
trap 'rm -rf "$root"' EXIT
chat=$root/chat
mkdir -p "$chat"/{node,rust/src,java/src/main/java,git,home} "$root/server"

program() { realpath "$(command -v "$1")"; }
java_home=$(dirname "$(dirname "$(program java)")")
node_folder=$(dirname "$(dirname "$(program node)")")
pnpm_folder=$(dirname "$(program pnpm)")
gradle_folder=$(dirname "$(dirname "$(program gradle)")")
rust_folder=$(realpath "$(rustc --print sysroot)")
postgres_folder= postgres_read=
if command -v initdb > /dev/null; then
  postgres_folder=$(dirname "$(dirname "$(program initdb)")")
  postgres_read=", \"$postgres_folder\""
  PATH=$postgres_folder/bin:$PATH
fi
PATH=$rust_folder/bin:$node_folder/bin:$pnpm_folder:$gradle_folder/bin:$java_home/bin:$PATH

variables="export HOME='$chat/home' CARGO_HOME='$chat/cargo' GRADLE_USER_HOME='$chat/gradle' \
JAVA_HOME='$java_home' npm_config_store_dir='$chat/store' CI=1 NO_COLOR=1; cd '$chat'"

cat > "$chat/node/package.json" <<'J'
{ "name": "orion", "private": true, "type": "module",
  "devDependencies": { "tsx": "4", "vitest": "4" } }
J
echo 'strictDepBuilds: false' > "$chat/node/pnpm-workspace.yaml"
echo 'const works: string = "tsx works"; console.log(works);' > "$chat/node/main.ts"
cat > "$chat/node/sum.test.ts" <<'J'
import { expect, test } from "vitest";
test("adds", () => expect(1 + 1).toBe(2));
J
cat > "$chat/node/child.mjs" <<'J'
import { execFileSync, fork } from "node:child_process";
if (process.send) {
  process.send("hello");
  process.disconnect();
} else {
  console.log(execFileSync("uname").toString());
  fork(import.meta.filename).on("message", (text) => console.log(text));
}
J
cat > "$chat/rust/Cargo.toml" <<'J'
[package]
name = "willow"
version = "0.1.0"
edition = "2024"
[dependencies]
itoa = "1"
J
cat > "$chat/rust/src/main.rs" <<'J'
fn main() { println!("{}", itoa::Buffer::new().format(1)); }
#[test]
fn adds() { assert_eq!(1 + 1, 2); }
J
echo 'plugins { java }' > "$chat/java/build.gradle.kts"
echo 'rootProject.name = "atlas"' > "$chat/java/settings.gradle.kts"
echo 'class Main {}' > "$chat/java/src/main/java/Main.java"
cat > "$chat/servers.py" <<'J'
import asyncio, multiprocessing, tempfile

def add(queue):
    queue.put("python works")

async def answer(reader, writer):
    writer.write(await reader.readline())
    writer.close()

async def ask(place):
    server = await asyncio.start_unix_server(answer, place)
    reader, writer = await asyncio.open_unix_connection(place)
    writer.write(b"hello\n")
    assert await reader.readline() == b"hello\n"
    server.close()

if __name__ == "__main__":
    asyncio.run(ask(tempfile.mkdtemp() + "/server"))
    multiprocessing.set_start_method("forkserver")
    with multiprocessing.Manager() as manager:
        queue = manager.Queue()
        process = multiprocessing.Process(target=add, args=(queue,))
        process.start()
        print(queue.get(timeout=30))
        process.join()
J
git -c init.defaultBranch=main init -q "$chat/git"
echo text > "$chat/git/file"

pnpm_install="cd node && rm -rf node_modules && pnpm install"
gradle_build="cd java && rm -rf build .gradle && gradle --offline --no-watch-fs"
bash -c "$variables; ($pnpm_install); (cd rust && cargo fetch); \
  (cd java && gradle build --no-daemon)" > "$root/prepare.txt" 2>&1 \
  || { tail -30 "$root/prepare.txt"; exit 1; }

python3 -Ic 'import socket, sys
for path in sys.argv[1:]: socket.socket(socket.AF_UNIX).bind(path)' \
  "$root/server/approvals"

run() {
  local containers=$1 command=$2
  cat > "$root/server/settings.json" <<J
{ "nono": "$(program nono)", "folder": "$chat", "private_folder": "$root/private",
  "hidden_folders": ["$root/server", "$root/private"], "approvals": "$root/server/approvals",
  "harness": {
    "read": ["$java_home", "$node_folder", "$pnpm_folder", "$gradle_folder",
      "$rust_folder"$postgres_read] },
  "policy": ${policy/\"containers\": false/\"containers\": $containers} }
J
  timeout -k 5 240 env -i PATH="$PATH" HOME="$HOME" USER="${USER:-sam}" LANG=C.UTF-8 \
    "$sandbox" run "$root/server/settings.json" -- \
    /bin/bash -c "$variables; $command" > "$root/output.txt" 2>&1 < /dev/null
}

try() {
  local name=$1 command=$2 containers label code
  for containers in false true; do
    label=$([ "$containers" = false ] && echo "isolated" || echo "containers")
    code=0
    run "$containers" "$command" || code=$?
    if [ "$code" = 0 ]; then
      printf '%-26s %-10s works\n' "$name" "$label"
    else
      printf '%-26s %-10s FAILS (%s)\n' "$name" "$label" "$code"
      grep -v '^ *$' "$root/output.txt" | tail -12 | cut -c1-300 | sed 's/^/    /'
    fi
  done
}

try "node child process" "node node/child.mjs | grep hello"
try "pnpm install" "$pnpm_install --offline --frozen-lockfile"
try "tsx" "cd node && node_modules/.bin/tsx main.ts"
try "node --import tsx" "cd node && node --import tsx main.ts"
try "vitest" "cd node && node_modules/.bin/vitest run"
try "cargo build" "cd rust && cargo build --offline && target/debug/willow"
try "cargo test" "cd rust && cargo test --offline"
try "gradle build" "$gradle_build build"
try "gradle build, no daemon" "$gradle_build --no-daemon build"
try "git commit" "cd git && git add file && \
  git -c user.name=Sam -c user.email=sam@example.com commit -q --allow-empty -m test"
try "python servers" "python3 servers.py | grep works"
if [ -n "$postgres_folder" ]; then
  try "postgres" "rm -rf pg && initdb -D pg -A peer > /dev/null && \
    pg_ctl -D pg -w -l pg/log -o \"-k '$chat/pg' -c listen_addresses=''\" start && \
    psql -h '$chat/pg' -d postgres -Atc 'select 1' | grep 1 && pg_ctl -D pg -w stop"
else
  echo "postgres                   not tried: there is no initdb on the path"
fi
if [ -S /nix/var/nix/daemon-socket/socket ]; then
  try "nix daemon" "nix --extra-experimental-features nix-command store ping --store daemon"
else
  echo "nix daemon                 not tried: this machine has none"
fi
