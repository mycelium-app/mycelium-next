#!/usr/bin/env bash
# build.sh <commit> <link to make>: builds the programs of a commit with cargo, in a folder
# that lasts from one release to the next, so that only what changed compiles. Nix then
# wraps the finished programs.
# MYCELIUM_RUNTIME_VERSION  the version of the release, such as 0.11.0
# RELEASE_FOLDER            where the source and the target folder are kept
set -euo pipefail
version=${MYCELIUM_RUNTIME_VERSION:?set it to the version of the release}
export MYCELIUM_RUNTIME_VERSION
if ! [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || [ "$version" = 0.0.0 ]; then
  echo "$version is not the version of a release" >&2
  exit 1
fi
root=$(realpath "$(dirname "$0")/../..")
commit=$(git -C "$root" rev-parse "$1^{commit}") link=$(realpath -ms "$2")
folder=${RELEASE_FOLDER:-/var/tmp/mycelium-release}
mkdir -p "$folder"
exec 9> "$folder/lock"
flock -n 9 || { echo "Another release is being built in $folder"; exit 1; }

nix() { command nix --extra-experimental-features 'nix-command flakes' "$@"; }

[ -d "$folder/source" ] || git clone -q --no-checkout "$root" "$folder/source"
cd "$folder/source"
git fetch -q "$root" "$commit"
git checkout -q --force --detach "$commit"
git clean -qfdx
flake="git+file://$folder/source?rev=$commit"

export CARGO_HOME=$folder/cargo CARGO_TARGET_DIR=$folder/target CARGO_INCREMENTAL=0
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="--remap-path-prefix=$folder=/build"
export CFLAGS="-ffile-prefix-map=$folder=/build" CXXFLAGS="-ffile-prefix-map=$folder=/build"
nix develop "$flake#release" --command bash -euo pipefail -c '
  packages=() programs=$1
  # Rust uses these two of glibc 2.39 only where they are there.
  export NIX_LDFLAGS="$NIX_LDFLAGS --defsym=pidfd_spawnp=0 --defsym=pidfd_getpid=0"
  for program in $RELEASE_PROGRAMS; do packages+=("--package=$program"); done
  cargo build --release --locked "${packages[@]}"
  rm -rf "$programs"
  mkdir -p "$programs/bin"
  for program in $RELEASE_PROGRAMS; do
    strip -S -o "$programs/bin/$program" "$CARGO_TARGET_DIR/release/$program"
  done
' build "$folder/programs"

nix build --impure --out-link "$link" --expr "
  (builtins.getFlake \"$flake\").lib.packageOf \"$version\" (builtins.path {
    path = $folder/programs;
    name = \"mycelium-runtime-programs\";
  })"
