#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    command::{Context, Earlier, RunningTurn},
    id::{AppId, HarnessId, MachineId, Mark, Position, PromptId, Term, Timestamp},
    log::{
        AcpMessage, AcpSide, AgentExited, AgentStarting, AppNoted, ChatMoved, ChatNotShortened,
        Entry, Event, ExitCause, ImagesLeftOut, MoveReason, PromptAccepted, PromptQueued,
        PromptWithdrawn, SummaryWritten, TurnEnded, TurnOutcome, TurnStarted, WithdrawnBy,
    },
    raw::RawJson,
};
use serde_json::{Value, json};
use ui_chat::input::Input;
use ui_chat::transcript::{
    Answer, Ask, Call, Delivery, Detail, Item, Notice, ToolState, Transcript,
};

#[derive(Default)]
struct Log {
    transcript: Transcript,
    last: Option<Entry>,
    entries: Vec<Entry>,
}

impl Log {
    fn add(&mut self, event: impl Into<Event>) {
        let event = event.into();
        let last = self.transcript.newest().map_or(0, |mark| mark.position.0);
        let entry = Entry {
            position: Position(last + 1),
            term: Term::FIRST,
            at: Timestamp(0),
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        };
        self.last = Some(entry.clone());
        self.entries.push(entry.clone());
        self.transcript.apply(entry);
    }

    fn message(&mut self, from: AcpSide, message: Value) {
        let message = RawJson::of(&message).unwrap();
        self.add(AcpMessage { from, message });
    }

    fn update(&mut self, update: Value) {
        self.message(
            AcpSide::Agent,
            json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "s", "update": update } }),
        );
    }

    fn say(&mut self, id: &str, text: &str) {
        self.update(json!({ "sessionUpdate": "agent_message_chunk", "messageId": id, "content": { "type": "text", "text": text } }));
    }

    fn tool(&mut self, id: &str, title: &str, status: &str) {
        self.update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "title": title, "status": status }));
    }

    fn ask(&mut self) {
        self.message(
            AcpSide::Runtime,
            json!({ "jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {
                "sessionId": "s", "title": "Run the tests",
                "options": [{ "optionId": "yes", "name": "Allow", "kind": "allow_once" }]
            } }),
        );
    }

    fn start(&mut self, harness: &str) {
        self.add(AgentStarting {
            machine: None,
            account: None,
            moved: None,
            harness: HarnessId::new(harness),
            model: None,
            folder: "/work".to_owned(),
            sandboxed: false,
        });
    }

    fn accept(&mut self, prompt: PromptId) {
        self.add(PromptAccepted {
            prompt,
            message_id: "u1".to_owned(),
        });
    }

    fn queue(&mut self, prompt: PromptId, text: &str) {
        let content = RawJson::of(&json!([{ "type": "text", "text": text }])).unwrap();
        self.add(PromptQueued { prompt, content });
    }

    fn answer_yes(&mut self) {
        self.message(
            AcpSide::Client,
            json!({ "jsonrpc": "2.0", "id": 7, "result": yes() }),
        );
    }

    fn question(&self) -> (Mark, Answer) {
        let mut items = self.transcript.items().iter();
        let question = items.find_map(|item| match item {
            Item::Question(question) => Some((question.request, question.answer.clone())),
            _ => None,
        });
        question.unwrap()
    }
}

fn yes() -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": "yes" } })
}

#[test]
fn streamed_text_grows_one_answer_and_reports_only_that_item() {
    let mut log = Log::default();
    log.say("m1", "Hello");
    log.transcript.take_changed();

    log.say("m1", ", world");

    assert_eq!(
        log.transcript.items(),
        [Item::Answer("Hello, world".into())]
    );
    assert_eq!(log.transcript.take_changed(), [0].into());
}

