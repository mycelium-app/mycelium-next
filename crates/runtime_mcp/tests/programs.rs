#![allow(clippy::unwrap_used)]

mod common;

use common::{Runtime, program_server};

use runtime_protocol::{
    id::GroupId,
    mcp::{ConnectionId, FromMcp, ServerState, ToMcp},
    settings::Rule,
};

/// Speaks just enough MCP. Its one tool shows a variable and how often it was
/// called, and after a call every copy of the server has another tool. With `NEWEST` it speaks the
/// version without a handshake, where a client has to ask for announcements. With `OLDER` it
/// refuses that version and lists the ones it speaks.
const SERVER: &str = r#"
tools='{"name":"show","inputSchema":{"type":"object"}}'
calls=0
echo $$ >> "$PID_FILE"
while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    case "$line" in
        *'"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"test","version":"1"}}' ;;
        *'"tools/list"'*)
            all=$tools
            if [ -e "$PID_FILE.called" ]; then
                all="$tools,{\"name\":\"later\",\"inputSchema\":{\"type\":\"object\"}}"
            fi
            result="{\"tools\":[$all]}" ;;
        *'"tools/call"'*)
            calls=$((calls + 1))
            result="{\"content\":[{\"type\":\"text\",\"text\":\"$GIVEN/$RUNTIME_OWN_VARIABLE/$calls\"}]}"
            touch "$PID_FILE.called"
            echo "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\",\"params\":{$about}}" ;;
        *'"subscriptions/listen"'*)
            about="\"_meta\":{\"io.modelcontextprotocol/subscriptionId\":$id}"
            echo "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/subscriptions/acknowledged\",\"params\":{$about,\"notifications\":{\"toolsListChanged\":true}}}"
            continue ;;
        *'"server/discover"'*)
            if [ -n "$NEWEST" ]; then
                echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"resultType\":\"complete\",\"supportedVersions\":[\"2026-07-28\"],\"capabilities\":{\"tools\":{\"listChanged\":true}},\"ttlMs\":0,\"cacheScope\":\"private\"}}"
                continue
            fi
            if [ -n "$OLDER" ]; then
                echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32022,\"message\":\"Unsupported protocol version\",\"data\":{\"supported\":[\"2025-11-25\",\"2025-06-18\",\"2025-03-26\"],\"requested\":\"2026-07-28\"}}}"
                continue
            fi
            echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32601,\"message\":\"Method not found\"}}"
            continue ;;
        *) continue ;;
    esac
    echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$result}"
done
"#;

#[tokio::test]
async fn a_program_gets_its_own_variables_and_announces_new_tools() {
    runs_and_announces("").await;
}

#[tokio::test]
async fn a_program_of_the_newest_version_does_so_too() {
    runs_and_announces("yes").await;
}

#[tokio::test]
async fn a_program_that_refuses_the_newest_version_is_used_with_an_older_one() {
    let folder = tempfile::tempdir().unwrap();
    let pid_file = folder.path().join("pid");
    let variables = [("OLDER", "yes"), ("PID_FILE", pid_file.to_str().unwrap())];
    let servers = vec![program_server("local", SERVER, &variables)];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("show".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime.ready("local").await;

    assert_eq!(runtime.list_tools().await, ["local__show"]);
    assert_eq!(runtime.call("local__show").await, ("//1".to_owned(), false));
}

fn is_running(pid: &str) -> bool {
    std::path::Path::new("/proc").join(pid).exists()
}

async fn runs_and_announces(newest: &str) {
    let folder = tempfile::tempdir().unwrap();
    let pid_file = folder.path().join("pid");
    let variables = [
        ("GIVEN", "from-settings"),
        ("NEWEST", newest),
        ("PID_FILE", pid_file.to_str().unwrap()),
    ];
    let servers = vec![program_server("local", SERVER, &variables)];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("show".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    assert_eq!(runtime.ready("local").await.shown_address, None);
    assert_eq!(runtime.list_tools().await, ["local__show"]);

    let shown = runtime.call("local__show").await;
    assert_eq!(shown, ("from-settings//1".to_owned(), false));
    let later = runtime.wait_for(|message| match message {
        FromMcp::ServerChanged(status) => status.tools.get(1).cloned(),
        _ => None,
    });
    assert_eq!(later.await.tool, "later");
    assert_eq!(runtime.list_tools().await, ["local__show"]);

    let pids = std::fs::read_to_string(&pid_file).unwrap();
    assert_eq!(pids.lines().filter(|pid| is_running(pid)).count(), 2);
    runtime.stop().await;
    assert!(!pids.lines().any(is_running));
}

#[tokio::test]
async fn programs_that_refuse_to_stop_are_stopped_too() {
    let folder = tempfile::tempdir().unwrap();
    let pid_file = folder.path().join("pid");
    let script = format!("trap '' TERM\n{SERVER}\nwhile :; do sleep 1; done");
    let variables = [("PID_FILE", pid_file.to_str().unwrap())];
    let servers = vec![program_server("local", &script, &variables)];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("show".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    assert_eq!(runtime.call("local__show").await.0, "//1");

    runtime.stop().await;

    let pids = std::fs::read_to_string(&pid_file).unwrap();
    assert_eq!(pids.lines().count(), 2);
    assert!(!pids.lines().any(is_running));
}

#[tokio::test]
async fn groups_do_not_share_what_a_server_keeps() {
    let folder = tempfile::tempdir().unwrap();
    let pid_file = folder.path().join("pid");
    let variables = [("PID_FILE", pid_file.to_str().unwrap())];
    let servers = vec![program_server("local", SERVER, &variables)];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("show".to_owned(), Rule::Allow);
    let one = Some(GroupId::generate());
    let other = Some(GroupId::generate());

    for (connection, group, expected) in [
        (1, one, "//1"),
        (2, one, "//2"),
        (3, other, "//1"),
        (4, None, "//1"),
        (5, one, "//3"),
    ] {
        runtime.chat.connection = ConnectionId(connection);
        runtime.chat.group = group;
        runtime.open_chat().await;
        assert_eq!(runtime.call("local__show").await.0, expected);
    }

    for connection in [1, 2, 5] {
        let connection = ConnectionId(connection);
        runtime.send(ToMcp::ChatClosed { connection }).await;
    }

    let pids = std::fs::read_to_string(&pid_file).unwrap();
    let first_group = pids.lines().nth(1).unwrap();
    while is_running(first_group) {
        runtime.all_calls().await;
    }

    runtime.chat.connection = ConnectionId(6);
    runtime.open_chat().await;
    assert_eq!(runtime.call("local__show").await.0, "//1");
}

#[tokio::test]
async fn a_program_that_fails_says_why_without_its_secrets() {
    let folder = tempfile::tempdir().unwrap();
    let script = "echo \"cannot use $API_KEY\" >&2; exit 3";
    let servers = vec![program_server(
        "local",
        script,
        &[("API_KEY", "very-secret")],
    )];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;

    let is_unreachable = |state: &ServerState| matches!(state, ServerState::Unreachable(_));
    let status = runtime.status("local", is_unreachable).await;

    let ServerState::Unreachable(reason) = status.state else {
        unreachable!();
    };
    assert!(reason.contains("cannot use [hidden]"), "{reason}");
}
