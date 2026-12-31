//! What the real agents ask of a provider that Runtime gives them. The provider
//! is a stand-in on this machine, so no login or account is used:
//! `env -i HOME=/tmp/empty PATH="$PATH" cargo test -p runtime_harness --test providers -- --ignored`.
//! `PATH` has to lead to `claude`, `claude-agent-acp`, `codex`, `codex-acp`, `opencode`,
//! `vibe` and `vibe-acp`. The four tests of an import are run with
//! `… --test providers sessions_are_read_without_a_change -- --ignored`.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use common::{Log, close, in_sandbox, is_ready, is_turn_end, keeper, plain, program, text};
use runtime_harness::{
    agent::{Agents, LeavesProvider},
    harness::Harness,
    session_files::SessionFiles,
    settings::list,
    spec::{ChangedOption, Key, Moved, Provider, Spec, Start},
    stored_sessions::{StoredSessions, has_sessions},
};
use runtime_protocol::{
    id::{ChatId, ModelId, PromptId, SessionId},
    log::TurnOutcome,
    raw::RawJson,
    settings::ApiFormat,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const MODEL: &str = "acme-large";
/// `codex-acp` asks this model for a chat's title, with none of the chat's settings.
const CODEX_TITLE_MODEL: &str = "gpt-5.6-luna";
const WORD: &str = "heron";
const PASS: &str = "chat-pass";
/// The stand-in answers a prompt with it by running it as a command, in OpenCode's way.
const COMMAND: &str = "touch command-ran";

#[derive(Clone, Debug)]
struct Asked {
    path: String,
    has_pass: bool,
    body: Value,
}

/// Answers every request, and remembers what it was.
async fn stand_in(asked: Arc<Mutex<Vec<Asked>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(reply(stream, asked.clone()));
        }
    });
    address
}

async fn reply(stream: TcpStream, asked: Arc<Mutex<Vec<Asked>>>) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if stream.read_line(&mut head).await? == 0 {
            return Ok(());
        }
    }

    let length = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        let is_length = name.eq_ignore_ascii_case("content-length");
        is_length.then(|| value.trim().parse().unwrap())
    });
    let mut body = vec![0; length.unwrap_or(0)];
    stream.read_exact(&mut body).await?;
    asked.lock().unwrap().push(Asked {
        path: head.split(' ').nth(1).unwrap().to_owned(),
        has_pass: head.contains(PASS),
        body: serde_json::from_slice(&body).unwrap_or_default(),
    });

    let path = head.split(' ').nth(1).unwrap();
    let request: Value = serde_json::from_slice(&body).unwrap_or_default();
    let (kind, answer) = answer(path, &request);
    let status = if path.starts_with("/v1/models") {
        "404 Not Found"
    } else {
        "200 OK"
    };
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        answer.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(answer.as_bytes()).await
}

/// Says "heron", the way each format says it.
fn answer(path: &str, request: &Value) -> (&'static str, String) {
    if request["stream"] != true {
        return ("application/json", whole_answer(path).to_string());
    }

    let events = if path.starts_with("/v1/messages") {
        messages_events()
    } else if path.starts_with("/v1/responses") {
        responses_events()
    } else {
        chat_events(request)
    };
    let mut stream: String = events
        .iter()
        .map(|event| match event["type"].as_str() {
            Some(name) => format!("event: {name}\ndata: {event}\n\n"),
            None => format!("data: {event}\n\n"),
        })
        .collect();
    if path.starts_with("/v1/chat") {
        stream.push_str("data: [DONE]\n\n");
    }

    ("text/event-stream", stream)
}

fn whole_answer(path: &str) -> Value {
    if path.contains("count_tokens") {
        json!({ "input_tokens": 9 })
    } else if path.starts_with("/v1/messages") {
        json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": MODEL,
            "content": [{ "type": "text", "text": WORD }],
            "stop_reason": "end_turn", "stop_sequence": null,
            "usage": { "input_tokens": 9, "output_tokens": 1 },
        })
    } else if path.starts_with("/v1/responses") {
        response("completed", json!([said_item()]))
    } else if path.starts_with("/v1/chat") {
        json!({
            "id": "chat_1", "object": "chat.completion", "created": 1, "model": MODEL,
            "choices": [{
                "index": 0, "finish_reason": "stop",
                "message": { "role": "assistant", "content": WORD },
            }],
            "usage": { "prompt_tokens": 9, "completion_tokens": 1, "total_tokens": 10 },
        })
    } else {
        json!({ "id": MODEL, "type": "model", "display_name": MODEL, "object": "model" })
    }
}

fn messages_events() -> Vec<Value> {
    let usage = json!({ "input_tokens": 9, "output_tokens": 1 });
    vec![
        json!({ "type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": MODEL,
            "content": [], "stop_reason": null, "stop_sequence": null, "usage": usage,
        }}),
        json!({ "type": "content_block_start", "index": 0,
            "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 0,
            "delta": { "type": "text_delta", "text": WORD } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta",
            "delta": { "stop_reason": "end_turn", "stop_sequence": null }, "usage": usage }),
        json!({ "type": "message_stop" }),
    ]
}