#[test]
fn a_sent_prompt_shows_at_once_and_moves_into_the_chat_when_the_agent_has_it() {
    let mut log = Log::default();
    let prompt = PromptId::generate();

    log.transcript.send(prompt, "Hello".into());
    assert_eq!(log.transcript.waiting()[0].delivery, Delivery::Sending);
    log.queue(prompt, "Hello");
    assert_eq!(log.transcript.waiting()[0].delivery, Delivery::Queued);
    log.accept(prompt);
    log.accept(prompt);

    assert!(log.transcript.waiting().is_empty());
    assert_eq!(log.transcript.items(), [Item::Prompt("Hello".into())]);
}

#[test]
fn a_refused_prompt_keeps_its_text_and_can_be_sent_again() {
    let mut transcript = Transcript::default();
    let prompt = PromptId::generate();
    transcript.send(prompt, "Hello".into());

    transcript.refuse(prompt, "Runtime is not running".into());
    let refused = transcript.waiting()[0].clone();
    assert_eq!(
        refused.delivery,
        Delivery::Refused("Runtime is not running".into())
    );
    transcript.send(prompt, refused.message);

    assert_eq!(transcript.waiting().len(), 1);
    assert_eq!(transcript.waiting()[0].delivery, Delivery::Sending);
}

#[test]
fn a_turn_that_the_agent_started_by_itself_can_be_stopped_until_it_is_over() {
    let mut log = Log::default();
    log.start("claude");
    log.add(TurnStarted {});
    let started = RunningTurn::Own(log.last.as_ref().unwrap().mark());
    assert_eq!(log.transcript.running(), Some(started));

    log.add(TurnEnded {
        outcome: TurnOutcome::Finished,
        tokens: None,
    });
    assert_eq!(log.transcript.running(), None);

    log.add(TurnStarted {});
    log.start("claude");
    assert_eq!(log.transcript.running(), None);
}

#[test]
fn a_withdrawn_prompt_disappears() {
    let mut log = Log::default();
    let prompt = PromptId::generate();
    log.queue(prompt, "Hello");

    log.add(PromptWithdrawn {
        prompt,
        by: WithdrawnBy::Person,
    });

    assert!(log.transcript.waiting().is_empty());
    assert!(log.transcript.items().is_empty());
}

#[test]
fn a_prompt_the_agent_turned_away_stays_in_the_chat() {
    let mut log = Log::default();
    let prompt = PromptId::generate();
    log.queue(prompt, "Hello");
    let message = "The request was too large";
    let outcome = TurnOutcome::Failed {
        message: message.into(),
    };

    log.add(PromptWithdrawn {
        prompt,
        by: WithdrawnBy::Agent,
    });
    log.add(TurnEnded {
        outcome,
        tokens: None,
    });

    let failed = Item::Notice(Notice::Failed {
        message: message.into(),
    });
    let turned_away = Item::TurnedAway("Hello".into());
    assert_eq!(log.transcript.items(), [turned_away, failed.clone()]);

    log.queue(PromptId::generate(), "Hello again");
    let settled = Item::Prompt("Hello".into());
    assert_eq!(log.transcript.items(), [settled, failed]);
}

#[test]
fn a_cancelled_question_is_closed() {
    let mut log = Log::default();
    log.ask();

    log.message(
        AcpSide::Runtime,
        json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 7 } }),
    );

    let Item::Question(question) = &log.transcript.items()[0] else {
        panic!("not a question");
    };
    assert_eq!(question.answer, Answer::Closed);
}

#[test]
fn a_moved_chat_leaves_the_sign_in_of_its_old_machine_behind() {
    let mut log = Log::default();
    log.start("claude");
    log.add(AgentExited {
        cause: ExitCause::SignedOut,
        detail: "Authentication required".into(),
    });
    assert!(log.transcript.agent_unusable());

    log.add(ChatMoved {
        machine: MachineId::new("a-public-key"),
        folder: "/work".into(),
        missing_files: Vec::new(),
    });

    assert!(!log.transcript.agent_unusable());
}

