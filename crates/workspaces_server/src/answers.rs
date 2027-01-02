//! What a chat's log says about the work of its agent.

use std::{collections::VecDeque, mem, sync::Arc};

use runtime_client::app::answer::LastAnswer;
use runtime_protocol::{
    command::{Command, Context, FollowFrom, Reply},
    id::{AccountId, ChatId, Mark, Position, PromptId, Timestamp},
    log::{Entry, Event, TurnEnded},
};

use crate::{
    problem::Problem,
    server::{Server, State},
};

const MOST_TURNS: usize = 50;
/// How much of a chat is read, apart from what still counts of the rest.
const NEWEST_ENTRIES: u32 = 2_000;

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
    /// Tells it from another one for the same chat, as after this machine left its network.
    identity: Arc<()>,
    /// Whether everything before `held` was heard, so that nothing has to be held any more.
    has_begun: bool,
    /// Entries without a gap, up to the newest, that wait for those before them.
    held: Vec<Entry>,
    read_to: Option<Position>,
    /// The end of the log when this server started to read it.
    expected: Option<Position>,
    is_expected_known: bool,
    answer: LastAnswer,
    /// The messages that the agent took since the last turn ended.
    accepted: Vec<PromptId>,
    turns: VecDeque<EndedTurn>,
    account: Option<AccountId>,
    limits_changed: Option<Position>,
}

impl Talk {
    /// For a chat whose entries after `to` are replaced. The new ones still arrive.
    pub fn rewind(&mut self, to: Option<Position>) {
        if self.has_begun {
            *self = Self {
                has_begun: true,
                is_expected_known: true,
                ..Self::default()
            };
            return;
        }

        self.held.retain(|entry| Some(entry.position) <= to);
        self.expected = match self.is_expected_known {
            true => self.expected.min(to),
            false => to,
        };
        self.is_expected_known = true;
    }

    /// Hears what came before the entries that are held, and then those. Returns the same
    /// as `hear`.
    fn begin(&mut self, mut earlier: Vec<Entry>) -> bool {
        self.has_begun = true;
        earlier.append(&mut self.held);
        self.hear(earlier)
    }

    /// Where to read on backwards, unless `gone` says that this entry was replaced.
    fn first_held(&self, gone: Option<Mark>) -> Option<Mark> {
        let first = self.held.first().map(Entry::mark);
        first.filter(|first| Some(*first) != gone)
    }

    /// As `first_held`, and fails if this is another talk than the one that is being read.
    fn first_held_of(
        &self,
        identity: &Arc<()>,
        gone: Option<Mark>,
    ) -> Option<Result<Mark, Problem>> {
        if !Arc::ptr_eq(&self.identity, identity) {
            return Some(Err(Problem::Gone));
        }

        self.first_held(gone).map(Ok)
    }

    /// Returns whether the entries still fit, which they do not once `before` was replaced.
    fn hold_earlier(&mut self, before: Mark, mut earlier: Vec<Entry>) -> bool {
        let fits = self.first_held(None) == Some(before);
        if fits {
            earlier.append(&mut self.held);
            self.held = earlier;
        }

        fits
    }

    /// How many entries to read before those that are held. Those that were added since the
    /// reading began do not count.
    fn missing(&self) -> u32 {
        let was_there = |entry: &&Entry| Some(entry.position) <= self.expected;
        let held = self.held.iter().filter(was_there).count();
        NEWEST_ENTRIES.saturating_sub(u32::try_from(held).unwrap_or(u32::MAX))
    }

    /// Does nothing once the chat was rewound, because `newest` may be from before that.
    fn expect(&mut self, newest: Option<Mark>) {
        if !self.is_expected_known {
            self.expected = newest.map(|mark| mark.position);
            self.is_expected_known = true;
        }
    }

    /// Whether everything arrived that was there at the start.
    pub fn is_read(&self) -> bool {
        self.has_begun && self.is_expected_known && self.read_to >= self.expected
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
        self.answer.text()
    }

    pub fn account(&self) -> Option<AccountId> {
        self.account
    }

    /// Where a person last chose what the chat may do.
    pub fn limits_changed(&self) -> Option<Position> {
        self.limits_changed
    }

