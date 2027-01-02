#![allow(clippy::unwrap_used)]

mod support;

use std::collections::{BTreeMap, HashMap};

use proptest::prelude::*;
use runtime_log::{Error, NewestPart};
use runtime_protocol::{
    command::{Context, Earlier, FollowFrom},
    git::Repository,
    id::{ChatId, GitToolId, Mark, Position, PromptId, RouteId, Term},
    log::{
        AcpSide, Entry, Event, ExitCause, LimitsChanged, PlaceChanged, PromptWithdrawn,
        RepositoryChosen, RepositoryCloned, RouteChanged, StopRequested, TurnOutcome, TurnStarted,
        WithdrawnBy,
    },
};
use serde_json::{Value, json};

use crate::support::{
    NOW, TestLog, accepted, copy, elicitation, ended, exited, from_agent, from_client, moved,
    paused, permission_question, queued, ready, starting, text_chunk, tool_call,
};

/// What a client shows, as far as entries before the ones it got can change it.
#[derive(Default)]
struct Reader {
    /// The choices and what the chat does.
    standing: BTreeMap<&'static str, Value>,
    waiting: Vec<(PromptId, String)>,
    items: Vec<Item>,
    /// The item that each name of the agent process stands for.
    names: HashMap<String, usize>,
    changed: Vec<usize>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Item {
    fields: BTreeMap<String, Value>,
    content: Vec<Value>,
    is_open: bool,
}

impl Reader {
    fn after(entries: &[Entry]) -> Self {
        let mut reader = Self::default();
        for entry in entries {
            reader.apply(entry);
        }

        reader.changed.clear();
        reader
    }

    fn set(&mut self, name: &'static str, value: impl Into<Value>) {
        self.standing.insert(name, value.into());
    }

    fn start(&mut self) {
        let route = self.standing["route"].clone();
        self.set("last route", route);
    }

    fn runs(&self) -> &str {
        let running = self.standing.get("running");
        running.and_then(Value::as_str).unwrap_or_default()
    }

    fn apply(&mut self, entry: &Entry) {
        let data: Value = entry.data.read().unwrap();
        match entry.read().unwrap().unwrap() {
            Event::ChatCreated(created) => {
                self.set("route", json!([created.route, created.agent]));
                self.set("limits", data["limits"].clone());
            }
            Event::RouteChanged(changed) => {
                self.set("route", json!([changed.route, changed.agent]));
                self.set("unusable", false);
            }
            Event::PlaceChanged(_) => self.set("place", data),
            Event::LimitsChanged(_) => self.set("limits", data["limits"].clone()),
            Event::RepositoryChosen(_) => {
                self.set("repository", data);
                self.set("is cloned", false);
                self.set("paused", false);
            }
            Event::RepositoryCloned(_) => self.set("is cloned", true),
            Event::ChatPaused(_) => self.set("paused", data),
            Event::PromptQueued(queued) => {
                let content = queued.content.as_str().to_owned();
                self.waiting.push((queued.prompt, content));
            }
            Event::PromptWithdrawn(withdrawn) => self.stop_waiting(withdrawn.prompt),
            Event::PromptAccepted(accepted) => {
                self.stop_waiting(accepted.prompt);
                if !self.runs().starts_with("prompt") {
                    self.start();
                }

                self.set("running", format!("prompt {}", accepted.prompt));
            }
            Event::TurnStarted(_) => {
                if self.runs().is_empty() {
                    self.set("running", format!("own {:?}", entry.mark()));
                }
            }
            Event::TurnEnded(_) => self.set("running", ""),
            Event::AgentStarting(_) => {
                self.set("agent", data);
                self.set("unusable", false);
                self.start();
                self.end_process();
            }
            Event::ChatMoved(_) => {
                self.set("unusable", false);
                self.end_process();
            }
            Event::AgentExited(exited) => {
                self.set("unusable", exited.cause == ExitCause::SignedOut);
                self.end_process();
            }
            Event::AcpMessage(message) => {
                let acp = message.message.read().unwrap();
                self.hear(message.from, &acp);
            }
            _ => {}
        }
    }

    fn stop_waiting(&mut self, prompt: PromptId) {
        self.waiting.retain(|(waiting, _)| *waiting != prompt);
    }

    fn end_process(&mut self) {
        if self.runs().starts_with("own") {
            self.set("running", "");
        }

        for index in std::mem::take(&mut self.names).into_values() {
            if std::mem::take(&mut self.items[index].is_open) {
                self.changed.push(index);
            }
        }
    }

