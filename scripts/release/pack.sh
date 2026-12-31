#!/usr/bin/env bash
# pack.sh <built package> <folder>: writes the files of a GitHub release.
set -euo pipefail
package=$(realpath "$1")
version=$("$package/bin/runtime_server" --version)
version=${version#runtime_server }
[ "$version" != 0.0.0 ] || { echo "$package is a development build" >&2; exit 1; }
mkdir -p "$2"
out=$(realpath "$2")
root=$(realpath "$(dirname "$0")/../..")
work=$(mktemp -d)
trap 'chmod -R u+w "$work"; rm -rf "$work"' EXIT

pack() {
  tar -C "$1" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@1 \
    --mode=u+rw,go-w -c "$2"
}

programs=$work/mycelium-runtime-$version
mkdir -p "$programs/bin"
for program in "$package"/bin/*; do
  name=$(basename "$program")
  unwrapped=$package/bin/.$name-wrapped
  [ ! -e "$unwrapped" ] || program=$unwrapped
  install -m 755 "$program" "$programs/bin/$name"
done

archive=mycelium-runtime-$version-x86_64-linux.tar.xz
pack "$work" "mycelium-runtime-$version" | xz -T4 -3 > "$out/$archive"
sha256=$(sha256sum "$out/$archive" | cut -d' ' -f1)

tools=$root/nix/portable/tools.json
if ! diff <("$root/scripts/release/versions.sh" "$package" | sort) <(jq -r '
  .[] | "\(.name) \(.version)",
    (.name as $name | .downloads[1:][] |
      "\($name)/\(.to) \(.address | capture("-(?<version>[0-9.]+)\\.tgz$").version)")
  ' "$tools" | sort) >&2; then
  echo "Make $tools again with scripts/release/tools.sh: the package has other versions" >&2
  exit 1
fi

from_nixpkgs() {
  nix --extra-experimental-features 'nix-command flakes' \
    build --inputs-from "$root" "nixpkgs#$1" --no-link --print-out-paths
}

patchelf=$(from_nixpkgs patchelf)/bin/patchelf
aws_lc=$(nix --extra-experimental-features 'nix-command flakes' \
  build "$root#aws-lc-for-older-glibc.out" --no-link --print-out-paths)
portable=$work/portable/mycelium-runtime-$version
shared=$portable/share/mycelium-runtime
mkdir -p "$portable/lib" "$portable/tools" "$shared/apps"
cp -r "$programs/bin" "$portable/bin"
rm "$portable"/bin/*_app
cp -r "$root/nix/portable/bin" "$portable/tools/bin"
install -m 644 -t "$shared" "$tools" "$root"/nix/portable/*.service
install -m 644 -t "$shared/apps" "$package"/share/mycelium-runtime/apps/*.json
install -m 644 "$package/share/mycelium-runtime/built" "$shared/built"
touch "$shared/portable"

take_libraries() {
  local folders library found
  folders="$aws_lc/lib $("$patchelf" --print-rpath "$1" | tr : ' ')"
  for library in $("$patchelf" --print-needed "$1"); do
    case $library in
      libc.so.6 | libm.so.6 | libgcc_s.so.1 | ld-linux-x86-64.so.2) continue ;;
    esac
    [ ! -e "$portable/lib/$library" ] || continue
    found=$(find $folders -maxdepth 1 -name "$library" -print -quit)
    [ -n "$found" ] || { echo "$1 needs $library, which is not there" >&2; exit 1; }
    install -m 755 "$found" "$portable/lib/$library"
    take_libraries "$portable/lib/$library"
  done
}

for program in "$portable"/bin/*; do
  take_libraries "$program"
  "$patchelf" --set-interpreter /lib64/ld-linux-x86-64.so.2 --set-rpath "\$ORIGIN/../lib" "$program"
done
for library in "$portable"/lib/*; do
  "$patchelf" --set-rpath "\$ORIGIN" "$library"
done
install -D -m 755 -t "$portable/lib/node" "$(from_nixpkgs stdenv.cc.cc.lib)/lib/libatomic.so.1"
"$patchelf" --remove-rpath "$portable/lib/node/libatomic.so.1"
newest=$(find "$portable/bin" "$portable/lib" -type f -exec objdump -T {} + | grep -oP 'GLIBC_\K2[0-9.]*' | sort -Vu | tail -1)
if [ "$(printf '%s\n' "$newest" 2.35 | sort -V | tail -1)" != 2.35 ]; then
  echo "The programs need glibc $newest, and Ubuntu 22.04 has 2.35" >&2
  exit 1
fi

portable_archive=mycelium-runtime-$version-portable-x86_64-linux.tar.xz
pack "$work/portable" "mycelium-runtime-$version" | xz -T4 -3 > "$out/$portable_archive"
(cd "$out" && sha256sum "$portable_archive" > "$portable_archive.sha256")
echo "$version" > "$out/latest"

flake=$work/mycelium-next
mkdir -p "$flake/apps"
sed -e "s|@VERSION@|$version|" -e "s|@ARCHIVE@|$archive|" -e "s|@SHA256@|$sha256|" \
  -e "s|@BUILT@|$(cat "$package/share/mycelium-runtime/built")|" \
  "$root/nix/release/flake.nix" > "$flake/flake.nix"
cp "$root/nix/package.nix" "$root/nix/service.nix" "$flake/"
install -m 644 -t "$flake/apps" "$package"/share/mycelium-runtime/apps/*.json
jq 'del(.nodes.crane, .nodes.root.inputs.crane)' "$root/flake.lock" > "$flake/flake.lock"
pack "$work" mycelium-next | gzip > "$out/mycelium-next-flake.tar.gz"
(cd "$out" && sha256sum "$archive" "$portable_archive" mycelium-next-flake.tar.gz)