    /// Whether a turn ended, or something else changed that others wait for.
    pub fn hear(&mut self, mut entries: Vec<Entry>) -> bool {
        if !self.has_begun {
            self.held.append(&mut entries);
            return false;
        }

        let before = self.newest_change();
        for entry in &entries {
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
            Ok(Some(Event::AcpMessage(message))) => self.answer.hear(&message),
            Ok(Some(Event::LimitsChanged(_))) => self.limits_changed = Some(entry.position),
            Ok(Some(Event::AgentStarting(starting))) => self.account = starting.account,
            Ok(Some(Event::PromptAccepted(accepted))) => self.accepted.push(accepted.prompt),
            Ok(Some(Event::TurnEnded(end))) => {
                self.answer.end_turn();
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
}

impl Server {
    /// Looks at the end of a chat, once it was read.
    pub async fn read_talk<T>(
        &self,
        chat: ChatId,
        look: impl Fn(&Talk) -> T,
    ) -> Result<T, Problem> {
        self.follow(chat).await?;
        self.wait_for(chat, |talk| talk.is_read().then(|| look(talk)))
            .await
    }

    async fn wait_for<T>(
        &self,
        chat: ChatId,
        look: impl Fn(&Talk) -> Option<T>,
    ) -> Result<T, Problem> {
        loop {
            let changed = self.wake.talks.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = self.state();
                let talk = state.talks.get(&chat).ok_or(Problem::Gone)?;
                if let Some(found) = look(talk) {
                    return Ok(found);
                }
            }

            changed.await;
        }
    }

    /// Starts to listen to a chat, unless this server does so already. Goes on if the
    /// caller goes away, because others may wait for the same chat.
    async fn follow(&self, chat: ChatId) -> Result<(), Problem> {
        let identity;
        {
            let mut state = self.state();
            if state.talks.contains_key(&chat) {
                return Ok(());
            }

            let talk = Talk::default();
            identity = talk.identity.clone();
            state.talks.insert(chat, talk);
        }

        let server = self.clone();
        let beginning = tokio::spawn(async move {
            let begun = server.begin_talk(chat, &identity).await;
            match &begun {
                Ok(true) => server.wake_all(),
                Ok(false) => server.wake.talks.notify_waiters(),
                Err(_) => {
                    let mut state = server.state();
                    if same_talk(&mut state, chat, &identity).is_ok() {
                        state.talks.remove(&chat);
                    }

                    drop(state);
                    server.wake.talks.notify_waiters();
                }
            }

            begun.map(|_| ())
        });
        let begun = beginning.await;
        begun.map_err(|error| Problem::other(error.to_string()))?
    }

    /// Returns whether the chat has a turn that ended, or limits that changed.
    async fn begin_talk(&self, chat: ChatId, identity: &Arc<()>) -> Result<bool, Problem> {
        let command = Command::Follow {
            chat,
            from: FollowFrom::Newest(NEWEST_ENTRIES),
        };
        let Reply::Following {
            newest, context, ..
        } = self.command(command).await?
        else {
            return Err(Problem::other("Runtime did not follow the chat"));
        };
        same_talk(&mut self.state(), chat, identity)?.expect(newest);

        let mut context = context.unwrap_or(Context {
            entries: Vec::new(),
            has_earlier: false,
        });
        let mut gone = None;
        loop {
            let count = {
                let mut state = self.state();
                let talk = same_talk(&mut state, chat, identity)?;
                let count = talk.missing();
                if count == 0 || !context.has_earlier {
                    return Ok(talk.begin(context.entries));
                }

                count
            };
            let first = self.wait_for(chat, |talk| talk.first_held_of(identity, gone));
            let before = first.await??;
            let command = Command::ReadEarlier {
                chat,
                before,
                count,
                back_to: None,
            };
            match self.command(command).await {
                Ok(Reply::Earlier(earlier)) => {
                    let mut state = self.state();
                    let talk = same_talk(&mut state, chat, identity)?;
                    if talk.hold_earlier(before, earlier.entries) {
                        context = earlier.context;
                    }
                }
                Ok(_) => return Err(Problem::other("Runtime did not read the chat")),
                Err(problem) if problem.is_change() => gone = Some(before),
                Err(problem) => return Err(problem),
            }
        }
    }
}

/// Fails if the chat was deleted or is read anew.
fn same_talk<'a>(
    state: &'a mut State,
    chat: ChatId,
    identity: &Arc<()>,
) -> Result<&'a mut Talk, Problem> {
    let talk = state.talks.get_mut(&chat);
    talk.filter(|talk| Arc::ptr_eq(&talk.identity, identity))
        .ok_or(Problem::Gone)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use runtime_client::app::testing::pretend;
    use runtime_protocol::{
        id::{AppId, Term},
        log::{LimitsChanged, Status, TurnOutcome},
        settings::Role,
    };
    use tokio::time::timeout;
    use workspaces_protocol::APP;

