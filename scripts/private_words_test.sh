#!/usr/bin/env bash
# private_words_test.sh: tries private_words.sh with made-up words.
# needs: what private_words.sh needs, without bao
set -euo pipefail
scan=$(realpath "$(dirname "$0")/private_words.sh")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export TMPDIR=$work/tmp GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
mkdir "$TMPDIR" "$work/files"
words() { printf 'harvest-moon\nwillow[0-9]+\\.example\n'; }

# Runs the scan, and keeps what it said and its code.
scan() {
  code=0
  said=$("$scan" "$@" 2>&1) || code=$?
}

expect() {
  [ "$code" = "$2" ] || { echo "BAD $1: it ended with $code and said: $said"; exit 1; }
  [[ $said == *"$3"* ]] || { echo "BAD $1: it said: $said"; exit 1; }
  if grep -qiE 'harvest|willow' <<< "$said"; then echo "BAD $1: it shows a word"; exit 1; fi
  [ -z "$(ls -A "$TMPDIR")" ] || { echo "BAD $1: it left its copy of the list"; exit 1; }
  echo "ok  $1"
}

cd "$work/files"
printf 'nothing\nsee Harvest-Moon here\n' > notes.txt
echo nothing > other.txt
scan notes.txt other.txt < <(words)
expect "a list through a pipe finds a word, and only its file and line are shown" 1 "notes.txt:2"
scan other.txt < <(words)
expect "files without a word pass" 0 ""
mkdir harvest-moon && echo nothing > harvest-moon/plain.txt
scan . < <(words)
expect "a file name with a word is found and not shown" 1 "a file whose name has one"
rm -r harvest-moon
mkdir -p "$work/harvest-moon/own" && echo nothing > "$work/harvest-moon/own/plain.txt"
scan "$work/harvest-moon/own" "$work/harvest-moon/own/plain.txt" < <(words)
expect "the path that was given is not searched itself" 0 ""
printf 'bytes \xff\xfe harvest-moon \xff\n' > bytes.txt
scan bytes.txt < <(words)
expect "a word between bytes that are no UTF-8 is found" 1 "bytes.txt:1"
scan --range HEAD < /dev/null
expect "an empty list fails" 2 "The list is empty"
scan other.txt < <(printf '\n  \n')
expect "a list of blank lines fails" 2 "The list is empty"
scan other.txt < <(printf 'harvest(\n')
expect "a list that grep cannot read fails" 2 "grep cannot read"

words > "$work/list"
chmod 644 "$work/list"
scan --words "$work/list" notes.txt
expect "a file that others can read is refused" 2 "chmod 600"
chmod 600 "$work/list"
scan --words "$work/list" notes.txt
expect "a file with mode 600 works" 1 "notes.txt:2"
[ "$(cat "$work/list")" = "$(words)" ] || { echo "BAD it changed a file that it did not make"; exit 1; }
scan --words "$work/missing" notes.txt
expect "a list that is missing fails" 2 "cannot be read"

mkdir "$work/bin"
for program in git grep sed awk cat find mktemp wc rm; do
  cat > "$work/bin/$program" <<EOF
#!$BASH
{ printf '%s\n' "\$@"; env; } >> "$work/seen"
PATH=\${PATH#*:} exec $program "\$@"
EOF
  chmod +x "$work/bin/$program"
done
PATH=$work/bin:$PATH scan notes.txt < <(words)
expect "it works with programs that note their arguments" 1 "notes.txt:2"
if grep -qiE 'harvest-moon|willow\[' "$work/seen"; then
  echo "BAD a word was an argument or in the environment"
  exit 1
fi
echo "ok  no word is an argument or in the environment of a program"

git init -q -b main "$work/repository"
cd "$work/repository"
commit() {
  git add -A
  git -c user.name="${author:-Sam}" -c user.email="${email:-sam@example.com}" \
    commit -q --allow-empty -m "$1"
  git rev-parse HEAD | cut -c1-12
}
printf 'one\ntwo\nthree\n' > notes.txt
base=$(commit "start")
scan --range "$base..HEAD" < <(words)
expect "a range without commits passes" 0 ""
printf 'one\ntwo\nwillow7.example\nthree\n++ harvest-moon\n' > notes.txt
added=$(commit "add lines")
printf 'one\ntwo\nthree\n' > notes.txt
commit "take them away again" > /dev/null
scan --range "$base..HEAD" < <(words)
expect "a line that a later commit removes is found" 1 "$added notes.txt:3"
expect "a line that starts with plus signs is found" 1 "$added notes.txt:5"
clean=$(git rev-parse HEAD)
message=$(commit "plain title

Written under the harvest-moon")
scan --range "$clean..HEAD" < <(words)
expect "a word in a message is found with its line" 1 "$message message line 3"
clean=$(git rev-parse HEAD)
by=$(author="Harvest-Moon" email=sam@willow1.example commit "by another")
scan --range "$clean..HEAD" < <(words)
expect "a word in the name of an author is found" 1 "$by author name"
expect "a word in the email of an author is found" 1 "$by author email"
clean=$(git rev-parse HEAD)
git checkout -q -b side
echo side > notes.txt
commit "side" > /dev/null
git checkout -q main
echo main > notes.txt
commit "main" > /dev/null
git merge -q side > /dev/null 2>&1 || true
echo harvest-moon > notes.txt
merge=$(commit "merge")
scan --range "$clean..HEAD" < <(words)
expect "a word that only a merge adds is found" 1 "$merge notes.txt:1"
scan --range "missing..HEAD" < <(words)
expect "a range that is missing fails" 2 "is not a range"
echo "ALL OK"
