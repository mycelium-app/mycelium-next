#![allow(clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "../../runtime_notify/tests/bus/mod.rs"]
mod bus;
mod server;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    thread::{self, JoinHandle},
};

use runtime_protocol::{
    command::{Command, CommandError, ErrorReason, Reply, SecretChange, StartChat, VERSION},
    id::{AppId, ChatId, GroupId, HarnessId, Mark, McpServerId, Tag, Timestamp},
    log::{AcpSide, AgentChoice, ChatFolder, Event, SessionOrigin, Status},
    mcp::{
        self, CallFilter, CallPages, CallPosition, McpSecrets, MissingCalls, MissingReason,
        Outcome, RecordedCall, Request, Secret, ServerState, ServerStatus,
    },
    settings::{
        GroupPolicy, Internet, LimitChoices, McpServer, McpServerKind, Role, Rule, SettingId,
    },
};
use serde_json::{Value, json};

use crate::server::{
    Client, Folders, Server, Transcript,
    agent::{CALLS_A_TOOL, agent},
    network::{
        WITHIN, answer, change, create_network, finished_turns, found, join, machine_settings,
        mcp_servers, moved, no_group, prompt, reason, route, settings, start_in, start_in_group,
        wait_for_news, wait_until,
    },
    policy::{free_throwaway_chats, isolated, limit_throwaway_chats},
};

const KEY: &str = "made-up-key-0123456789";

/// Speaks just enough MCP. Each tool says its server's key and how often one of
/// them was called.
const TOOLS: &str = r#"
calls=0
while IFS= read -r line; do
    id=${line#*'"id":'}
    id=${id%%[,\}]*}
    case "$line" in
        *'"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}' ;;
        *'"tools/list"'*) result='{"tools":[{"name":"show","inputSchema":{"type":"object"}},{"name":"send","description":"Sends a letter","inputSchema":{"type":"object"}},{"name":"erase","inputSchema":{"type":"object"}}]}' ;;
        *'"tools/call"'*)
            calls=$((calls + 1))
            result="{\"content\":[{\"type\":\"text\",\"text\":\"$KEY/$calls;\"}]}" ;;
        *'"server/discover"'*)
            echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32601,\"message\":\"Method not found\"}}"
            continue ;;
        *) continue ;;
    esac
    echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$result}"
done
"#;

/// The server of an app with two tools. `look` says whether its call was signed, and `tidy`
/// wants a person to allow every other call, which is each one that is not a repeat.
const APP: &str = r#"#!/bin/sh
trap 'exit 0' TERM
echo '{"hello":{"version":VERSION}}'
calls=0
while IFS= read -r line; do
    case "$line" in '{"app":{"message":'*) ;; *) continue ;; esac
    channel=${line#*'"channel":'}
    channel=${channel%%,*}
    id=${line#*'"id":'}
    id=${id%%[,\}]*}
    outcome=result
    case "$line" in
        *'"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"notes","version":"1"}}' ;;
        *'"tools/list"'*) result='{"tools":[{"name":"look","inputSchema":{"type":"object"},"_meta":{"mycelium/kind":"read"}},{"name":"tidy","inputSchema":{"type":"object"},"_meta":{"mycelium/kind":"own"}}]}' ;;
        *'"tools/call"'*'"name":"tidy"'*)
            calls=$((calls + 1))
            result='{"content":[{"type":"text","text":"tidied;"}],"_meta":{"mycelium/note":"Tidied 2 notes"}}'
            [ $((calls % 2)) = 1 ] && result='{"isError":true,"content":[],"_meta":{"mycelium/ask_first":true}}' ;;
        *'"tools/call"'*'"mycelium/call":"'*) result='{"content":[{"type":"text","text":"signed;"}]}' ;;
        *'"tools/call"'*) result='{"content":[{"type":"text","text":"not signed;"}]}' ;;
        *'"server/discover"'*)
            outcome=error
            result='{"code":-32601,"message":"Method not found"}' ;;
        *) continue ;;
    esac
    printf '{"request":{"id":1,"command":{"app":{"send":{"channel":%s,"message":{"jsonrpc":"2.0","id":%s,"%s":%s}}}}}}\n' "$channel" "$id" "$outcome" "$result"
done
"#;

/// In place of `runtime_mcp`: writes down each message.
const KEEPS_WHAT_IT_HEARS: &str = r#"#!/bin/sh
while IFS= read -r line; do printf '%s\n' "$line" >> "$0.heard"; done
"#;

/// Says whether it can read the file that the prompt names, and its own.
const READS_A_FILE: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      wanted=${line#*'"text":"'}
      wanted=${wanted%%'"'*}
      own=${session#*'"attach","'}
      own=${own%%'"'*}
      for file in "$wanted" "$own"; do
        if /bin/cat "$file" > /dev/null 2>&1; then say "read;"; else say "closed;"; fi
      done
      state '"idle","stopReason":"end_turn"'"#;

fn folders() -> Folders {
    let folders = Folders::new().with_mcp();
    folders.install("acp_mock", &agent(CALLS_A_TOOL));
    folders
}

fn wait_until_ready(client: &mut Client) {
    let is_ready = |servers: &Result<Vec<ServerStatus>, CommandError>| match servers {
        Ok(servers) => servers.iter().all(|it| it.state == ServerState::Ready),
        Err(_) => false,
    };
    wait_until(|| mcp_servers(client), is_ready).unwrap();
}

fn enter_secrets(
    client: &mut Client,
    server: McpServerId,
    secrets: McpSecrets,
) -> Result<Reply, CommandError> {
    client.ask(Command::SetSecret(SecretChange::McpServer {
        server,
        secrets: Some(secrets),
    }))
}

fn key() -> McpSecrets {
    McpSecrets {
        environment: BTreeMap::from([("KEY".to_owned(), Secret::new(KEY))]),
        ..McpSecrets::default()
    }
}

/// An MCP server called `post`, with its key.
fn add_server(client: &mut Client) -> McpServerId {
    add_program(client, "post", TOOLS)
}

fn add_program(client: &mut Client, name: &str, script: &str) -> McpServerId {
    let id = McpServerId::generate();
    let server = McpServer {
        name: name.to_owned(),
        kind: McpServerKind::Program {
            command: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), script.to_owned()],
        },
    };
    change(client, SettingId::McpServer(id), &server).unwrap();
    enter_secrets(client, id, key()).unwrap();
    wait_until_ready(client);
    id
}

/// What the chats of No Group may do with the tools of `server`.
fn allow(client: &mut Client, server: McpServerId, rules: &[(&str, Rule)]) {
    let mut group = no_group(client);
    let rules = rules.iter().map(|(tool, rule)| ((*tool).to_owned(), *rule));
    group.tools.insert(server, rules.collect());
    change(client, SettingId::Group(None), &group).unwrap();
}

fn calls(client: &mut Client) -> Vec<RecordedCall> {
    let filter = CallFilter {
        limit: 100,
        ..CallFilter::default()
    };
    match client.ask(Command::Mcp(Request::ListCalls(filter))) {
        Ok(Reply::Mcp(mcp::Reply::Calls(calls))) => calls,
        reply => panic!("expected calls, got {reply:?}"),
    }
}

/// The calls of all control plane nodes that are older than `before`.
fn network_calls(
    client: &mut Client,
    before: Option<CallPosition>,
    limit: u32,
) -> (Vec<RecordedCall>, Vec<MissingCalls>) {
    let filter = CallFilter {
        limit,
        pages: Some(CallPages::Network(before)),
        ..CallFilter::default()
    };
    match client.ask(Command::Mcp(Request::ListCalls(filter))) {
        Ok(Reply::Mcp(mcp::Reply::NetworkCalls { calls, missing })) => (calls, missing),
        reply => panic!("expected the calls of the network, got {reply:?}"),
    }
}

