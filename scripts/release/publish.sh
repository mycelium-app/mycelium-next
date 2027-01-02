#!/usr/bin/env bash
# publish.sh [--try] <commit> <built package> <notes file>
#
# Copies the source of the commit to GitHub as one new commit, and publishes a release with
# the programs, the portable archive for install.sh and the flake. The branch nix gets the
# flake as one more commit. It can run again after a failure.
# --try           does everything except writing to GitHub, and lists what it would publish
# PRIVATE_WORDS   a file with the list for private_words.sh, with mode 600. Unset: the list comes
#                 through a pipe. A hit stops it
# FILES           the folder that pack.sh wrote, to not pack again
# APKS            the folder with the signed apps for Android, mycelium-chats.apk and
#                 mycelium-workspaces.apk, from crates/phone_android/build.sh release
#
# The token for the API of GitHub is the field MYCELIUM_GITHUB_TOKEN of tokens/mycelium-github
# in the mount slop of OpenBao, and may write the contents of the repository. Git uses its own
# login, which Runtime gives it in a chat.
#
# needs: bao 2, git, curl 7.76 or newer, jq, unzip, strings, and what pack.sh needs
set -euo pipefail
is_trial=false
if [ "${1:-}" = --try ]; then
  is_trial=true
  shift
fi
commit=$1 package=$(realpath "$2") notes=$(realpath "$3")
version=$("$package/bin/runtime_server" --version)
version=${version#runtime_server }
repository=mycelium-app/mycelium-next
api=https://api.github.com/repos/$repository
root=$(realpath "$(dirname "$0")/../..")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

authorization() {
  printf 'Authorization: Bearer '
  bao kv get -mount=slop -field=MYCELIUM_GITHUB_TOKEN tokens/mycelium-github
}

github() {
  authorization |
    curl -sS --fail-with-body --retry 3 -H @- -H 'Accept: application/vnd.github+json' "$@"
}

push() {
  if $is_trial; then
    git push -q --dry-run origin "HEAD:$1"
  else
    git push -q origin "HEAD:$1"
  fi
}

echo "Looking for the token"
fields=$(bao read -format=json slop/subkeys/tokens/mycelium-github) ||
  { echo "OpenBao does not show tokens/mycelium-github in the mount slop, which holds the token"
    exit 1; }
jq -e '.data.subkeys // {} | has("MYCELIUM_GITHUB_TOKEN")' <<< "$fields" > /dev/null ||
  { echo "tokens/mycelium-github in the mount slop of OpenBao has no field MYCELIUM_GITHUB_TOKEN"
    exit 1; }
# This needs the permission to write contents, and GitHub saves nothing.
status=$(github -o "$work/answer" -w '%{http_code}' -d "{\"tag_name\": \"v$version\"}" \
  "$api/releases/generate-notes") ||
  { echo "The token may not write the contents of $repository. GitHub answered ${status:-nothing}:" \
    "$(jq -r .message "$work/answer" 2> /dev/null)"; exit 1; }

words=${PRIVATE_WORDS:-$work/words}
[ -n "${PRIVATE_WORDS:-}" ] || (umask 077 && cat > "$words")

apks=$(realpath "${APKS:?name the folder with the signed apps for Android}")
apps=(mycelium-chats.apk mycelium-workspaces.apk)
files=${FILES:-$work/files}
[ -n "${FILES:-}" ] || "$root/scripts/release/pack.sh" "$package" "$files"
archive=mycelium-runtime-$version-x86_64-linux.tar.xz
portable=mycelium-runtime-$version-portable-x86_64-linux.tar.xz
[ "$(cat "$files/latest")" = "$version" ] || { echo "$files is not $version"; exit 1; }
(cd "$files" && sha256sum --check --quiet "$portable.sha256")

echo "Looking for private words"
mkdir "$work/source" "$work/flake" "$work/programs"
git -C "$root" archive "$commit" | tar x -C "$work/source"
tar xzf "$files/mycelium-next-flake.tar.gz" -C "$work/flake"
tar xJf "$files/$archive" -C "$work/programs"
mkdir "$work/portable"
tar xJf "$files/$portable" -C "$work/portable"
"$root/scripts/private_words.sh" --words "$words" "$work/source" "$work/flake" "$notes"
find "$work/programs" "$work/portable" -type f -exec strings -n 6 {} + > "$work/strings"
for app in "${apps[@]}"; do
  mkdir -p "$work/app/$app"
  unzip -q "$apks/$app" -d "$work/app/$app"
done
# AndroidX brings the public list of all top-level domains, which are ordinary words.
find "$work/app" -type f -exec strings -n 6 {} + -exec strings -n 6 -e l {} + |
  sed -E "s/aaa\|aarp\|[][()?:a-z0-9|-]+//g" >> "$work/strings"
"$root/scripts/private_words.sh" --words "$words" "$work/strings"

echo "Comparing the portable archive with $commit"
unpacked=$work/portable/mycelium-runtime-$version
for program in runtime_server runtime_arbiter; do
  [ "$("$unpacked/bin/$program" --version)" = "$program $version" ] ||
    { echo "$program is not $version"; exit 1; }
done
diff -r --no-dereference "$work/source/nix/portable/bin" "$unpacked/tools/bin"
for file in "$work"/source/nix/portable/{tools.json,*.service}; do
  cmp "$file" "$unpacked/share/mycelium-runtime/$(basename "$file")"
done

for app in "${apps[@]}"; do
  strings -n 5 -e l "$work/app/$app/AndroidManifest.xml" | grep -Fx "$version" > /dev/null ||
    { echo "$app is not $version"; exit 1; }
done

echo "Copying the source"
export GIT_AUTHOR_NAME=Claude GIT_AUTHOR_EMAIL=noreply@anthropic.com
export GIT_COMMITTER_NAME=Claude GIT_COMMITTER_EMAIL=noreply@anthropic.com
trailers='Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>
Co-Authored-By: puppybat <puppybat@tb.pro>'
git clone -q --depth 1 "https://github.com/$repository.git" "$work/copy"
find "$work/copy" -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {} +
cp -a "$work/source/." "$work/copy/"
cd "$work/copy"
git add -A -f
[ "$(git write-tree)" = "$(git -C "$root" rev-parse "$commit^{tree}")" ] ||
  { echo "The copy differs from $commit"; exit 1; }
if ! git diff --cached --quiet; then
  git commit -q -m "feat: [ai] publish Mycelium Runtime $version" -m "$trailers"
  push main
fi
copy=$(git rev-parse HEAD)

mkdir "$work/assets"
cp "$files/$archive" "$files/$portable" "$files/$portable.sha256" "$files/latest" \
  "$files/mycelium-next-flake.tar.gz" "${apps[@]/#/$apks/}" "$work/assets"

publish() {
  jq -n --arg tag "v$version" --arg copy "$copy" --rawfile notes "$notes" \
    '{tag_name: $tag, target_commitish: $copy, name: "Mycelium Runtime \($tag)", body: $notes,
      draft: true}' > "$work/release.json"
  id=$(github -X POST -d "@$work/release.json" "$api/releases" | jq -r .id)
  for file in "$work"/assets/*; do
    github -X POST -H 'Content-Type: application/octet-stream' -T "$file" \
      "https://uploads.github.com/repos/$repository/releases/$id/assets?name=$(basename "$file")" |
      jq -r '"\(.name) \(.state)"'
  done
  github -X PATCH -d '{"draft": false, "make_latest": "true"}' "$api/releases/$id" |
    jq -r .html_url
}

echo "Publishing v$version"
is_published=false
old=$(github "$api/releases?per_page=50" |
  jq -r --arg tag "v$version" '.[] | select(.tag_name == $tag) | "\(.id) \(.draft)"')
while read -r id is_draft; do
  [ -n "$id" ] || continue
  if [ "$is_draft" = true ]; then
    $is_trial || github -X DELETE "$api/releases/$id"
  else
    is_published=true
  fi
done <<< "$old"
if $is_published; then
  echo "v$version is published already"
  for file in mycelium-next-flake.tar.gz "$portable.sha256" latest; do
    curl -sSL --fail --retry 3 \
      "https://github.com/$repository/releases/download/v$version/$file" | cmp - "$files/$file"
  done
elif $is_trial; then
  echo "These would be the files of v$version:"
  (cd "$work/assets" && wc -c -- *)
else
  publish
fi

echo "Adding the flake to the branch nix"
git init -q -b nix "$work/nix"
cd "$work/nix"
git remote add origin "https://github.com/$repository.git"
if [ -n "$(git ls-remote origin refs/heads/nix)" ]; then
  git fetch -q --depth 1 origin nix
  git reset -q --soft FETCH_HEAD
fi
cp -a "$work/flake/mycelium-next/." .
git add -A -f
if ! git diff --cached --quiet; then
  git commit -q -m "feat: [ai] install Mycelium Runtime $version" -m "$trailers"
  push nix
fi
if $is_trial; then
  echo "Nothing was written to GitHub"
else
  echo "github:$repository/nix is at $(git rev-parse HEAD)"
fi
