#![allow(dead_code)]

use std::{collections::BTreeSet, path::Path};

use runtime_log::{ChatState, Held, Log, Page, SessionBatch, SessionCopy, SessionFile};
use runtime_protocol::{
    command::FollowFrom,
    id::{ChatId, HarnessId, MachineId, Mark, PromptId, SessionId, Tag, Term, Timestamp},
    log::{
        AcpMessage, AcpSide, AgentExited, AgentStarting, ChatCreated, ChatFolder, ChatMoved,
        ChatPaused, Entry, Event, ExitCause, PromptAccepted, PromptQueued, SessionOrigin,
        SessionReady, TurnEnded, TurnOutcome,
    },
    raw::RawJson,
};
use serde_json::{Value, json};
use tempfile::TempDir;

pub const NOW: Timestamp = Timestamp(1_000);

pub struct TestLog {
    pub log: Log,
    pub folder: TempDir,
}

impl TestLog {
    pub fn new() -> Self {
        let in_memory = Path::new("/dev/shm");
        let folder = if in_memory.is_dir() {
            tempfile::tempdir_in(in_memory)
        } else {
            tempfile::tempdir()
        };
        Self::open(folder.expect("a temporary folder"))
    }

    pub fn open(folder: TempDir) -> Self {
        let log = Log::open(folder.path().join("log.db")).expect("a log");
        Self { log, folder }
    }

    pub fn close(self) -> TempDir {
        self.folder
    }

    pub fn reopen(self) -> Self {
        Self::open(self.close())
    }

    pub fn database(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.folder.path().join("log.db")).expect("the log's database")
    }

    pub fn new_chat(&self) -> ChatId {
        let chat = ChatId::generate();
        self.log
            .create_chat(chat, Term::FIRST, NOW, &created(&[]))
            .expect("a new chat");
        chat
    }

    pub fn append(&self, chat: ChatId, events: &[Event]) -> Vec<Entry> {
        self.log
            .append(chat, Term::FIRST, NOW, events, None)
            .expect("events that can come next")
    }

    /// Checks on the way that the kept state is what the entries say.
    pub fn state(&self, chat: ChatId) -> ChatState {
        let state = self.log.state(chat).expect("the chat's state");
        assert_eq!(state, self.log.state_from_entries(chat).expect("a fold"));
        state
    }

    pub fn read_all(&self, chat: ChatId) -> Vec<Entry> {
        read_from(&self.log, chat, FollowFrom::Start)
    }
}

pub fn read_from(log: &Log, chat: ChatId, from: FollowFrom) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut page: Page = log.read(chat, from, 100).expect("a page");
    while let Some(end) = page.end() {
        if page.entries.is_empty() {
            break;
        }

        entries.append(&mut page.entries);
        page = log.read(chat, FollowFrom::After(end), 100).expect("a page");
    }

    entries
}

/// Sends everything `to` lacks, and returns how many batches it took.
pub fn copy(from: &TestLog, to: &TestLog, chat: ChatId, term: Term) -> usize {
    let mut held: Held = to.log.held(chat).expect("what is held");
    let mut batches = 0;
    while let Some(batch) = from.log.missing(chat, term, &held).expect("a batch") {
        held = to.log.receive(chat, term, &batch).expect("an answer");
        batches += 1;
        assert!(batches < 1_000, "copying does not get anywhere");
    }

    batches
}

pub fn session(covers: Mark, files: &[(&str, &[u8])]) -> SessionCopy {
    SessionCopy {
        session: SessionId::new("session-1"),
        harness: HarnessId::new("claude"),
        covers,
        files: files
            .iter()
            .map(|(name, content)| SessionFile {
                name: (*name).to_owned(),
                content: content.to_vec(),
            })
            .collect(),
    }
}