#[test]
fn a_chat_says_which_images_the_next_agent_does_not_get() {
    let mut log = Log::default();
    log.add(ImagesLeftOut { count: 2 });
    let notice = Item::Notice(Notice::ImagesLeftOut(2));
    assert_eq!(log.transcript.items(), [notice]);
}

#[test]
fn only_a_question_from_runtime_is_for_a_person() {
    let request = json!({ "jsonrpc": "2.0", "id": "1", "method": "session/request_permission", "params": {
        "sessionId": "s", "title": "Run the tests",
        "options": [{ "optionId": "yes", "name": "Allow", "kind": "allow_once" }]
    } });
    let mut log = Log::default();

    log.message(AcpSide::Agent, request.clone());
    assert!(log.transcript.items().is_empty());

    log.message(AcpSide::Runtime, request);
    assert!(matches!(log.transcript.items(), [Item::Question(_)]));
}

#[test]
fn an_entry_that_arrives_twice_shows_once() {
    let mut log = Log::default();
    log.say("m1", "Hello");
    let again = log.last.clone().unwrap();

    log.transcript.apply(again);

    assert_eq!(log.transcript.items(), [Item::Answer("Hello".into())]);
}

#[test]
fn an_answered_question_names_the_choice() {
    let mut log = Log::default();
    log.ask();

    log.answer_yes();

    let (request, answer) = log.question();
    assert_eq!(request.position, Position(1));
    assert_eq!(answer, Answer::Given("Allow".into()));
}

#[test]
fn an_answer_the_log_has_is_not_opened_again() {
    let mut log = Log::default();
    log.ask();
    let (request, _) = log.question();
    log.answer_yes();

    let open = log.transcript.set_answer(request, None);

    assert!(!open);
    assert_eq!(log.question().1, Answer::Given("Allow".into()));
}

#[test]
fn an_answer_that_came_too_late_for_the_agent_is_not_shown_as_given() {
    let mut log = Log::default();
    log.ask();
    let (request, _) = log.question();
    let result = RawJson::of(&yes()).unwrap();
    assert!(log.transcript.set_answer(request, Some(&result)));

    log.add(AgentExited {
        cause: ExitCause::Crashed,
        detail: "exit code 1".into(),
    });

    assert_eq!(log.question().1, Answer::Closed);
}

#[test]
fn a_question_shows_the_command_it_is_about() {
    let mut log = Log::default();
    log.message(
        AcpSide::Runtime,
        json!({ "jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {
            "sessionId": "s", "title": "Run a command",
            "subject": { "type": "command", "command": "rm -r build", "cwd": "/work" },
            "options": [{ "optionId": "yes", "name": "Allow", "kind": "allow_once" }]
        } }),
    );

    let Item::Question(question) = &log.transcript.items()[0] else {
        panic!("not a question");
    };
    assert_eq!(
        question.subject,
        [
            Detail::Text("rm -r build".into()),
            Detail::Text("In /work".into())
        ]
    );
}

#[test]
fn a_question_about_a_tool_has_its_title_and_what_it_gets() {
    let mut log = Log::default();
    log.message(
        AcpSide::Runtime,
        json!({ "jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {
            "sessionId": "s", "title": "Create an event with Calendar?",
            "subject": { "type": "tool_call", "toolCall": {
                "toolCallId": "a", "title": "create_event of Calendar\u{202e}",
                "rawInput": { "start_time": "08:00" }
            } },
            "options": [{ "optionId": "yes", "name": "Allow", "kind": "allow_once" }]
        } }),
    );

    let Item::Question(question) = &log.transcript.items()[0] else {
        panic!("not a question");
    };
    let input = Input {
        fields: vec![("Start time".into(), "08:00".into())],
        raw: r#"{"start_time":"08:00"}"#.into(),
    };
    assert_eq!(
        question.call,
        Some(Call {
            title: Some("create_event of Calendar\\u202e".into()),
            input: Some(input),
        })
    );
    assert!(question.subject.is_empty());
}