    fn hear(&mut self, from: AcpSide, message: &Value) {
        if from == AcpSide::Client || message["method"] == "$/cancel_request" {
            let answered = message["params"].get("requestId").unwrap_or(&message["id"]);
            if let Some(index) = self.names.remove(&format!("question {answered}")) {
                self.items[index].is_open = false;
                self.items[index].content.push(message["result"].clone());
                self.changed.push(index);
            }

            return;
        }

        if message.get("id").is_some() {
            self.names
                .insert(format!("question {}", message["id"]), self.items.len());
            self.changed.push(self.items.len());
            self.items.push(Item {
                content: vec![message.clone()],
                is_open: true,
                ..Item::default()
            });
            return;
        }

        let update = &message["params"]["update"];
        let kind = update["sessionUpdate"].as_str().unwrap();
        let name = match update.get("toolCallId") {
            Some(tool) => format!("tool {tool}"),
            None => format!(
                "{} {}",
                kind.trim_end_matches("_chunk"),
                update["messageId"]
            ),
        };
        if kind.starts_with("agent_") && update.get("content").is_none() {
            return;
        }

        let index = *self.names.entry(name).or_insert_with(|| {
            let is_open = kind.starts_with("tool");
            self.items.push(Item {
                is_open,
                ..Item::default()
            });
            self.items.len() - 1
        });
        self.changed.push(index);
        let item = &mut self.items[index];
        if kind.ends_with("_chunk") {
            item.content.push(update["content"].clone());
            return;
        }

        for (field, value) in update.as_object().unwrap() {
            match field.as_str() {
                "content" => item.content = vec![value.clone()],
                "status" => item.is_open = value != "completed",
                _ => drop(item.fields.insert(field.clone(), value.clone())),
            }
        }
    }