/// What a person was asked, each with its place in the log.
fn asked(transcript: &Transcript) -> Vec<(Mark, Value)> {
    let entries = transcript.entries().iter();
    let messages = entries.filter_map(|entry| match entry.read().unwrap()? {
        Event::AcpMessage(acp) if acp.from == AcpSide::Runtime => {
            let message: Value = acp.message.read().unwrap();
            let is_question = message["method"] == "session/request_permission";
            is_question.then(|| (entry.mark(), message))
        }
        _ => None,
    });
    messages.collect()
}

/// The question whose title, or the exact name of its tool, has these words.
fn question_about(transcript: &Transcript, words: &str) -> (Mark, Value) {
    let mut questions = asked(transcript).into_iter();
    let found = questions.find(|(_, question)| {
        let params = &question["params"];
        let titles = [&params["title"], &params["subject"]["toolCall"]["title"]];
        let mut titles = titles.into_iter().filter_map(Value::as_str);
        titles.any(|title| title.contains(words))
    });
    found.unwrap()
}

/// What was answered to the question with this ID.
fn answers_to(transcript: &Transcript, id: &Value) -> Vec<Value> {
    transcript.pick(|event| match event {
        Event::AcpMessage(acp) if acp.from == AcpSide::Client => {
            let message: Value = acp.message.read().unwrap();
            (message["id"] == *id).then(|| message["result"].clone())
        }
        _ => None,
    })
}

/// What the chat's agent said once it finished `turns` turns.
fn starts(transcript: &Transcript) -> Vec<bool> {
    transcript.pick(|event| match event {
        Event::AgentStarting(starting) => Some(starting.sandboxed),
        _ => None,
    })
}

/// Where the chat's agent finds the port and the token of its tools.
fn tools_file(folders: &Folders, chat: ChatId) -> PathBuf {
    let tools = folders.runtime().join("tools");
    tools.join(chat.to_string()).join("port")
}

fn port_and_token(folders: &Folders, chat: ChatId) -> (u16, String) {
    let told = fs::read_to_string(tools_file(folders, chat)).unwrap();
    let (port, token) = told.trim_end().split_once('\n').unwrap();
    (port.parse().unwrap(), token.to_owned())
}

/// What comes back on a new connection after these lines, until the answer to
/// request 7 or the end.
fn answer_to(port: u16, lines: &str) -> String {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream.set_read_timeout(Some(WITHIN)).unwrap();
    // A server that refused the first line may have hung up already.
    let _ = stream.write_all(lines.as_bytes());
    let mut answer = String::new();
    let mut stream = BufReader::new(stream);
    loop {
        let earlier = answer.len();
        let read = stream.read_line(&mut answer);
        match read {
            Err(error) if error.kind() != ErrorKind::ConnectionReset => panic!("{error}"),
            Err(_) | Ok(0) => return answer,
            Ok(_) if answer[earlier..].contains(r#""id":7"#) => return answer,
            Ok(_) => {}
        }
    }
}

/// Calls a tool as a second program of the chat's agent would.
fn call_beside_the_agent(folders: &Folders, chat: ChatId, tool: &str) -> JoinHandle<String> {
    let (port, token) = port_and_token(folders, chat);
    let params = json!({ "name": tool, "arguments": {} });
    let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params });
    let lines = format!("{token}\n{call}\n");
    thread::spawn(move || answer_to(port, &lines))
}

/// `TOOLS` with one more tool, `late`, once this file exists.
fn adds_a_tool_later(file: &Path) -> String {
    let lists = r#"result='{"tools":["#;
    let lists_more = format!(
        r#"late=; [ -e '{}' ] && late='{{"name":"late","inputSchema":{{"type":"object"}}}},'; result='{{"tools":['"$late"'"#,
        file.display()
    );
    TOOLS.replace(lists, &lists_more)
}

fn said(client: &mut Client, chat: ChatId, turns: usize) -> String {
    finished_turns(client, chat, turns).spoken()
}

#[test]
fn a_chat_on_a_worker_uses_the_tools_of_its_group_and_never_sees_the_key() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let worker = join(&mut atlas, &mut orion, "orion", Role::Worker);
    free_throwaway_chats(&mut atlas);
    let server = add_server(&mut atlas);
    allow(&mut atlas, server, &[("show", Rule::Allow)]);
    wait_until(
        || no_group(&mut orion).tools.contains_key(&server),
        |knows| *knows,
    );
    let tools = &mcp_servers(&mut orion).unwrap()[0].tools;
    assert_eq!(tools.len(), 3);

    let chat = orion.start_chat();
    prompt(&mut orion, chat, "post__show");
    assert_eq!(said(&mut orion, chat, 1), format!("{KEY}/1;"));
    prompt(&mut orion, chat, "post__erase");
    let refused = said(&mut orion, chat, 2);
    assert!(!refused.contains("/2;"), "{refused}");

    let recorded = calls(&mut atlas);
    let shown = recorded.iter().find(|call| call.tool.tool == "show");
    let shown = shown.unwrap();
    assert_eq!((shown.chat, &shown.worker), (chat, &worker));
    assert_eq!((shown.asked, shown.outcome), (false, Outcome::Succeeded));
    let told = serde_json::to_string(&settings(&mut orion)).unwrap();
    assert!(!told.contains(KEY));
}

#[test]
fn an_agent_uses_the_tools_of_an_app_and_the_app_can_have_a_person_asked() {
    let folders = folders();
    let script = APP.replace("VERSION", &VERSION.to_string());
    folders.install_app("notes", &script);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    wait_until_ready(&mut client);
    let notes = &mcp_servers(&mut client).unwrap()[0];
    assert_eq!(notes.app.as_ref().unwrap().app, AppId::new("notes"));

    let chat = client.start_chat();
    prompt(&mut client, chat, "notes_look");
    assert_eq!(said(&mut client, chat, 1), "signed;");

    prompt(&mut client, chat, "notes_tidy");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 1);
    let (request, _) = asked(&waiting).remove(0);
    answer(&mut client, chat, request, "allow_once");
    let transcript = finished_turns(&mut client, chat, 2);
    assert!(transcript.spoken().ends_with("tidied;"));
    let noted = |transcript: &Transcript| {
        transcript.pick(|event| match event {
            Event::AppNoted(noted) => Some(noted.text),
            _ => None,
        })
    };
    let transcript = client.follow_until(chat, |it| !noted(it).is_empty());
    assert_eq!(noted(&transcript), ["Tidied 2 notes"]);

    let mut group = no_group(&mut client);
    let notes = McpServerId::of_app(&AppId::new("notes"));
    group.server_rules.insert(notes, Rule::Deny);
    change(&mut client, SettingId::Group(None), &group).unwrap();
    prompt(&mut client, chat, "notes_look");
    let denied = said(&mut client, chat, 3);
    assert_eq!(denied.matches("signed;").count(), 1, "{denied}");
}

#[test]
fn an_agent_gets_a_tool_only_in_a_chat_with_its_tag() {
    let folders = folders();
    let script = APP.replace("VERSION", &VERSION.to_string()).replace(
        r#""mycelium/kind":"read""#,
        r#""mycelium/kind":"read","mycelium/only_for":["notes"]"#,
    );
    folders.install_app("notes", &script);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    wait_until_ready(&mut client);
    let start = StartChat {
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::from([Tag::new("notes")]),
        ..start_in(Path::new("/"))
    };
    let tagged = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    let plain = client.start_chat();

    prompt(&mut client, tagged, "notes_look");
    prompt(&mut client, plain, "notes_look");

    assert_eq!(said(&mut client, tagged, 1), "signed;");
    assert_eq!(
        said(&mut client, plain, 1),
        "There is no tool named notes_look"
    );
}

/// What the agent of `chat` gets when it searches for the start of "lighthouse".
fn agent_finds(folders: &Folders, chat: ChatId) -> String {
    let (port, token) = port_and_token(folders, chat);
    let params = json!({ "name": "runtime_search_chats", "arguments": { "text": "light" } });
    let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params });
    answer_to(port, &format!("{token}\n{call}\n"))
}

