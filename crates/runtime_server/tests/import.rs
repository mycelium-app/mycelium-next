#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Condvar, Mutex},
    thread,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtime_log::Log;
use runtime_protocol::{
    app,
    command::{Command, CommandError, ErrorReason, FollowFrom, Reply, SecretChange},
    id::{ChatId, GroupId, HarnessId, McpServerId},
    import::{
        Collection, ImportedRules, OpenedTools, PICTURES, Place, ProblemKind, QUEUED_MESSAGES,
        Request, RuleCollection, RuleProblem, RuleProblemKind, Run, RunState, SignIn, Source,
        Start, Status, TOOL_OUTPUTS,
    },
    log::{ChatCreated, ChatFolder, Event},
    mcp::{McpSecrets, Secret, ServerState, ServerStatus},
    mycelium::{Answer, Question, Reading},
    settings::{Group, McpServer, McpServerKind, Role, Rule, SettingId},
};
use serde_json::{Value, json};

use crate::server::{
    Client, Folders, Server, Transcript,
    agent::{CALLS_A_TOOL, agent},
    app::{App, passes_on},
    artefacts::Artefacts,
    mock_agent,
    network::{
        WITHIN, change, create_network, finished_turns, join, machine_settings, mcp_servers, moved,
        no_group, paused, prompt, reason, settings, wait_until,
    },
    policy::free_throwaway_chats,
};

/// What a proxy hears when the server looks for a newer version. No login is in it.
const ASKS_FOR_NEWEST_VERSION: &str = "GET http://127.0.0.1:1/latest/download/latest";
const GROUP: &str = "3f0c9a52-77aa-4be1-8d15-51b0c6a4de10";
const ASSISTANT: &str = "5a1d6a0e-2f7f-4c55-9a43-0c6f5d1b7e21";
const TOKEN: &str = "made-up-chats-token-0123456789";
/// Few, so that a chat takes several questions.
const EVENTS_AT_ONCE: usize = 2;
const CODE: &str = "WXYZ-2345";
const ARTEFACT: &str = "0c1f4c1e-6f0a-4a53-9d5e-0a4f7f3b2c11";
const ARTEFACT_TEXT: &str = "Low water at four";
const CANNOT_OPEN: &str =
    "This chat cannot open that artefact. Call request_access and give a reason.";
const ARTEFACT_SHA256: &str = "e14a6b81633518c0116499355024fc737c203541de33ea072cc8b53bd458da60";

/// A chat as Mycelium's API describes it, which leaves a missing group out.
fn conversation(chat: ChatId, group: Option<&str>) -> Value {
    let mut conversation = json!({
        "id": chat, "cwd": "", "title": "Plan the harbour",
        "status": "done", "created_at": "2026-12-01T08:00:00Z", "archived_at": null,
        "updated_at": "2026-12-01T09:00:00Z", "queued_messages": 0,
    });
    if let Some(group) = group {
        conversation["group_id"] = json!(group);
    }

    conversation
}

fn events_of(conversation: &Value, events: &[(&str, Value)]) -> Vec<Value> {
    let events = (1..).zip(events).map(|(seq, (kind, payload))| {
        json!({
            "conversation_id": conversation["id"], "seq": seq, "kind": kind,
            "payload": payload, "created_at": "2026-12-01T08:00:01Z",
        })
    });
    events.collect()
}

/// What a stand-in for Mycelium has, and what it was asked.
#[derive(Default)]
struct Site {
    groups: Vec<Value>,
    chats: Vec<(Value, Vec<Value>)>,
    /// Its setup export.
    setup: Value,
    /// What it hands over to Mycelium Artefacts.
    export: Value,
    /// The files of every assistant.
    files: BTreeMap<String, String>,
    /// Is older than the login that can only read chats.
    is_old: bool,
    /// Is older than the login that also reads the setup export.
    knows_only_chats: bool,
    /// The kind of login that it was last asked for.
    kind: String,
    /// What it says instead of giving a token.
    refuses_with: Option<&'static str>,
    /// Takes the token no longer.
    has_signed_out: bool,
    /// Does not answer about the messages of this chat.
    holds: Option<ChatId>,
    /// Does not let anyone read this chat.
    hides: Option<ChatId>,
    /// Does not say yet which page a person signs in on.
    holds_sign_in: bool,
    /// Does not say yet which groups it has.
    holds_groups: bool,
    trouble: Option<Trouble>,
    asked: Vec<String>,
}

#[derive(Clone)]
enum Trouble {
    /// Every question about chats gets this status.
    Status(u16),
    /// Every answer about chats ends too early.
    Cut,
    /// Every question about chats is sent on to this address.
    SentTo(String),
}

#[derive(Clone)]
struct Mycelium {
    address: String,
    site: Arc<Mutex<Site>>,
    changed: Arc<Condvar>,
}