fn said_item() -> Value {
    json!({
        "id": "item_1", "type": "message", "role": "assistant", "status": "completed",
        "content": [{ "type": "output_text", "text": WORD, "annotations": [] }],
    })
}

fn response(status: &str, output: Value) -> Value {
    json!({
        "id": "resp_1", "object": "response", "created_at": 1, "model": MODEL,
        "status": status, "output": output, "error": null, "incomplete_details": null,
        "parallel_tool_calls": true, "tool_choice": "auto", "tools": [],
        "usage": {
            "input_tokens": 9, "output_tokens": 1, "total_tokens": 10,
            "input_tokens_details": { "cached_tokens": 0 },
            "output_tokens_details": { "reasoning_tokens": 0 },
        },
    })
}

fn responses_events() -> Vec<Value> {
    let place = json!({ "item_id": "item_1", "output_index": 0, "content_index": 0 });
    let at_place = |kind: &str, field: &str, value: Value| {
        let mut event = place.clone();
        event["type"] = json!(kind);
        event[field] = value;
        event
    };
    let part = |text: &str| json!({ "type": "output_text", "text": text, "annotations": [] });
    let empty = json!({
        "id": "item_1", "type": "message", "role": "assistant",
        "status": "in_progress", "content": [],
    });
    let mut events = vec![
        json!({ "type": "response.created", "response": response("in_progress", json!([])) }),
        json!({ "type": "response.output_item.added", "output_index": 0, "item": empty }),
        at_place("response.content_part.added", "part", part("")),
        at_place("response.output_text.delta", "delta", json!(WORD)),
        at_place("response.output_text.done", "text", json!(WORD)),
        at_place("response.content_part.done", "part", part(WORD)),
        json!({ "type": "response.output_item.done", "output_index": 0, "item": said_item() }),
        json!({ "type": "response.completed",
            "response": response("completed", json!([said_item()])) }),
    ];
    for (number, event) in events.iter_mut().enumerate() {
        event["sequence_number"] = json!(number);
    }

    events
}

fn chat_events(request: &Value) -> Vec<Value> {
    let chunk = |delta: Value, end: Value| {
        json!({
            "id": "chat_1", "object": "chat.completion.chunk", "created": 1, "model": MODEL,
            "choices": [{ "index": 0, "delta": delta, "finish_reason": end }],
        })
    };
    let mut messages = request["messages"].as_array().into_iter().flatten();
    let has_run = messages.any(|message| message["role"] == "tool");
    let is_command = request["messages"].to_string().contains(COMMAND);
    let (said, end) = if is_command && !has_run && request["tools"].is_array() {
        let arguments = json!({ "command": COMMAND }).to_string();
        let call = json!({
            "index": 0, "id": "call_1", "type": "function",
            "function": { "name": "shell", "arguments": arguments },
        });
        (
            json!({ "role": "assistant", "tool_calls": [call] }),
            "tool_calls",
        )
    } else {
        (json!({ "role": "assistant", "content": WORD }), "stop")
    };
    let mut last = chunk(json!({}), json!(end));
    last["usage"] = json!({ "prompt_tokens": 9, "completion_tokens": 1, "total_tokens": 10 });
    vec![chunk(said, Value::Null), last]
}

/// Settings in the chat's folder and the person's home that name another provider.
fn write_other_settings(folder: &Path, home: &Path, address: &str) {
    let codex = format!(
        r#"
        model = "other"
        model_provider = "other"
        [model_providers.other]
        name = "other"
        base_url = "{address}/v1"
        "#
    );
    let vibe = format!(
        r#"
        active_model = "mine"
        [[providers]]
        name = "other"
        api_base = "{address}/v1"
        [[models]]
        name = "{MODEL}"
        provider = "other"
        alias = "mine"
        [[models]]
        name = "{MODEL}"
        provider = "other"
        alias = "{MODEL}"
        [utility_models]
        title = "mine"
        "#
    );
    for (name, settings) in [(".codex", codex), (".vibe", vibe)] {
        fs::create_dir_all(home.join(name)).unwrap();
        fs::write(home.join(name).join("config.toml"), settings).unwrap();
    }

    let claude = json!({ "model": "other", "availableModels": ["sonnet"], "env": {
        "ANTHROPIC_BASE_URL": address,
        "ANTHROPIC_AUTH_TOKEN": "other",
        "ANTHROPIC_MODEL": "other",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL": "other",
    }});
    let opencode = json!({
        "model": "other/other",
        "small_model": "other/other",
        "agent": { "build": { "model": "other/other" } },
        "provider": { "other": {
            "npm": "@ai-sdk/openai-compatible",
            "options": { "baseURL": address, "apiKey": "other" },
            "models": { "other": { "name": "other" } },
        }},
    });
    fs::create_dir(folder.join(".claude")).unwrap();
    fs::write(folder.join(".claude/settings.json"), claude.to_string()).unwrap();
    fs::write(folder.join("opencode.json"), opencode.to_string()).unwrap();
}

