//! An agent that a test writes as a shell script.

/// An agent with one model. `ON_PROMPT` is what it does with a prompt.
const AGENT: &str = r#"#!/bin/sh
answer() { printf '{"jsonrpc":"2.0","id":"%s","result":{%s}}\n' "$id" "$1"; }
update() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{%s}}}\n' "$1"; }
state() { update '"sessionUpdate":"state_update","state":'"$1"; }
say() { update '"sessionUpdate":"agent_message_chunk","messageId":"a1","content":{"type":"text","text":"'"$1"'"}'; }
options='"configOptions":[{"configId":"model","name":"Model","category":"model","type":"select","currentValue":"large","options":[{"value":"large","name":"Large"}]}]'
while read -r line; do
  id=${line#*'"id":"'}
  id=${id%%'"'*}
  case $line in
    *'"initialize"'*) answer '"protocolVersion":2,"info":{"name":"agent","version":"1"},"capabilities":{"session":{}}' ;;
    *'"session/new"'* | *'"session/resume"'*)
      session=$line
      answer '"sessionId":"s1",'"$options" ;;
    *'"session/set_config_option"'*) answer "$options" ;;
    *'"session/prompt"'*)
      ON_PROMPT ;;
  esac
done
"#;

pub const FINISHES: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      say "done"
      state '"idle","stopReason":"end_turn"'"#;

pub fn agent(on_prompt: &str) -> String {
    AGENT.replace("ON_PROMPT", on_prompt)
}