#[test]
fn a_filled_in_form_shows_what_was_given() {
    let mut log = Log::default();
    log.message(
        AcpSide::Agent,
        json!({ "jsonrpc": "2.0", "id": 8, "method": "elicitation/create", "params": {
            "mode": "form", "sessionId": "s", "message": "Where should it run?",
            "requestedSchema": { "type": "object", "properties": { "region": { "type": "string" } } }
        } }),
    );

    log.message(
        AcpSide::Client,
        json!({ "jsonrpc": "2.0", "id": 8, "result": { "action": "accept", "content": { "region": "London" } } }),
    );

    let Item::Question(question) = &log.transcript.items()[0] else {
        panic!("not a question");
    };
    assert_eq!(question.title, "Where should it run?");
    assert_eq!(question.answer, Answer::Given("London".into()));
}

#[test]
fn a_question_that_cannot_be_read_is_still_shown() {
    for (params, title) in [
        (
            json!({ "mode": "form", "sessionId": "s", "message": "Which bird?", "requestedSchema": 3 }),
            "Which bird?",
        ),
        (json!({}), "The agent has a question"),
    ] {
        let mut log = Log::default();
        let request =
            json!({ "jsonrpc": "2.0", "id": 8, "method": "elicitation/create", "params": params });
        log.message(AcpSide::Agent, request);

        let [Item::Question(question)] = log.transcript.items() else {
            panic!("not a question");
        };
        assert_eq!(question.title, title);
        assert_eq!(question.ask, Ask::Unknown);
        assert_eq!(question.answer, Answer::Open);
    }
}

#[test]
fn a_question_can_still_be_answered_after_its_turn() {
    let mut log = Log::default();
    log.ask();

    log.add(TurnEnded {
        outcome: TurnOutcome::Stopped,
        tokens: None,
    });

    let (request, answer) = log.question();
    assert_eq!(answer, Answer::Open);
    assert_eq!(log.transcript.items()[1], Item::Notice(Notice::Stopped));
    let result = RawJson::of(&yes()).unwrap();
    assert!(log.transcript.set_answer(request, Some(&result)));
    log.answer_yes();
    assert_eq!(log.question().1, Answer::Given("Allow".into()));
}

#[test]
fn a_tool_call_without_a_result_is_unknown_once_the_agent_is_gone() {
    let mut log = Log::default();
    log.start("claude");
    log.update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "title": "Delete a file", "status": "in_progress" }));
    log.update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t2", "title": "Read a file", "status": "completed" }));

    log.add(AgentExited {
        cause: ExitCause::Crashed,
        detail: "exit code 1".into(),
    });

    let states: Vec<_> = log
        .transcript
        .items()
        .iter()
        .filter_map(|item| match item {
            Item::Tool(tool) => Some(tool.state),
            _ => None,
        })
        .collect();
    assert_eq!(states, [ToolState::Unknown, ToolState::Done]);
}

#[test]
fn a_crash_that_ends_the_turn_is_told_once() {
    let mut log = Log::default();
    log.start("claude");
    let detail = "Exited with code 3".to_owned();

    log.add(TurnEnded {
        outcome: TurnOutcome::Failed {
            message: detail.clone(),
        },
        tokens: None,
    });
    log.add(AgentExited {
        cause: ExitCause::Crashed,
        detail: detail.clone(),
    });

    let gone = Notice::AgentGone {
        cause: ExitCause::Crashed,
        detail,
    };
    assert_eq!(log.transcript.items(), [Item::Notice(gone)]);
}

#[test]
fn another_agent_reusing_a_message_id_starts_a_new_answer() {
    let mut log = Log::default();
    log.start("claude");
    log.say("m1", "First");

    log.start("codex");
    log.say("m1", "Second");

    assert_eq!(
        log.transcript.items(),
        [
            Item::Answer("First".into()),
            Item::Notice(Notice::AgentChanged(HarnessId::new("codex"))),
            Item::Answer("Second".into()),
        ]
    );
}