impl Mycelium {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mycelium = Self {
            address: format!("http://{}", listener.local_addr().unwrap()),
            site: Arc::default(),
            changed: Arc::default(),
        };
        let answering = mycelium.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (stream, mycelium) = (stream.unwrap(), answering.clone());
                thread::spawn(move || mycelium.answer(stream));
            }
        });
        mycelium
    }

    fn with_chats(chats: &[(&Value, &str)]) -> Self {
        let mycelium = Self::start();
        for (conversation, text) in chats {
            mycelium.has(conversation, text);
        }
        mycelium
    }

    fn change(&self, change: impl FnOnce(&mut Site)) {
        change(&mut self.site.lock().unwrap());
        self.changed.notify_all();
    }

    /// Has this chat, with one message, in place of the one with the same ID.
    fn has(&self, conversation: &Value, text: &str) {
        let events = [
            ("user_message", json!({ "text": text })),
            ("turn_end", json!({ "stop_reason": "end_turn" })),
        ];
        self.has_events(conversation, &events);
    }

    fn has_events(&self, conversation: &Value, events: &[(&str, Value)]) {
        let events = events_of(conversation, events);
        self.change(|site| {
            site.chats.retain(|(it, _)| it["id"] != conversation["id"]);
            site.chats.push((conversation.clone(), events));
        });
    }

    fn was_asked(&self, question: &str) -> usize {
        let site = self.site.lock().unwrap();
        site.asked.iter().filter(|it| *it == question).count()
    }

    fn answer(&self, stream: TcpStream) {
        let mut lines = BufReader::new(stream);
        let mut first = String::new();
        lines.read_line(&mut first).unwrap();
        let (mut length, mut token) = (0, None);
        loop {
            let mut line = String::new();
            if lines.read_line(&mut line).unwrap() == 0 {
                return;
            }

            let Some((name, value)) = line.trim().split_once(": ") else {
                break;
            };
            match name.to_lowercase().as_str() {
                "content-length" => length = value.parse().unwrap(),
                "authorization" => token = Some(value.to_owned()),
                _ => {}
            }
        }

        let mut body = vec![0; length];
        lines.read_exact(&mut body).unwrap();
        let body = serde_json::from_slice(&body).unwrap_or_default();
        let (question, _) = first.trim().rsplit_once(' ').unwrap();
        let (status, answer) = self.answer_to(question, &body, token.as_deref());
        let answer = match answer {
            Value::String(file) => file,
            answer => answer.to_string(),
        };
        let trouble = self.site.lock().unwrap().trouble.clone();
        let trouble = trouble.filter(|_| question.starts_with("GET "));
        let (status, missing, place) = match trouble {
            Some(Trouble::Status(status)) => (status, 0, String::new()),
            Some(Trouble::Cut) => (status, 1, String::new()),
            Some(Trouble::SentTo(address)) => (307, 0, format!("location: {address}\r\n")),
            None => (status, 0, String::new()),
        };
        let mut stream = lines.into_inner();
        let _ = write!(
            stream,
            "HTTP/1.1 {status} Answer\r\nconnection: close\r\n{place}content-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
            answer.len() + missing,
        );
    }

    fn answer_to(&self, question: &str, body: &Value, token: Option<&str>) -> (u16, Value) {
        let error = |status, error: &str| (status, json!({ "error": error, "message": error }));
        let mut site = self.site.lock().unwrap();
        site.asked.push(question.to_owned());
        match question {
            "POST /api/v1/device" => {
                site.kind = body["kind"].as_str().unwrap().to_owned();
                assert!(["setup", "chats"].contains(&site.kind.as_str()));
                let is_held = |site: &mut Site| site.holds_sign_in;
                site = self.changed.wait_while(site, is_held).unwrap();
                return if site.is_old || (site.knows_only_chats && site.kind == "setup") {
                    error(422, "unknown_kind")
                } else {
                    let device = json!({
                        "device_code": "made-up-device", "user_code": CODE,
                        "verification_uri": format!("{}/device", self.address),
                        "verification_uri_complete": format!("{}/device?code={CODE}", self.address),
                        "interval": 1, "expires_in": 600,
                    });
                    (200, device)
                };
            }
            "POST /api/v1/device/token" => {
                assert_eq!(body["device_code"], "made-up-device");
                return match site.refuses_with {
                    Some(reason) => error(400, reason),
                    None => (200, json!({ "kind": site.kind, "id": "1", "token": TOKEN })),
                };
            }
            _ => {}
        }

        if site.has_signed_out || token != Some(&format!("Bearer {TOKEN}")) {
            return error(401, "unauthorised");
        }

        if question == "POST /auth/logout" {
            return (200, json!({}));
        }

        if question == "PUT /api/v1/export/read-only" {
            return (200, json!({}));
        }

        let path = question.strip_prefix("GET /api/v1/").unwrap();
        if path == "groups" {
            let is_held = |site: &mut Site| site.holds_groups;
            site = self.changed.wait_while(site, is_held).unwrap();
            return (200, json!(site.groups));
        }

        if path == "export" {
            return (200, site.export.clone());
        }

        if path == format!("export/files/{ARTEFACT_SHA256}") {
            return (200, json!(ARTEFACT_TEXT));
        }

        if path == "export/setup" {
            return (200, site.setup.clone());
        }

        if let Some(path) =
            path.strip_prefix(&format!("export/setup/assistants/{ASSISTANT}/files/"))
        {
            let file = site.files.get(path);
            return file.map_or_else(|| error(404, "not_found"), |file| (200, json!(file)));
        }

        let is_archived = |chat: &&(Value, Vec<Value>)| !chat.0["archived_at"].is_null();
        if let Some(query) = path.strip_prefix("conversations")
            && !query.starts_with('/')
        {
            let wants_archived = query == "?archived=true";
            let chats = site.chats.iter();
            let chats = chats.filter(|chat| is_archived(chat) == wants_archived);
            return (200, chats.map(|(it, _)| it.clone()).collect());
        }

        let Some(path) = path.strip_prefix("conversations/") else {
            return error(403, "scope_not_granted");
        };
        let (chat, query) = path.split_once("/events").unwrap_or((path, ""));
        if !query.is_empty() {
            let is_held = |site: &mut Site| site.holds.is_some_and(|held| held.to_string() == chat);
            site = self.changed.wait_while(site, is_held).unwrap();
        }

        if site.hides.is_some_and(|hidden| hidden.to_string() == chat) {
            return error(403, "forbidden");
        }

        let Some((conversation, events)) = site.chats.iter().find(|(it, _)| it["id"] == chat)
        else {
            return error(404, "not_found");
        };
        if query.is_empty() {
            return (200, conversation.clone());
        }

        let after = query.strip_prefix("?after=").unwrap();
        let after: u64 = after.split('&').next().unwrap().parse().unwrap();
        let events = events.iter();
        let events = events
            .filter(|it| it["seq"].as_u64().unwrap() > after)
            .take(EVENTS_AT_ONCE);
        (200, events.cloned().collect())
    }
}

fn ask(client: &mut Client, request: Request) -> Result<Reply, CommandError> {
    client.ask(Command::ImportChats(request))
}

fn status(client: &mut Client, request: Request) -> Status {
    match ask(client, request).unwrap() {
        Reply::ChatImport(status) => status,
        reply => panic!("expected the import, got {reply:?}"),
    }
}

fn find(client: &mut Client, source: Source) -> Vec<Collection> {
    match ask(client, Request::Find(source)).unwrap() {
        Reply::ChatsToImport(found) => found,
        reply => panic!("expected chats to import, got {reply:?}"),
    }
}

fn ask_to_sign_in(client: &mut Client, mycelium: &Mycelium) {
    let address = mycelium.address.clone();
    let asked = status(client, Request::SignIn { address });
    let SignIn::Waiting(page) = asked.sign_in else {
        panic!("expected a page, got {asked:?}");
    };
    assert_eq!(page.code.unwrap().expose(), CODE);
    assert!(page.address.expose().ends_with(CODE));
}

fn sign_in(client: &mut Client, mycelium: &Mycelium) {
    ask_to_sign_in(client, mycelium);
    let signed_in = wait_until(
        || status(client, Request::Read).sign_in,
        |it| !matches!(it, SignIn::Waiting(_)),
    );
    let address = mycelium.address.clone();
    assert_eq!(signed_in, SignIn::SignedIn { address });
}

fn begin(client: &mut Client, mycelium: &Mycelium, chats: &[ChatId]) {
    sign_in(client, mycelium);
    let chats = chats.iter().copied().collect();
    status(client, Request::Start(Start::Mycelium { chats }));
}

fn ended(client: &mut Client) -> Run {
    wait_until(
        || status(client, Request::Read).run.unwrap(),
        |run| run.state != RunState::Running,
    )
}

fn is_signed_in(client: &mut Client) -> bool {
    let now = status(client, Request::Read).sign_in;
    matches!(now, SignIn::SignedIn { .. })
}

/// Imports the one chat, and returns what a person is told about it.
fn import(client: &mut Client, conversation: &Value, text: &str) -> Option<ProblemKind> {
    let mycelium = Mycelium::with_chats(&[(conversation, text)]);
    let chat = conversation["id"].as_str().unwrap().parse().unwrap();
    import_from(client, &mycelium, chat)
}

fn import_from(client: &mut Client, mycelium: &Mycelium, chat: ChatId) -> Option<ProblemKind> {
    begin(client, mycelium, &[chat]);
    let mut run = ended(client);
    assert_eq!((run.total, run.done), (1, 1));
    assert_eq!(run.state, RunState::Finished);
    run.problems.pop().map(|problem| problem.kind)
}

fn failure(problem: Option<ProblemKind>) -> String {
    match problem {
        Some(ProblemKind::Failed(reason)) => reason,
        problem => panic!("expected a failure, got {problem:?}"),
    }
}

fn created(transcript: &Transcript) -> ChatCreated {
    let mut created = transcript.pick(|event| match event {
        Event::ChatCreated(created) => Some(created),
        _ => None,
    });
    created.remove(0)
}

/// An imported chat has neither a route nor an agent until a person chooses one.
fn choose_agent(client: &mut Client, chat: ChatId) {
    let choice = Command::SetRoute {
        chat,
        route: None,
        agent: Some(mock_agent()),
    };
    client.ask(choice).unwrap();
}

fn everything(client: &mut Client, chat: ChatId) -> Vec<Event> {
    finished_turns(client, chat, 1).events()
}