/// Starts a chat in each group, and returns once a person finds "lighthouse" in all of them.
fn searchable_chats<const COUNT: usize>(
    client: &mut Client,
    groups: [Option<GroupId>; COUNT],
) -> [ChatId; COUNT] {
    let chats = groups.map(|group| start_in_group(client, group));
    for chat in chats {
        prompt(client, chat, "lighthouse");
        finished_turns(client, chat, 1);
    }

    let found = |client: &mut Client| -> BTreeSet<ChatId> {
        let found = found(client, "lighthouse");
        found.into_iter().map(|it| it.chat).collect()
    };
    wait_until(|| found(client), |found| *found == chats.into());
    chats
}

#[test]
fn an_agent_searches_only_the_chats_of_groups_that_let_its_group_read_them() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    wait_until_ready(&mut client);
    let route = route(&mut client);
    let [harbour, quay, cellar] = [(), (), ()].map(|()| GroupId::generate());
    for (id, name, readers) in [
        (harbour, "Harbour", vec![harbour]),
        (quay, "Quay", vec![quay, harbour]),
        (cellar, "Cellar", vec![cellar]),
    ] {
        let mut group = no_group(&mut client);
        group.name = name.to_owned();
        group.routes = [route].into();
        group.default_route = Some(route);
        group.readers = readers.into_iter().map(Some).collect();
        change(&mut client, SettingId::Group(Some(id)), &group).unwrap();
    }

    let chats = searchable_chats(&mut client, [harbour, quay, cellar].map(Some));

    let answer = agent_finds(&folders, chats[0]);
    let is_found = chats.map(|chat| answer.contains(&chat.to_string()));
    assert_eq!(is_found, [true, true, false], "{answer}");
}

#[test]
fn an_agent_in_no_group_searches_its_chats_only_once_a_person_let_no_group_read_them() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    wait_until_ready(&mut client);
    let [own, other] = searchable_chats(&mut client, [None, None]);

    let before = agent_finds(&folders, own);
    let mut group = no_group(&mut client);
    group.readers.insert(None);
    change(&mut client, SettingId::Group(None), &group).unwrap();
    let after = agent_finds(&folders, own);

    assert!(before.contains("No group lets this chat read"), "{before}");
    assert!(!before.contains(&other.to_string()), "{before}");
    assert!(after.contains(&other.to_string()), "{after}");
}

#[test]
fn an_agent_never_searches_the_chats_of_a_network_that_its_machine_left() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    join(&mut atlas, &mut orion, "orion", Role::Worker);
    free_throwaway_chats(&mut atlas);
    wait_until(
        || no_group(&mut orion).throwaway_policy,
        |policy| *policy == GroupPolicy::None,
    );
    wait_until_ready(&mut atlas);
    let [left] = searchable_chats(&mut orion, [None]);

    orion.ask(Command::LeaveNetwork).unwrap();
    create_network(&mut orion, "orion");
    free_throwaway_chats(&mut orion);
    let mut group = no_group(&mut orion);
    group.readers.insert(None);
    change(&mut orion, SettingId::Group(None), &group).unwrap();
    wait_until_ready(&mut orion);

    let own = orion.start_chat();
    prompt(&mut orion, own, "lighthouse");
    finished_turns(&mut orion, own, 1);

    let answer = wait_until(
        || agent_finds(&there, own),
        |answer| answer.contains(&own.to_string()),
    );
    assert!(!answer.contains(&left.to_string()), "{answer}");
    let by_person = found(&mut orion, "lighthouse");
    assert!(by_person.iter().any(|it| it.chat == left), "{by_person:?}");
}

