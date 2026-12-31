#!/bin/sh
set -eu

root="$(cd "$(dirname "$0")/../.." && pwd)"
work="$(mktemp -d)"
server=""
trap 'if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; fi; rm -rf "$work"' EXIT
failures=0
export HOME="$work/home" XDG_RUNTIME_DIR="$work/run"
installed="$HOME/.local/share/mycelium-runtime"
units="$HOME/.config/systemd/user"

mkdir -p "$work/bin" "$work/site"
cat >"$work/bin/systemctl" <<'END'
#!/bin/sh
echo "$@" >>"$HOME/systemctl.log"
case "$*" in
  *"restart mycelium-runtime.service") "$HOME/.local/share/mycelium-runtime/current/bin/runtime_server" serve ;;
  *MainPID*) if [ -e "$HOME/crashes" ]; then date +%N; else echo 1; fi ;;
esac
END
cat >"$work/bin/sleep" <<'END'
#!/bin/sh
END
cat >"$work/bin/loginctl" <<'END'
#!/bin/sh
echo no
END
chmod +x "$work/bin"/*
export PATH="$work/bin:$PATH"

publish() {
  version="$1"
  name="mycelium-runtime-$version"
  archive="$name-portable-x86_64-linux.tar.xz"
  there="$work/site/download/v$version"
  mkdir -p "$there" "$work/site/latest/download" "$work/$name/bin" "$work/$name/share/mycelium-runtime"
  cat >"$work/$name/bin/runtime_server" <<END
#!/bin/sh
echo "\$*" >>"\$HOME/runtime_server.log"
case "\$1" in
  --version) echo "runtime_server $version" ;;
  serve)
    [ "${2:-}" != broken ] || exit 0
    mkdir -p "$installed/started"
    printf %s "$version" >"$installed/started/runtime_server"
    ;;
  join)
    read -r code
    echo "\$code" >"\$HOME/joined-with"
    mkdir -p "$installed/network"
    touch "$installed/network/place.json"
    ;;
esac
END
  cat >"$work/$name/bin/runtime_arbiter" <<END
#!/bin/sh
echo "\$*" >>"\$HOME/runtime_arbiter.log"
case "\$1" in
  --version) echo "runtime_arbiter $version" ;;
  --folder)
    read -r code
    mkdir -p "\$2"
    touch "\$2/joined.json"
    ;;
esac
END
  chmod +x "$work/$name/bin"/*
  cp "$root"/nix/portable/*.service "$work/$name/share/mycelium-runtime"
  tar -C "$work" -cJf "$there/$archive" "$name"
  (cd "$there" && sha256sum "$archive" >"$archive.sha256")
  echo "$version" >"$work/site/latest/download/latest"
}

serve() {
  mkfifo "$work/address"
  python3 -I -c '
import functools, http.server, sys
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
print(f"http://127.0.0.1:{server.server_port}", flush=True)
server.serve_forever()
' "$work/site" >"$work/address" 2>/dev/null &
  server=$!
  read -r MYCELIUM_RUNTIME_RELEASES <"$work/address"
  export MYCELIUM_RUNTIME_RELEASES
}

start_over() {
  rm -rf "$HOME" "$XDG_RUNTIME_DIR" "$work/site"
  mkdir -p "$HOME"
  publish 1.0.0
}

install() {
  sh "$root/install.sh" "$@" >"$work/said" 2>&1
}

install_in_a_terminal() {
  echo "one-code" | script -qec "sh '$root/install.sh' $*" /dev/null >"$work/said" 2>&1
}

check() {
  behaviour="$1"
  start_over
  if "$2"; then
    echo "ok   $behaviour"
  else
    echo "FAIL $behaviour"
    sed 's/^/     /' "$work/said"
    failures=$((failures + 1))
  fi
}

installs_the_latest_version() {
  install &&
    [ "$(readlink "$installed/current")" = versions/1.0.0 ] &&
    [ "$("$HOME/.local/bin/runtime_server" --version)" = "runtime_server 1.0.0" ] &&
    [ "$(stat -c %a "$installed")" = 700 ] &&
    grep -qx fetch_tools "$HOME/runtime_server.log" &&
    cmp "$root/nix/portable/mycelium-runtime.service" "$units/mycelium-runtime.service" &&
    grep -qx -- '--user restart mycelium-runtime.service' "$HOME/systemctl.log"
}

says_what_needs_root() {
  install && grep -q "sudo loginctl enable-linger $(id -un)" "$work/said"
}

running_again_repairs_without_a_download() {
  install || return 1
  rm "$installed/current" "$HOME/.local/bin/runtime_server" "$units/mycelium-runtime.service"
  rm -r "$work/site/download"
  install && "$HOME/.local/bin/runtime_server" --version >/dev/null &&
    [ -e "$units/mycelium-runtime.service" ]
}

running_again_brings_the_newest_version() {
  install || return 1
  publish 1.1.0
  install && [ "$("$HOME/.local/bin/runtime_server" --version)" = "runtime_server 1.1.0" ] &&
    [ -d "$installed/versions/1.0.0" ]
}

a_wrong_checksum_changes_nothing() {
  install || return 1
  publish 1.1.0
  echo more >>"$work/site/download/v1.1.0/mycelium-runtime-1.1.0-portable-x86_64-linux.tar.xz"
  ! install && grep -q "does not match its checksum" "$work/said" &&
    [ "$(readlink "$installed/current")" = versions/1.0.0 ] &&
    [ "$(ls "$installed/versions")" = 1.0.0 ]
}

a_version_that_says_another_number_changes_nothing() {
  install || return 1
  publish 1.1.0
  mv "$work/site/download/v1.1.0" "$work/site/download/v1.2.0"
  for ending in .tar.xz .tar.xz.sha256; do
    mv "$work/site/download/v1.2.0/mycelium-runtime-1.1.0-portable-x86_64-linux$ending" \
      "$work/site/download/v1.2.0/mycelium-runtime-1.2.0-portable-x86_64-linux$ending"
  done
  echo 1.2.0 >"$work/site/latest/download/latest"
  ! install && [ "$(ls "$installed/versions")" = 1.0.0 ]
}

joins_with_the_code_that_is_typed_and_only_once() {
  install_in_a_terminal join && [ "$(cat "$HOME/joined-with")" = one-code ] || return 1
  install_in_a_terminal join && grep -q "in a network already" "$work/said" &&
    [ "$(grep -cx join "$HOME/runtime_server.log")" = 1 ]
}

an_arbiter_starts_once_it_has_joined() {
  install arbiter && grep -q "starts once it is in a network" "$work/said" &&
    ! grep -q restart "$HOME/systemctl.log" || return 1
  install_in_a_terminal arbiter join &&
    grep -qx -- '--user restart mycelium-arbiter.service' "$HOME/systemctl.log" &&
    ! grep -q "restart mycelium-runtime.service" "$HOME/systemctl.log"
}

printed_commands() {
  sed -n 's/^  //p' "$work/said" | grep "$1"
}

without_the_folder_in_path_it_prints_what_works_in_this_shell() {
  install || return 1
  grep -q "~/.local/bin is not in the PATH of this shell" "$work/said" &&
    [ "$(printed_commands join)" = '~/.local/bin/runtime_server join' ] || return 1
  echo one-code | sh -c "$(printed_commands join)" && [ "$(cat "$HOME/joined-with")" = one-code ]
}

with_the_folder_in_path_it_prints_the_short_name() {
  PATH="$HOME/.local/bin:$PATH" install && ! grep -q "not in the PATH" "$work/said" &&
    [ "$(printed_commands join)" = "runtime_server join" ]
}

a_joined_machine_is_not_told_to_join() {
  install_in_a_terminal join && ! grep -q "To join a network" "$work/said" &&
    grep -q "use ~/.local/bin/runtime_server here" "$work/said" || return 1
  install && ! grep -q "To join a network" "$work/said"
}

an_arbiter_prints_the_command_that_joins_and_starts_it() {
  install arbiter || return 1
  joining="$(printed_commands join)"
  case "$joining" in '~/.local/bin/runtime_arbiter '*) ;; *) return 1 ;; esac
  echo one-code | sh -c "$joining" && [ -e "$HOME/.local/share/mycelium-arbiter/joined.json" ] &&
    grep -qx -- '--user enable --now mycelium-arbiter.service' "$HOME/systemctl.log" || return 1
  install && ! grep -q "starts once it is in a network" "$work/said"
}

beside_another_program_of_the_same_name_it_prints_the_whole_path() {
  mkdir -p "$HOME/.local/bin"
  echo mine >"$HOME/.local/bin/runtime_server"
  install && ! grep -q "alone works after" "$work/said" &&
    [ "$(printed_commands join)" = '~/.local/share/mycelium-runtime/current/bin/runtime_server join' ]
}

an_arbiter_stays_one_when_nothing_is_said() {
  install_in_a_terminal arbiter join && install &&
    ! [ -e "$units/mycelium-runtime.service" ] && ! [ -e "$HOME/runtime_server.log" ]
}

an_arbiter_that_has_not_joined_stays_one_too() {
  install arbiter && install && ! [ -e "$units/mycelium-runtime.service" ]
}

an_arbiter_that_stops_at_once_is_a_failure() {
  touch "$HOME/crashes"
  ! install_in_a_terminal arbiter join && grep -q "did not start" "$work/said"
}

a_version_that_does_not_start_is_undone() {
  install || return 1
  publish 1.1.0 broken
  ! install && grep -q "went back to 1.0.0" "$work/said" &&
    [ "$(readlink "$installed/current")" = versions/1.0.0 ] &&
    [ "$(cat "$installed/started/runtime_server")" = 1.0.0 ]
}

a_first_version_that_does_not_start_is_a_failure() {
  publish 1.0.0 broken
  ! install && grep -q "did not start" "$work/said" && ! grep -q "is installed" "$work/said"
}

a_damaged_version_is_replaced() {
  install || return 1
  echo damaged >"$installed/versions/1.0.0/bin/runtime_server"
  install && [ "$("$HOME/.local/bin/runtime_server" --version)" = "runtime_server 1.0.0" ]
}

an_interrupted_download_leaves_nothing() {
  install || return 1
  publish 1.1.0
  cat >"$work/bin/tar" <<'END'
#!/bin/sh
kill -TERM "$PPID"
END
  chmod +x "$work/bin/tar"
  install && status=0 || status=$?
  rm "$work/bin/tar"
  [ "$status" != 0 ] && [ "$(ls "$installed/versions")" = 1.0.0 ] &&
    [ "$(readlink "$installed/current")" = versions/1.0.0 ]
}

a_runtime_from_nix_without_a_service_is_left_alone() {
  mkdir -p "$HOME/nix"
  touch "$HOME/nix/runtime_server"
  chmod +x "$HOME/nix/runtime_server"
  cat >"$work/bin/readlink" <<'END'
#!/bin/sh
case "$*" in *nix/runtime_server) echo /nix/store/made-up/bin/runtime_server ;; *) exec /usr/bin/readlink "$@" ;; esac
END
  chmod +x "$work/bin/readlink"
  PATH="$HOME/nix:$PATH" install && status=0 || status=$?
  rm "$work/bin/readlink"
  [ "$status" != 0 ] && grep -q "installed through Nix" "$work/said" && ! [ -e "$installed" ]
}

an_arbiter_does_not_share_a_user_with_the_server() {
  install || return 1
  ! install arbiter && grep -q "another user" "$work/said" &&
    ! [ -e "$units/mycelium-arbiter.service" ]
}

another_program_of_the_same_name_stays() {
  mkdir -p "$HOME/.local/bin"
  echo mine >"$HOME/.local/bin/runtime_server"
  install && [ "$(cat "$HOME/.local/bin/runtime_server")" = mine ] &&
    [ -L "$HOME/.local/bin/runtime_arbiter" ]
}

an_installation_through_nix_is_left_alone() {
  mkdir -p "$units"
  ln -s /nix/store/made-up/mycelium-runtime.service "$units/mycelium-runtime.service"
  ! install && grep -q "installed through Nix" "$work/said" && ! [ -e "$installed" ]
}

an_update_that_runs_is_not_disturbed() {
  install || return 1
  publish 1.1.0
  ! flock "$installed/update.lock" sh "$root/install.sh" >"$work/said" 2>&1 &&
    grep -q "An update is running" "$work/said" &&
    [ "$(readlink "$installed/current")" = versions/1.0.0 ]
}

an_unknown_word_is_refused() {
  ! install jion && grep -q '"jion" is not known here' "$work/said" && ! [ -e "$installed" ]
}

serve
check "the latest version is installed and started" installs_the_latest_version
check "it prints the commands that need root" says_what_needs_root
check "running it again repairs without a download" running_again_repairs_without_a_download
check "running it again brings the newest version" running_again_brings_the_newest_version
check "a wrong checksum changes nothing" a_wrong_checksum_changes_nothing
check "a version that says another number changes nothing" a_version_that_says_another_number_changes_nothing
check "it joins with the code that is typed, and only once" joins_with_the_code_that_is_typed_and_only_once
check "an arbiter starts once it has joined" an_arbiter_starts_once_it_has_joined
check "without its folder in PATH it prints commands that work in this shell" without_the_folder_in_path_it_prints_what_works_in_this_shell
check "with its folder in PATH it prints the short name" with_the_folder_in_path_it_prints_the_short_name
check "a machine that has joined is not told to join" a_joined_machine_is_not_told_to_join
check "an arbiter prints the command that joins and starts it" an_arbiter_prints_the_command_that_joins_and_starts_it
check "beside another program of the same name it prints the whole path" beside_another_program_of_the_same_name_it_prints_the_whole_path
check "an arbiter stays one when nothing is said" an_arbiter_stays_one_when_nothing_is_said
check "an arbiter that has not joined stays one too" an_arbiter_that_has_not_joined_stays_one_too
check "an arbiter that stops at once is a failure" an_arbiter_that_stops_at_once_is_a_failure
check "a version that does not start is undone" a_version_that_does_not_start_is_undone
check "a first version that does not start is a failure" a_first_version_that_does_not_start_is_a_failure
check "a damaged version is replaced" a_damaged_version_is_replaced
check "an interrupted download leaves nothing" an_interrupted_download_leaves_nothing
check "a Runtime from Nix without a service is left alone" a_runtime_from_nix_without_a_service_is_left_alone
check "an arbiter does not share a user with the server" an_arbiter_does_not_share_a_user_with_the_server
check "another program of the same name stays" another_program_of_the_same_name_stays
check "an installation through Nix is left alone" an_installation_through_nix_is_left_alone
check "an update that runs is not disturbed" an_update_that_runs_is_not_disturbed
check "an unknown word is refused" an_unknown_word_is_refused

exit "$failures"