#[test]
fn an_entry_from_a_newer_version_shows_nothing() {
    let mut transcript = Transcript::default();

    transcript.apply(Entry {
        position: Position(1),
        term: Term::FIRST,
        at: Timestamp(0),
        kind: "invented_later".into(),
        data: RawJson::of(&json!({})).unwrap(),
    });

    assert!(transcript.items().is_empty());
}

#[test]
fn a_rewind_drops_later_entries_and_keeps_every_prompt_they_held() {
    let mut log = Log::default();
    let accepted = PromptId::generate();
    let queued = PromptId::generate();
    let taken_back = PromptId::generate();
    let refused = PromptId::generate();
    let unconfirmed = PromptId::generate();
    log.say("m1", "Kept");
    log.say("m1", " and dropped");
    log.queue(accepted, "Accepted by an old owner");
    log.accept(accepted);
    log.queue(queued, "Queued by an old owner");
    log.queue(taken_back, "Not this one");
    log.transcript.set_withdrawn(taken_back, true);
    log.queue(refused, "Refused by the agent");
    log.add(PromptWithdrawn {
        prompt: refused,
        by: WithdrawnBy::Agent,
    });
    log.transcript.send(unconfirmed, "Still sending".into());

    log.transcript.rewind(Some(Position(1)));
    log.say("m1", ", then replaced");

    assert_eq!(
        log.transcript.items(),
        [Item::Answer("Kept, then replaced".into())]
    );
    let waiting = log.transcript.waiting().iter();
    let waiting: Vec<_> = waiting
        .map(|prompt| (prompt.id, prompt.delivery == Delivery::Sending))
        .collect();
    assert_eq!(
        waiting,
        [
            (accepted, false),
            (queued, false),
            (refused, false),
            (unconfirmed, true)
        ]
    );
}

#[test]
fn a_shortened_chat_says_so_and_one_that_could_not_be_says_why() {
    let mut log = Log::default();
    for reason in [
        Some(MoveReason::UsageLimit),
        None,
        Some(MoveReason::Compaction),
    ] {
        let text = "We counted herons".to_owned();
        log.add(SummaryWritten { text, reason });
    }

    let reason = "the agent answered without a summary".to_owned();
    log.add(ChatNotShortened {
        detail: reason.clone(),
    });

    assert_eq!(
        log.transcript.items(),
        [
            Item::Shortened("We counted herons".to_owned()),
            Item::NotShortened { reason },
        ]
    );
}

#[test]
fn a_note_of_an_app_shows_as_the_plain_text_it_is() {
    let mut log = Log::default();

    log.add(AppNoted {
        app: AppId::new("memory"),
        text: "Remembered **the release day**".to_owned(),
    });

    let note = Notice::FromApp("Remembered **the release day**".to_owned());
    assert_eq!(log.transcript.items(), [Item::Notice(note)]);
}

#[test]
fn a_turn_has_all_that_followed_its_prompts_until_the_next_one() {
    let mut log = Log::default();
    let [first, during, second, unknown] = [(); 4].map(|()| PromptId::generate());
    log.queue(first, "Count the herons");
    log.accept(first);
    log.say("m1", "Counting");
    log.queue(during, "And the geese");
    log.accept(during);
    log.say("m2", "Both");
    log.add(TurnEnded {
        outcome: TurnOutcome::Finished,
        tokens: None,
    });
    log.queue(second, "Thanks");
    log.accept(second);
    log.say("m3", "You are welcome");

    assert_eq!(log.transcript.turn(first), Some(0..4));
    assert_eq!(log.transcript.turn(during), Some(0..4));
    assert_eq!(log.transcript.turn(second), Some(4..6));
    assert_eq!(log.transcript.turn(unknown), None);
}