/// Sends the newest session files as [`runtime_log::Log::missing_session`] says.
pub fn copy_session(from: &TestLog, to: &TestLog, chat: ChatId, term: Term) -> Vec<SessionBatch> {
    let mut held = to.log.held_session(chat).expect("an exchange");
    let mut sent = Vec::new();
    while let Some(batch) = from
        .log
        .missing_session(chat, term, &held)
        .expect("an exchange")
    {
        let answer = to
            .log
            .receive_session(chat, term, &batch)
            .expect("an exchange");
        sent.push(batch);
        if answer == held {
            break;
        }

        held = answer;
        assert!(sent.len() < 100, "copying does not get anywhere");
    }

    sent
}

pub fn created(tags: &[&str]) -> ChatCreated {
    ChatCreated {
        group: None,
        folder: ChatFolder::Throwaway,
        tags: tag_set(tags),
        route: None,
        limits: Default::default(),
        agent: None,
    }
}

pub fn tag_set(tags: &[&str]) -> BTreeSet<Tag> {
    tags.iter().map(|tag| Tag::new(*tag)).collect()
}

pub fn raw(value: &Value) -> RawJson {
    RawJson::of(value).expect("JSON")
}

pub fn queued(prompt: PromptId) -> PromptQueued {
    PromptQueued {
        prompt,
        content: raw(&json!([{ "type": "text", "text": "Hello" }])),
    }
}

pub fn accepted(prompt: PromptId) -> Event {
    PromptAccepted {
        prompt,
        message_id: "message-1".to_owned(),
    }
    .into()
}

pub fn starting() -> Event {
    AgentStarting {
        machine: None,
        account: None,
        moved: None,
        harness: HarnessId::new("claude"),
        model: None,
        folder: "/work/atlas".to_owned(),
        sandboxed: false,
    }
    .into()
}

pub fn ready() -> Event {
    SessionReady {
        session: SessionId::new("session-1"),
        origin: SessionOrigin::New,
        setup: raw(&json!({})),
    }
    .into()
}

pub fn ended(outcome: TurnOutcome) -> Event {
    TurnEnded {
        outcome,
        tokens: None,
    }
    .into()
}

pub fn exited(cause: ExitCause) -> Event {
    AgentExited {
        cause,
        detail: "exit code 1".to_owned(),
    }
    .into()
}

pub fn from_agent(message: &Value) -> Event {
    AcpMessage {
        from: AcpSide::Agent,
        message: raw(message),
    }
    .into()
}

pub fn from_client(message: &Value) -> Event {
    AcpMessage {
        from: AcpSide::Client,
        message: raw(message),
    }
    .into()
}

pub fn from_runtime(message: &Value) -> Event {
    AcpMessage {
        from: AcpSide::Runtime,
        message: raw(message),
    }
    .into()
}

pub fn text_chunk(text: &str) -> Event {
    from_agent(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "session-1",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": "message-1",
                "content": { "type": "text", "text": text },
            },
        },
    }))
}

pub fn tool_call(update: &Value) -> Event {
    from_agent(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": "session-1", "update": update },
    }))
}

/// The agent asks for permission, which Runtime answers.
pub fn permission_request(id: &Value) -> Event {
    from_agent(&permission_message(id))
}

/// Runtime asks a person for permission.
pub fn permission_question(id: &Value) -> Event {
    from_runtime(&permission_message(id))
}

fn permission_message(id: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/request_permission",
        "params": { "sessionId": "session-1", "title": "Run the tests" },
    })
}

/// The agent asks a person something.
pub fn elicitation(id: &Value) -> Event {
    from_agent(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "elicitation/create",
        "params": { "sessionId": "session-1", "message": "Which branch?" },
    }))
}

pub fn paused() -> Event {
    ChatPaused {
        until: Some(Timestamp(9_000)),
        detail: "No usage is left until 12:00 UTC.".to_owned(),
        clone_failed: false,
    }
    .into()
}

pub fn moved(folder: &str) -> Event {
    ChatMoved {
        machine: MachineId::new("orion"),
        folder: folder.to_owned(),
        missing_files: Vec::new(),
    }
    .into()
}
