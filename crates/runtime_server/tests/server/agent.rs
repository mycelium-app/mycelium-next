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

/// Calls the tool that the last part of the prompt names, with the arguments `{"to":"Sam"}`,
/// and says what came back. For `wait_for_other_tools` it waits until it hears that its
/// tools changed. For `read_tools` it connects only to list its tools, and hangs up, as
/// Vibe does.
pub const CALLS_A_TOOL: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      tool=${line##*'"text":"'}
      tool=${tool%%'"'*}
      if [ "$tool" = read_tools ]; then
        exec 3>&- 4<&-
        connected=
      fi
      if [ -z "$connected" ]; then
        program=${session#*'"command":"'}
        program=${program%%'"'*}
        file=${session#*'"attach","'}
        file=${file%%'"'*}
        /bin/rm -f to_tools from_tools
        /usr/bin/mkfifo to_tools from_tools
        "$program" attach "$file" < to_tools > from_tools &
        attached=$!
        exec 3> to_tools 4< from_tools
        connected=yes
      fi
      case $session/$tool in
        *'"attach"'*/wait_for_other_tools)
          while read -r reply <&4; do
            case $reply in *'tools/list_changed'*) break ;; esac
          done
          say "other tools;" ;;
        *'"attach"'*/read_tools)
          printf '{"jsonrpc":"2.0","id":8,"method":"tools/list"}\n' >&3
          while read -r reply <&4; do
            case $reply in *'"id":8'*) break ;; esac
          done
          exec 3>&- 4<&-
          connected=
          wait "$attached"
          say "read;" ;;
        *'"attach"'*)
          printf '{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"%s","arguments":{"to":"Sam"}}}\n' "$tool" >&3
          while read -r reply <&4; do
            case $reply in *'"id":7'*) break ;; esac
          done
          case $reply in
            *'"text":"'*) reply=${reply#*'"text":"'} ;;
            *) reply=${reply#*'"message":"'} ;;
          esac
          say "${reply%%'"'*}" ;;
        *) say "no tools;" ;;
      esac
      state '"idle","stopReason":"end_turn"'"#;

pub fn agent(on_prompt: &str) -> String {
    AGENT.replace("ON_PROMPT", on_prompt)
}