#[test]
fn an_imported_chat_keeps_its_id_and_messages_and_goes_on_after_a_restart_offline() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = ChatId::generate();

    assert_eq!(
        import(&mut client, &conversation(chat, None), "Hello"),
        None
    );

    let before = everything(&mut client, chat);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    assert_eq!(client.list(Default::default()), [chat]);
    assert_eq!(everything(&mut client, chat), before);
    let transcript = finished_turns(&mut client, chat, 1);
    assert_eq!(created(&transcript).folder, ChatFolder::Throwaway);
    choose_agent(&mut client, chat);
    prompt(&mut client, chat, "go on");
    finished_turns(&mut client, chat, 2);
}

#[test]
fn importing_a_chat_again_changes_nothing() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = ChatId::generate();
    let original = conversation(chat, None);
    assert_eq!(import(&mut client, &original, "Hello"), None);
    choose_agent(&mut client, chat);
    prompt(&mut client, chat, "go on");
    let before = finished_turns(&mut client, chat, 2).events();

    assert_eq!(import(&mut client, &original, "Hello"), None);

    let mut archived = original;
    archived["archived_at"] = json!("2026-12-02T08:00:00Z");
    let different = import(&mut client, &archived, "Hello");
    assert_eq!(different, Some(ProblemKind::AlreadyHereAndDifferent));
    assert_eq!(finished_turns(&mut client, chat, 2).events(), before);
    let Reply::Chats(chats) = client
        .ask(Command::ListChats {
            tags: Default::default(),
        })
        .unwrap()
    else {
        panic!("expected chats");
    };
    assert!(!chats[0].archived);
}

#[test]
fn a_chat_imported_again_after_a_stop_runs_in_the_folder_that_it_has_now() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = ChatId::generate();
    let mut original = conversation(chat, None);
    assert_eq!(import(&mut client, &original, "Hello"), None);
    server.kill();
    let log = Log::open(folders.data().join("chats.db")).unwrap();
    log.delete_chat(chat).unwrap();
    drop(log);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let folder = tempfile::tempdir().unwrap();
    original["cwd"] = json!(folder.path());

    assert_eq!(import(&mut client, &original, "Hello"), None);

    choose_agent(&mut client, chat);
    prompt(&mut client, chat, "go on");
    finished_turns(&mut client, chat, 2);
}

#[test]
fn an_import_never_replaces_another_chat() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = client.start_chat();
    prompt(&mut client, chat, "mine");
    let before = everything(&mut client, chat);

    let different = import(&mut client, &conversation(chat, None), "Hello");

    assert_eq!(different, Some(ProblemKind::AlreadyHereAndDifferent));
    assert_eq!(everything(&mut client, chat), before);
}

#[test]
fn a_chat_that_cannot_be_imported_whole_is_refused_and_leaves_nothing() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = ChatId::generate();
    let mut working = conversation(chat, None);
    working["status"] = json!("working");

    let unfinished = failure(import(&mut client, &working, "Hello"));
    let nameless_group = import(&mut client, &conversation(chat, Some(GROUP)), "Hello");

    assert!(unfinished.contains("still working"), "{unfinished}");
    assert!(failure(nameless_group).contains("group"));
    assert!(client.list(Default::default()).is_empty());
}

#[test]
fn an_imported_chat_is_in_its_group_and_its_missing_folder_only_stops_new_turns() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let group: GroupId = GROUP.parse().unwrap();
    let mut settings = no_group(&mut client);
    settings.name = "Harbour".to_owned();
    settings.readers = [Some(group)].into();
    change(&mut client, SettingId::Group(Some(group)), &settings).unwrap();
    let chat = ChatId::generate();
    let mut original = conversation(chat, Some(GROUP));
    original["cwd"] = json!("/srv/not-there");

    assert_eq!(import(&mut client, &original, "Hello"), None);

    let transcript = finished_turns(&mut client, chat, 1);
    let created = created(&transcript);
    assert_eq!(created.group, Some(group));
    assert_eq!(
        created.folder,
        ChatFolder::Chosen("/srv/not-there".to_owned())
    );
    prompt(&mut client, chat, "go on");
    client.follow_until(chat, |it| !it.pick(paused).is_empty());
}

#[test]
fn an_imported_chat_is_read_on_every_machine_and_its_id_is_taken_there() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let chat = ChatId::generate();
    let original = conversation(chat, None);

    assert_eq!(import(&mut on_atlas, &original, "Hello"), None);

    wait_until(
        || on_orion.follow(chat, FollowFrom::Start),
        |answer| answer.is_ok(),
    )
    .unwrap();
    let there = everything(&mut on_orion, chat);
    assert_eq!(there, everything(&mut on_atlas, chat));
    let other = import(&mut on_orion, &original, "Something else");
    assert_eq!(other, Some(ProblemKind::AlreadyHereAndDifferent));
    assert_eq!(everything(&mut on_atlas, chat), there);
}

fn chats(count: usize) -> (Vec<ChatId>, Mycelium) {
    let mut chats: Vec<ChatId> = (0..count).map(|_| ChatId::generate()).collect();
    chats.sort();
    let mycelium = Mycelium::start();
    for chat in &chats {
        mycelium.has(&conversation(*chat, None), "Hello");
    }

    (chats, mycelium)
}

fn begin_and_hold_second(client: &mut Client) -> (Vec<ChatId>, Mycelium) {
    let (chats, mycelium) = chats(3);
    mycelium.change(|site| site.holds = Some(chats[1]));
    begin(client, &mycelium, &chats);
    let held = format!(
        "GET /api/v1/conversations/{}/events?after=0&limit=1000",
        chats[1]
    );
    wait_until(|| mycelium.was_asked(&held), |asked| *asked > 0);
    (chats, mycelium)
}

/// Whether a file below the folder has this text.
fn is_on_disk(folder: &Path, text: &str) -> bool {
    let files = fs::read_dir(folder).unwrap().map(|file| file.unwrap());
    files.into_iter().any(|file| {
        let kind = file.file_type().unwrap();
        if kind.is_dir() {
            return is_on_disk(&file.path(), text);
        }

        let content = kind.is_file().then(|| fs::read(file.path()).ok()).flatten();
        let content = content.unwrap_or_default();
        content
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    })
}

#[test]
fn a_new_group_is_made_and_chats_that_were_not_chosen_stay_in_mycelium() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (wanted, other) = (ChatId::generate(), ChatId::generate());
    let mut archived = conversation(other, None);
    archived["archived_at"] = json!("2026-12-02T08:00:00Z");
    let mycelium = Mycelium::with_chats(&[
        (&conversation(wanted, Some(GROUP)), "Hello"),
        (&archived, "Hello"),
    ]);
    mycelium.change(|site| site.groups = vec![json!({ "id": GROUP, "name": "Harbour" })]);
    sign_in(&mut client, &mycelium);

    let found = find(&mut client, Source::Mycelium);

    let group: GroupId = GROUP.parse().unwrap();
    let place = |is_new| Place::Group {
        group,
        name: "Harbour".to_owned(),
        is_new,
    };
    let places: Vec<Place> = found.iter().map(|it| it.place.clone()).collect();
    assert_eq!(places, [place(true), Place::NoGroup]);
    assert_eq!(found[0].chats[0].id, wanted.to_string());
    assert_eq!(found[0].chats[0].title, "Plan the harbour");
    let is_there = |client: &mut Client| {
        let all = settings(client);
        let id = SettingId::Group(Some(group));
        let found = all.iter().find(|(it, _)| *it == id);
        found.map(|(_, group)| group.read::<Group>().unwrap())
    };
    assert_eq!(is_there(&mut client), None);
    let chats = [wanted].into();
    status(&mut client, Request::Start(Start::Mycelium { chats }));
    assert_eq!(ended(&mut client).imported, 1);
    let made = is_there(&mut client).unwrap();
    assert_eq!(made.name, "Harbour");
    assert_eq!(made.readers, [Some(group)].into());
    assert!(made.tools.is_empty() && made.routes.is_empty());
    let transcript = finished_turns(&mut client, wanted, 1);
    assert_eq!(created(&transcript).group, Some(group));
    assert_eq!(client.list(Default::default()), [wanted]);

    assert_eq!(find(&mut client, Source::Mycelium)[0].place, place(false));
}

