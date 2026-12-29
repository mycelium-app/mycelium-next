//! What a chat's log says about the work of its agent.

use std::{collections::VecDeque, mem};

use runtime_protocol::{
    id::{AccountId, ChatId, Mark, Position, PromptId, Timestamp},
    log::{AcpSide, Entry, Event, TurnEnded},
};
use serde_json::Value;

use crate::{problem::Problem, server::Server};

const MOST_TURNS: usize = 50;

/// A turn that is over.
#[derive(Clone, Debug)]
pub struct EndedTurn {
    pub at: Timestamp,
    pub end: TurnEnded,
    position: Position,
    /// The messages that its agent took.
    prompts: Vec<PromptId>,
}

/// The end of a chat, as far as it was read.
#[derive(Default)]
pub struct Talk {
    read_to: Option<Position>,
    /// The end of the log when this server started to read it.
    expected: Option<Position>,
    is_expected_known: bool,
    message: Option<String>,
    answer: String,
    /// The messages that the agent took since the last turn ended.
    accepted: Vec<PromptId>,
    turns: VecDeque<EndedTurn>,
    account: Option<AccountId>,
    limits_changed: Option<Position>,
}

impl Talk {
    /// For a chat whose end is replaced: everything that counts still arrives.
    pub fn rewound() -> Self {
        Self {
            is_expected_known: true,
            ..Self::default()
        }
    }

    pub fn expect(&mut self, newest: Option<Mark>) {
        self.expected = newest.map(|mark| mark.position);
        self.is_expected_known = true;
    }

    /// Whether everything arrived that was there at the start.
    pub fn is_read(&self) -> bool {
        self.is_expected_known && self.read_to >= self.expected
    }

    /// The first turn that answered the message or ended after that time. A turn that
    /// ended at that very time does not count, because the message may have followed it.
    pub fn turn_for(&self, prompt: Option<PromptId>, since: Timestamp) -> Option<&EndedTurn> {
        self.turns.iter().find(|turn| {
            let answers_it = prompt.is_some_and(|prompt| turn.prompts.contains(&prompt));
            answers_it || turn.at > since
        })
    }

    pub fn last_turn(&self) -> Option<&TurnEnded> {
        self.turns.back().map(|turn| &turn.end)
    }

    /// The last message of the agent.
    pub fn answer(&self) -> &str {
        &self.answer
    }

    pub fn account(&self) -> Option<AccountId> {
        self.account
    }

    /// Where a person last chose what the chat may do.
    pub fn limits_changed(&self) -> Option<Position> {
        self.limits_changed
    }

    /// Whether a turn ended, or something else changed that others wait for.
    pub fn hear(&mut self, entries: &[Entry]) -> bool {
        let before = self.newest_change();
        for entry in entries {
            self.hear_entry(entry);
        }

        before != self.newest_change()
    }

    fn newest_change(&self) -> (Option<Position>, Option<Position>) {
        let turn = self.turns.back().map(|turn| turn.position);
        (turn, self.limits_changed)
    }

    fn hear_entry(&mut self, entry: &Entry) {
        self.read_to = Some(entry.position);
        match entry.read() {
            Ok(Some(Event::AcpMessage(message))) if message.from == AcpSide::Agent => {
                if let Ok(message) = message.message.read::<Value>() {
                    self.hear_agent(&message["params"]["update"]);
                }
            }
            Ok(Some(Event::LimitsChanged(_))) => self.limits_changed = Some(entry.position),
            Ok(Some(Event::AgentStarting(starting))) => self.account = starting.account,
            Ok(Some(Event::PromptAccepted(accepted))) => self.accepted.push(accepted.prompt),
            Ok(Some(Event::TurnEnded(end))) => {
                self.turns.push_back(EndedTurn {
                    at: entry.at,
                    end,
                    position: entry.position,
                    prompts: mem::take(&mut self.accepted),
                });
                if self.turns.len() > MOST_TURNS {
                    self.turns.pop_front();
                }
            }
            _ => {}
        }
    }

    fn hear_agent(&mut self, update: &Value) {
        let kind = update["sessionUpdate"].as_str();
        if !matches!(kind, Some("agent_message_chunk" | "agent_message")) {
            return;
        }

        let message = update["messageId"].as_str().map(str::to_owned);
        let is_whole = kind == Some("agent_message");
        if is_whole || message != self.message {
            self.answer.clear();
            self.message = message;
        }

        let content = &update["content"];
        let blocks = content
            .as_array()
            .map_or(std::slice::from_ref(content), Vec::as_slice);
        for block in blocks {
            self.answer
                .push_str(block["text"].as_str().unwrap_or_default());
        }
    }
}

impl Server {
    /// Looks at the end of a chat, once it was read.
    pub async fn read_talk<T>(
        &self,
        chat: ChatId,
        look: impl Fn(&Talk) -> T,
    ) -> Result<T, Problem> {
        self.follow(chat).await?;
        loop {
            let changed = self.wake.talks.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = self.state();
                let talk = state.talks.get(&chat).ok_or(Problem::Gone)?;
                if talk.is_read() {
                    return Ok(look(talk));
                }
            }

            changed.await;
        }
    }
}