    /// The items that changed, in their order, and everything else.
    fn shown(mut self) -> (Vec<Item>, impl PartialEq + std::fmt::Debug) {
        self.standing
            .retain(|_, value| *value != "" && *value != false);
        self.changed.sort_unstable();
        self.changed.dedup();
        let changed = self.changed.iter().map(|index| self.items[*index].clone());
        (changed.collect(), (self.standing, self.waiting))
    }
}

/// Fails unless a client that got `context` and then every entry from `first` on shows the
/// same as one that got them all.
fn check_context(all: &[Entry], context: &Context, first: usize) {
    let positions = context.entries.iter().map(|entry| entry.position);
    assert!(positions.is_sorted_by(|one, next| one < next));
    for entry in &context.entries {
        assert!(all[..first].contains(entry), "{entry:?}");
    }

    assert_eq!(context.has_earlier, first > 0);
    if first == 0 {
        return;
    }

    let mut with_everything = Reader::after(&all[..first]);
    let mut with_context = Reader::after(&context.entries);
    for entry in &all[first..] {
        with_everything.apply(entry);
        with_context.apply(entry);
    }

    assert_eq!(
        with_context.shown(),
        with_everything.shown(),
        "from entry {}",
        first + 1
    );
}

/// Checks the newest part of every size, and reading back from each in steps of `step`.
fn check_every_part(test: &TestLog, chat: ChatId, step: u32) {
    let all = test.read_all(chat);
    let open = test.state(chat).open_requests;
    let asked = open.iter().map(|open| open.position.0 as usize - 1).min();
    for count in 0..=all.len() {
        let part = test.log.newest_part(chat, count as u32).unwrap();
        let first = all.len() - count;
        let first = asked.map_or(first, |asked| asked.min(first));
        assert_eq!(part.page.entries, all[first..]);
        assert_eq!(part.page.after.is_some(), first > 0);
        assert_eq!(part.state, test.log.state(chat).unwrap());
        check_context(&all, &part.context, first);
    }

    let mut first = all.len() - 1;
    while first > 0 {
        let before = all[first].mark();
        let earlier = test.log.earlier_part(chat, before, step, None).unwrap();
        let start = first.saturating_sub(step as usize);
        assert_eq!(earlier.entries, all[start..first]);
        first = start;
        check_context(&all, &earlier.context, first);
    }
}

fn update(update: &Value) -> Event {
    tool_call(update)
}

fn text(kind: &str, message: u8, text: &str) -> Event {
    let content = json!({ "type": "text", "text": text });
    update(&json!({
        "sessionUpdate": kind,
        "messageId": format!("message-{message}"),
        "content": if kind.ends_with("chunk") { content } else { json!([content]) },
    }))
}

fn withdrawn(prompt: PromptId, by: WithdrawnBy) -> Event {
    PromptWithdrawn { prompt, by }.into()
}

fn routed() -> Event {
    RouteChanged {
        route: Some(RouteId::generate()),
        agent: None,
    }
    .into()
}

fn repository() -> Event {
    let repository = Repository {
        tool: GitToolId::generate(),
        address: "https://git.example.com/sam/harvest".to_owned(),
    };
    RepositoryChosen { repository }.into()
}

/// The event that a number stands for, if it can come next.
fn event(test: &TestLog, chat: ChatId, kind: u8, id: u8, number: usize) -> Option<Event> {
    let state = test.log.state(chat).unwrap();
    let waiting = state.queue.first().map(|queued| queued.prompt);
    let interrupted = state.interrupted.and_then(|it| it.prompts.first().copied());
    let tool = format!("tool-{id}");
    let said = format!("{number} ");
    Some(match kind {
        0..=2 => queued(PromptId::generate()).into(),
        3..=5 => accepted(waiting.or(interrupted)?),
        6 => withdrawn(waiting?, WithdrawnBy::Person),
        7 => withdrawn(waiting?, WithdrawnBy::Agent),
        8 => TurnStarted {}.into(),
        9..=10 => ended(TurnOutcome::Finished),
        11 => ended(TurnOutcome::Failed { message: said }),
        12..=13 => starting(),
        14 => exited(ExitCause::SignedOut),
        15 => exited(ExitCause::Stopped),
        16 => moved("/work/orion"),
        17..=18 => routed(),
        19 => PlaceChanged {
            place: serde_json::from_value(json!({ "machine": said, "policy": null })).unwrap(),
        }
        .into(),
        20 => LimitsChanged {
            limits: Default::default(),
        }
        .into(),
        21 => repository(),
        22 => RepositoryCloned {}.into(),
        23 => paused(),
        24..=28 => text("agent_message_chunk", id, &said),
        29 => text("agent_message", id, &said),
        30..=31 => text("agent_thought_chunk", id, &said),
        32 => text("agent_thought", id, &said),
        33..=34 => update(&json!({
            "sessionUpdate": "tool_call_update", "toolCallId": tool,
            "title": said, "kind": "execute", "status": "in_progress",
        })),
        35 => update(&json!({
            "sessionUpdate": "tool_call_update", "toolCallId": tool, "rawOutput": said,
        })),
        36 => update(&json!({
            "sessionUpdate": "tool_call_update", "toolCallId": tool, "content": [said],
        })),
        37 => update(&json!({
            "sessionUpdate": "tool_call_update", "toolCallId": tool,
            "title": null, "status": "completed",
        })),
        38..=39 => update(&json!({
            "sessionUpdate": "tool_call_content_chunk", "toolCallId": tool, "content": said,
        })),
        40..=41 => elicitation(&json!(id)),
        42 => permission_question(&json!(tool)),
        43..=44 => from_client(&json!({ "jsonrpc": "2.0", "id": id, "result": said })),
        45..=46 => from_client(&json!({ "jsonrpc": "2.0", "id": tool, "result": said })),
        47 => from_agent(&json!({
            "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": id },
        })),
        48 => ready(),
        _ => StopRequested {}.into(),
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_part_and_its_context_show_the_same_as_the_whole_chat(
        kinds in prop::collection::vec((0..50_u8, 1..4_u8), 1..70),
        step in 1..6_u32,
    ) {
        let test = TestLog::new();
        let chat = test.new_chat();
        for (number, (kind, id)) in kinds.into_iter().enumerate() {
            if let Some(event) = event(&test, chat, kind, id, number) {
                let _ = test.log.append(chat, Term::FIRST, NOW, &[event], None);
            }
        }

        check_every_part(&test, chat, step);
    }
}

#[test]
fn a_long_chat_has_a_small_context() {
    let test = TestLog::new();
    let chat = test.new_chat();
    test.append(chat, &[starting(), ready()]);
    for turn in 0..200 {
        let prompt = PromptId::generate();
        let turn = turn.to_string();
        let tool = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": turn, "status": "completed",
        });
        let message = json!({
            "sessionUpdate": "agent_message_chunk", "messageId": turn,
            "content": { "type": "text", "text": "Done" },
        });
        let (tool, message) = (update(&tool), update(&message));
        let turn = [
            queued(prompt).into(),
            accepted(prompt),
            tool,
            message,
            ended(TurnOutcome::Finished),
        ];
        test.append(chat, &turn);
    }