#[test]
fn stopping_keeps_what_is_imported_and_the_sign_in_until_it_is_given_up() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (chats, mycelium) = begin_and_hold_second(&mut client);
    let again = Start::Mycelium {
        chats: chats.iter().copied().collect(),
    };
    let refused = ask(&mut client, Request::Start(again));
    assert_eq!(reason(refused), ErrorReason::Conflict);

    let run = status(&mut client, Request::Stop).run.unwrap();

    assert_eq!(run.state, RunState::Stopped);
    assert_eq!((run.total, run.done, run.imported), (3, 1, 1));
    assert_eq!(client.list(Default::default()), [chats[0]]);
    assert!(is_signed_in(&mut client));
    assert_eq!(mycelium.was_asked("POST /auth/logout"), 0);
    status(&mut client, Request::CancelSignIn);
    wait_until(|| mycelium.was_asked("POST /auth/logout"), |it| *it == 1);
    let refused = ask(&mut client, Request::Find(Source::Mycelium));
    assert_eq!(reason(refused), ErrorReason::NotAllowed);
    assert_eq!(status(&mut client, Request::Dismiss).run, None);
}

#[test]
fn an_import_goes_on_while_no_window_is_open() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (_, mycelium) = begin_and_hold_second(&mut client);
    drop(client);

    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let run = status(&mut client, Request::Read).run.unwrap();
    assert_eq!((run.total, run.done), (3, 1));
    assert_eq!(run.state, RunState::Running);
    mycelium.change(|site| site.holds = None);

    let run = ended(&mut client);
    assert_eq!((run.done, run.imported), (3, 3));
    assert_eq!(run.state, RunState::Finished);
    assert!(run.problems.is_empty());
}

#[test]
fn a_restart_ends_the_import_and_says_that_the_login_is_gone() {
    let folders = Folders::new();
    let (server, log) = Server::start_with_log(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (chats, _mycelium) = begin_and_hold_second(&mut client);
    server.kill();
    assert!(!is_on_disk(folders.home(), TOKEN));
    assert!(!fs::read_to_string(log).unwrap().contains(TOKEN));
    let saved = fs::read_to_string(folders.data().join("import.json")).unwrap();
    assert!(!saved.contains("Hello"), "{saved}");
    let left_over = folders.data().join("import/sessions-old");
    fs::create_dir_all(&left_over).unwrap();

    let server = Server::start(&folders);

    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let status = status(&mut client, Request::Read);
    assert_eq!(status.sign_in, SignIn::SignedOut);
    let run = status.run.unwrap();
    assert_eq!((run.total, run.done, run.imported), (3, 1, 1));
    let RunState::Failed(why) = run.state else {
        panic!("the import still seems to run");
    };
    assert!(
        why.contains("restarted") && why.contains("Sign in again"),
        "{why}"
    );
    assert_eq!(client.list(Default::default()), [chats[0]]);
    assert!(!left_over.exists());
}

#[test]
fn stopping_the_server_ends_the_login_and_the_import_counts_as_cut_off() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (_, mycelium) = begin_and_hold_second(&mut client);

    assert!(server.stop().success());

    assert_eq!(mycelium.was_asked("POST /auth/logout"), 1);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let run = status(&mut client, Request::Read).run.unwrap();
    assert_eq!((run.total, run.done), (3, 1));
    assert!(matches!(run.state, RunState::Failed(why) if why.contains("restarted")));

    sign_in(&mut client, &mycelium);
    assert!(server.stop().success());
    assert_eq!(mycelium.was_asked("POST /auth/logout"), 2);
}

#[test]
fn an_import_goes_on_after_mycelium_was_away() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    for trouble in [Trouble::Status(502), Trouble::Cut] {
        let (chats, mycelium) = begin_and_hold_second(&mut client);
        let asked = || mycelium.site.lock().unwrap().asked.len();
        let before = asked();
        mycelium.change(|site| {
            site.trouble = Some(trouble);
            site.holds = None;
        });
        wait_until(asked, |asked| *asked > before);
        mycelium.change(|site| site.trouble = None);

        let run = ended(&mut client);

        assert_eq!(run.state, RunState::Finished);
        assert_eq!(run.imported, chats.len());
    }
}

#[test]
fn a_chat_that_may_not_be_read_fails_alone() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (chats, mycelium) = chats(2);
    mycelium.change(|site| site.hides = Some(chats[0]));

    begin(&mut client, &mycelium, &chats);

    let run = ended(&mut client);
    assert_eq!(run.state, RunState::Finished);
    assert_eq!((run.done, run.imported), (2, 1));
    assert_eq!(run.problems[0].id, chats[0].to_string());
}

#[test]
fn a_sign_in_that_was_given_up_or_replaced_never_shows_its_page() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let (slow, mycelium) = (Mycelium::start(), Mycelium::start());
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let begin_slowly = || {
        slow.change(|site| site.holds_sign_in = true);
        let question = "POST /api/v1/device";
        let before = slow.was_asked(question);
        let mut other = server.connect();
        other.wait_at_most(WITHIN);
        let address = slow.address.clone();
        let asked = thread::spawn(move || status(&mut other, Request::SignIn { address }));
        wait_until(|| slow.was_asked(question), |asked| *asked > before);
        asked
    };

    let asked = begin_slowly();
    status(&mut client, Request::CancelSignIn);
    slow.change(|site| site.holds_sign_in = false);
    assert_eq!(asked.join().unwrap().sign_in, SignIn::SignedOut);

    let asked = begin_slowly();
    sign_in(&mut client, &mycelium);
    slow.change(|site| site.holds_sign_in = false);
    let address = mycelium.address.clone();
    let signed_in = SignIn::SignedIn { address };
    assert_eq!(asked.join().unwrap().sign_in, signed_in);
    assert_eq!(slow.was_asked("POST /api/v1/device/token"), 0);

    let signed_out = status(&mut client, Request::CancelSignIn);
    assert_eq!(signed_out.sign_in, SignIn::SignedOut);
    wait_until(|| mycelium.was_asked("POST /auth/logout"), |it| *it == 1);
}

#[test]
fn another_sign_in_ends_the_list_of_the_login_before_it() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let (slow, mycelium) = (Mycelium::start(), Mycelium::start());
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    sign_in(&mut client, &slow);
    slow.change(|site| site.holds_groups = true);
    let mut other = server.connect();
    other.wait_at_most(WITHIN);
    let listed = thread::spawn(move || ask(&mut other, Request::Find(Source::Mycelium)));
    wait_until(|| slow.was_asked("GET /api/v1/groups"), |asked| *asked > 0);

    sign_in(&mut client, &mycelium);

    let refused = listed.join().unwrap().unwrap_err();
    assert_eq!(refused.reason, ErrorReason::Conflict);
    slow.change(|site| site.holds_groups = false);
    let address = mycelium.address.clone();
    let now = status(&mut client, Request::Read).sign_in;
    assert_eq!(now, SignIn::SignedIn { address });
}