impl Log {
    fn entry(&self) -> Mark {
        self.last.as_ref().unwrap().mark()
    }
}

#[test]
fn an_agents_message_begins_with_its_first_text() {
    let mut log = Log::default();
    log.say("m1", "");
    let empty = log.entry();
    log.say("m1", "Herons");
    let first = log.entry();
    log.say("m1", " and geese");
    let second = log.entry();

    assert_eq!(log.transcript.row_of(first), Some(0));
    assert_eq!(log.transcript.row_of(empty), None);
    assert_eq!(log.transcript.row_of(second), None);
}

#[test]
fn messages_whose_chunks_alternate_each_keep_their_row() {
    let mut log = Log::default();
    log.say("m1", "One");
    let one = log.entry();
    log.say("m2", "Two");
    let two = log.entry();
    log.say("m1", " more");
    log.say("m2", " more");

    assert_eq!(log.transcript.row_of(one), Some(0));
    assert_eq!(log.transcript.row_of(two), Some(1));
}

#[test]
fn a_persons_message_is_found_while_it_waits_and_after_the_agent_has_it() {
    let mut log = Log::default();
    log.say("m1", "Ready");
    let prompt = PromptId::generate();
    log.queue(prompt, "Count the herons");
    let queued = log.entry();
    assert_eq!(log.transcript.row_of(queued), Some(1));

    log.say("m1", " now");
    log.say("m2", "Waiting");
    assert_eq!(log.transcript.row_of(queued), Some(2));
    log.accept(prompt);

    assert_eq!(log.transcript.row_of(queued), Some(2));
}

#[test]
fn messages_are_still_found_after_a_rewind() {
    let mut log = Log::default();
    log.say("m1", "Kept");
    let kept = log.entry();
    let to = kept.position;
    log.say("m2", "Dropped");
    let dropped = log.entry();

    log.transcript.rewind(Some(to));

    assert_eq!(log.transcript.row_of(kept), Some(0));
    assert_eq!(log.transcript.row_of(dropped), None);
}

/// The entries of this chat from `first` on, and what a node sends before them.
fn cut(entries: &[Entry], first: usize) -> (Context, Vec<Entry>) {
    let (before, part) = entries.split_at(first);
    let context = Context {
        entries: before.to_vec(),
        has_earlier: first > 0,
    };
    (context, part.to_vec())
}

/// A chat with messages, steps, a question, a turn that goes on and a prompt that waits.
fn eventful() -> (Log, Vec<Entry>, [PromptId; 3]) {
    let mut log = Log::default();
    let prompts = [(); 3].map(|()| PromptId::generate());
    log.start("claude");
    log.queue(prompts[0], "Count the herons");
    log.accept(prompts[0]);
    log.say("m1", "I count");
    log.say("m1", " them");
    log.tool("t1", "Read herons.txt", "in_progress");
    log.say("m1", " now");
    log.tool("t1", "Read herons.txt", "completed");
    log.ask();
    log.answer_yes();
    log.add(TurnEnded {
        outcome: TurnOutcome::Finished,
        tokens: None,
    });
    log.queue(prompts[1], "And the geese");
    log.accept(prompts[1]);
    log.tool("t2", "Read geese.txt", "in_progress");
    log.say("m2", "Two");
    log.queue(prompts[2], "And the swans");
    log.say("m2", " geese");
    let entries = log.entries.clone();
    (log, entries, prompts)
}