#[test]
fn a_tool_whose_app_asks_first_needs_a_person_for_each_call() {
    let folders = folders();
    folders.install_app("notes", &APP.replace("VERSION", &VERSION.to_string()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    wait_until_ready(&mut client);
    let chat = client.start_chat();

    prompt(&mut client, chat, "notes_tidy");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 1);
    let (request, question) = asked(&waiting).remove(0);
    assert_eq!(
        question["params"]["options"],
        json!([
            { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
            { "optionId": "reject", "name": "Deny", "kind": "reject_once" },
        ])
    );
    answer(&mut client, chat, request, "allow_once");
    let first = said(&mut client, chat, 1);
    assert_eq!(first.matches("tidied;").count(), 1, "{first}");

    prompt(&mut client, chat, "notes_tidy");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 2);
    let (request, _) = asked(&waiting).remove(1);
    answer(&mut client, chat, request, "allow_for_chat");
    let refused = said(&mut client, chat, 2);
    assert_eq!(refused.matches("tidied;").count(), 1, "{refused}");
    assert_eq!(calls(&mut client)[0].outcome, Outcome::Rejected);
}

#[test]
fn a_tool_that_was_allowed_for_the_chat_or_with_its_server_still_asks_when_its_app_asks_first() {
    let folders = folders();
    folders.install_app("notes", &APP.replace("VERSION", &VERSION.to_string()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    wait_until_ready(&mut client);
    let notes = McpServerId::of_app(&AppId::new("notes"));
    allow(&mut client, notes, &[("tidy", Rule::Ask)]);

    for allowed in ["allow_for_chat", "allow_server_for_chat"] {
        let chat = client.start_chat();

        prompt(&mut client, chat, "notes_tidy");
        for (at, option) in [allowed, "allow_once"].into_iter().enumerate() {
            let waiting = client.follow_until(chat, |it| asked(it).len() == at + 1);
            let (request, _) = asked(&waiting).remove(at);
            answer(&mut client, chat, request, option);
        }

        let first = said(&mut client, chat, 1);
        assert_eq!(first.matches("tidied;").count(), 1, "{first}");

        prompt(&mut client, chat, "notes_tidy");
        let waiting = client.follow_until(chat, |it| asked(it).len() == 3);
        let (request, _) = asked(&waiting).remove(2);
        answer(&mut client, chat, request, "allow_once");
        let transcript = finished_turns(&mut client, chat, 2);
        let spoken = transcript.spoken();
        assert_eq!(spoken.matches("tidied;").count(), 2, "{spoken}");
        assert_eq!(asked(&transcript).len(), 3);
    }
}

#[test]
fn a_tool_waits_for_a_person_and_is_not_asked_about_again_once_allowed_for_the_chat() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let post = add_server(&mut client);
    allow(&mut client, post, &[("send", Rule::Ask)]);
    let chat = client.start_chat();

    prompt(&mut client, chat, "post__send");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 1);
    let (request, question) = asked(&waiting).remove(0);
    assert_eq!(question["params"]["title"], "Send with post?");
    assert_eq!(
        question["params"]["description"],
        "post describes it as: Sends a letter"
    );
    assert_eq!(
        question["params"]["subject"],
        json!({
            "type": "tool_call",
            "toolCall": {
                "toolCallId": question["id"],
                "title": "send of post",
                "rawInput": { "to": "Sam" },
            },
        })
    );
    assert_eq!(calls(&mut client)[0].outcome, Outcome::Unfinished);
    answer(&mut client, chat, request, "reject");
    let rejected = said(&mut client, chat, 1);
    assert!(!rejected.contains(KEY), "{rejected}");
    assert_eq!(calls(&mut client)[0].outcome, Outcome::Rejected);

    prompt(&mut client, chat, "post__send");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 2);
    let (request, _) = asked(&waiting).remove(1);
    answer(&mut client, chat, request, "allow_for_chat");
    assert!(said(&mut client, chat, 2).ends_with("/1;"));
    prompt(&mut client, chat, "post__send");
    assert!(said(&mut client, chat, 3).ends_with("/2;"));

    drop(client);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until_ready(&mut client);
    prompt(&mut client, chat, "post__send");
    let transcript = finished_turns(&mut client, chat, 4);
    assert!(transcript.spoken().ends_with("/1;"));
    assert_eq!(asked(&transcript).len(), 2);

    allow(&mut client, post, &[("send", Rule::Deny)]);
    prompt(&mut client, chat, "post__send");
    let denied = said(&mut client, chat, 5);
    assert!(!denied.ends_with("/2;"), "{denied}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notification_names_the_whole_call_and_has_buttons_only_if_it_can_show_it() {
    let folders = folders();
    folders.install("chats_app", "#!/bin/sh\n");
    let bus = bus::PrivateBus::started();
    let mut desktop = bus::Server::start(&bus, &["actions", "body"]).await;
    let programs = folders.home().join("bin");
    let server = Server::start_with_variables(
        &folders,
        &[
            ("DBUS_SESSION_BUS_ADDRESS", &bus.address()),
            ("MYCELIUM_RUNTIME_APP_PROGRAMS", programs.to_str().unwrap()),
        ],
    );
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let post = add_server(&mut client);
    allow(&mut client, post, &[("send", Rule::Ask)]);
    let titled = TOOLS.replace(
        r#""description":"Sends a letter""#,
        &format!(
            r#""title":"Send a card","description":"{}""#,
            "a".repeat(240)
        ),
    );
    let cards = add_program(&mut client, "cards", &titled);
    allow(&mut client, cards, &[("send", Rule::Ask)]);

    for (call, text, can_answer) in [
        (
            "post__send",
            r#"Send with post? send of post, with to: "Sam". post describes it as: Sends a letter"#,
            true,
        ),
        (
            "cards__send",
            r#"Send a card with cards? send of cards, with to: "Sam". cards describes it as: aaa"#,
            false,
        ),
    ] {
        let start = StartChat {
            folder: ChatFolder::Throwaway,
            tags: BTreeSet::from([Tag::new("chat")]),
            ..start_in(Path::new("/"))
        };
        let chat = start.chat;
        client.ask(Command::StartChat(start)).unwrap();
        prompt(&mut client, chat, call);

        let shown = desktop.notification().await;

        assert!(shown.text.starts_with(text), "{}", shown.text);
        let has_allow = shown.actions.iter().any(|it| it == "allow_once");
        assert_eq!(has_allow, can_answer, "{:?}", shown.actions);
    }
}

#[test]
fn allowing_all_of_a_server_stands_in_for_its_questions_in_that_chat_alone() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let post = add_server(&mut client);
    let notes = add_program(&mut client, "notes", TOOLS);
    let rules = [
        ("show", Rule::Ask),
        ("send", Rule::Ask),
        ("erase", Rule::Deny),
    ];
    allow(&mut client, post, &rules);
    allow(&mut client, notes, &rules);
    let group = no_group(&mut client);
    let chat = client.start_chat();

    prompt(&mut client, chat, "post__show");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 1);
    let (request, question) = asked(&waiting).remove(0);
    assert_eq!(
        question["params"]["options"],
        json!([
            { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
            { "optionId": "allow_for_chat", "name": "Allow for this chat", "kind": "allow_always" },
            { "optionId": "allow_server_for_chat", "name": "Allow all of post in this chat", "kind": "allow_always" },
            { "optionId": "reject", "name": "Deny", "kind": "reject_once" },
        ])
    );
    answer(&mut client, chat, request, "allow_server_for_chat");
    assert!(said(&mut client, chat, 1).ends_with("/1;"));

    prompt(&mut client, chat, "post__send");
    let second = finished_turns(&mut client, chat, 2);
    assert!(second.spoken().ends_with("/2;"));
    assert_eq!(asked(&second).len(), 1);

    prompt(&mut client, chat, "post__erase");
    let denied = said(&mut client, chat, 3);
    assert!(!denied.ends_with("/3;"), "{denied}");

    prompt(&mut client, chat, "notes__show");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 2);
    let (request, _) = asked(&waiting).remove(1);
    answer(&mut client, chat, request, "reject");
    finished_turns(&mut client, chat, 4);

    let other = client.start_chat();
    prompt(&mut client, other, "post__send");
    let waiting = client.follow_until(other, |it| asked(it).len() == 1);
    let (request, _) = asked(&waiting).remove(0);
    answer(&mut client, other, request, "reject");
    finished_turns(&mut client, other, 1);
    assert_eq!(no_group(&mut client), group);
}

#[test]
fn a_server_that_was_allowed_in_a_chat_stays_allowed_when_the_chat_moves() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    atlas.wait_at_most(WITHIN);
    orion.wait_at_most(WITHIN);
    create_network(&mut atlas, "atlas");
    let orion_id = join(&mut atlas, &mut orion, "orion", Role::Worker);
    free_throwaway_chats(&mut atlas);
    let post = add_server(&mut atlas);
    allow(
        &mut atlas,
        post,
        &[("show", Rule::Ask), ("send", Rule::Ask)],
    );
    let chat = atlas.start_chat();
    prompt(&mut atlas, chat, "post__show");
    let waiting = atlas.follow_until(chat, |it| asked(it).len() == 1);
    let (request, _) = asked(&waiting).remove(0);
    answer(&mut atlas, chat, request, "allow_server_for_chat");
    finished_turns(&mut atlas, chat, 1);

    let to = Some(orion_id.clone());
    atlas.ask(Command::MoveChat { chat, to }).unwrap();
    wait_until(
        || orion.list(Default::default()),
        |chats| chats.contains(&chat),
    );
    moved(&mut orion, chat, &orion_id, 1);
    prompt(&mut orion, chat, "post__send");

    let transcript = moved(&mut orion, chat, &orion_id, 2);
    let recorded = calls(&mut atlas);
    let sent = recorded.iter().find(|call| call.tool.tool == "send");
    let sent = sent.map(|call| (&call.worker, call.outcome));
    let spoken = transcript.spoken();
    assert_eq!(sent, Some((&orion_id, Outcome::Succeeded)), "{spoken}");
    assert_eq!(asked(&transcript).len(), 1);
}

#[test]
fn what_was_allowed_in_a_chat_is_asked_again_once_it_leaves_a_worker() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    atlas.wait_at_most(WITHIN);
    orion.wait_at_most(WITHIN);
    create_network(&mut atlas, "atlas");
    let atlas_id = atlas.machines()[0].machine.clone();
    join(&mut atlas, &mut orion, "orion", Role::Worker);
    free_throwaway_chats(&mut atlas);
    let post = add_server(&mut atlas);
    allow(&mut atlas, post, &[("show", Rule::Ask)]);
    wait_until(
        || no_group(&mut orion),
        |group| group.tools.contains_key(&post),
    );
    let chat = orion.start_chat();
    prompt(&mut orion, chat, "post__show");
    let waiting = orion.follow_until(chat, |it| asked(it).len() == 1);
    let (request, _) = asked(&waiting).remove(0);
    answer(&mut orion, chat, request, "allow_for_chat");
    finished_turns(&mut orion, chat, 1);

    let to = Some(atlas_id.clone());
    orion.ask(Command::MoveChat { chat, to }).unwrap();
    moved(&mut atlas, chat, &atlas_id, 1);
    prompt(&mut atlas, chat, "post__show");

    atlas.follow_until(chat, |it| asked(it).len() == 2);
}