#[test]
fn the_login_goes_neither_through_a_proxy_nor_to_another_address() {
    let folders = Folders::new();
    let proxy = Mycelium::start();
    let server = Server::start_with_variable(&folders, "ALL_PROXY", &proxy.address);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (mycelium, other) = (Mycelium::start(), Mycelium::start());
    sign_in(&mut client, &mycelium);
    let address = format!("{}/api/v1/groups", other.address);
    mycelium.change(|site| site.trouble = Some(Trouble::SentTo(address)));

    assert!(ask(&mut client, Request::Find(Source::Mycelium)).is_err());

    assert!(mycelium.was_asked("GET /api/v1/groups") > 0);
    assert_eq!(other.site.lock().unwrap().asked, [""; 0]);
    let mut through_proxy = proxy.site.lock().unwrap().asked.clone();
    through_proxy.retain(|question| question != ASKS_FOR_NEWEST_VERSION);
    assert_eq!(through_proxy, [""; 0]);
}

#[test]
fn a_deletion_that_a_machine_missed_and_a_move_stop_an_import_and_leave_no_new_group() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut client, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut client, "atlas");
    join(&mut client, &mut on_orion, "orion", Role::Worker);
    let machines = client.machines();
    let atlas_id = machines.iter().find(|it| it.is_this_machine).unwrap();
    let atlas_id = atlas_id.machine.clone();
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);
    let to = Some(atlas_id.clone());
    on_orion.ask(Command::MoveChat { chat, to }).unwrap();
    moved(&mut client, chat, &atlas_id, 1);
    orion.kill();
    client.ask(Command::DeleteChat { chat }).unwrap();
    let (deleted, moved) = (chat, ChatId::generate());
    let mycelium = Mycelium::with_chats(&[
        (&conversation(deleted, Some(GROUP)), "Hello"),
        (&conversation(moved, None), "Hello"),
    ]);
    mycelium.change(|site| site.groups = vec![json!({ "id": GROUP, "name": "Harbour" })]);
    sign_in(&mut client, &mycelium);
    find(&mut client, Source::Mycelium);
    mycelium.has(&conversation(moved, Some(GROUP)), "Hello");

    let chats = [deleted, moved].into();
    status(&mut client, Request::Start(Start::Mycelium { chats }));

    let run = ended(&mut client);
    assert_eq!((run.done, run.imported), (2, 0));
    let reason_of = |chat: ChatId| {
        let mut problems = run.problems.iter();
        let problem = problems.find(|it| it.id == chat.to_string()).unwrap();
        failure(Some(problem.kind.clone()))
    };
    assert_eq!(reason_of(deleted), "A deleted chat had this ID");
    assert!(reason_of(moved).contains("moved to another group"));
    let group = SettingId::Group(Some(GROUP.parse().unwrap()));
    assert!(settings(&mut client).iter().all(|(id, _)| *id != group));
    assert!(client.list(Default::default()).is_empty());
}

#[test]
fn a_sign_in_that_is_refused_or_not_offered_or_not_safe_says_so() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let mycelium = Mycelium::start();
    mycelium.change(|site| site.refuses_with = Some("access_denied"));

    ask_to_sign_in(&mut client, &mycelium);
    let refused = wait_until(
        || status(&mut client, Request::Read).sign_in,
        |it| !matches!(it, SignIn::Waiting(_)),
    );
    let SignIn::Failed(refused) = refused else {
        panic!("expected a refusal, got {refused:?}");
    };
    assert!(refused.contains("refused"), "{refused}");

    mycelium.change(|site| site.is_old = true);
    let mut refuses = |address: &str, wanted: &str| {
        let address = address.to_owned();
        let error = ask(&mut client, Request::SignIn { address }).unwrap_err();
        assert!(error.message.contains(wanted), "{error:?}");
    };
    refuses(&mycelium.address, "update Mycelium");
    refuses("http://mycelium.example.com", "https://");
    refuses(" ", "Enter the address");
}

#[test]
fn a_login_that_expires_ends_the_import() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (chats, mycelium) = begin_and_hold_second(&mut client);

    mycelium.change(|site| {
        site.has_signed_out = true;
        site.holds = None;
    });

    let run = ended(&mut client);
    let RunState::Failed(why) = run.state else {
        panic!("expected a failure, got {run:?}");
    };
    assert!(why.contains("Sign in again"), "{why}");
    let now = status(&mut client, Request::Read).sign_in;
    assert_eq!(now, SignIn::Failed(why));
    assert_eq!(client.list(Default::default()), [chats[0]]);
}

#[test]
fn the_result_names_failures_first_and_counts_only_what_a_person_misses() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (chats, mycelium) = chats(3);
    let mut with_queue = conversation(chats[0], None);
    with_queue["queued_messages"] = json!(2);
    let picture = json!({
        "sha256": "5a105e8b", "name": "map.png", "media_type": "image/png", "size": 3,
    });
    let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "1", "kind": "read" });
    let text = json!([{ "type": "content", "content": { "type": "text", "text": "First line" } }]);
    let done = json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "1", "status": "completed",
        "content": text,
    });
    let usage = json!({ "sessionUpdate": "usage_update", "used": 1, "size": 2 });
    let events = [
        (
            "user_message",
            json!({ "text": "Look", "attachments": [picture] }),
        ),
        ("acp_update", json!({ "update": call })),
        ("acp_update", json!({ "update": done })),
        ("acp_update", json!({ "update": usage })),
        ("turn_end", json!({ "stop_reason": "end_turn" })),
    ];
    mycelium.has_events(&with_queue, &events);
    let mut working = conversation(chats[2], None);
    working["status"] = json!("working");
    mycelium.has(&working, "Hello");

    begin(&mut client, &mycelium, &chats);

    let run = ended(&mut client);
    assert_eq!((run.total, run.done, run.imported), (3, 3, 2));
    let ids: Vec<&str> = run.problems.iter().map(|it| it.id.as_str()).collect();
    assert_eq!(ids, [chats[2].to_string(), chats[0].to_string()]);
    assert_eq!(run.problems[1].title, "Plan the harbour");
    let lost = [(PICTURES, 1), (QUEUED_MESSAGES, 2), (TOOL_OUTPUTS, 1)];
    let lost = lost.map(|(kind, count)| (kind.to_owned(), count));
    assert_eq!(
        run.problems[1].kind,
        ProblemKind::LeftOut(BTreeMap::from(lost))
    );
}