    use super::*;

    fn entry(position: u64, term: Term, event: impl Into<Event>) -> Entry {
        let event = event.into();
        Entry {
            position: Position(position),
            term,
            at: Timestamp(position),
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        }
    }

    fn entries(positions: impl IntoIterator<Item = u64>) -> Vec<Entry> {
        let limits = LimitsChanged {
            limits: Default::default(),
        };
        let positions = positions.into_iter();
        positions
            .map(|position| entry(position, Term::FIRST, limits.clone()))
            .collect()
    }

    fn turn_ended(position: u64) -> Entry {
        let ended = TurnEnded {
            outcome: TurnOutcome::Finished,
            tokens: Some(1_000),
        };
        entry(position, Term(2), ended)
    }

    #[test]
    fn an_answer_that_comes_after_a_rewind_does_not_wait_for_the_discarded_end() {
        let mut talk = Talk::default();
        talk.hear(entries(5..=9));
        talk.rewind(Some(Position(6)));
        talk.hear(vec![turn_ended(7)]);

        talk.expect(entries([9]).first().map(Entry::mark));
        talk.begin(Vec::new());

        assert!(talk.is_read());
        assert_eq!(talk.last_turn().unwrap().tokens, Some(1_000));
    }

    #[test]
    fn a_reading_from_before_the_network_was_left_does_not_touch_the_next_one() {
        let (chat, mut state) = (ChatId::generate(), State::default());
        let old = Talk::default().identity;
        let new = Talk::default();
        let identity = new.identity.clone();
        state.talks.insert(chat, new);

        assert!(same_talk(&mut state, chat, &old).is_err());
        assert!(same_talk(&mut state, chat, &identity).is_ok());
    }

    #[test]
    fn a_reading_from_before_the_network_was_left_does_not_wait_for_the_next_one() {
        let old = Talk::default().identity;
        let mut new = Talk::default();
        new.begin(entries(1..=3));

        let first = new.first_held_of(&old, None);

        assert!(matches!(first, Some(Err(Problem::Gone))));
        assert!(new.first_held_of(&new.identity, None).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reading_that_waits_for_entries_ends_once_the_next_one_took_its_place() {
        let runtime = pretend();
        let atlas = runtime.add_machine("atlas", Role::ControlPlane);
        runtime.answer_with(|_, command| match command {
            Command::Follow { .. } => Ok(Reply::Following {
                newest: None,
                status: Status::Idle,
                progress: None,
                context: Some(Context {
                    entries: Vec::new(),
                    has_earlier: true,
                }),
            }),
            other => panic!("the reading asked for {other:?}"),
        });
        let (connection, _messages) = runtime.start_server(&AppId::new(APP), &atlas);
        let server = Server::new(connection, Arc::new(|| Timestamp(0)));
        let (chat, old) = (ChatId::generate(), Talk::default());
        let identity = old.identity.clone();
        server.state().talks.insert(chat, old);
        let reading = server.begin_talk(chat, &identity);
        tokio::pin!(reading);
        let long = Duration::from_secs(60);
        assert!(timeout(long, &mut reading).await.is_err());

        let mut next = Talk::default();
        next.begin(entries(1..=3));
        server.state().talks.insert(chat, next);
        server.wake.talks.notify_waiters();

        let ended = timeout(long, reading).await;
        assert!(matches!(ended.expect("an end"), Err(Problem::Gone)));
    }

    #[test]
    fn a_rewind_before_everything_held_asks_for_all_of_the_history_again() {
        let mut talk = Talk::default();
        talk.hear(entries(5..=9));
        talk.expect(entries([9]).first().map(Entry::mark));

        talk.rewind(Some(Position(3)));
        assert_eq!(talk.first_held(None), None);
        talk.hear(vec![turn_ended(4)]);

        assert_eq!(talk.missing(), NEWEST_ENTRIES);
        talk.begin(entries(1..=3));
        assert!(talk.is_read());
    }

    #[test]
    fn what_is_added_while_reading_back_does_not_shorten_the_history() {
        let mut talk = Talk::default();
        talk.hear(entries(5_000..=5_002));
        talk.expect(entries([5_002]).first().map(Entry::mark));

        talk.hear(entries(5_003..=9_000));

        assert_eq!(talk.missing(), NEWEST_ENTRIES - 3);
    }
}