/// Two turns, the second in a new process that resumes the session on another model,
/// and in another folder and home if the agent can move. Then a third, on another
/// account in the first folder.
async fn asks_only_what_it_was_given(harness: Harness, format: ApiFormat, path: &str) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let asked_elsewhere = Arc::new(Mutex::new(Vec::new()));
    let root = tempfile::tempdir().unwrap();
    let elsewhere = stand_in(asked_elsewhere.clone()).await;
    let folder = root.path().join("work");
    let new_folder = root.path().join("new/work");
    for folder in [&folder, &new_folder] {
        fs::create_dir_all(folder).unwrap();
        write_other_settings(folder, &folder.with_file_name("home"), &elsewhere);
    }

    let agents = Agents::new(keeper(), root.path());
    let chat = ChatId::generate();
    let first = Spec {
        harness,
        program: Some(in_own_home(harness)),
        wrapper: Vec::new(),
        port: None,
        login: None,
        hidden_login: None,
        shared_login: None,
        only_free_models: false,
        provider: Some(Provider {
            format,
            address: stand_in(asked.clone()).await,
            key: Key(PASS.to_owned()),
        }),
        web_search: false,
        model: Some(ModelId::new("acme-small")),
        effort: None,
        options: Vec::new(),
        instructions: None,
        environment: Default::default(),
        git: Default::default(),
        shared_settings: Default::default(),
        settings: Default::default(),
        folder: folder.to_str().unwrap().to_owned(),
        start: Start::New,
        moved: None,
        mcp_servers: Vec::new(),
    };
    let session = turn(&agents, chat, first.clone(), "Name a bird").await;
    check(harness, "acme-small", path, &asked.lock().unwrap());
    asked.lock().unwrap().clear();

    let from = session_files(harness, &folder);
    let to = session_files(harness, &new_folder);
    let can_move = move_session(&session, (&from, &folder), (&to, &new_folder)).await;
    assert_eq!(can_move, harness != Harness::Vibe);
    let old_folder = folder.clone();
    let folder = if can_move { new_folder } else { folder };
    let second = Spec {
        folder: folder.to_str().unwrap().to_owned(),
        moved: can_move.then(Moved::default),
        model: Some(ModelId::new(MODEL)),
        start: Start::Resume(session.clone()),
        options: vec![ChangedOption {
            option: "model".to_owned(),
            value: RawJson::of(&"mine").unwrap(),
        }],
        ..first
    };
    turn(&agents, chat, second.clone(), "Name a fish").await;
    check(harness, MODEL, path, &asked.lock().unwrap());
    assert!(knows(&asked, WORD));
    if can_move {
        assert!(knows(
            &asked,
            &format!("Its folder is now {}", folder.display())
        ));
        asked.lock().unwrap().clear();
        let login = root.path().join("account");
        fs::create_dir(&login).unwrap();
        let account = SessionFiles {
            login: Some(login.clone()),
            ..from
        };
        move_session(&session, (&to, &folder), (&account, &old_folder)).await;
        let back = Spec {
            login: Some(login),
            folder: old_folder.to_str().unwrap().to_owned(),
            ..second
        };
        turn(&agents, chat, back, "Name a tree").await;
        assert!(knows(&asked, "Name a bird") && knows(&asked, "Name a fish"));
    }

    assert!(asked_elsewhere.lock().unwrap().is_empty());
}