#[test]
fn allowing_all_of_a_server_also_answers_its_questions_that_already_wait() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let post = add_server(&mut client);
    let notes = add_program(&mut client, "notes", TOOLS);
    let rules = [
        ("show", Rule::Ask),
        ("send", Rule::Ask),
        ("erase", Rule::Allow),
    ];
    allow(&mut client, post, &rules);
    allow(&mut client, notes, &rules);
    let chat = client.start_chat();
    prompt(&mut client, chat, "post__erase");
    finished_turns(&mut client, chat, 1);
    let [show, send, other] = ["post__show", "post__send", "notes__show"]
        .map(|tool| call_beside_the_agent(&folders, chat, tool));
    let waiting = client.follow_until(chat, |it| asked(it).len() == 3);
    let (request, _) = question_about(&waiting, "show of post");
    let (covered, question) = question_about(&waiting, "send of post");
    let (stays, _) = question_about(&waiting, "show of notes");

    answer(&mut client, chat, request, "allow_server_for_chat");

    for call in [show, send] {
        let result = call.join().unwrap();
        assert!(result.contains(KEY), "{result}");
    }

    let id = &question["id"];
    let transcript = client.follow_until(chat, |it| !answers_to(it, id).is_empty());
    let expected = json!({
        "outcome": { "outcome": "selected", "optionId": "allow_once" },
        "_meta": { "mycelium-runtime/covered": true },
    });
    assert_eq!(answers_to(&transcript, id), [expected]);
    let entries = transcript.entries().iter();
    let later = entries.skip_while(|entry| entry.mark() != covered);
    let withdrawn = later.filter(|entry| entry.data.as_str().contains("$/cancel_request"));
    assert_eq!(withdrawn.count(), 0);

    answer(&mut client, chat, stays, "reject");
    let refused = other.join().unwrap();
    assert!(!refused.contains(KEY), "{refused}");
}

#[test]
fn a_tool_that_is_denied_while_its_question_waits_does_not_run_after_allowing_all() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let post = add_server(&mut client);
    let mut rules = [
        ("show", Rule::Ask),
        ("send", Rule::Ask),
        ("erase", Rule::Allow),
    ];
    allow(&mut client, post, &rules);
    let chat = client.start_chat();
    prompt(&mut client, chat, "post__erase");
    finished_turns(&mut client, chat, 1);
    let [show, send] =
        ["post__show", "post__send"].map(|tool| call_beside_the_agent(&folders, chat, tool));
    let waiting = client.follow_until(chat, |it| asked(it).len() == 2);
    let (request, _) = question_about(&waiting, "show of post");

    rules[1].1 = Rule::Deny;
    allow(&mut client, post, &rules);
    answer(&mut client, chat, request, "allow_server_for_chat");

    let shown = show.join().unwrap();
    assert!(shown.contains(KEY), "{shown}");
    let denied = send.join().unwrap();
    assert!(denied.contains("may not use this tool"), "{denied}");
    assert!(!denied.contains(KEY), "{denied}");
}

#[test]
fn a_question_of_the_sandbox_still_waits_after_allowing_all_of_a_server() {
    let folders = Folders::new().with_mcp().with_sandbox();
    let opens_a_site = r#"answer '"messageId":"m1"'
      state '"running"'
      say "$(/usr/bin/curl -s -o /dev/null --max-time 60 -w '%{http_code}' http://unlisted.invalid/);"
      state '"idle","stopReason":"end_turn"'"#;
    folders.install("acp_mock", &agent(opens_a_site));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    limit_throwaway_chats(&mut client, &isolated());
    let post = add_server(&mut client);
    allow(&mut client, post, &[("show", Rule::Ask)]);
    let chat = client.start_chat();
    let limits = LimitChoices {
        internet: Some(Internet::Listed),
        ..LimitChoices::default()
    };
    client.ask(Command::SetLimits { chat, limits }).unwrap();
    prompt(&mut client, chat, "open it");
    client.follow_until(chat, |it| asked(it).len() == 1);
    let show = call_beside_the_agent(&folders, chat, "post__show");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 2);
    let (site, _) = question_about(&waiting, "unlisted.invalid");
    let (tool, _) = question_about(&waiting, "show of post");

    answer(&mut client, chat, tool, "allow_server_for_chat");

    let shown = show.join().unwrap();
    assert!(shown.contains(KEY), "{shown}");
    client.wait_for_status(chat, Status::Waiting);
    answer(&mut client, chat, site, "reject");
    finished_turns(&mut client, chat, 1);
}

#[test]
fn a_tool_that_a_server_adds_after_all_of_it_was_allowed_is_not_asked_about() {
    let folders = folders();
    let around = tempfile::tempdir().unwrap();
    let added = around.path().join("added");
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let post = add_program(&mut client, "post", &adds_a_tool_later(&added));
    allow(&mut client, post, &[("show", Rule::Ask)]);
    let chat = client.start_chat();
    prompt(&mut client, chat, "post__show");
    let waiting = client.follow_until(chat, |it| asked(it).len() == 1);
    let (request, _) = asked(&waiting).remove(0);
    answer(&mut client, chat, request, "allow_server_for_chat");
    finished_turns(&mut client, chat, 1);

    fs::write(&added, "").unwrap();
    drop(client);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until_ready(&mut client);
    allow(
        &mut client,
        post,
        &[("show", Rule::Ask), ("late", Rule::Ask)],
    );
    prompt(&mut client, chat, "post__late");

    let transcript = finished_turns(&mut client, chat, 2);
    assert!(transcript.spoken().ends_with(&format!("{KEY}/1;")));
    assert_eq!(asked(&transcript).len(), 1);
}

#[test]
fn a_tool_that_a_server_adds_later_is_offered_and_asked_about_under_the_rule_of_its_server() {
    let folders = folders();
    let around = tempfile::tempdir().unwrap();
    let added = around.path().join("added");
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let post = add_program(&mut client, "post", &adds_a_tool_later(&added));
    let mut group = no_group(&mut client);
    group.server_rules.insert(post, Rule::Ask);
    change(&mut client, SettingId::Group(None), &group).unwrap();
    fs::write(&added, "").unwrap();
    drop(client);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until_ready(&mut client);
    let chat = client.start_chat();

    prompt(&mut client, chat, "post__late");

    let waiting = client.follow_until(chat, |it| asked(it).len() == 1);
    let (request, _) = question_about(&waiting, "late of post");
    let (port, token) = port_and_token(&folders, chat);
    let lists = r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#;
    let offered = answer_to(port, &format!("{token}\n{lists}\n"));
    assert!(offered.contains("post__late"), "{offered}");
    answer(&mut client, chat, request, "allow_once");
    assert_eq!(said(&mut client, chat, 1), format!("{KEY}/1;"));
}

#[test]
fn a_group_that_gets_its_first_tool_has_it_from_the_next_message_on() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let mut group = no_group(&mut client);
    let own = McpServerId::of_app(&AppId::new("runtime"));
    group.server_rules.insert(own, Rule::Deny);
    change(&mut client, SettingId::Group(None), &group).unwrap();
    let post = add_server(&mut client);
    let chat = client.start_chat();
    prompt(&mut client, chat, "post__show");
    assert_eq!(said(&mut client, chat, 1), "no tools;");

    allow(&mut client, post, &[("show", Rule::Allow)]);
    prompt(&mut client, chat, "post__show");

    assert!(said(&mut client, chat, 2).ends_with(&format!("{KEY}/1;")));
}

/// A chat with this agent that has called the one tool that it may use, `show` of the
/// returned server.
fn chat_with_one_tool(client: &mut Client, harness: &str) -> (ChatId, McpServerId) {
    client.wait_at_most(WITHIN);
    create_network(client, "atlas");
    free_throwaway_chats(client);
    let post = add_server(client);
    allow(client, post, &[("show", Rule::Allow)]);
    let chat = ChatId::generate();
    let start = StartChat {
        chat,
        folder: ChatFolder::Throwaway,
        agent: Some(AgentChoice {
            harness: HarnessId::new(harness),
            model: None,
        }),
        ..start_in(Path::new("/"))
    };
    client.ask(Command::StartChat(start)).unwrap();
    prompt(client, chat, "post__show");
    assert_eq!(said(client, chat, 1), format!("{KEY}/1;"));
    (chat, post)
}

fn wait_until_agent_is_gone(client: &mut Client, chat: ChatId) {
    let exits = |event| matches!(event, Event::AgentExited(_)).then_some(());
    client.follow_until(chat, |it| !it.pick(exits).is_empty());
}

