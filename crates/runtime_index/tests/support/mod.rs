#![allow(dead_code)]

use std::path::PathBuf;

use runtime_index::{Among, Index};
use runtime_protocol::{
    id::{ChatId, GroupId, HarnessId, MachineId, Mark, Position, PromptId, Term, Timestamp},
    log::{
        AcpMessage, AcpSide, AgentStarting, ChatCreated, ChatFolder, ChatMoved, Entry, Event,
        PromptAccepted, PromptQueued, PromptWithdrawn, WithdrawnBy,
    },
    raw::RawJson,
    search::Found,
};
use serde_json::{Value, json};
use tempfile::TempDir;

pub struct TestIndex {
    pub index: Index,
    pub folder: TempDir,
}

impl TestIndex {
    pub fn new() -> Self {
        Self::open(tempfile::tempdir().unwrap())
    }

    pub fn open(folder: TempDir) -> Self {
        let index = Index::open(folder.path().join("index.db")).unwrap();
        Self { index, folder }
    }

    pub fn close(self) -> TempDir {
        self.folder
    }

    pub fn path(&self) -> PathBuf {
        self.folder.path().join("index.db")
    }

    /// Adds what the index lacks of a chat, three entries at a time.
    pub fn add(&self, chat: &Chat) {
        for _ in 0..1_000 {
            let from = self.index.read_to(chat.id).unwrap();
            let (after, entries) = chat.page(from);
            let page = &entries[..entries.len().min(3)];
            let next = self.index.add(chat.id, chat.group, from, after, page);
            if next.unwrap() == from {
                assert_eq!(from, chat.newest());
                return;
            }
        }

        panic!("the index never catches up");
    }

    pub fn search(&self, text: &str) -> Vec<Found> {
        self.index.search(text, &Among::EveryGroup, 100).unwrap()
    }

    pub fn finds(&self, text: &str) -> bool {
        !self.search(text).is_empty()
    }
}

/// A chat's log, in which each entry is one millisecond after the last.
#[derive(Clone)]
pub struct Chat {
    pub id: ChatId,
    pub group: Option<GroupId>,
    pub term: Term,
    pub entries: Vec<Entry>,
}

impl Chat {
    pub fn new() -> Self {
        Self::in_group(None)
    }

    pub fn in_group(group: Option<GroupId>) -> Self {
        let mut chat = Self {
            id: ChatId::generate(),
            group,
            term: Term::FIRST,
            entries: Vec::new(),
        };
        chat.push(ChatCreated {
            group,
            folder: ChatFolder::Throwaway,
            tags: Default::default(),
            route: None,
            agent: None,
            limits: Default::default(),
        });
        chat
    }

    pub fn push(&mut self, event: impl Into<Event>) -> Mark {
        let event = event.into();
        let position = self.entries.len() as u64 + 1;
        let entry = Entry {
            position: Position(position),
            term: self.term,
            at: Timestamp(1_000 + position),
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        };
        let mark = entry.mark();
        self.entries.push(entry);
        mark
    }

    pub fn person_says(&mut self, text: &str) -> Mark {
        let (prompt, mark) = self.queue(text);
        self.accept(prompt);
        mark
    }

    pub fn queue(&mut self, text: &str) -> (PromptId, Mark) {
        let prompt = PromptId::generate();
        let content = raw(&json!([{ "type": "text", "text": text }]));
        (prompt, self.push(PromptQueued { prompt, content }))
    }

    pub fn accept(&mut self, prompt: PromptId) -> Mark {
        let message_id = prompt.to_string();
        self.push(PromptAccepted { prompt, message_id })
    }

    pub fn withdraw(&mut self, prompt: PromptId, by: WithdrawnBy) -> Mark {
        self.push(PromptWithdrawn { prompt, by })
    }

    pub fn agent_says(&mut self, message: &str, text: &str) -> Mark {
        self.update(json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": message,
            "content": { "type": "text", "text": text },
        }))
    }

    pub fn update(&mut self, update: Value) -> Mark {
        self.message(
            AcpSide::Agent,
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": "session-1", "update": update },
            }),
        )
    }

    pub fn message(&mut self, from: AcpSide, message: Value) -> Mark {
        let message = raw(&message);
        self.push(AcpMessage { from, message })
    }

    pub fn start_agent(&mut self) -> Mark {
        self.push(AgentStarting {
            machine: None,
            account: None,
            moved: None,
            harness: HarnessId::new("claude"),
            model: None,
            folder: "/work/atlas".to_owned(),
            sandboxed: false,
        })
    }

    /// Another machine goes on after this many entries, and the rest is lost.
    pub fn taken_over_after(&self, entries: usize) -> Self {
        let mut chat = self.clone();
        chat.entries.truncate(entries);
        chat.term = self.term.next();
        chat.push(ChatMoved {
            machine: MachineId::new("orion"),
            folder: "/srv/atlas".to_owned(),
            missing_files: Vec::new(),
        });
        chat
    }

    /// What follows `from`. A reader whose entries were replaced begins again.
    pub fn page(&self, from: Option<Mark>) -> (Option<Mark>, &[Entry]) {
        let mut marks = self.entries.iter().map(|entry| Some(entry.mark()));
        match marks.position(|mark| mark == from) {
            Some(last_read) => (from, &self.entries[last_read + 1..]),
            None => (None, &self.entries[..]),
        }
    }

    pub fn newest(&self) -> Option<Mark> {
        self.entries.last().map(Entry::mark)
    }
}

pub fn raw(value: &Value) -> RawJson {
    RawJson::of(value).unwrap()
}

pub fn matched(found: &Found) -> Vec<&str> {
    let extract = &found.extract;
    let matches = extract.matches.iter();
    matches.map(|range| &extract.text[range.clone()]).collect()
}
