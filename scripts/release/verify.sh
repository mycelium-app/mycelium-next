#!/usr/bin/env bash
# verify.sh <version>: installs the newest published release into an empty Nix store, checks
# that it is this version, and starts it. Without user namespaces it installs into the store
# of this machine and builds it there once more. Then it installs the release with install.sh
# in Ubuntu 22.04, and checks that the apps for Android can be downloaded.
# GITHUB_TOKEN    optional: Nix uses it for GitHub, which limits anonymous requests
set -euo pipefail
version=$1
address=github:mycelium-app/mycelium-next/nix
work=$(mktemp -d -p "${TMPDIR:-/var/tmp}")
trap 'chmod -R u+w "$work"; rm -rf "$work"' EXIT
export HOME=$work/home XDG_CACHE_HOME=$work/cache
mkdir "$HOME"
cd "$HOME"
if [ -n "${GITHUB_TOKEN:-}" ]; then
  export NIX_CONFIG="${NIX_CONFIG:+$NIX_CONFIG
}extra-access-tokens = github.com=$GITHUB_TOKEN"
fi
nix() { command nix --extra-experimental-features 'nix-command flakes' "$@"; }

store=(--store "$work/store")
if ! unshare --user --map-root-user --mount true 2> /dev/null; then
  echo "No user namespaces here: using the store of this machine"
  store=()
fi

install() {
  nix build "$address" "${store[@]}" --no-link --print-out-paths -L "$@" \
    > "$work/path" 2>> "$work/log" || { tail -40 "$work/log"; exit 1; }
}

started=$(date +%s)
install
[ ${#store[@]} -gt 0 ] || install --rebuild
grep -q -- "-mycelium-runtime-$version$" "$work/path" ||
  { echo "This is not $version: $(cat "$work/path")"; exit 1; }
echo "Installed in $(($(date +%s) - started)) s: $(cat "$work/path")"
grep -E "^building|will be built" -A20 "$work/log" | grep -o "[a-z0-9]*-[^/' ]*\.drv" | sort -u || true
if grep -E "Compiling|rustc|cargo" "$work/log"; then
  echo "Something of Runtime was compiled"
  exit 1
fi
nix path-info "${store[@]}" -Sh "$(cat "$work/path")"
nix shell "${store[@]}" "$address" -c sh -c '
  for program in runtime_server chats_app runtime_sandbox runtime_mcp; do
    "$program" --help > /dev/null 2>&1; code=$?
    echo "$program --help: $code"
    [ "$code" -lt 126 ] || exit 1
  done'

echo "Installing it with install.sh in Ubuntu 22.04"
docker run --rm -i ubuntu:22.04 bash -euo pipefail -s "$version" <<'EOF'
apt-get update -qq > /dev/null
apt-get install -y -qq curl xz-utils git bubblewrap > /dev/null 2>&1
useradd -m sam
cd /home/sam
su sam -c 'curl -fsSL https://raw.githubusercontent.com/mycelium-app/mycelium-next/main/install.sh | sh'
[ "$(su sam -c '~/.local/bin/runtime_server --version')" = "runtime_server $1" ]
for tool in "claude-agent-acp --cli --version" "codex-acp cli -V" "opencode --version" \
  "vibe-acp --version" "nono --version" "restic version"; do
  su sam -c "~/.local/share/mycelium-runtime/current/tools/bin/$tool" < /dev/null
done
EOF

echo "Downloading the apps for Android"
for app in mycelium-chats.apk mycelium-workspaces.apk; do
  curl -fsSL -o "$work/$app" \
    "https://github.com/mycelium-app/mycelium-next/releases/latest/download/$app"
  unzip -tq "$work/$app"
done