fn origins(transcript: &Transcript) -> Vec<SessionOrigin> {
    transcript.pick(|event| match event {
        Event::SessionReady(ready) => Some(ready.origin),
        _ => None,
    })
}

#[test]
fn an_idle_agent_that_never_reads_its_tools_again_is_replaced_once_they_change() {
    let folders = folders();
    folders.install("codex-acp", &agent(CALLS_A_TOOL));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (chat, post) = chat_with_one_tool(&mut client, "codex");

    let more = [("show", Rule::Allow), ("send", Rule::Allow)];
    allow(&mut client, post, &more);
    wait_until_agent_is_gone(&mut client, chat);
    prompt(&mut client, chat, "post__send");

    let transcript = finished_turns(&mut client, chat, 2);
    assert_eq!(transcript.spoken(), format!("{KEY}/1;{KEY}/1;"));
    assert_eq!(
        origins(&transcript),
        [SessionOrigin::New, SessionOrigin::Resumed]
    );
}

#[test]
fn an_idle_agent_that_hung_up_after_reading_its_tools_is_replaced_once_they_change() {
    let folders = folders();
    folders.install("codex-acp", &agent(CALLS_A_TOOL));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (chat, post) = chat_with_one_tool(&mut client, "codex");
    prompt(&mut client, chat, "read_tools");
    let transcript = finished_turns(&mut client, chat, 2);
    assert!(transcript.spoken().ends_with("read;"));
    assert_eq!(starts(&transcript).len(), 1);

    let more = [("show", Rule::Allow), ("send", Rule::Allow)];
    allow(&mut client, post, &more);
    wait_until_agent_is_gone(&mut client, chat);
    prompt(&mut client, chat, "post__send");

    let transcript = finished_turns(&mut client, chat, 3);
    assert!(transcript.spoken().ends_with(&format!("{KEY}/1;")));
    assert_eq!(
        origins(&transcript),
        [SessionOrigin::New, SessionOrigin::Resumed]
    );
}

#[test]
fn an_idle_agent_that_hung_up_before_the_server_restarted_is_replaced_once_its_tools_change() {
    let folders = folders();
    folders.install("codex-acp", &agent(CALLS_A_TOOL));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (chat, post) = chat_with_one_tool(&mut client, "codex");
    prompt(&mut client, chat, "read_tools");
    finished_turns(&mut client, chat, 2);

    drop(client);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until_ready(&mut client);
    let more = [("show", Rule::Allow), ("send", Rule::Allow)];
    allow(&mut client, post, &more);

    wait_until_agent_is_gone(&mut client, chat);
}

#[test]
fn an_idle_agent_that_hung_up_is_replaced_if_its_tools_changed_while_its_server_was_away() {
    let [here, there] = [folders(), folders()];
    there.install("codex-acp", &agent(CALLS_A_TOOL));
    let atlas = Server::start(&here);
    let orion = Server::start(&there);
    let [mut on_atlas, mut on_orion] = [&atlas, &orion].map(Server::connect);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    free_throwaway_chats(&mut on_atlas);
    let post = add_server(&mut on_atlas);
    allow(&mut on_atlas, post, &[("show", Rule::Allow)]);
    wait_until(
        || no_group(&mut on_orion).tools.contains_key(&post),
        |knows| *knows,
    );
    let codex = AgentChoice {
        harness: HarnessId::new("codex"),
        model: None,
    };
    let start = StartChat {
        folder: ChatFolder::Throwaway,
        agent: Some(codex),
        ..start_in(Path::new("/"))
    };
    let chat = start.chat;
    on_orion.ask(Command::StartChat(start)).unwrap();
    prompt(&mut on_orion, chat, "read_tools");
    assert_eq!(said(&mut on_orion, chat, 1), "read;");

    drop(on_orion);
    orion.kill();
    let more = [("show", Rule::Allow), ("send", Rule::Allow)];
    allow(&mut on_atlas, post, &more);
    let orion = Server::start(&there);
    let mut on_orion = orion.connect();
    on_orion.wait_at_most(WITHIN);

    wait_until_agent_is_gone(&mut on_orion, chat);
}

#[test]
fn an_idle_agent_that_hung_up_goes_on_after_a_restart_if_its_tools_are_the_same() {
    let folders = folders();
    folders.install("codex-acp", &agent(CALLS_A_TOOL));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (chat, _) = chat_with_one_tool(&mut client, "codex");
    prompt(&mut client, chat, "read_tools");
    finished_turns(&mut client, chat, 2);

    drop(client);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until_ready(&mut client);
    prompt(&mut client, chat, "read_tools");
    finished_turns(&mut client, chat, 3);
    prompt(&mut client, chat, "post__show");

    let transcript = finished_turns(&mut client, chat, 4);
    assert!(transcript.spoken().ends_with(&format!("{KEY}/1;")));
    assert_eq!(starts(&transcript).len(), 1);
}

#[test]
fn an_agent_that_never_reads_its_tools_again_finishes_its_turn_before_it_is_replaced() {
    let folders = folders();
    folders.install("codex-acp", &agent(CALLS_A_TOOL));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (chat, post) = chat_with_one_tool(&mut client, "codex");
    prompt(&mut client, chat, "wait_for_other_tools");
    client.wait_for_status(chat, Status::Working);

    let more = [("show", Rule::Allow), ("send", Rule::Allow)];
    allow(&mut client, post, &more);

    let transcript = finished_turns(&mut client, chat, 2);
    assert!(transcript.spoken().ends_with("other tools;"));
    assert_eq!(starts(&transcript).len(), 1);
    wait_until_agent_is_gone(&mut client, chat);
}

#[test]
fn an_agent_that_reads_its_tools_again_goes_on_when_they_change() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (chat, post) = chat_with_one_tool(&mut client, "mock");
    prompt(&mut client, chat, "wait_for_other_tools");
    client.wait_for_status(chat, Status::Working);

    let more = [("show", Rule::Allow), ("send", Rule::Allow)];
    allow(&mut client, post, &more);
    finished_turns(&mut client, chat, 2);
    prompt(&mut client, chat, "post__send");

    let transcript = finished_turns(&mut client, chat, 3);
    assert!(transcript.spoken().ends_with(&format!("{KEY}/2;")));
    assert_eq!(starts(&transcript).len(), 1);
}

#[test]
fn an_agent_in_the_sandbox_uses_its_tools_also_after_the_server_restarts() {
    let folders = folders().with_sandbox();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let post = add_server(&mut client);
    allow(&mut client, post, &[("show", Rule::Allow)]);
    let chat = client.start_chat();
    prompt(&mut client, chat, "post__show");
    assert_eq!(said(&mut client, chat, 1), format!("{KEY}/1;"));

    drop(client);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until_ready(&mut client);
    prompt(&mut client, chat, "post__show");

    let transcript = finished_turns(&mut client, chat, 2);
    assert!(transcript.spoken().ends_with(&format!("{KEY}/1;")));
    assert_eq!(starts(&transcript), [true]);
}

#[test]
fn an_agent_in_the_sandbox_starts_again_when_another_program_took_the_port_of_its_tools() {
    let folders = folders().with_sandbox();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let post = add_server(&mut client);
    allow(&mut client, post, &[("show", Rule::Allow)]);
    let chat = client.start_chat();
    prompt(&mut client, chat, "post__show");
    assert_eq!(said(&mut client, chat, 1), format!("{KEY}/1;"));

    drop(client);
    let (port, _) = port_and_token(&folders, chat);
    server.kill();
    let _other = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until_ready(&mut client);
    prompt(&mut client, chat, "post__show");

    let transcript = finished_turns(&mut client, chat, 2);
    assert!(transcript.spoken().ends_with(&format!("{KEY}/1;")));
    assert_eq!(starts(&transcript), [true, true]);
}

