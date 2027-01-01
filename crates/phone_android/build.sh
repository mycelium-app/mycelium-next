#!/usr/bin/env bash
# heavy mise exec -- crates/phone_android/build.sh [check|debug|release]
#   check    compiles the Rust parts of both apps for the emulator
#   debug    builds both apps for the emulator
#   release  builds target/android/mycelium-chats.apk and mycelium-workspaces.apk for phones, signed
# MYCELIUM_RUNTIME_VERSION  for release: the version, such as 0.11.0
# ANDROID_HOME  the SDK, with an NDK in it
# JAVA_HOME     a JDK 21
# GRADLE        the program
# CHATS_KEY     for release: the folder with chats.p12 and password, outside the repository
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
what=${1:-debug}
case $what in
  check | debug) target=x86_64-linux-android abi=x86_64 profile=dev built=debug ;;
  release)
    target=aarch64-linux-android abi=arm64-v8a profile=release built=release
    : "${CHATS_KEY:?name the folder with the key}"
    : "${MYCELIUM_RUNTIME_VERSION:?set it to the version of the release}"
    export MYCELIUM_RUNTIME_VERSION
    export CHATS_KEY
    ;;
  *) echo "Unknown: $what" >&2; exit 2 ;;
esac

ndk=$(ls -d "$ANDROID_HOME"/ndk/* | sort -V | tail -1)
tools=$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin
name=${target//-/_}
clang=$tools/${target}26-clang
no_home=-ffile-prefix-map=$HOME=/build
export "CC_$name=$clang" "CXX_$name=$clang++" "AR_$name=$tools/llvm-ar"
export "CFLAGS_$name=$no_home" "CXXFLAGS_$name=$no_home"
export "CARGO_TARGET_${name^^}_LINKER=$clang"
export "CARGO_TARGET_${name^^}_RUSTFLAGS=--remap-path-prefix=$HOME=/build -Clink-arg=-Wl,-z,max-page-size=16384"
export CARGO_PROFILE_DEV_DEBUG=0

cd "$here/../.."
out=${CARGO_TARGET_DIR:-target}
if [ "$what" = check ]; then
  exec cargo check --jobs 4 --target "$target" -p chats_android -p workspaces_android
fi

# accesskit_android 0.7.5 counts below zero for an emptied field, which panics in debug builds.
cargo build --jobs 4 --profile "$profile" --target "$target" -p chats_android -p workspaces_android \
  --config 'profile.dev.package.accesskit_android.overflow-checks=false'
for app in chats workspaces; do
  libs=crates/${app}_android/android/src/main/jniLibs/$abi
  mkdir -p "$libs"
  "$tools/llvm-strip" -o "$libs/libphone.so" "$out/$target/$built/lib${app}_android.so"
done

"$GRADLE" --no-daemon --max-workers=4 -p "$here/android" \
  -PruntimeVersion="${MYCELIUM_RUNTIME_VERSION:-0.0.0}" \
  "assemble${what^}"
if [ "$what" = release ]; then
  mkdir -p "$out/android"
  for app in chats workspaces; do
    cp "crates/${app}_android/android/build/outputs/apk/release/$app-release.apk" "$out/android/mycelium-$app.apk"
  done
fi
