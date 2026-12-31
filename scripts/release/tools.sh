#!/usr/bin/env bash
# tools.sh <built package>: prints nix/portable/tools.json, with the agents and helpers in the
# versions of the package and the checksums that their makers publish.
set -euo pipefail
versions=$("$(dirname "$0")/versions.sh" "$1")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fetch() {
  curl -fsSL --retry 3 "$@"
}

version_of() {
  awk -v name="$1" '$1 == name { print $2 }' <<< "$versions"
}

download() {
  [[ $2 =~ ^[0-9a-f]{64}$ ]] || { echo "$1 has no checksum" >&2; exit 1; }
  jq -n --arg address "$1" --arg sha256 "$2" --arg form "$3" --arg to "$4" --argjson strip "$5" \
    '{$address, $sha256, $form}
      + if $to == "" then {} else {$to} end
      + if $strip == 0 then {} else {$strip} end'
}

from_github() {
  local sha256
  sha256=$(fetch "https://api.github.com/repos/$1/releases/tags/$2" |
    jq -r --arg file "$3" '.assets[] | select(.name == $file) | .digest | ltrimstr("sha256:")')
  download "https://github.com/$1/releases/download/$2/$3" "$sha256" "$4" "$5" "$6"
}

from_npm() {
  local about address
  about=$(fetch "https://registry.npmjs.org/$1/$2")
  address=$(jq -r .dist.tarball <<< "$about")
  fetch -o "$work/package" "$address"
  [ "sha512-$(openssl dgst -sha512 -binary "$work/package" | base64 -w0)" = \
    "$(jq -r .dist.integrity <<< "$about")" ] || { echo "$1 is not what npm says" >&2; exit 1; }
  download "$address" "$(sha256sum "$work/package" | cut -d' ' -f1)" tar "$3" 1
}

downloads_of() {
  local name=$1 version=$2 file
  case $name in
    claude-agent-acp)
      from_npm "@agentclientprotocol/$name" "$version" "node_modules/@agentclientprotocol/$name"
      while read -r package needed; do
        from_npm "${package#*/node_modules/}" "$needed" "${package#*/}"
      done < <(grep '^claude-agent-acp/node_modules/' <<< "$versions")
      ;;
    claude-code)
      local releases=https://downloads.claude.ai/claude-code-releases/$version
      file=$(fetch "$releases/manifest.json" | jq -r '.platforms["linux-x64"].checksum')
      download "$releases/linux-x64/claude" "$file" file claude 0
      ;;
    codex)
      from_github openai/codex "rust-v$version" \
        codex-package-x86_64-unknown-linux-musl.tar.gz tar "" 0
      ;;
    codex-acp)
      from_npm "@agentclientprotocol/$name" "$version" ""
      ;;
    node)
      file=node-v$version-linux-x64.tar.xz
      download "https://nodejs.org/dist/v$version/$file" \
        "$(fetch "https://nodejs.org/dist/v$version/SHASUMS256.txt" |
          awk -v file="$file" '$2 == file { print $1 }')" tar "" 1
      ;;
    nono)
      from_github nolabs-ai/nono "v$version" "nono-v$version-x86_64-unknown-linux-gnu.tar.gz" \
        tar "" 0
      ;;
    opencode)
      from_github anomalyco/opencode "v$version" opencode-linux-x64.tar.gz tar "" 0
      ;;
    restic)
      from_github restic/restic "v$version" "restic_${version}_linux_amd64.bz2" bzip2 restic 0
      ;;
    ripgrep)
      from_github BurntSushi/ripgrep "$version" \
        "ripgrep-$version-x86_64-unknown-linux-musl.tar.gz" tar "" 1
      ;;
    vibe)
      from_github mistralai/mistral-vibe "v$version" "vibe-acp-linux-x86_64-$version.tar.gz" \
        tar "" 0
      ;;
  esac
}

for name in claude-agent-acp claude-code codex codex-acp node nono opencode restic ripgrep vibe; do
  version=$(version_of "$name")
  downloads_of "$name" "$version" > "$work/downloads"
  jq -s --arg name "$name" --arg version "$version" '{$name, $version, downloads: .}' \
    "$work/downloads"
done | jq -s .
