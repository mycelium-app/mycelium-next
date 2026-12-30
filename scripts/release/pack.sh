#!/usr/bin/env bash
# pack.sh <built package> <version> <folder>: writes the two files of a GitHub release.
set -euo pipefail
package=$(realpath "$1") version=$2
mkdir -p "$3"
out=$(realpath "$3")
root=$(realpath "$(dirname "$0")/../..")
work=$(mktemp -d)
trap 'chmod -R u+w "$work"; rm -rf "$work"' EXIT

programs=$work/mycelium-runtime-$version
mkdir -p "$programs/bin"
for program in "$package"/bin/*; do
  name=$(basename "$program")
  unwrapped=$package/bin/.$name-wrapped
  [ ! -e "$unwrapped" ] || program=$unwrapped
  install -m 755 "$program" "$programs/bin/$name"
done

archive=mycelium-runtime-$version-x86_64-linux.tar.xz
tar -C "$work" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@1 \
  -c "mycelium-runtime-$version" | xz -T4 -3 > "$out/$archive"
sha256=$(sha256sum "$out/$archive" | cut -d' ' -f1)

flake=$work/mycelium-next
mkdir -p "$flake/apps"
sed -e "s|@VERSION@|$version|" -e "s|@ARCHIVE@|$archive|" -e "s|@SHA256@|$sha256|" \
  -e "s|@BUILT@|$(cat "$package/share/mycelium-runtime/built")|" \
  "$root/nix/release/flake.nix" > "$flake/flake.nix"
cp "$root/nix/package.nix" "$root/nix/service.nix" "$flake/"
install -m 644 -t "$flake/apps" "$package"/share/mycelium-runtime/apps/*.json
jq 'del(.nodes.crane, .nodes.root.inputs.crane)' "$root/flake.lock" > "$flake/flake.lock"
tar -C "$work" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@1 \
  -czf "$out/mycelium-next-flake.tar.gz" mycelium-next
(cd "$out" && sha256sum "$archive" mycelium-next-flake.tar.gz)