#[test]
fn a_chat_is_the_same_wherever_it_was_cut_once_the_older_part_is_there() {
    let (whole, entries, prompts) = eventful();
    for first in 1..entries.len() {
        let (context, part) = cut(&entries, first);
        let mut transcript = Transcript::default();
        transcript.begin(context);
        for entry in part {
            transcript.apply(entry);
        }

        transcript.take_changed();
        let origins = transcript.origins().iter().copied();
        let shown: Vec<_> = origins.zip(transcript.items().to_vec()).collect();
        let (context, entries) = cut(&entries[..first], 0);
        transcript.prepend(Earlier { entries, context });

        assert_eq!(transcript.items(), whole.transcript.items(), "from {first}");
        assert_eq!(transcript.waiting(), whole.transcript.waiting());
        for prompt in prompts {
            assert_eq!(transcript.turn(prompt), whole.transcript.turn(prompt));
            assert!(!transcript.lacks_turn(prompt));
        }

        let changed = transcript.take_changed();
        for (index, origin) in transcript.origins().iter().enumerate() {
            let same = (*origin, transcript.items()[index].clone());
            assert_eq!(
                changed.contains(&index),
                !shown.contains(&same),
                "from {first}"
            );
        }
    }
}

#[test]
fn what_began_before_the_newest_part_and_goes_on_in_it_is_whole() {
    let (_, entries, _) = eventful();
    let (context, part) = cut(&entries, 6);
    let mut transcript = Transcript::default();
    transcript.begin(context);
    for entry in part {
        transcript.apply(entry);
    }

    assert_eq!(
        transcript.items()[0],
        Item::Answer("I count them now".into())
    );
    assert_eq!(transcript.row_of(entries[3].mark()), Some(0));
    let Item::Tool(tool) = &transcript.items()[1] else {
        panic!("not a tool: {:?}", transcript.items()[1]);
    };
    assert_eq!(tool.title, "Read herons.txt");
    assert_eq!(tool.state, ToolState::Done);
}

#[test]
fn a_context_shows_nothing_but_the_prompts_that_wait() {
    let (whole, entries, prompts) = eventful();
    let (context, _) = cut(&entries, entries.len());
    let mut transcript = Transcript::default();
    transcript.begin(context);

    assert!(transcript.items().is_empty());
    assert_eq!(transcript.waiting(), whole.transcript.waiting());
    let next = transcript.next_queued().unwrap();
    assert_eq!(next.0, prompts[2]);
}

#[test]
fn a_turn_that_began_before_the_newest_part_is_lacking_until_it_is_whole() {
    let (_, entries, prompts) = eventful();
    let (context, part) = cut(&entries, 6);
    let mut transcript = Transcript::default();
    transcript.begin(context);
    for entry in part {
        transcript.apply(entry);
    }

    assert!(transcript.lacks_turn(prompts[0]));
    assert!(!transcript.lacks_turn(prompts[1]));
    assert!(!transcript.lacks_turn(prompts[2]));
    assert!(transcript.lacks_turn(PromptId::generate()));
}

#[test]
fn an_answer_given_here_stays_when_an_older_part_comes() {
    let mut log = Log::default();
    log.say("m1", "May I?");
    log.ask();
    let (context, part) = cut(&log.entries, 1);
    let mut transcript = Transcript::default();
    transcript.begin(context);
    for entry in part {
        transcript.apply(entry);
    }

    let (request, _) = log.question();
    let result = RawJson::of(&yes()).unwrap();
    transcript.set_answer(request, Some(&result));
    let given = transcript.items()[0].clone();
    let (context, entries) = cut(&log.entries[..1], 0);
    transcript.prepend(Earlier { entries, context });

    assert_eq!(transcript.items()[1], given);
}

#[test]
fn a_rewind_to_before_the_newest_part_keeps_the_prompts_that_wait() {
    let (_, entries, _) = eventful();
    let (context, part) = cut(&entries, 15);
    let mut transcript = Transcript::default();
    transcript.begin(context);
    for entry in part {
        transcript.apply(entry);
    }

    transcript.rewind(Some(Position(3)));

    assert!(transcript.items().is_empty());
    assert_eq!(transcript.newest(), None);
    let waiting = transcript.waiting().iter();
    let texts: Vec<_> = waiting.map(|prompt| prompt.message.text.as_str()).collect();
    assert!(texts.contains(&"And the swans"), "{texts:?}");
}