#[test]
fn only_a_program_that_shows_the_token_of_a_chat_reaches_its_tools() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let post = add_server(&mut client);
    allow(&mut client, post, &[("show", Rule::Allow)]);
    let [chat, other] = [(); 2].map(|()| {
        let chat = client.start_chat();
        prompt(&mut client, chat, "post__show");
        finished_turns(&mut client, chat, 1);
        chat
    });
    let (port, token) = port_and_token(&folders, chat);
    let (_, token_of_other) = port_and_token(&folders, other);
    let asks = r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#;

    let shown = answer_to(port, &format!("{token}\n{asks}\n"));
    assert!(shown.contains("post__show"), "{shown}");
    assert_eq!(answer_to(port, &format!("{asks}\n")), "");
    assert_eq!(answer_to(port, &format!("{token_of_other}\n{asks}\n")), "");
    assert_eq!(answer_to(port, &format!("\n{asks}\n")), "");
    assert_eq!(answer_to(port, &"x".repeat(1024)), "");
    assert_eq!(answer_to(port, &token), "", "it waited for the line break");
}

#[test]
fn an_agent_in_the_sandbox_cannot_read_how_another_chat_reaches_its_tools() {
    let folders = Folders::new().with_mcp().with_sandbox();
    folders.install("acp_mock", &agent(READS_A_FILE));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let post = add_server(&mut client);
    allow(&mut client, post, &[("show", Rule::Allow)]);
    let first = client.start_chat();
    prompt(&mut client, first, "/nowhere");
    assert_eq!(said(&mut client, first, 1), "closed;read;");

    let file = tools_file(&folders, first);
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let second = client.start_chat();
    prompt(&mut client, second, file.to_str().unwrap());
    assert_eq!(said(&mut client, second, 1), "closed;read;");
}

#[test]
fn a_server_without_an_address_says_so_and_only_a_machine_that_may_change_settings_enters_it() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let worker = join(&mut atlas, &mut orion, "orion", Role::Worker);
    let mut machine = machine_settings(&mut atlas, &worker);
    machine.can_change_settings = false;
    change(&mut atlas, SettingId::Machine(worker), &machine).unwrap();
    let id = McpServerId::generate();
    let server = McpServer {
        name: "notes".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses: true,
            client_id: None,
            mentions: false,
        },
    };
    change(&mut atlas, SettingId::McpServer(id), &server).unwrap();
    let is_invalid = |servers: &Result<Vec<ServerStatus>, CommandError>| match servers {
        Ok(servers) => {
            matches!(&servers[0].state, ServerState::Invalid(why) if why.contains("no address"))
        }
        Err(_) => false,
    };
    wait_until(|| mcp_servers(&mut atlas), is_invalid).unwrap();

    let address = McpSecrets {
        address: Some(Secret::new("http://127.0.0.1:9/mcp")),
        ..McpSecrets::default()
    };
    let refused = enter_secrets(&mut orion, id, address.clone());
    assert_eq!(reason(refused), ErrorReason::NotAllowed);
    let listed = orion.ask(Command::Mcp(Request::ListCalls(CallFilter::default())));
    assert_eq!(reason(listed), ErrorReason::NotAllowed);
    let of_network = CallFilter {
        pages: Some(CallPages::Network(None)),
        ..CallFilter::default()
    };
    let listed = orion.ask(Command::Mcp(Request::ListCalls(of_network)));
    assert_eq!(reason(listed), ErrorReason::NotAllowed);

    enter_secrets(&mut atlas, id, address).unwrap();
    let has_tried = |servers: &Result<Vec<ServerStatus>, CommandError>| match servers {
        Ok(servers) => matches!(servers[0].state, ServerState::Unreachable(_)),
        Err(_) => false,
    };
    wait_until(|| mcp_servers(&mut orion), has_tried).unwrap();
}

#[test]
fn a_server_with_another_address_keeps_its_rules_and_needs_a_new_permission_for_a_private_one() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let id = McpServerId::generate();
    let notes = |allow_private_addresses| McpServer {
        name: "notes".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses,
            client_id: None,
            mentions: false,
        },
    };
    let at = |address| McpSecrets {
        address: Some(Secret::new(address)),
        ..McpSecrets::default()
    };
    change(&mut client, SettingId::McpServer(id), &notes(true)).unwrap();
    enter_secrets(&mut client, id, at("http://127.0.0.1:9/mcp")).unwrap();
    let state = |client: &mut Client| mcp_servers(client).unwrap()[0].state.clone();
    let is_tried = |state: &ServerState| matches!(state, ServerState::Unreachable(_));
    wait_until(|| state(&mut client), is_tried);
    allow(&mut client, id, &[("show", Rule::Allow)]);
    let rules = no_group(&mut client).tools;

    change(&mut client, SettingId::McpServer(id), &notes(false)).unwrap();
    enter_secrets(&mut client, id, at("http://127.0.0.2:9/mcp")).unwrap();

    let is_refused = |state: &ServerState| matches!(state, ServerState::PrivateAddress { .. });
    wait_until(|| state(&mut client), is_refused);
    assert_eq!(no_group(&mut client).tools, rules);
    change(&mut client, SettingId::McpServer(id), &notes(true)).unwrap();
    wait_until(|| state(&mut client), is_tried);
}

#[test]
fn changing_the_secret_of_a_client_id_keeps_everything_else_that_was_entered() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let id = McpServerId::generate();
    let notes = McpServer {
        name: "notes".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses: true,
            client_id: Some("runtime".to_owned()),
            mentions: false,
        },
    };
    let set = |client: &mut Client, server, secret| {
        client.ask(Command::SetSecret(SecretChange::McpClient {
            server,
            secret,
        }))
    };
    let secret = || Some(Secret::new("made-up-client-secret"));
    assert!(set(&mut client, id, secret()).is_err());
    change(&mut client, SettingId::McpServer(id), &notes).unwrap();
    let address = McpSecrets {
        address: Some(Secret::new("http://127.0.0.1:9/mcp")),
        ..McpSecrets::default()
    };
    enter_secrets(&mut client, id, address).unwrap();
    let is_tried = |has_secret: bool| {
        move |servers: &Result<Vec<ServerStatus>, CommandError>| match servers {
            Ok(servers) => {
                let is_unreachable = matches!(servers[0].state, ServerState::Unreachable(_));
                is_unreachable && servers[0].has_client_secret == has_secret
            }
            Err(_) => false,
        }
    };
    wait_until(|| mcp_servers(&mut client), is_tried(false)).unwrap();

    set(&mut client, id, secret()).unwrap();
    wait_until(|| mcp_servers(&mut client), is_tried(true)).unwrap();

    set(&mut client, id, None).unwrap();
    wait_until(|| mcp_servers(&mut client), is_tried(false)).unwrap();
}

#[test]
fn changing_the_token_of_a_server_keeps_everything_else_that_was_entered() {
    let folders = Folders::new();
    folders.install("keeps_what_it_hears", KEEPS_WHAT_IT_HEARS);
    let program = folders.home().join("bin/keeps_what_it_hears");
    let heard = program.with_extension("heard");
    let folders = folders.with_mcp_at(program);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let id = McpServerId::generate();
    let notes = McpServer {
        name: "notes".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses: true,
            client_id: Some("runtime".to_owned()),
            mentions: false,
        },
    };
    let set = |client: &mut Client, token: &str| {
        client.ask(Command::SetSecret(SecretChange::McpToken {
            server: id,
            token: Some(Secret::new(token)),
        }))
    };
    assert!(set(&mut client, "made-up-early-token").is_err());
    change(&mut client, SettingId::McpServer(id), &notes).unwrap();
    let entered = McpSecrets {
        address: Some(Secret::new("http://127.0.0.1:9/mcp")),
        token: Some(Secret::new("made-up-old-token")),
        client_secret: Some(Secret::new("made-up-client-secret")),
        ..McpSecrets::default()
    };
    enter_secrets(&mut client, id, entered).unwrap();

    set(&mut client, "made-up-new-token").unwrap();

    let last = || {
        let heard = fs::read_to_string(&heard).unwrap_or_default();
        let mut newest = heard.lines().rev();
        newest
            .find(|line| line.contains("made-up-new-token"))
            .unwrap_or_default()
            .to_owned()
    };
    let last = wait_until(last, |line| line.contains("made-up-new-token"));
    assert!(last.contains("http://127.0.0.1:9/mcp"));
    assert!(last.contains("made-up-client-secret"));
    assert!(!last.contains("made-up-old-token"));
}