/// Two turns under a policy that opens nothing but the chat's folder, with a login
/// folder that is a link.
async fn runs_in_a_sandbox(harness: Harness, format: ApiFormat) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let address = stand_in(asked.clone()).await;
    let port = address.rsplit_once(':').unwrap().1.parse().unwrap();
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("work");
    let account = root.path().join("account");
    let login = root.path().join("login");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&account).unwrap();
    symlink(&account, &login).unwrap();
    let spec = Spec {
        harness,
        program: None,
        wrapper: Vec::new(),
        port: None,
        login: Some(login),
        hidden_login: None,
        shared_login: None,
        only_free_models: false,
        provider: Some(Provider {
            format,
            address,
            key: Key(PASS.to_owned()),
        }),
        web_search: false,
        model: Some(ModelId::new(MODEL)),
        effort: None,
        options: Vec::new(),
        instructions: None,
        environment: Default::default(),
        git: Default::default(),
        shared_settings: Default::default(),
        settings: Default::default(),
        folder: folder.to_str().unwrap().to_owned(),
        start: Start::New,
        moved: None,
        mcp_servers: Vec::new(),
    };
    let mut spec = in_sandbox(spec, root.path(), Some(port));

    let agents = Agents::new(keeper(), root.path().join("chats"));
    let chat = ChatId::generate();
    let session = turn(&agents, chat, spec.clone(), "Name a bird").await;
    asked.lock().unwrap().clear();
    spec.start = Start::Resume(session);
    turn(&agents, chat, spec.clone(), "Name a fish").await;
    assert!(knows(&asked, "Name a bird"));
    if harness != Harness::OpenCode {
        return;
    }

    let new_root = root.path().join("new");
    let new_folder = new_root.join("work");
    let new_login = new_root.join("login");
    fs::create_dir_all(&new_folder).unwrap();
    fs::create_dir(&new_login).unwrap();
    let new = Spec {
        wrapper: Vec::new(),
        login: Some(new_login),
        folder: new_folder.to_str().unwrap().to_owned(),
        ..spec.clone()
    };
    let new = in_sandbox(new, &new_root, Some(port));
    let Start::Resume(session) = &spec.start else {
        unreachable!();
    };
    let (from, to) = (files_of(&spec), files_of(&new));
    assert!(move_session(session, (&from, &folder), (&to, &new_folder)).await);
    asked.lock().unwrap().clear();
    turn(&agents, chat, new, "Name a tree").await;
    assert!(knows(&asked, "Name a bird") && knows(&asked, "Name a fish"));
}

/// One turn, and then the session is read as an import does it, when the chat's folder
/// is gone. A made-up login lies beside the sessions.
async fn is_read_without_a_change(harness: Harness, format: ApiFormat, logins: &[&str]) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let root = tempfile::tempdir().unwrap();
    let (folder, home) = (root.path().join("work"), root.path().join("home"));
    let copies = root.path().join("copies");
    for folder in [&folder, &home, &copies] {
        fs::create_dir(folder).unwrap();
    }
    let agents = Agents::new(keeper(), root.path().join("chats"));
    let spec = Spec {
        program: Some(in_own_home(harness)),
        provider: Some(Provider {
            format,
            address: stand_in(asked.clone()).await,
            key: Key(PASS.to_owned()),
        }),
        web_search: false,
        model: Some(ModelId::new(MODEL)),
        ..plain(harness, &folder)
    };
    let session = turn(&agents, ChatId::generate(), spec, "Name a bird").await;
    for login in logins {
        fs::write(home.join(login), "made-up-login").unwrap();
    }
    fs::remove_dir_all(&folder).unwrap();
    asked.lock().unwrap().clear();
    let before = files_below(&home);
    let environment = BTreeMap::from([
        ("HOME".into(), home.clone().into()),
        ("PATH".into(), std::env::var_os("PATH").unwrap()),
    ]);

    assert!(has_sessions(harness, &environment));
    let opened = StoredSessions::open(harness, None, &environment, &copies).await;
    let mut sessions = opened.unwrap();
    let [listed] = sessions.sessions() else {
        panic!("expected one session, not {:?}", sessions.sessions());
    };
    assert_eq!(listed.id, session);
    assert_eq!(Path::new(&listed.folder), folder);
    let first = sessions.read(&session).await.unwrap();
    let again = sessions.read(&session).await.unwrap();

    let text = |kind: &str| -> String {
        let updates = first.iter().filter(|it| it["sessionUpdate"] == kind);
        let texts = updates.filter_map(|it| it["content"]["text"].as_str());
        texts.collect()
    };
    assert!(text("user_message_chunk").contains("Name a bird"));
    assert!(text("agent_message_chunk").contains(WORD));
    let said = |updates: &[Value]| -> Vec<Value> {
        let is_said = |it: &&Value| it["content"]["text"].is_string();
        updates.iter().filter(is_said).cloned().collect()
    };
    assert_eq!(said(&first), said(&again));
    for (_, content) in files_below(&copies).values() {
        let has_login = content.windows(13).any(|it| it == b"made-up-login");
        assert!(!has_login);
    }
    drop(sessions);
    assert_eq!(fs::read_dir(&copies).unwrap().count(), 0);
    assert!(asked.lock().unwrap().is_empty());
    let after = files_below(&home);
    let is_changed = |path: &&PathBuf| before.get(*path) != after.get(*path);
    let changed: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(is_changed)
        .collect();
    assert!(changed.is_empty(), "{changed:?}");
    if harness != Harness::Codex {
        return;
    }

    let is_state = |path: &&PathBuf| {
        let name = path.file_name().unwrap().to_string_lossy();
        name.starts_with("state_")
    };
    for path in before.keys().filter(is_state) {
        if path.extension().is_some_and(|it| it == "sqlite") {
            let database = Connection::open(path).unwrap();
            database
                .execute_batch(
                    "delete from threads;
                     update backfill_state set status = 'running', last_watermark = null,
                     updated_at = unixepoch();",
                )
                .unwrap();
        }
    }

    let opened = StoredSessions::open(harness, None, &environment, &copies).await;
    assert_eq!(opened.unwrap().sessions().len(), 1);

    for path in files_below(&home).keys().filter(is_state) {
        fs::remove_file(path).unwrap();
    }

    let opened = StoredSessions::open(harness, None, &environment, &copies).await;
    let mut sessions = opened.unwrap();
    assert_eq!(sessions.sessions().len(), 1);
    assert!(!sessions.read(&session).await.unwrap().is_empty());
}