/// Answers only where an import starts it.
const VIBE: &str = r#"#!/bin/sh
case "$HOME" in */import/*) ;; *) exit 1 ;; esac
answer() { printf '{"jsonrpc":"2.0","id":"%s","result":%s}\n' "$1" "$2"; }
update() {
    printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"one","update":{"sessionUpdate":"%s","content":{"type":"text","text":"%s"}}}}\n' "$1" "$2"
}
while IFS= read -r line; do
    case "$line" in
        *'"session/list"'*) answer session/list "$(while read -r it; do printf '%s' "$it"; done < "$VIBE_HOME/logs/session/list")" ;;
        *'"session/load"'*)
            update user_message_chunk Hello
            update agent_message_chunk Welcome
            answer session/load '{}'
            ;;
        *'"session/prompt"'*) exit 1 ;;
        *'"session/close"'*) answer session/close '{}' ;;
        *) answer initialize '{"protocolVersion":1}' ;;
    esac
done
"#;

#[test]
fn chats_of_an_agent_are_imported_by_folder_without_a_change_to_its_files() {
    let folders = Folders::new();
    folders.install("vibe-acp", VIBE);
    let own = folders.home().join(".vibe");
    fs::create_dir_all(own.join("logs/session")).unwrap();
    let session = |id: &str, folder: &Path| {
        json!({
            "sessionId": id, "cwd": folder, "title": "Plan the garden",
            "updatedAt": "2026-12-01T08:00:00Z",
        })
    };
    let of_runtime = folders.data().join("folders/made-up");
    let list = json!({ "sessions": [
        session("one", Path::new("/srv/garden")), session("two", &of_runtime),
    ] });
    let file = own.join("logs/session/list");
    fs::write(&file, format!("{list}\n")).unwrap();
    fs::write(own.join(".env"), "MISTRAL_API_KEY=made-up").unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let vibe = HarnessId::new("vibe");
    assert_eq!(
        status(&mut client, Request::Read).agents,
        std::slice::from_ref(&vibe)
    );

    let mycelium = Mycelium::start();
    sign_in(&mut client, &mycelium);
    let found = find(&mut client, Source::Agent(vibe.clone()));

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].place, Place::Folder("/srv/garden".to_owned()));
    let sessions: Vec<&str> = found[0].chats.iter().map(|it| it.id.as_str()).collect();
    assert_eq!(sessions, ["one"]);
    for _ in 0..2 {
        let start = Start::Agent {
            harness: vibe.clone(),
            sessions: ["one".to_owned()].into(),
            group: None,
        };
        status(&mut client, Request::Start(start));
        let run = ended(&mut client);
        assert_eq!(run.state, RunState::Finished);
        assert_eq!((run.imported, run.problems.len()), (1, 0));
    }

    assert!(is_signed_in(&mut client));
    let chats = client.list(Default::default());
    assert_eq!(chats.len(), 1);
    assert_eq!(finished_turns(&mut client, chats[0], 1).spoken(), "Welcome");
    let left = fs::read_dir(&own).unwrap().count();
    assert_eq!(left, 2);
    assert_eq!(fs::read_to_string(file).unwrap(), format!("{list}\n"));
    let copies = folders.data().join("import");
    assert_eq!(fs::read_dir(copies).unwrap().count(), 0);
}

fn ask_for_app(
    app: &mut App,
    window: &mut Client,
    question: Question,
) -> Result<Answer, ErrorReason> {
    let channel = app.channel_of_server();
    let command = Command::App(app::Command::Mycelium { channel, question });
    match app.ask(window, command) {
        Ok(Reply::App(app::Reply::Mycelium(answer))) => Ok(answer),
        Ok(other) => panic!("{other:?} is not about Mycelium"),
        Err(error) => Err(error.reason),
    }
}

/// Reads part after part, and returns how many there were too.
fn read_for_app(app: &mut App, window: &mut Client, reading: &Reading) -> (Vec<u8>, usize) {
    let (mut read, mut parts) = (Vec::new(), 0);
    loop {
        let question = Question::Read {
            reading: reading.clone(),
            from: read.len() as u64,
        };
        let answer = ask_for_app(app, window, question).unwrap();
        let Answer::Part(part) = answer else {
            panic!("{answer:?} is not a part");
        };
        read.extend(STANDARD.decode(part.data).unwrap());
        parts += 1;
        if read.len() as u64 == part.total {
            return (read, parts);
        }
    }
}

fn setup() -> Value {
    json!({
        "groups": [{ "id": GROUP, "name": "Harbour" }],
        "machines": [
            { "id": "1", "name": "Old name", "hostname": "Atlas" },
            { "id": "2", "name": "willow", "hostname": "willow" },
        ],
        "assistants": [{ "id": ASSISTANT, "name": "Planner" }],
        "schedules": [], "duties": [{ "text": "Review" }], "projects": [],
        "integrations": [{ "name": "Zulip" }],
    })
}

#[test]
fn an_app_reads_what_it_imports_for_a_window_with_the_sign_in_of_this_machine() {
    let folders = Folders::new();
    let folder = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    let atlas = window.machines()[0].machine.clone();
    let mycelium = Mycelium::start();
    let long = "long ".repeat(130_000);
    mycelium.change(|site| {
        site.setup = setup();
        site.groups = vec![json!({ "id": GROUP, "name": "Harbour" })];
        site.files = [("notes/my%20plan%3F.md".to_owned(), long.clone())].into();
    });
    let mut app = App::open(folder, &mut window);
    let start = |reading| Question::Read { reading, from: 0 };
    let make = |group: GroupId| Question::MakeGroup { group };
    let group: GroupId = GROUP.parse().unwrap();
    for question in [start(Reading::Duties), make(group)] {
        let answer = ask_for_app(&mut app, &mut window, question);
        assert_eq!(answer, Ok(Answer::SignedOut));
    }

    sign_in(&mut window, &mycelium);

    let (assistants, _) = read_for_app(&mut app, &mut window, &Reading::Assistants);
    let assistants: Value = serde_json::from_slice(&assistants).unwrap();
    let machines = json!([
        { "id": "1", "name": "Old name", "hostname": "Atlas", "runtime_machine": atlas },
        { "id": "2", "name": "willow", "hostname": "willow", "runtime_machine": null },
    ]);
    let wanted = json!({
        "groups": setup()["groups"], "machines": machines,
        "assistants": setup()["assistants"], "schedules": [], "projects": [],
    });
    assert_eq!(assistants, wanted);
    let (duties, _) = read_for_app(&mut app, &mut window, &Reading::Duties);
    let duties: Value = serde_json::from_slice(&duties).unwrap();
    assert_eq!(duties["duties"], setup()["duties"]);
    assert_eq!(duties.get("assistants"), None);
    let file = |path: &str| Reading::AssistantFile {
        assistant: ASSISTANT.parse().unwrap(),
        path: path.to_owned(),
    };
    let read = read_for_app(&mut app, &mut window, &file("notes/my plan?.md"));
    assert_eq!(read, (long.into_bytes(), 2));

    let later = Question::Read {
        reading: file("notes/my plan?.md"),
        from: 5,
    };
    let answer = ask_for_app(&mut app, &mut window, later);
    assert_eq!(answer, Err(ErrorReason::Conflict));
    let asked = mycelium.site.lock().unwrap().asked.len();
    let elsewhere = start(file("../../../../conversations"));
    assert!(ask_for_app(&mut app, &mut window, elsewhere).is_err());
    assert_eq!(mycelium.site.lock().unwrap().asked.len(), asked);

    let unknown = ask_for_app(&mut app, &mut window, make(GroupId::generate()));
    assert_eq!(unknown, Err(ErrorReason::InvalidRequest));
    for _ in 0..2 {
        let made = ask_for_app(&mut app, &mut window, make(group));
        assert_eq!(made, Ok(Answer::GroupIsHere));
    }
    let id = SettingId::Group(Some(group));
    let made = settings(&mut window).into_iter().find(|(it, _)| *it == id);
    assert_eq!(made.unwrap().1.read::<Group>().unwrap().name, "Harbour");
}

#[test]
fn an_app_hears_that_mycelium_is_too_old_while_its_chats_can_be_imported() {
    let folders = Folders::new();
    let folder = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    let chat = ChatId::generate();
    let mycelium = Mycelium::with_chats(&[(&conversation(chat, None), "Hello")]);
    mycelium.change(|site| site.knows_only_chats = true);
    sign_in(&mut window, &mycelium);
    let mut app = App::open(folder, &mut window);

    let reading = Reading::Assistants;
    let question = Question::Read { reading, from: 0 };
    let answer = ask_for_app(&mut app, &mut window, question);

    assert_eq!(answer, Ok(Answer::MyceliumIsTooOld));
    let found = find(&mut window, Source::Mycelium);
    assert_eq!(found[0].chats[0].id, chat.to_string());
}

#[test]
fn a_window_on_another_machine_cannot_use_the_sign_in_of_this_one() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let folder = at_atlas.install_app("notes", &passes_on());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines()[0].machine.clone();
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let mycelium = Mycelium::start();
    mycelium.change(|site| site.setup = setup());
    sign_in(&mut on_atlas, &mycelium);
    let mut app = App::open_on(Some(atlas_id), folder, &mut on_orion);

    let reading = Reading::Assistants;
    let question = Question::Read { reading, from: 0 };
    let answer = ask_for_app(&mut app, &mut on_orion, question);

    assert_eq!(answer, Err(ErrorReason::NotAllowed));
    assert_eq!(mycelium.was_asked("GET /api/v1/export/setup"), 0);
}

/// Nothing answers there.
const NOTES_ADDRESS: &str = "http://127.0.0.1:9/mcp";

/// An integration of Mycelium whose reading tool is allowed, and whose writing tool asks.
fn integration(name: &str, address: &str) -> Value {
    json!({
        "name": name, "kind": "mcp", "address": address, "address_shortened": false,
        "enabled": true, "preset": "ask_writes",
        "ask": { "read": null, "write": null, "tools": {} },
        "edit": { "read": null, "write": null, "tools": {} },
        "tools": [
            { "name": "read", "kind": "read", "asks": false, "edits": false },
            { "name": "write", "kind": "write", "asks": true, "edits": false },
        ],
        "blocks": {
            "cloud": false, "zero_retention": false, "eu": false, "local": false,
            "blocked_groups": [], "only_groups": null, "limits": [],
        },
    })
}

fn has_rules(mycelium: &Mycelium, integrations: &[Value]) {
    mycelium.change(|site| {
        site.setup = setup();
        site.setup["integrations"] = json!(integrations);
    });
}

fn add_notes(client: &mut Client) -> McpServerId {
    let server = McpServerId::generate();
    let kind = McpServerKind::Http {
        allow_private_addresses: true,
        client_id: None,
        mentions: false,
    };
    let name = "My notes".to_owned();
    change(
        client,
        SettingId::McpServer(server),
        &McpServer { name, kind },
    )
    .unwrap();
    let secrets = McpSecrets {
        address: Some(Secret::new(NOTES_ADDRESS)),
        ..McpSecrets::default()
    };
    let secrets = SecretChange::McpServer {
        server,
        secrets: Some(secrets),
    };
    client.ask(Command::SetSecret(secrets)).unwrap();
    wait_until(|| mcp_servers(client), Result::is_ok).unwrap();
    server
}

fn find_rules(client: &mut Client) -> Vec<RuleCollection> {
    match ask(client, Request::FindRules).unwrap() {
        Reply::RulesToImport(found) => found,
        reply => panic!("expected rules, got {reply:?}"),
    }
}

fn import_rules(
    client: &mut Client,
    groups: &[Option<GroupId>],
) -> Result<ImportedRules, CommandError> {
    let groups = groups.iter().copied().collect();
    match ask(client, Request::ImportRules { groups })? {
        Reply::RulesImported(imported) => Ok(imported),
        reply => panic!("expected imported rules, got {reply:?}"),
    }
}

fn group(client: &mut Client, group: GroupId) -> Option<Group> {
    let id = SettingId::Group(Some(group));
    let found = settings(client).into_iter().find(|(it, _)| *it == id);
    found.map(|(_, group)| group.read().unwrap())
}

#[test]
fn rules_are_imported_for_the_chosen_groups_and_what_is_set_here_is_kept() {
    let folders = Folders::new().with_mcp();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let notes = add_notes(&mut client);
    let mycelium = Mycelium::start();
    let missing = integration("Weather", "https://weather.example.com/mcp");
    let known = integration("Notes", NOTES_ADDRESS);
    has_rules(&mycelium, &[known.clone(), missing]);
    let harbour: GroupId = GROUP.parse().unwrap();
    let mut before = no_group(&mut client);
    before.tools = [(notes, [("read".to_owned(), Rule::Deny)].into())].into();
    change(&mut client, SettingId::Group(None), &before).unwrap();
    assert!(ask(&mut client, Request::FindRules).is_err());
    sign_in(&mut client, &mycelium);

    let found = find_rules(&mut client);

    let place = |is_new| Place::Group {
        group: harbour,
        name: "Harbour".to_owned(),
        is_new,
    };
    let collection = |place| RuleCollection {
        place,
        rules: 6,
        servers: 2,
    };
    assert_eq!(found, [collection(place(true)), collection(Place::NoGroup)]);

    let imported = import_rules(&mut client, &[Some(harbour)]).unwrap();

    let problem = |place, server: &str, kind, rules| RuleProblem {
        place,
        server: server.to_owned(),
        kind,
        rules,
    };
    let no_server = |place| problem(place, "Weather", RuleProblemKind::NoServer, 3);
    let wanted = ImportedRules {
        total: 6,
        imported: 3,
        opened: Vec::new(),
        problems: vec![no_server(place(true))],
    };
    assert_eq!(imported, wanted);
    let made = group(&mut client, harbour).unwrap();
    assert_eq!(made.name, "Harbour");
    assert_eq!(made.server_rules, [(notes, Rule::Ask)].into());
    let read = [("read".to_owned(), Rule::Allow)];
    assert_eq!(made.tools, [(notes, read.into())].into());
    assert_eq!(no_group(&mut client), before);
    assert!(is_signed_in(&mut client));

    let mut looser = known;
    looser["preset"] = json!("dont_ask");
    looser["tools"][1]["asks"] = json!(false);
    has_rules(&mycelium, &[looser]);

    let again = import_rules(&mut client, &[Some(harbour), None]).unwrap();

    let kept = |place, rules| problem(place, "Notes", RuleProblemKind::KeptHere, rules);
    let wanted = ImportedRules {
        total: 6,
        imported: 3,
        opened: vec![OpenedTools {
            place: Place::NoGroup,
            server: "My notes".to_owned(),
            tools: vec!["write".to_owned()],
            other_tools: true,
        }],
        problems: vec![kept(place(false), 2), kept(Place::NoGroup, 1)],
    };
    assert_eq!(again, wanted);
    assert_eq!(group(&mut client, harbour).unwrap(), made);
    let after = no_group(&mut client);
    assert_eq!(after.tools, before.tools);
    assert_eq!(after.server_rules, [(notes, Rule::Allow)].into());

    let repeated = import_rules(&mut client, &[Some(harbour), None]).unwrap();

    let nothing_new = ImportedRules {
        opened: Vec::new(),
        ..wanted
    };
    assert_eq!(repeated, nothing_new);
    assert_eq!(no_group(&mut client), after);
}

#[test]
fn a_refused_import_of_rules_saves_nothing_and_keeps_the_sign_in() {
    let (at_atlas, at_orion) = (Folders::new().with_mcp(), Folders::new());
    let (atlas, orion) = (Server::start(&at_atlas), Server::start(&at_orion));
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    add_notes(&mut on_atlas);
    let worker = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let mut machine = machine_settings(&mut on_atlas, &worker);
    machine.can_change_settings = false;
    change(&mut on_atlas, SettingId::Machine(worker.clone()), &machine).unwrap();
    let mycelium = Mycelium::start();
    let mut limited = integration("Notes", NOTES_ADDRESS);
    limited["blocks"]["cloud"] = json!(true);
    has_rules(&mycelium, &[limited]);
    let harbour: GroupId = GROUP.parse().unwrap();
    sign_in(&mut on_orion, &mycelium);
    assert_eq!(find_rules(&mut on_orion)[0].rules, 3);

    let refused = import_rules(&mut on_orion, &[Some(harbour)]);

    assert!(refused.is_err());
    assert_eq!(group(&mut on_atlas, harbour), None);
    let state = status(&mut on_orion, Request::Read);
    assert!(matches!(state.sign_in, SignIn::SignedIn { .. }));
    let unknown = import_rules(&mut on_orion, &[Some(GroupId::generate())]);
    assert_eq!(unknown.unwrap_err().reason, ErrorReason::InvalidRequest);
    machine.can_change_settings = true;
    change(&mut on_atlas, SettingId::Machine(worker), &machine).unwrap();

    let imported = import_rules(&mut on_orion, &[Some(harbour)]).unwrap();

    let stricter = (RuleProblemKind::KindsOfModel, 3);
    let problems = imported.problems.iter().map(|it| (it.kind, it.rules));
    assert_eq!(problems.collect::<Vec<_>>(), [stricter]);
    assert_eq!((imported.total, imported.imported), (3, 3));
}

/// Everything that Mycelium hands over to Artefacts: one artefact, shared with one chat.
fn artefact_shared_with(chat: ChatId, others: &[ChatId]) -> Value {
    let chats = [chat].into_iter().chain(others.iter().copied());
    let chats = chats.map(|chat| json!({ "id": chat, "title": "Plan the harbour" }));
    json!({
        "groups": [], "collections": [], "pages": [], "chats": chats.collect::<Vec<_>>(),
        "artefacts": [{
            "id": ARTEFACT, "kind": "markdown", "title": "Tide table", "address": "tide-table",
            "public": false, "design_system_id": null, "chat_id": null,
            "access": [{ "chat_id": chat, "level": "view" }],
            "created_at": "2026-12-01T08:00:00Z", "updated_at": "2026-12-01T08:00:00Z",
            "versions": [{
                "version": 1, "media_type": "text/markdown", "sha256": ARTEFACT_SHA256,
                "note": null, "author": { "kind": "person", "name": "Sam" },
                "created_at": "2026-12-01T08:00:00Z",
            }],
            "comments": [], "data": [],
        }],
    })
}

/// Connects the network to Artefacts, and lets its chats without a group read there.
fn use_artefacts(client: &mut Client, artefacts: &Artefacts) {
    let Reply::NetworkIdentity(identity) = client.ask(Command::NetworkIdentity).unwrap() else {
        panic!("expected the network identity");
    };
    let token = artefacts.connect_network(&identity.id, &identity.key.read().unwrap());
    let server = McpServerId::generate();
    let settings = McpServer {
        name: "artefacts".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses: true,
            client_id: None,
            mentions: false,
        },
    };
    change(client, SettingId::McpServer(server), &settings).unwrap();
    let secrets = McpSecrets {
        address: Some(Secret::new(format!("{}/mcp", artefacts.address))),
        token: Some(Secret::new(token)),
        ..McpSecrets::default()
    };
    let secrets = SecretChange::McpServer {
        server,
        secrets: Some(secrets),
    };
    client.ask(Command::SetSecret(secrets)).unwrap();
    let is_ready = |servers: &Result<Vec<ServerStatus>, CommandError>| {
        let mut servers = servers.iter().flatten();
        servers.any(|it| it.server == server && it.state == ServerState::Ready)
    };
    wait_until(|| mcp_servers(client), is_ready).unwrap();
    let mut group = no_group(client);
    let may_read = [("read_artifact".to_owned(), Rule::Allow)];
    group.tools.insert(server, may_read.into());
    change(client, SettingId::Group(None), &group).unwrap();
}

/// Has the chat's agent open the artefact in the chat's turn number `turn`.
fn assert_opens(client: &mut Client, chat: ChatId, turn: usize, may_open: bool) {
    prompt(client, chat, "artefacts__read_artifact");
    let transcript = client.follow_until(chat, |transcript| {
        let ended = transcript.pick(|event| matches!(event, Event::TurnEnded(_)).then_some(()));
        ended.len() == turn
    });
    let answer = if may_open { ARTEFACT_TEXT } else { CANNOT_OPEN };
    let spoken = transcript.spoken();
    assert!(spoken.ends_with(answer), "{spoken}");
}

/// Mycelium shared an artefact with one of its chats. Artefacts and Runtime then both
/// import from Mycelium.
fn only_the_chat_it_was_shared_with_opens_an_artefact(is_mycelium_connected: bool) {
    let [shared, other] = [ChatId::generate(), ChatId::generate()];
    let conversations = [shared, other].map(|chat| conversation(chat, None));
    let mycelium = Mycelium::with_chats(&[(&conversations[0], "Hello"), (&conversations[1], "Hi")]);
    mycelium.change(|site| site.export = artefact_shared_with(shared, &[other]));
    let artefacts = Artefacts::start(&mycelium.address);
    let token_of_mycelium = is_mycelium_connected.then(|| artefacts.sign_in_from_mycelium());
    artefacts.import_from_mycelium(TOKEN);
    assert_eq!(artefacts.chats_that_open(ARTEFACT), shared.to_string());
    let read_from_mycelium = || {
        let token = token_of_mycelium.as_ref()?;
        Some(artefacts.read_from_mycelium(token, shared, ARTEFACT))
    };
    if let Some(answer) = read_from_mycelium() {
        assert_eq!(answer, ARTEFACT_TEXT);
    }

    let folders = || {
        let folders = Folders::new().with_mcp();
        let arguments = json!({ "artifact": ARTEFACT }).to_string();
        let reads = CALLS_A_TOOL.replace(r#"{"to":"Sam"}"#, &arguments);
        folders.install("acp_mock", &agent(&reads));
        folders
    };
    let [at_atlas, at_orion] = [folders(), folders()];
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = atlas.connect();
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    free_throwaway_chats(&mut on_atlas);
    use_artefacts(&mut on_atlas, &artefacts);
    begin(&mut on_atlas, &mycelium, &[shared, other]);
    let run = ended(&mut on_atlas);
    assert_eq!((run.state, run.imported), (RunState::Finished, 2));
    choose_agent(&mut on_atlas, shared);
    choose_agent(&mut on_atlas, other);
    let new = on_atlas.start_chat();

    assert_opens(&mut on_atlas, other, 2, false);
    assert_opens(&mut on_atlas, new, 1, false);
    assert_opens(&mut on_atlas, shared, 2, true);
    if let Some(answer) = read_from_mycelium() {
        assert_eq!(answer, CANNOT_OPEN);
    }

    assert!(atlas.stop().success());
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = atlas.connect();
    on_atlas.wait_at_most(WITHIN);
    assert_opens(&mut on_atlas, shared, 3, true);
    assert_opens(&mut on_atlas, other, 3, false);

    let orion = Server::start(&at_orion);
    let mut on_orion = orion.connect();
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    for (chat, may_open) in [(shared, true), (other, false)] {
        let to = Some(orion_id.clone());
        on_atlas.ask(Command::MoveChat { chat, to }).unwrap();
        wait_until(
            || on_orion.list(Default::default()),
            |chats| chats.contains(&chat),
        );
        moved(&mut on_orion, chat, &orion_id, 3);
        assert_opens(&mut on_orion, chat, 4, may_open);
    }
}

#[test]
#[ignore = "needs Docker and the image that ARTEFACTS_IMAGE names"]
fn an_imported_chat_opens_what_mycelium_shared_with_it() {
    only_the_chat_it_was_shared_with_opens_an_artefact(false);
}

#[test]
#[ignore = "needs Docker and the image that ARTEFACTS_IMAGE names"]
fn an_imported_chat_opens_what_mycelium_shared_with_it_while_connected_to_artefacts() {
    only_the_chat_it_was_shared_with_opens_an_artefact(true);
}
