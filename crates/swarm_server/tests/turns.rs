#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    command::RunningTurn,
    id::{Mark, Position, PromptId, Term, Timestamp},
    log::{
        AcpMessage, AcpSide, AgentExited, Entry, Event, ExitCause, PromptAccepted, PromptQueued,
        PromptWithdrawn, TurnEnded, TurnOutcome, TurnStarted, WithdrawnBy,
    },
    raw::RawJson,
};
use swarm_server::turns::{Ending, Reader, Turn};

struct Chat {
    reader: Reader,
    position: u64,
}

impl Chat {
    fn new() -> Self {
        Self {
            reader: Reader::default(),
            position: 0,
        }
    }

    fn log(&mut self, event: impl Into<Event>) {
        let event = event.into();
        self.position += 1;
        self.reader.read(&Entry {
            position: Position(self.position),
            term: Term::FIRST,
            at: Timestamp(self.position * 1000),
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        });
    }

    fn queue(&mut self, prompt: PromptId) {
        let content = RawJson::parse("[]".into()).unwrap();
        self.log(PromptQueued { prompt, content });
    }

    fn accept(&mut self, prompt: PromptId) {
        self.log(PromptAccepted {
            prompt,
            message_id: "m".into(),
        });
    }

    fn say(&mut self, message: &str, text: &str) {
        let text = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message,
                    "content": { "type": "text", "text": text },
                },
            },
        });
        self.log(AcpMessage {
            from: AcpSide::Agent,
            message: RawJson::of(&text).unwrap(),
        });
    }

    fn end(&mut self, outcome: TurnOutcome, tokens: Option<u64>) {
        self.log(TurnEnded { outcome, tokens });
    }

    fn take(&mut self) -> Vec<Turn> {
        self.reader
            .take()
            .map(|(turns, _)| turns)
            .unwrap_or_default()
    }
}

#[test]
fn a_turn_has_its_last_message_and_its_tokens() {
    let mut chat = Chat::new();
    let prompt = PromptId::generate();
    chat.queue(prompt);
    assert!(chat.reader.has(prompt));
    chat.accept(prompt);
    chat.say("one", "I look at the disks.");
    chat.say("two", "Freed ");
    chat.say("two", "4 GB.");
    assert!(chat.take().is_empty());

    chat.end(TurnOutcome::Finished, Some(50));
    let turns = chat.take();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].prompt(), prompt);
    assert_eq!(turns[0].answer, "Freed 4 GB.");
    assert_eq!(turns[0].ending, Ending::Finished);
    assert_eq!(turns[0].tokens, Some(50));
    assert!(chat.take().is_empty());
}

#[test]
fn a_turn_that_the_agent_started_by_itself_is_the_one_to_stop_until_it_is_over() {
    let mut chat = Chat::new();
    let prompt = PromptId::generate();
    chat.accept(prompt);
    chat.end(TurnOutcome::Finished, None);
    chat.log(TurnStarted {});
    let started = Mark {
        term: Term::FIRST,
        position: Position(chat.position),
    };
    assert_eq!(chat.reader.running(), Some(RunningTurn::Own(started)));

    chat.end(TurnOutcome::Finished, None);
    assert_eq!(chat.reader.running(), Some(RunningTurn::Prompt(prompt)));
}

#[test]
fn an_agent_that_goes_on_with_another_account_is_in_the_same_turn() {
    let mut chat = Chat::new();
    let prompt = PromptId::generate();
    chat.accept(prompt);
    chat.end(TurnOutcome::OutOfUsage { resets_at: None }, Some(20));
    chat.accept(prompt);
    chat.say("one", "Done.");
    chat.end(TurnOutcome::Finished, Some(30));

    let turns = chat.take();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].ending, Ending::Finished);
    assert_eq!(turns[0].tokens, Some(50));
}

#[test]
fn a_message_sent_during_a_turn_is_part_of_it_and_one_after_it_is_not() {
    let mut chat = Chat::new();
    let [first, during, later] = std::array::from_fn(|_| PromptId::generate());
    chat.accept(first);
    chat.accept(during);
    chat.end(TurnOutcome::Finished, None);
    chat.accept(later);
    chat.end(TurnOutcome::Stopped, None);

    let turns = chat.take();
    let prompts: Vec<_> = turns.iter().map(|turn| turn.prompts.clone()).collect();
    assert_eq!(prompts, [vec![first, during], vec![later]]);
    assert_eq!(turns[1].ending, Ending::Stopped);
}

#[test]
fn an_agent_that_went_away_ends_its_turn_with_the_reason() {
    let mut chat = Chat::new();
    chat.accept(PromptId::generate());
    chat.log(AgentExited {
        cause: ExitCause::Crashed,
        detail: "The agent stopped unexpectedly.".into(),
    });
    let turns = chat.take();
    let reason = "The agent stopped unexpectedly.".to_owned();
    assert_eq!(turns[0].ending, Ending::Failed(reason));
}

#[test]
fn a_prompt_that_was_taken_back_never_ran() {
    let mut chat = Chat::new();
    let prompt = PromptId::generate();
    chat.queue(prompt);
    chat.log(PromptWithdrawn {
        prompt,
        by: WithdrawnBy::Person,
    });
    let turns = chat.take();
    assert_eq!(turns[0].ending, Ending::Withdrawn);
}

#[test]
fn entries_that_do_not_follow_on_are_left_out() {
    let mut chat = Chat::new();
    let (known, other) = (PromptId::generate(), PromptId::generate());
    chat.reader = Reader::after(Some(Position(1)));
    chat.reader.expect(Some(Mark {
        position: Position(3),
        term: Term::FIRST,
    }));
    chat.accept(other);
    assert!(!chat.reader.has(other));
    chat.accept(known);
    assert!(chat.reader.has(known));
    assert!(!chat.reader.is_up_to_date());

    chat.end(TurnOutcome::Finished, None);
    assert!(chat.reader.is_up_to_date());
    chat.position = 1;
    chat.accept(other);
    assert!(!chat.reader.has(other));
    assert_eq!(chat.take().len(), 1);
}
