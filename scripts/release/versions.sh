#!/usr/bin/env bash
# versions.sh <built package>: prints the version of each agent and helper that the package
# uses, and of each npm package that Claude's adapter needs.
set -euo pipefail
package=$(realpath "$1")

used_by() {
  strings -n 8 "$1" | grep -oE "/nix/store/[a-z0-9]{32}-$2-[0-9][0-9.]*" | sort -u |
    grep . || { echo "$1 does not name $2" >&2; exit 1; }
}

show() {
  echo "$1 ${2##*-}"
}

server=$package/bin/runtime_server
for helper in nono restic claude-agent-acp codex-acp opencode; do
  show "$helper" "$(used_by "$server" "$helper")"
done
show vibe "$(used_by "$server" mistral-vibe)"

claude=$(used_by "$server" claude-agent-acp)
codex=$(used_by "$server" codex-acp)
opencode=$(used_by "$server" opencode)
show claude-code "$(used_by "$claude/bin/claude-agent-acp" claude-code)"
show codex "$(used_by "$codex/bin/codex-acp" codex)"
show node "$(used_by "$codex/bin/.codex-acp-wrapped" nodejs)"
show ripgrep "$(used_by "$opencode/bin/opencode" ripgrep)"

adapter=$claude/lib/node_modules/@agentclientprotocol/claude-agent-acp
jq -r '.dependencies | keys[]' "$adapter/package.json" | while read -r name; do
  echo "claude-agent-acp/node_modules/$name $(jq -r .version "$adapter/node_modules/$name/package.json")"
done