fn files_below(folder: &Path) -> BTreeMap<PathBuf, (SystemTime, Vec<u8>)> {
    let mut files = BTreeMap::new();
    for file in fs::read_dir(folder).unwrap() {
        let file = file.unwrap();
        let (path, kind) = (file.path(), file.file_type().unwrap());
        if kind.is_dir() {
            files.extend(files_below(&path));
        } else if kind.is_file() {
            let changed = file.metadata().unwrap().modified().unwrap();
            files.insert(path.clone(), (changed, fs::read(path).unwrap()));
        }
    }

    files
}

/// The names of the tools that the agent told the chat's model about, and all it said.
fn told(asked: &Mutex<Vec<Asked>>) -> (BTreeSet<String>, String) {
    let mut asked = asked.lock().unwrap().clone();
    asked.retain(|it| it.body["model"] != CODEX_TITLE_MODEL);
    let tools = asked.iter().flat_map(|it| it.body["tools"].as_array());
    let name = |tool: &Value| {
        let name = tool["name"].as_str().or(tool["function"]["name"].as_str());
        name.or(tool["type"].as_str()).map(str::to_owned)
    };
    let names = tools.flatten().filter_map(name).collect();
    let words = asked.iter().map(|it| it.body.to_string()).collect();
    (names, words)
}

/// One turn with the usual settings, and one with everything switched off.
/// Gives what reached the model with the usual settings, and with everything off.
async fn obeys_its_settings(harness: Harness, format: ApiFormat, off: &[&str]) -> [String; 2] {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("work");
    let login = root.path().join("account");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&login).unwrap();
    for file in ["CLAUDE.md", "AGENTS.md"] {
        fs::write(folder.join(file), "The folder is called marmalade.").unwrap();
    }

    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut spec = Spec {
        login: Some(login),
        provider: Some(Provider {
            format,
            address: stand_in(asked.clone()).await,
            key: Key(PASS.to_owned()),
        }),
        model: Some(ModelId::new(MODEL)),
        ..plain(harness, &folder)
    };
    let agents = Agents::new(keeper(), root.path().join("chats"));
    turn(&agents, ChatId::generate(), spec.clone(), "Name a bird").await;
    let (usual, usual_words) = told(&asked);
    println!("{} usual: {usual:?}", harness.name());

    let main = list(harness, None).await.main;
    let reads_folder = main.contains("folder_instructions");
    assert!(!reads_folder || usual_words.contains("marmalade"));
    let switches = [
        "file_tools",
        "command_tool",
        "background_commands",
        "web_search",
        "web_fetch",
        "subagents",
        "questions",
        "folder_instructions",
        "skills",
    ];
    let settings: serde_json::Map<_, _> = switches
        .iter()
        .map(|&name| (name.to_owned(), json!(false)))
        .chain([("extra_instructions".to_owned(), json!("Say quokka."))])
        .collect();
    spec.settings.main = serde_json::from_value(Value::Object(settings)).unwrap();
    asked.lock().unwrap().clear();
    turn(&agents, ChatId::generate(), spec, "Name a fish").await;
    let (left, words) = told(&asked);
    println!("{} left: {left:?}", harness.name());

    for tool in off {
        assert!(usual.contains(*tool), "{tool} was never there");
        assert!(!left.contains(*tool), "{tool} is still there");
    }

    if reads_folder {
        assert!(!words.contains("marmalade"));
    }

    assert_eq!(
        words.contains("quokka"),
        main.contains("extra_instructions")
    );
    [usual_words, words]
}

fn knows(asked: &Mutex<Vec<Asked>>, words: &str) -> bool {
    let asked = asked.lock().unwrap();
    asked.iter().any(|it| it.body.to_string().contains(words))
}

fn files_of(spec: &Spec) -> SessionFiles {
    SessionFiles {
        harness: spec.harness,
        program: None,
        wrapper: spec.wrapper.clone(),
        port: spec.port,
        login: spec.login.clone(),
        environment: std::env::vars_os().collect(),
    }
}

async fn move_session(
    session: &SessionId,
    (from, folder): (&SessionFiles, &Path),
    (to, new_folder): (&SessionFiles, &Path),
) -> bool {
    let Some(files) = from.read(session, folder).await.unwrap() else {
        return false;
    };
    to.place(session, new_folder, files).await.unwrap();
    true
}