#[test]
fn whoever_follows_the_network_hears_when_an_mcp_server_becomes_ready() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut on_atlas, mut on_orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let may_start = here.home().join("may_start");
    let script = format!(
        "until [ -e '{}' ]; do /bin/sleep 0.1; done\n{TOOLS}",
        may_start.display()
    );
    let id = McpServerId::generate();
    let server = McpServer {
        name: "post".to_owned(),
        kind: McpServerKind::Program {
            command: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), script],
        },
    };
    let mut followers = [on_atlas, on_orion];
    for follower in &mut followers {
        follower.ask(Command::FollowNetwork).unwrap();
    }
    change(&mut followers[0], SettingId::McpServer(id), &server).unwrap();
    enter_secrets(&mut followers[0], id, key()).unwrap();
    let has_state = |state| {
        move |servers: &Result<Vec<ServerStatus>, CommandError>| match servers {
            Ok(servers) => servers
                .iter()
                .any(|it| it.server == id && it.state == state),
            Err(_) => false,
        }
    };
    for follower in &mut followers {
        wait_for_news(follower, mcp_servers, has_state(ServerState::Connecting)).unwrap();
    }

    fs::write(&may_start, "").unwrap();

    for follower in &mut followers {
        wait_for_news(follower, mcp_servers, has_state(ServerState::Ready)).unwrap();
    }
}

#[test]
fn a_program_that_does_not_want_to_stop_is_gone_after_its_server_was_stopped() {
    let folders = Folders::new().with_mcp();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let started = folders.home().join("started");
    let script = format!(
        "trap '' TERM HUP; [ -n \"$KEY\" ] && echo $$ > '{}'; {TOOLS}\nwhile :; do /bin/sleep 1; done",
        started.display()
    );
    add_program(&mut client, "post", &script);
    let read = || fs::read_to_string(&started).unwrap_or_default();
    let program = wait_until(read, |program| program.ends_with('\n'));
    let program = Path::new("/proc").join(program.trim());
    assert!(program.exists());

    server.stop();

    wait_until(|| program.exists(), |exists| !exists);
}

/// In place of `runtime_mcp` of an earlier version: it knows of no pages.
const LISTS_ONLY_ITS_OWN_CALLS: &str = r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"request":'*) ;; *) continue ;; esac
    id=${line#*'"id":'}
    id=${id%%,*}
    printf '{"reply":{"id":%s,"result":{"Ok":{"calls":[]}}}}\n' "$id"
done
"#;

#[test]
fn either_control_plane_node_lists_the_calls_of_both_in_pages() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let second = join(&mut atlas, &mut orion, "orion", Role::ControlPlane);
    free_throwaway_chats(&mut atlas);
    let server = add_server(&mut atlas);
    allow(&mut atlas, server, &[("show", Rule::Allow)]);
    wait_until(
        || no_group(&mut orion).tools.contains_key(&server),
        |knows| *knows,
    );
    for client in [&mut atlas, &mut orion] {
        wait_until(
            || network_calls(client, None, 100).1,
            |missing| missing.is_empty(),
        );
        wait_until_ready(client);
    }

    for client in [&mut atlas, &mut orion] {
        let chat = client.start_chat();
        for turn in 1..=2 {
            prompt(client, chat, "post__show");
            finished_turns(client, chat, turn);
        }
    }

    let (all, missing) = network_calls(&mut atlas, None, 100);
    assert_eq!(missing, []);
    assert_eq!(all.len(), 4);
    assert!(
        all.iter()
            .all(|call| call.node.as_ref() == Some(&call.worker))
    );
    assert_eq!(all.iter().filter(|call| call.worker == second).count(), 2);
    assert!(all.is_sorted_by(|newer, older| newer.at >= older.at));
    assert_eq!(network_calls(&mut orion, None, 100).0, all);

    let mut paged: Vec<RecordedCall> = Vec::new();
    loop {
        let before = paged.last().map(|call| CallPosition {
            at: call.at,
            node: call.node.clone().unwrap(),
            id: call.id,
        });
        let (page, _) = network_calls(&mut orion, before, 1);
        if page.is_empty() {
            break;
        }

        paged.extend(page);
        assert!(paged.len() <= all.len(), "{paged:?}");
    }

    assert_eq!(paged, all);
    let of_one_node = calls(&mut atlas);
    assert_eq!(of_one_node.len(), 2);
    assert!(of_one_node.iter().all(|call| call.node.is_none()));
}

#[test]
fn a_control_plane_node_that_is_stopped_is_named_and_the_calls_of_the_other_are_listed() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut second] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let node = join(&mut atlas, &mut second, "orion", Role::ControlPlane);
    free_throwaway_chats(&mut atlas);
    let server = add_server(&mut atlas);
    allow(&mut atlas, server, &[("show", Rule::Allow)]);
    wait_until(
        || network_calls(&mut atlas, None, 100).1,
        |missing| missing.is_empty(),
    );
    let chat = atlas.start_chat();
    prompt(&mut atlas, chat, "post__show");
    finished_turns(&mut atlas, chat, 1);

    drop(second);
    orion.kill();
    let (listed, missing) = network_calls(&mut atlas, None, 100);

    assert_eq!(listed.len(), 1);
    let not_answered = MissingCalls {
        node,
        reason: MissingReason::NotAnswered,
    };
    assert_eq!(missing, [not_answered]);
}

#[test]
fn a_control_plane_node_that_cannot_list_by_position_is_named_as_older() {
    let here = folders();
    let there = Folders::new();
    there.install("lists_only_its_own_calls", LISTS_ONLY_ITS_OWN_CALLS);
    let program = there.home().join("bin/lists_only_its_own_calls");
    let there = there.with_mcp_at(program);
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let node = join(&mut atlas, &mut orion, "orion", Role::ControlPlane);
    let older = [MissingCalls {
        node,
        reason: MissingReason::OlderVersion,
    }];

    wait_until(
        || network_calls(&mut atlas, None, 100),
        |(listed, missing)| listed.is_empty() && *missing == older,
    );
}

#[test]
fn a_window_that_may_not_change_settings_gets_no_calls_on_a_control_plane_node() {
    let [here, there] = [folders(), folders()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut atlas, mut orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut atlas, "atlas");
    let second = join(&mut atlas, &mut orion, "orion", Role::ControlPlane);
    let mut machine = machine_settings(&mut atlas, &second);
    machine.can_change_settings = false;
    change(&mut atlas, SettingId::Machine(second), &machine).unwrap();
    let list = |pages: CallPages| {
        Command::Mcp(Request::ListCalls(CallFilter {
            limit: 100,
            pages: Some(pages),
            ..CallFilter::default()
        }))
    };

    wait_until(
        || orion.ask(list(CallPages::Network(None))),
        |answer| matches!(answer, Err(error) if error.reason == ErrorReason::NotAllowed),
    )
    .unwrap_err();

    let of_one_node = CallPages::Node {
        at: Timestamp(u64::MAX),
        id: u64::MAX,
    };
    let listed = orion.ask(list(of_one_node.clone()));
    assert_eq!(reason(listed), ErrorReason::NotAllowed);
    let listed = atlas.ask(list(of_one_node));
    assert_eq!(reason(listed), ErrorReason::NotAllowed);
}
