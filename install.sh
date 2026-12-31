#!/bin/sh
set -eu

releases="${MYCELIUM_RUNTIME_RELEASES:-https://github.com/mycelium-app/mycelium-next/releases}"
root="$HOME/.local/share/mycelium-runtime"
arbiter_folder="$HOME/.local/share/mycelium-arbiter"
programs="$HOME/.local/bin"
units="$HOME/.config/systemd/user"
role=runtime
joins=false

say() {
  echo "mycelium install: $*"
}

fail() {
  say "$*" >&2
  exit 1
}

check_machine() {
  [ "$(uname -s)-$(uname -m)" = Linux-x86_64 ] ||
    fail "Mycelium Runtime runs on Linux on x86_64. This is $(uname -s) on $(uname -m)."
  for needed in curl tar xz sha256sum flock; do
    command -v "$needed" >/dev/null 2>&1 || fail "$needed is missing. Install it and run this again."
  done
  glibc="$(getconf GNU_LIBC_VERSION 2>/dev/null | cut -d' ' -f2)"
  [ "$(printf '%s\n' "${glibc:-0}" 2.35 | sort -V | head -n 1)" = 2.35 ] ||
    fail "Mycelium Runtime needs glibc 2.35 or newer, such as in Ubuntu 22.04. This machine has ${glibc:-another C library}."
  for place in "$units/$service" "$(command -v runtime_server || true)" \
    "$(systemctl --user show -P FragmentPath "$service" 2>/dev/null || true)"; do
    case "$(readlink -m "$place" 2>/dev/null || true)" in
      /nix/store/*) fail "Mycelium Runtime was installed through Nix here. Update it there, or remove it there first." ;;
    esac
  done
}

lock() {
  mkdir -p "$HOME/.local/share"
  [ -d "$root" ] || mkdir -m 700 "$root"
  mkdir -p "$root/versions"
  exec 9<>"$root/update.lock"
  flock -w 2 9 || fail "An update is running on this machine. Try again when it has ended."
}

says_its_version() {
  [ "$("$1/bin/$program" --version 2>/dev/null </dev/null | sed 's/.* //')" = "$version" ]
}

install_version() {
  version="$(curl -fsSL --retry 3 "$releases/latest/download/latest")" ||
    fail "$releases/latest/download/latest could not be read. Check the network connection."
  case "$version" in
    "" | *[!0-9.]*) fail "$releases/latest/download/latest does not name a version." ;;
  esac
  printf '%s' "$version" >"$root/update.lock"
  folder="$root/versions/$version"
  if ! says_its_version "$folder"; then
    download_version
  fi
  if [ "$role" = runtime ]; then
    say "Fetching the agents and helpers of Mycelium Runtime $version. The first time takes a few minutes."
    "$folder/bin/runtime_server" fetch_tools </dev/null ||
      fail "The agents and helpers could not be fetched. Run this again."
  fi
}

use_version() {
  ln -sfn "versions/$1" "$root/current.new"
  mv -T "$root/current.new" "$root/current"
}

download_version() {
  archive="mycelium-runtime-$version-portable-x86_64-linux.tar.xz"
  unfinished="$root/versions/$version.unfinished"
  rm -rf "$unfinished"
  mkdir "$unfinished"
  trap 'rm -rf "$unfinished"' EXIT
  trap 'exit 1' HUP INT TERM
  say "Downloading Mycelium Runtime $version."
  for file in "$archive" "$archive.sha256"; do
    curl -fsSL --retry 3 -o "$unfinished/$file" "$releases/download/v$version/$file" ||
      fail "$releases/download/v$version/$file could not be downloaded."
  done
  expected="$(cut -d' ' -f1 "$unfinished/$archive.sha256")"
  [ "$(sha256sum "$unfinished/$archive" | cut -d' ' -f1)" = "$expected" ] ||
    fail "The download of $archive does not match its checksum. Nothing was installed."
  mkdir "$unfinished/version"
  tar -xf "$unfinished/$archive" -C "$unfinished/version" --strip-components=1 --no-same-owner
  says_its_version "$unfinished/version" ||
    fail "Mycelium Runtime $version does not run on this machine. Nothing was installed."
  if [ -e "$folder" ]; then
    rm -rf "$folder.damaged"
    mv "$folder" "$folder.damaged"
  fi
  mv "$unfinished/version" "$folder"
  rm -rf "$unfinished"
  trap - EXIT HUP INT TERM
}

link_programs() {
  mkdir -p "$programs"
  for file in "$root/current/bin"/*; do
    link="$programs/${file##*/}"
    case "$(readlink "$link" 2>/dev/null || true)" in
      "$file") continue ;;
      "$root"/*) ;;
      *)
        if [ -e "$link" ] || [ -L "$link" ]; then
          say "$link is another program, so it stays. Use $file instead."
          continue
        fi
        ;;
    esac
    ln -sfn "$file" "$link"
  done
}

is_joined() {
  if [ "$role" = arbiter ]; then
    [ -e "$arbiter_folder/joined.json" ]
  else
    [ -e "$root/network/place.json" ]
  fi
}

has_systemd() {
  systemctl --user show-environment >/dev/null 2>&1
}

say_no_systemd() {
  say "This session has no systemd for your user, so nothing was started. Sign in directly, for example with SSH, and run this again."
}

restart_service() {
  systemctl --user daemon-reload && systemctl --user enable "$service" 2>/dev/null &&
    systemctl --user restart "$service"
}

main_process() {
  systemctl --user show -P MainPID "$service"
}

stays_up() {
  process="$(main_process)"
  sleep 5
  [ "$process" != 0 ] && [ "$(main_process)" = "$process" ]
}

starts() {
  rm -f "$root/started/$program"
  restart_service || return 1
  if [ "$role" = arbiter ]; then
    stays_up
    return
  fi
  tries=0
  until [ "$(cat "$root/started/$program" 2>/dev/null)" = "$version" ]; do
    tries=$((tries + 1))
    [ "$tries" -le 300 ] || return 1
    sleep 0.2
  done
}

start_service() {
  if ! has_systemd; then
    say_no_systemd
    joins=false
    return 0
  fi
  if starts; then
    return 0
  fi

  if [ -z "$before" ] || [ "$before" = "$version" ]; then
    fail "Mycelium Runtime $version did not start. See: journalctl --user -u $service"
  fi
  use_version "$before"
  restart_service || true
  fail "Mycelium Runtime $version did not start, so this machine went back to $before. See: journalctl --user -u $service"
}

join_network() {
  (: </dev/tty) 2>/dev/null || fail "Joining needs a terminal to type the code in."
  if [ "$role" = arbiter ]; then
    "$root/current/bin/runtime_arbiter" --folder "$arbiter_folder" join </dev/tty
  else
    "$root/current/bin/runtime_server" join </dev/tty
  fi
}

say_what_needs_root() {
  if [ "$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null)" != yes ]; then
    say "Without lingering, Mycelium Runtime stops when you sign out. To keep it running, run:"
    echo "  sudo loginctl enable-linger $(id -un)"
  fi
  [ "$role" = runtime ] || return 0

  missing=""
  command -v git >/dev/null 2>&1 || missing="$missing git"
  command -v bwrap >/dev/null 2>&1 || missing="$missing bubblewrap"
  if [ -n "$missing" ]; then
    say "Missing:$missing. Chats use git for copies of folders, and bubblewrap for their sandbox. To install, run:"
    if command -v apt-get >/dev/null 2>&1; then
      echo "  sudo apt-get install -y$missing"
    else
      echo "  the package manager of this system, for:$missing"
    fi
  fi
  profile=bwrap-userns-restrict
  if [ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null)" = 1 ] &&
    [ ! -e "/etc/apparmor.d/$profile" ]; then
    missing="$missing $profile"
    say "Ubuntu keeps bubblewrap from making namespaces, so a chat could see your other programs. To allow it for bubblewrap only, with the profile that Ubuntu has for it, run:"
    echo "  sudo apt-get install -y apparmor-profiles && sudo cp /usr/share/apparmor/extra-profiles/$profile /etc/apparmor.d/ && sudo apparmor_parser -r /etc/apparmor.d/$profile"
  fi
  if [ -n "$missing" ]; then
    say "Then run: systemctl --user restart $service"
  fi
}

our_command() {
  file="$root/current/bin/$program"
  link="$programs/$program"
  if [ "$(readlink "$link" 2>/dev/null || true)" != "$file" ]; then
    echo "~${file#"$HOME"}"
  elif [ "$(command -v "$program" 2>/dev/null || true)" != "$link" ]; then
    echo "~${link#"$HOME"}"
  else
    echo "$program"
  fi
}

say_how_to_go_on() {
  command="$(our_command)"
  case ":$PATH:$command" in
    *":$programs:"* | *"/current/bin/$program") ;;
    *) say "~${programs#"$HOME"} is not in the PATH of this shell, so use $command here. $program alone works after you sign in again." ;;
  esac
  ! is_joined || return 0

  if ! has_systemd; then
    [ "$role" = runtime ] || say_no_systemd
    return 0
  fi

  if [ "$role" = arbiter ]; then
    say "The arbiter starts once it is in a network. Choose to add a machine in Runtime settings on another machine, then run this and type the code:"
    echo "  $command --folder ~${arbiter_folder#"$HOME"} join && systemctl --user enable --now $service"
  else
    say "To join a network, choose to add a machine in Runtime settings on another machine, then run this and type the code:"
    echo "  $command join"
  fi
}

main() {
  if [ -e "$units/mycelium-arbiter.service" ] && [ ! -e "$units/mycelium-runtime.service" ]; then
    role=arbiter
  fi
  for word in "$@"; do
    case "$word" in
      arbiter) role=arbiter ;;
      join) joins=true ;;
      *) fail "\"$word\" is not known here. Use join, arbiter, or arbiter join." ;;
    esac
  done

  if [ "$role" = arbiter ] && [ -e "$units/mycelium-runtime.service" ]; then
    fail "This user runs Mycelium Runtime already. An arbiter needs another user, or better another machine."
  fi

  service="mycelium-$role.service"
  program="runtime_server"
  [ "$role" = runtime ] || program="runtime_arbiter"

  check_machine
  lock
  before="$(basename "$(readlink "$root/current" 2>/dev/null || true)")"
  install_version
  use_version "$version"
  link_programs
  mkdir -p "$units"
  cp "$root/current/share/mycelium-runtime/$service" "$units/$service"
  if [ "$role" = runtime ] || is_joined; then
    start_service
  fi
  exec 9>&-
  say_what_needs_root
  if $joins && is_joined; then
    say "This machine is in a network already."
  elif $joins; then
    join_network
    [ "$role" = runtime ] || start_service
  fi
  say "Mycelium Runtime $version is installed."
  say_how_to_go_on
}

main "$@"
