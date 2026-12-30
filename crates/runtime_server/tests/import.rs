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

use runtime_log::Log;
use runtime_protocol::{
    command::{Command, CommandError, ErrorReason, FollowFrom, Reply},
    id::{ChatId, GroupId, HarnessId},
    import::{
        Collection, PICTURES, Place, ProblemKind, QUEUED_MESSAGES, Request, Run, RunState, SignIn,
        Source, Start, Status, TOOL_OUTPUTS,
    },
    log::{ChatCreated, ChatFolder, Event},
    settings::{Group, Role, SettingId},
};
use serde_json::{Value, json};

use crate::server::{
    Client, Folders, Server, Transcript, mock_agent,
    network::{
        WITHIN, change, create_network, finished_turns, join, no_group, paused, prompt, reason,
        settings, wait_until,
    },
};

const GROUP: &str = "3f0c9a52-77aa-4be1-8d15-51b0c6a4de10";
const TOKEN: &str = "made-up-chats-token-0123456789";
/// Few, so that a chat takes several questions.
const EVENTS_AT_ONCE: usize = 2;
const CODE: &str = "WXYZ-2345";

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
    /// Is older than the login that can only read chats.
    is_old: bool,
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
        let answer = answer.to_string();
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
                assert_eq!(body["kind"], "chats");
                let is_held = |site: &mut Site| site.holds_sign_in;
                site = self.changed.wait_while(site, is_held).unwrap();
                return if site.is_old {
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
                    None => (200, json!({ "kind": "chats", "id": "1", "token": TOKEN })),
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

        let path = question.strip_prefix("GET /api/v1/").unwrap();
        if path == "groups" {
            let is_held = |site: &mut Site| site.holds_groups;
            site = self.changed.wait_while(site, is_held).unwrap();
            return (200, json!(site.groups));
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
    let run = wait_until(
        || status(client, Request::Read).run.unwrap(),
        |run| run.state != RunState::Running,
    );
    assert_eq!(status(client, Request::Read).sign_in, SignIn::SignedOut);
    run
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
fn an_import_never_replaces_another_chat_or_brings_a_deleted_one_back() {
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
    client.ask(Command::DeleteChat { chat }).unwrap();
    let refused = wait_until(
        || failure(import(&mut client, &conversation(chat, None), "Hello")),
        |reason| reason.contains("deleted"),
    );
    assert!(refused.contains("deleted"), "{refused}");
    assert!(client.list(Default::default()).is_empty());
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

    sign_in(&mut client, &mycelium);
    assert_eq!(find(&mut client, Source::Mycelium)[0].place, place(false));
}

#[test]
fn stopping_keeps_what_is_imported_and_ends_the_sign_in() {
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
    for elsewhere in [&other, &proxy] {
        assert!(elsewhere.site.lock().unwrap().asked.is_empty());
    }
}

#[test]
fn a_chat_that_cannot_be_saved_or_has_moved_leaves_no_new_group() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (deleted, moved) = (client.start_chat(), ChatId::generate());
    client.ask(Command::DeleteChat { chat: deleted }).unwrap();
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

    wait_until(|| mycelium.was_asked("POST /auth/logout"), |it| *it == 1);
    let chats = client.list(Default::default());
    assert_eq!(chats.len(), 1);
    assert_eq!(finished_turns(&mut client, chats[0], 1).spoken(), "Welcome");
    let left = fs::read_dir(&own).unwrap().count();
    assert_eq!(left, 2);
    assert_eq!(fs::read_to_string(file).unwrap(), format!("{list}\n"));
    let copies = folders.data().join("import");
    assert_eq!(fs::read_dir(copies).unwrap().count(), 0);
}
