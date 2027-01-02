#!/usr/bin/env bash
# private_words.sh [--words <file>] <path>...
# private_words.sh [--words <file>] --range <git range>
#
# Looks for private words in files and folders, or in what the commits of a range add: their
# lines, file names, messages and authors. Says where one is, never which one.
#
# The list has one extended regular expression per line, without regard to case. It comes
# through a pipe, or from a file that only its owner can read:
#   bao kv get -field=words slop/release/private-words | scripts/private_words.sh --range origin/main..HEAD
#
# A hit in a file is <file>:<line>. One in a commit is <commit> <file>:<line>, or <commit>
# and the field, such as "message line 3" or "author email". Files with a zero byte are left out:
# search what `strings` finds in them.
# Exits 0 without a hit, 1 with one, and 2 if it could not look.
#
# needs: bash 5, GNU grep 3 (tried with 3.11), GNU sed 4, awk (tried with GNU awk 5.2),
#        git 2.35 or newer for --range (tried with 2.43), and for the list, bao 2 (2.7.4)
# TMPDIR  where its own folder goes, which it removes at the end; /tmp if unset
set -euo pipefail

usage() {
  sed -n '2,/^set /{/^set /d;s/^# \{0,1\}//;p}' "$0"
}

fail() {
  echo "$1" >&2
  exit 2
}

list='' range='' paths=()
while [ $# -gt 0 ]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --words) list=${2:?name the file with the list}; shift 2 ;;
    --range) range=${2:?name the range}; shift 2 ;;
    -*) fail "There is no option $1. See --help" ;;
    *) paths+=("$1"); shift ;;
  esac
done
[ -n "$range" ] || [ ${#paths[@]} -gt 0 ] || fail "Name a path or --range. See --help"
[ -z "$range" ] || [ ${#paths[@]} -eq 0 ] || fail "Name paths or --range, not both"

umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 2' INT TERM HUP
words=$work/words

if [ -n "$list" ]; then
  [ -f "$list" ] && [ -r "$list" ] || fail "The list cannot be read"
  [[ $(stat -Lc %a "$list") =~ ^[46]00$ ]] || fail "Others can read the list. Run chmod 600 on it"
  cat "$list" > "$work/given"
else
  [ ! -t 0 ] || fail "Pipe the list into this script, or name it with --words"
  cat > "$work/given"
fi
sed 's/\r$//; /^[[:space:]]*$/d' "$work/given" > "$words"
[ -s "$words" ] || fail "The list is empty"
is_usable=0
echo | grep -qiE -f "$words" 2> /dev/null || is_usable=$?
[ "$is_usable" -ne 0 ] || fail "The list has an expression that fits everything"
[ "$is_usable" = 1 ] || fail "The list has an expression that grep cannot read"

# Prints the numbers of the lines with a hit.
lines_with_words() {
  local code=0
  grep -aniE -f "$words" -- "$1" > "$work/hits" 2> /dev/null || code=$?
  [ "$code" -le 1 ] || fail "Could not look for the words"
  LC_ALL=C sed 's/:.*//' "$work/hits"
}

# Of two files with as many lines, prints each line of the second whose line in the first has
# a hit. A place with a hit in itself is not shown either.
places_with_words() {
  lines_with_words "$1" > "$work/found"
  lines_with_words "$2" > "$work/hidden"
  awk -v found="$work/found" -v hidden="$work/hidden" '
    BEGIN {
      while ((getline line < found) > 0) is_found[line] = 1
      while ((getline line < hidden) > 0) is_hidden[line] = 1
    }
    FNR in is_found || FNR in is_hidden {
      if (FNR in is_hidden) print "a file whose name has one, entry " FNR
      else print
    }' "$2"
}

in_range() {
  git rev-list "$range" > "$work/commits" 2> /dev/null || fail "$range is not a range"
  : > "$work/text"
  : > "$work/places"
  while read -r commit; do
    local short=${commit:0:12} field value
    while IFS=: read -r field value; do
      git log -1 --format="$value" "$commit" >> "$work/text"
      echo "$short $field" >> "$work/places"
    done <<< 'author name:%an
author email:%ae
committer name:%cn
committer email:%ce'
    git log -1 --format=%B "$commit" > "$work/message"
    cat "$work/message" >> "$work/text"
    awk -v commit="$short" '{ print commit " message line " FNR }' "$work/message" >> "$work/places"
  done < "$work/commits"

  git -c core.quotePath=false log -p -U0 --remerge-diff --no-renames --no-color --no-ext-diff \
    --no-textconv --src-prefix=a/ --dst-prefix=b/ --format='commit %H' "$range" > "$work/diff"
  LC_ALL=C awk -v text="$work/added" -v places="$work/added-places" '
    BEGIN { printf "" > text; printf "" > places }
    left > 0 {
      kind = substr($0, 1, 1)
      if (kind == "+") {
        print substr($0, 2) >> text
        print commit " " file ":" line++ >> places
      }
      if (kind == "+" || kind == "-") left--
      next
    }
    /^commit / { commit = substr($2, 1, 12); next }
    /^diff --git / {
      file = substr($0, index($0, " b/") + 3)
      print file >> text
      print commit " the name of " file >> places
      next
    }
    /^@@ / {
      split($2, removed, ","); split($3, added, ",")
      line = substr(added[1], 2) + 0
      left = ($2 ~ /,/ ? removed[2] : 1) + ($3 ~ /,/ ? added[2] : 1)
    }' "$work/diff"
  cat "$work/added" >> "$work/text"
  cat "$work/added-places" >> "$work/places"
  [ "$(wc -l < "$work/text")" = "$(wc -l < "$work/places")" ] || fail "Could not read the commits"
  places_with_words "$work/text" "$work/places"
}

# The path that was given is the caller's own, so only what is below it counts as a name.
in_paths() {
  local path code at=0
  for path in "${paths[@]}"; do
    code=0 at=$((at + 1))
    [ -r "$path" ] || fail "One of the paths cannot be read"
    find "$path" -type f -printf '%P\n' > "$work/names" 2> /dev/null ||
      fail "One of the paths cannot be read"
    lines_with_words "$work/names" | sed "s/.*/a file whose name has one, below path $at/"
    LC_ALL=C grep -rInZHiE -f "$words" -- "$path" > "$work/lines" 2> /dev/null || code=$?
    [ "$code" -le 1 ] || fail "Could not look for the words"
    LC_ALL=C sed -E 's/\x00([0-9]+):.*$/:\1/' "$work/lines" > "$work/places"
    given=$path awk '{ print substr($0, length(ENVIRON["given"]) + 1) }' "$work/places" > "$work/below"
    lines_with_words "$work/below" > "$work/hidden"
    awk -v hidden="$work/hidden" '
      BEGIN { while ((getline line < hidden) > 0) is_hidden[line] = 1 }
      { print (FNR in is_hidden) ? "a line in a file whose name has one" : $0 }' "$work/places"
  done
}

if [ -n "$range" ]; then in_range > "$work/result"; else in_paths > "$work/result"; fi
if [ -s "$work/result" ]; then
  cat "$work/result"
  echo "Private words were found" >&2
  exit 1
fi