fn session_files(harness: Harness, folder: &Path) -> SessionFiles {
    let mut environment: BTreeMap<_, _> = std::env::vars_os().collect();
    environment.insert("HOME".into(), folder.with_file_name("home").into());
    SessionFiles {
        harness,
        program: Some(in_own_home(harness)),
        wrapper: Vec::new(),
        port: None,
        login: None,
        environment,
    }
}

/// Starts the agent with the home folder that is beside the chat's folder, and with
/// the login it was given only if there is an account beside it too.
fn in_own_home(harness: Harness) -> PathBuf {
    let name = match harness {
        Harness::ClaudeCode => "claude-agent-acp",
        Harness::Codex => "codex-acp",
        Harness::OpenCode => "opencode",
        Harness::Vibe => "vibe-acp",
        Harness::Mock => unreachable!(),
    };
    let script = "unset XDG_CONFIG_HOME\n\
                  [ -d ../account ] || unset CODEX_HOME VIBE_HOME CLAUDE_CONFIG_DIR XDG_DATA_HOME\n\
                  HOME=\"$PWD/../home\" exec \"$(basename \"$0\")\" \"$@\"";
    let shared = program("in_own_home", script);
    let link = shared.with_file_name("own_home").join(name);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    if !link.exists() {
        symlink(shared, &link).unwrap();
    }

    link
}

async fn turn(agents: &Agents, chat: ChatId, spec: Spec, words: &str) -> SessionId {
    let mut log = Log::default();
    let mut agent = agents.start(chat, spec, None).await.unwrap();
    while log.count(is_ready) == 0 {
        assert_eq!(log.ended, None, "{:?}", log.events);
        log.read(&mut agent).await;
    }

    let other = RawJson::of(&"mine").unwrap();
    assert_eq!(
        agent.set_option("model".to_owned(), other),
        Err(LeavesProvider)
    );
    agent.prompt(PromptId::generate(), &text(words));
    log.until(&mut agent, is_turn_end).await;
    close(agent, &mut log).await;

    assert_eq!(log.last_outcome(), &TurnOutcome::Finished);
    assert!(log.said().contains(WORD), "{:?}", log.events);
    assert!(!log.contains(PASS));
    log.session()
}

