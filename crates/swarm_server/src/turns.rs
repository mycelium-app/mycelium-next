//! What happened in an agent's chat, worked out from its log.

use std::collections::BTreeSet;

use runtime_client::app::answer::LastAnswer;
use runtime_protocol::{
    command::RunningTurn,
    id::{Mark, Position, PromptId, Timestamp},
    log::{Entry, Event, TurnOutcome, WithdrawnBy},
};

/// From a prompt until the chat came to rest. An agent that goes on by itself
/// with another account is still in the same turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    /// Never empty. More than one if something was sent during the turn.
    pub prompts: Vec<PromptId>,
    pub started_at: Timestamp,
    pub ended_at: Timestamp,
    pub ending: Ending,
    /// The agent's last message.
    pub answer: String,
    pub tokens: Option<u64>,
}

impl Turn {
    /// The prompt it began with, which names the round.
    pub fn prompt(&self) -> PromptId {
        self.prompts[0]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    Finished,
    Stopped,
    /// The agent never had the prompt.
    Withdrawn,
    /// With the reason, for a person to read.
    Failed(String),
}

/// Reads the entries of one chat in order. It leaves out those that do not follow
/// on what it has read.
#[derive(Debug, Default)]
pub struct Reader {
    read_to: Option<Position>,
    awaited: Option<Position>,
    seen: BTreeSet<PromptId>,
    open: Option<Open>,
    /// The entry that says the agent started a turn by itself, until that turn is over.
    own_turn: Option<Mark>,
    ended: Vec<Turn>,
    newest: Option<Mark>,
}

#[derive(Debug)]
struct Open {
    prompts: Vec<PromptId>,
    started_at: Timestamp,
    end: Option<(Ending, Timestamp)>,
    /// Why the agent program went away, if it did.
    exit: Option<(String, Timestamp)>,
    answer: LastAnswer,
    tokens: Option<u64>,
}

impl Reader {
    /// Begins behind this entry, or with the first one.
    pub fn after(position: Option<Position>) -> Self {
        Self {
            read_to: position,
            ..Self::default()
        }
    }

    /// The log goes at least this far.
    pub fn expect(&mut self, newest: Option<Mark>) {
        self.awaited = newest.map(|mark| mark.position);
    }

    /// Whether it has read what the log had when it began.
    pub fn is_up_to_date(&self) -> bool {
        self.awaited <= self.read_to
    }

    pub fn read(&mut self, entry: &Entry) {
        let next = self.read_to.map_or(Position::FIRST, Position::next);
        if entry.position != next {
            return;
        }

        self.read_to = Some(next);
        self.newest = Some(entry.mark());
        let Ok(Some(event)) = entry.read() else {
            return;
        };

        match event {
            Event::PromptQueued(queued) => {
                self.seen.insert(queued.prompt);
            }
            Event::PromptWithdrawn(withdrawn) => {
                let ending = match withdrawn.by {
                    WithdrawnBy::Person => Ending::Withdrawn,
                    WithdrawnBy::Agent => Ending::Failed("The agent refused the message.".into()),
                };
                self.ended.push(Turn {
                    prompts: vec![withdrawn.prompt],
                    started_at: entry.at,
                    ended_at: entry.at,
                    ending,
                    answer: String::new(),
                    tokens: None,
                });
            }
            Event::PromptAccepted(accepted) => self.accept(accepted.prompt, entry.at),
            Event::TurnStarted(_) => self.own_turn = Some(entry.mark()),
            Event::AcpMessage(message) => {
                if let Some(open) = &mut self.open {
                    open.answer.hear(&message);
                }
            }
            Event::TurnEnded(ended) => {
                self.own_turn = None;
                if let Some(open) = &mut self.open {
                    open.end = Some((ending(ended.outcome), entry.at));
                    open.exit = None;
                    open.tokens = match (open.tokens, ended.tokens) {
                        (Some(before), Some(more)) => Some(before.saturating_add(more)),
                        (before, more) => before.or(more),
                    };
                }
            }
            Event::AgentExited(exited) => {
                self.own_turn = None;
                if let Some(open) = &mut self.open {
                    open.exit = Some((exited.detail, entry.at));
                }
            }
            _ => {}
        }
    }

    /// Whether the chat has this prompt, so that it need not be sent.
    pub fn has(&self, prompt: PromptId) -> bool {
        self.seen.contains(&prompt)
    }

    /// The turn the chat is in.
    pub fn running(&self) -> Option<RunningTurn> {
        let own = self.own_turn.map(RunningTurn::Own);
        own.or_else(|| {
            let prompt = self.open.as_ref()?.prompts.first()?;
            Some(RunningTurn::Prompt(*prompt))
        })
    }

    /// The turns that ended, and the last entry read. Only right while the chat
    /// is at rest.
    pub fn take(&mut self) -> Option<(Vec<Turn>, Mark)> {
        self.close();
        let newest = self.newest?;
        Some((std::mem::take(&mut self.ended), newest))
    }

    fn accept(&mut self, prompt: PromptId, at: Timestamp) {
        self.seen.insert(prompt);
        let is_new = match &mut self.open {
            Some(open) if open.prompts.contains(&prompt) => false,
            Some(open) if open.end.is_none() => {
                open.prompts.push(prompt);
                false
            }
            _ => true,
        };
        if is_new {
            self.close();
            self.open = Some(Open {
                prompts: vec![prompt],
                started_at: at,
                end: None,
                exit: None,
                answer: LastAnswer::default(),
                tokens: None,
            });
        }
    }

    fn close(&mut self) {
        let Some(mut open) = self.open.take() else {
            return;
        };

        let exit = open.exit.take();
        let end = open
            .end
            .take()
            .or_else(|| exit.map(|(detail, at)| (Ending::Failed(detail), at)));
        let Some((ending, ended_at)) = end else {
            self.open = Some(open);
            return;
        };

        self.ended.push(Turn {
            prompts: open.prompts,
            started_at: open.started_at,
            ended_at,
            ending,
            answer: open.answer.text().to_owned(),
            tokens: open.tokens,
        });
    }
}

fn ending(outcome: TurnOutcome) -> Ending {
    match outcome {
        TurnOutcome::Finished => Ending::Finished,
        TurnOutcome::Stopped => Ending::Stopped,
        TurnOutcome::CutShort { reason } => Ending::Failed(reason),
        TurnOutcome::OutOfUsage { .. } => {
            Ending::Failed("No account of its route has usage left.".into())
        }
        TurnOutcome::Failed { message } => Ending::Failed(message),
    }
}