    let NewestPart { page, context, .. } = test.log.newest_part(chat, 20).unwrap();

    assert_eq!(page.entries.len(), 20);
    let kinds: Vec<&str> = context.entries.iter().map(|it| it.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "chat_created",
            "agent_starting",
            "prompt_accepted",
            "turn_ended"
        ]
    );
}

#[test]
fn a_part_is_smaller_when_its_entries_are_large_but_never_empty() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let sizes = [600_000, 200_000, 200_000, 200_000, 600_000];
    let chunks = sizes.map(|size| text_chunk(&"x".repeat(size)));
    let entries = test.append(chat, &chunks);

    let newest = test.log.newest_part(chat, 50).unwrap();
    let before = entries[4].mark();
    let earlier = test.log.earlier_part(chat, before, 50, None).unwrap();

    assert_eq!(newest.page.entries, entries[4..]);
    assert_eq!(earlier.entries, entries[2..4]);
}

#[test]
fn a_part_reaches_back_to_a_question_that_is_still_open() {
    let test = TestLog::new();
    let chat = test.new_chat();
    test.append(chat, &[starting(), ready()]);
    let asked = test.append(chat, &[elicitation(&json!(1)), elicitation(&json!(2))]);
    let chunks: Vec<Event> = (0..50)
        .map(|number| text_chunk(&number.to_string()))
        .collect();
    test.append(chat, &chunks);

    let with_both = test.log.newest_part(chat, 10).unwrap();
    test.append(
        chat,
        &[from_client(
            &json!({ "jsonrpc": "2.0", "id": 1, "result": {} }),
        )],
    );
    let with_one = test.log.newest_part(chat, 10).unwrap();

    assert_eq!(with_both.page.entries[0], asked[0]);
    assert_eq!(with_one.page.entries[0], asked[1]);
    assert!(with_one.context.entries.contains(&asked[0]));
}

#[test]
fn reading_back_can_go_on_to_an_entry_that_is_further_away() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let chunks = vec![text_chunk(&"x".repeat(100_000)); 20];
    let entries = test.append(chat, &chunks);
    let read = |to: usize| {
        let (before, to) = (entries[19].mark(), entries[to].mark());
        test.log.earlier_part(chat, before, 3, Some(to)).unwrap()
    };

    assert_eq!(read(2).entries, entries[2..19]);
    assert_eq!(read(18).entries, entries[16..19]);
}

#[test]
fn there_is_nothing_before_the_first_entry() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let first = test.read_all(chat)[0].mark();

    let earlier = test.log.earlier_part(chat, first, 10, None).unwrap();

    let context = Context {
        entries: Vec::new(),
        has_earlier: false,
    };
    let nothing = Earlier {
        entries: Vec::new(),
        context,
    };
    assert_eq!(earlier, nothing);
}

#[test]
fn only_entries_that_are_still_part_of_the_chat_are_read() {
    let (atlas, orion) = (TestLog::new(), TestLog::new());
    let chat = atlas.new_chat();
    let shared = atlas.append(chat, &[text_chunk("one")])[0].mark();
    copy(&atlas, &orion, chat, Term::FIRST);
    let replaced = atlas.append(chat, &[text_chunk("two"), text_chunk("three")]);
    let second = Term(2);
    orion
        .log
        .take_over(chat, second, NOW, shared, &moved("/work/orion"))
        .unwrap();
    copy(&orion, &atlas, chat, second);
    let newest = Mark {
        position: Position(3),
        term: second,
    };

    let gone = atlas.log.earlier_part(chat, replaced[1].mark(), 5, None);
    let back_to_gone = atlas
        .log
        .earlier_part(chat, newest, 5, Some(replaced[0].mark()));
    let kept = atlas.log.earlier_part(chat, newest, 5, None).unwrap();

    assert!(matches!(gone, Err(Error::EntryNotFound(_))));
    assert!(matches!(back_to_gone, Err(Error::EntryNotFound(_))));
    assert_eq!(kept.entries, atlas.read_all(chat)[..2]);
    let newest_part = atlas.log.newest_part(chat, 1).unwrap();
    let read = atlas.log.read(chat, FollowFrom::Newest(1), 10).unwrap();
    assert_eq!(newest_part.page, read);
}