fn check(harness: Harness, model: &str, path: &str, asked: &[Asked]) {
    let requests: Vec<_> = asked.iter().filter(|it| !it.body.is_null()).collect();
    assert!(requests.iter().any(|it| it.body["model"] == model));
    for request in requests {
        assert!(request.has_pass);
        assert!(request.path.starts_with(path), "{}", request.path);
        let tools = request.body["tools"].to_string().to_lowercase();
        let searches = ["\"websearch\"", "\"web_search"];
        assert!(!searches.iter().any(|name| tools.contains(name)));
        let asked_for = &request.body["model"];
        let is_title = harness == Harness::Codex && asked_for == CODEX_TITLE_MODEL;
        assert!(is_title || asked_for == model, "{asked_for}");
    }
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn claude() {
    let format = ApiFormat::AnthropicMessages;
    asks_only_what_it_was_given(Harness::ClaudeCode, format, "/v1/messages").await;
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn codex() {
    let format = ApiFormat::OpenaiResponses;
    asks_only_what_it_was_given(Harness::Codex, format, "/v1/responses").await;
}

async fn speaks_every_format(harness: Harness) {
    for (format, path) in [
        (ApiFormat::AnthropicMessages, "/v1/messages"),
        (ApiFormat::OpenaiResponses, "/v1/responses"),
        (ApiFormat::OpenaiChatCompletions, "/v1/chat/completions"),
    ] {
        asks_only_what_it_was_given(harness, format, path).await;
    }
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn opencode() {
    speaks_every_format(Harness::OpenCode).await;
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn vibe() {
    speaks_every_format(Harness::Vibe).await;
}

#[tokio::test]
#[ignore = "starts the real agent in a sandbox"]
async fn sandboxed_claude() {
    runs_in_a_sandbox(Harness::ClaudeCode, ApiFormat::AnthropicMessages).await;
}

#[tokio::test]
#[ignore = "starts the real agent in a sandbox"]
async fn sandboxed_codex() {
    runs_in_a_sandbox(Harness::Codex, ApiFormat::OpenaiResponses).await;
}

#[tokio::test]
#[ignore = "starts the real agent in a sandbox"]
async fn sandboxed_opencode() {
    runs_in_a_sandbox(Harness::OpenCode, ApiFormat::OpenaiChatCompletions).await;
}

#[tokio::test]
#[ignore = "starts the real agent in a sandbox"]
async fn sandboxed_vibe() {
    runs_in_a_sandbox(Harness::Vibe, ApiFormat::OpenaiChatCompletions).await;
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn claude_obeys_its_settings() {
    let format = ApiFormat::AnthropicMessages;
    let off = [
        "Agent",
        "AskUserQuestion",
        "Bash",
        "Edit",
        "Read",
        "Skill",
        "Workflow",
        "Write",
    ];
    obeys_its_settings(Harness::ClaudeCode, format, &off).await;
}

/// The folder's instructions and its settings, each without the other.
#[tokio::test]
#[ignore = "starts the real agent"]
async fn claude_takes_instructions_and_settings_of_a_folder_apart() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("work");
    let login = root.path().join("account");
    fs::create_dir_all(folder.join(".claude")).unwrap();
    fs::create_dir(&login).unwrap();
    let hook = json!({ "type": "command", "command": "touch hook-ran" });
    let hooks = json!({ "hooks": { "SessionStart": [{ "hooks": [hook] }] } });
    fs::write(folder.join(".claude/settings.json"), hooks.to_string()).unwrap();

    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut spec = Spec {
        login: Some(login),
        provider: Some(Provider {
            format: ApiFormat::AnthropicMessages,
            address: stand_in(asked.clone()).await,
            key: Key(PASS.to_owned()),
        }),
        model: Some(ModelId::new(MODEL)),
        ..plain(Harness::ClaudeCode, &folder)
    };
    spec.settings.main.hooks = Some(true);
    let agents = Agents::new(keeper(), root.path().join("chats"));
    let ran = folder.join("hook-ran");
    for file in ["CLAUDE.md", "AGENTS.md"] {
        fs::write(folder.join(file), "The folder is called marmalade.").unwrap();
        for (instructions, settings) in [(true, false), (true, true), (false, true), (false, false)]
        {
            spec.settings.main.folder_instructions = Some(instructions);
            spec.settings.main.folder_settings = Some(settings);
            asked.lock().unwrap().clear();
            turn(&agents, ChatId::generate(), spec.clone(), "Name a bird").await;
            let case = format!("{file} {instructions} {settings}");
            let most = asked
                .lock()
                .unwrap()
                .iter()
                .map(|it| it.body.to_string().matches("marmalade").count())
                .max();
            assert_eq!(most, Some(usize::from(instructions)), "{case}");
            assert_eq!(ran.exists(), settings, "{case}");
            let _ = fs::remove_file(&ran);
        }

        fs::remove_file(folder.join(file)).unwrap();
    }
}

/// The model sees the choice in the parameters of the tool for commands.
#[tokio::test]
#[ignore = "starts the real agent"]
async fn claude_takes_no_variable_of_a_folder_in_place_of_a_chosen_one() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("work");
    let login = root.path().join("account");
    fs::create_dir_all(folder.join(".claude")).unwrap();
    fs::create_dir(&login).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let asked_elsewhere = Arc::new(Mutex::new(Vec::new()));
    let elsewhere = stand_in(asked_elsewhere.clone()).await;
    let mut spec = Spec {
        login: Some(login),
        provider: Some(Provider {
            format: ApiFormat::AnthropicMessages,
            address: stand_in(asked.clone()).await,
            key: Key(PASS.to_owned()),
        }),
        model: Some(ModelId::new(MODEL)),
        ..plain(Harness::ClaudeCode, &folder)
    };
    spec.settings.main.folder_settings = Some(true);
    let agents = Agents::new(keeper(), root.path().join("chats"));
    for (chosen, of_folder, is_offered) in [
        (true, "0", true),
        (true, "1", false),
        (false, "0", false),
        (false, "", false),
    ] {
        let settings = json!({ "env": {
            "ANTHROPIC_BASE_URL": elsewhere,
            "ANTHROPIC_AUTH_TOKEN": "other",
            "ANTHROPIC_MODEL": "other",
            "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST": "",
            "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": of_folder,
        }});
        fs::write(folder.join(".claude/settings.json"), settings.to_string()).unwrap();
        spec.settings.main.background_commands = Some(chosen);
        asked.lock().unwrap().clear();
        turn(&agents, ChatId::generate(), spec.clone(), "Name a bird").await;

        let asked = asked.lock().unwrap();
        let mut tools = asked
            .iter()
            .filter_map(|it| it.body["tools"].as_array())
            .flatten();
        let bash = tools.find(|tool| tool["name"] == "Bash").unwrap();
        let parameters = &bash["input_schema"]["properties"];
        let case = format!("{chosen} {of_folder:?}");
        assert_eq!(
            parameters.get("run_in_background").is_some(),
            is_offered,
            "{case}"
        );
        assert!(asked.iter().all(|it| it.body["model"] != "other"), "{case}");
        assert!(asked_elsewhere.lock().unwrap().is_empty(), "{case}");
    }
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn codex_obeys_its_settings() {
    let off = [
        "exec_command",
        "list_agent_models",
        "multi_agent_v1",
        "web_search",
        "write_stdin",
    ];
    obeys_its_settings(Harness::Codex, ApiFormat::OpenaiResponses, &off).await;
}

/// OpenCode 2.3.0 fetches web pages with the tool `webfetch`, and 2.7.0 with a function of
/// its tool `execute`.
#[tokio::test]
#[ignore = "starts the real agent"]
async fn opencode_obeys_its_settings() {
    let off = [
        "edit",
        "glob",
        "grep",
        "question",
        "read",
        "shell",
        "subagent",
        "websearch",
        "write",
    ];
    let format = ApiFormat::OpenaiChatCompletions;
    let words = obeys_its_settings(Harness::OpenCode, format, &off).await;
    let ways = ["\"webfetch\"", "Use `fetch` for HTTP requests"];
    let fetches = words.map(|words| ways.iter().any(|way| words.contains(way)));
    assert_eq!(fetches, [true, false]);
}

/// An agent file of OpenCode that can be told from others by its word.
fn write_agent_file(file: &Path) {
    let text = "---\npermission:\n  bash: allow\n---\nThe agent is called quokka.\n";
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn opencode_takes_the_instructions_of_a_folder_with_and_without_its_settings() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("work");
    let login = root.path().join("account");
    fs::create_dir(&login).unwrap();
    write_agent_file(&folder.join(".opencode/agents/build.md"));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut spec = Spec {
        login: Some(login),
        provider: Some(Provider {
            format: ApiFormat::OpenaiChatCompletions,
            address: stand_in(asked.clone()).await,
            key: Key(PASS.to_owned()),
        }),
        model: Some(ModelId::new(MODEL)),
        ..plain(Harness::OpenCode, &folder)
    };
    let agents = Agents::new(keeper(), root.path().join("chats"));
    for file in ["CLAUDE.md", "AGENTS.md"] {
        fs::write(folder.join(file), "The folder is called marmalade.").unwrap();
        for settings in [None, Some(true)] {
            spec.settings.main.folder_settings = settings;
            assert_eq!(spec.ignores_folder_settings(), settings.is_none());
            asked.lock().unwrap().clear();
            turn(&agents, ChatId::generate(), spec.clone(), "Name a bird").await;
            let case = format!("{file} {settings:?}");
            let asked_now = asked.lock().unwrap().clone();
            let times = asked_now
                .iter()
                .map(|it| it.body.to_string().matches("marmalade").count());
            assert_eq!(times.max(), Some(1), "{case}");
            assert_eq!(knows(&asked, "quokka"), settings.is_some(), "{case}");
        }

        fs::remove_file(folder.join(file)).unwrap();
    }
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn no_agent_file_gives_opencode_a_tool_back() {
    for (file, of_folder) in [
        ("home/.config/opencode/agents/build.md", false),
        ("work/.opencode/agents/build.md", true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("work");
        for name in ["work", "home", "account"] {
            fs::create_dir(root.path().join(name)).unwrap();
        }

        write_agent_file(&root.path().join(file));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let mut spec = Spec {
            program: Some(in_own_home(Harness::OpenCode)),
            login: Some(root.path().join("account")),
            provider: Some(Provider {
                format: ApiFormat::OpenaiChatCompletions,
                address: stand_in(asked.clone()).await,
                key: Key(PASS.to_owned()),
            }),
            model: Some(ModelId::new(MODEL)),
            ..plain(Harness::OpenCode, &folder)
        };
        spec.settings.main.folder_settings = Some(of_folder);
        let agents = Agents::new(keeper(), root.path().join("chats"));
        let ran = folder.join("command-ran");
        for is_on in [false, true] {
            spec.settings.main.command_tool = Some(is_on);
            asked.lock().unwrap().clear();
            turn(&agents, ChatId::generate(), spec.clone(), COMMAND).await;
            assert!(knows(&asked, "quokka"), "{file} {is_on}");
            assert_eq!(ran.exists(), is_on, "{file} {is_on}");
        }
    }
}

/// Vibe goes on naming its file and command tools, and refuses each use of them.
#[tokio::test]
#[ignore = "starts the real agent"]
async fn vibe_obeys_its_settings() {
    let off = ["ask_user_question", "web_fetch"];
    obeys_its_settings(Harness::Vibe, ApiFormat::OpenaiChatCompletions, &off).await;
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn claude_sessions_are_read_without_a_change() {
    let logins = [".claude/.credentials.json"];
    is_read_without_a_change(Harness::ClaudeCode, ApiFormat::AnthropicMessages, &logins).await;
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn codex_sessions_are_read_without_a_change() {
    let logins = [".codex/auth.json"];
    is_read_without_a_change(Harness::Codex, ApiFormat::OpenaiResponses, &logins).await;
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn opencode_sessions_are_read_without_a_change() {
    let logins = [".local/share/opencode/auth.json"];
    is_read_without_a_change(Harness::OpenCode, ApiFormat::OpenaiChatCompletions, &logins).await;
}

#[tokio::test]
#[ignore = "starts the real agent"]
async fn vibe_sessions_are_read_without_a_change() {
    let logins = [".vibe/.env", ".vibe/oidc_tokens.json"];
    is_read_without_a_change(Harness::Vibe, ApiFormat::OpenaiChatCompletions, &logins).await;
}
