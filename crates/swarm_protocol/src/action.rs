use std::collections::BTreeSet;

use memory_protocol::memory::MemoryId;
use runtime_protocol::{
    app::{Change, Scope},
    id::{ChatId, GroupId, MachineId, Timestamp},
};
use serde::{Deserialize, Serialize};

use crate::{
    agent::{Agent, Archived, Duty, Place, Report, Used, Wake, WakeUp},
    book::Book,
    draft::Draft,
    history::{Event, Gone, What},
    id::{AgentId, EventId, MessageId, TalkId, WakeUpId},
    key::Key,
    settings::{GroupChoices, Limits},
    talk::{Ended, LONGEST_MESSAGE, Message, Talk},
};

const LONGEST_NAME: usize = 80;
const LONGEST_TITLE: usize = 120;
const LONGEST_NOTE: usize = 1000;
const LONGEST_DUTY: usize = 8000;
const LONGEST_INSTRUCTIONS: usize = 16_000;
const MOST_WAKE_UPS: usize = 20;
const WITHOUT_A_DUTY: &str = "Without a duty in Swarm, you can start agents, and act only on \
     those that you started yourself: say something to them, read the talk, change their duty, \
     stop, resume, archive, restore and delete them.";

/// Who does something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor<'a> {
    Person,
    Agent(AgentId),
    Chat(&'a WithoutDuty),
}

/// A chat that is no agent of Swarm, such as the one of an assistant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithoutDuty {
    pub chat: ChatId,
    pub group: Option<GroupId>,
    /// Those that its group may use.
    pub machines: BTreeSet<MachineId>,
}

impl Actor<'_> {
    fn agent(self) -> Option<AgentId> {
        match self {
            Self::Agent(agent) => Some(agent),
            Self::Person | Self::Chat(_) => None,
        }
    }

    fn chat(self) -> Option<ChatId> {
        match self {
            Self::Chat(starter) => Some(starter.chat),
            Self::Person | Self::Agent(_) => None,
        }
    }
}

/// What a person or an agent can do. Each is safe to repeat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start(Box<Start>),
    /// Takes an agent over from Mycelium, under the ID it has there. It is paused,
    /// because Mycelium may still run it. One that is here already, or was deleted
    /// here, stays as it is.
    Import(Box<Start>),
    /// `chat` is used if the agent has to go on in a new chat, because its folder
    /// or group is another one.
    ChangeDuty {
        agent: AgentId,
        duty: Box<Duty>,
        group: Option<GroupId>,
        chat: ChatId,
    },
    ChangeInstructions {
        agent: AgentId,
        instructions: String,
    },
    /// Lets the round it is in come to its end.
    Pause {
        agent: AgentId,
    },
    Resume {
        agent: AgentId,
    },
    PauseEveryAgent,
    /// Starts a round also if the agent is paused. `id` is chosen by whoever asks.
    RunNow {
        agent: AgentId,
        id: WakeUpId,
    },
    /// Pauses the agent and every agent it started, and stops their turns.
    Stop {
        agent: AgentId,
    },
    /// Stops the agent and every agent it started, and puts them out of the way
    /// until they are restored.
    Archive {
        agent: AgentId,
    },
    /// Brings back these agents and no others, each as it was before. A round that
    /// was stopped stays stopped.
    UndoArchive {
        agents: BTreeSet<AgentId>,
    },
    /// Brings back this agent and no other, paused.
    Restore {
        agent: AgentId,
    },
    /// Its chats go with it, and the agents it started stay.
    Delete {
        agent: AgentId,
    },
    Say(Box<Say>),
    BringIn {
        talk: TalkId,
        agent: AgentId,
    },
    EndTalk {
        talk: TalkId,
        agreement: Option<String>,
        /// The memory it was saved as. Only counts with an agreement.
        memory: Option<MemoryId>,
    },
    DeleteTalk {
        talk: TalkId,
    },
    /// What the agent did in the round it is in.
    Report(Report),
    WakeMe(WakeUp),
    CancelWakeUp {
        wake_up: WakeUpId,
    },
    Watch {
        agent: AgentId,
    },
    Unwatch {
        agent: AgentId,
    },
    ChangeLimits(Limits),
    ChangeGroup {
        group: Option<GroupId>,
        choices: GroupChoices,
    },
}

impl Action {
    /// The agents it names.
    pub fn agents(&self) -> Vec<AgentId> {
        match self {
            Self::ChangeDuty { agent, .. }
            | Self::ChangeInstructions { agent, .. }
            | Self::Pause { agent }
            | Self::Resume { agent }
            | Self::RunNow { agent, .. }
            | Self::Stop { agent }
            | Self::Archive { agent }
            | Self::Restore { agent }
            | Self::Delete { agent }
            | Self::BringIn { agent, .. }
            | Self::Watch { agent }
            | Self::Unwatch { agent } => vec![*agent],
            Self::UndoArchive { agents } => agents.iter().copied().collect(),
            Self::Say(say) => {
                let start = say.start.iter();
                start.flat_map(|new| new.members.iter().copied()).collect()
            }
            Self::Start(_)
            | Self::Import(_)
            | Self::PauseEveryAgent
            | Self::EndTalk { .. }
            | Self::DeleteTalk { .. }
            | Self::Report(_)
            | Self::WakeMe(_)
            | Self::CancelWakeUp { .. }
            | Self::ChangeLimits(_)
            | Self::ChangeGroup { .. } => Vec::new(),
        }
    }

    /// The talk it is about.
    pub fn talk(&self) -> Option<TalkId> {
        match self {
            Self::Say(say) => Some(say.talk),
            Self::BringIn { talk, .. } | Self::EndTalk { talk, .. } | Self::DeleteTalk { talk } => {
                Some(*talk)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub agent: AgentId,
    pub chat: ChatId,
    pub name: String,
    /// An agent or a chat that starts another does so in its own group.
    pub group: Option<GroupId>,
    pub duty: Duty,
    #[serde(default)]
    pub instructions: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Say {
    pub message: MessageId,
    pub text: String,
    #[serde(default)]
    pub link: Option<ChatId>,
    pub talk: TalkId,
    /// Starts the talk, if it is not there yet.
    #[serde(default)]
    pub start: Option<NewTalk>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTalk {
    pub title: String,
    pub members: BTreeSet<AgentId>,
}

/// Why something is not done and what to do about it, for a person or an agent
/// to read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refusal(pub String);

fn refuse<T>(message: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(message.into()))
}

/// The changes that an action makes, to be written all together or not at all.
/// None if it is already done.
pub fn act(
    book: &Book,
    by: Actor<'_>,
    action: &Action,
    now: Timestamp,
) -> Result<Vec<Change>, Refusal> {
    let mut acting = Acting {
        draft: Draft::new(book),
        book,
        by,
        now,
    };
    acting.carry_out(action)?;
    Ok(acting.draft.finish())
}

struct Acting<'a> {
    draft: Draft<'a>,
    book: &'a Book,
    by: Actor<'a>,
    now: Timestamp,
}

impl Acting<'_> {
    fn carry_out(&mut self, action: &Action) -> Result<(), Refusal> {
        if let Actor::Chat(starter) = self.by {
            self.without_a_duty(starter, action)?;
        }

        let by = self.by.agent().and_then(|agent| self.book.agent(agent));
        let may_only_report = by.is_some_and(Agent::is_archived);
        if may_only_report && !matches!(action, Action::Report(_)) {
            return refuse("You were archived. End your turn now.");
        }

        match action {
            Action::Start(start) => self.start(start),
            Action::Import(start) => self.import(start),
            Action::ChangeDuty {
                agent,
                duty,
                group,
                chat,
            } => self.change_duty(*agent, duty, *group, *chat),
            Action::ChangeInstructions {
                agent,
                instructions,
            } => self.change_instructions(*agent, instructions),
            Action::Pause { agent } => {
                self.only_a_person()?;
                self.pause(*agent)
            }
            Action::Resume { agent } => self.resume(*agent),
            Action::PauseEveryAgent => {
                self.only_a_person()?;
                let agents: Vec<AgentId> = self.book.agents.keys().copied().collect();
                agents.into_iter().try_for_each(|agent| self.pause(agent))
            }
            Action::RunNow { agent, id } => self.run_now(*agent, *id),
            Action::Stop { agent } => self.stop(*agent),
            Action::Archive { agent } => self.archive(*agent),
            Action::UndoArchive { agents } => self.undo_archive(agents),
            Action::Restore { agent } => self.restore(*agent),
            Action::Delete { agent } => self.delete(*agent),
            Action::Say(say) => self.say(say),
            Action::BringIn { talk, agent } => self.bring_in(*talk, *agent),
            Action::EndTalk {
                talk,
                agreement,
                memory,
            } => self.end_talk(*talk, agreement.as_deref(), *memory),
            Action::DeleteTalk { talk } => self.delete_talk(*talk),
            Action::Report(report) => {
                let summary = text("a summary", &report.summary, LONGEST_NOTE)?;
                self.myself()?.report = Some(Report {
                    summary,
                    nothing_to_do: report.nothing_to_do,
                });
                Ok(())
            }
            Action::WakeMe(wake_up) => self.wake_me(wake_up),
            Action::CancelWakeUp { wake_up } => {
                self.myself()?
                    .wake_ups
                    .retain(|waiting| waiting.id != *wake_up);
                Ok(())
            }
            Action::Watch { agent } => {
                self.reach(*agent)?;
                if self.by == Actor::Agent(*agent) {
                    return refuse("An agent cannot watch itself. Set a wake-up instead.");
                }

                self.myself()?.watching.insert(*agent);
                Ok(())
            }
            Action::Unwatch { agent } => {
                self.myself()?.watching.remove(agent);
                Ok(())
            }
            Action::ChangeLimits(limits) => {
                self.only_a_person()?;
                if limits.tokens_a_day == 0 {
                    return refuse("Enter a limit of at least 1 token a day.");
                }

                self.draft.put(Scope::Network, Key::Limits, limits);
                Ok(())
            }
            Action::ChangeGroup { group, choices } => self.change_group(*group, choices),
        }
    }

    fn start(&mut self, start: &Start) -> Result<(), Refusal> {
        if self.book.name(start.agent).is_some() {
            return Ok(());
        }

        let group = match self.by {
            Actor::Person => start.group,
            Actor::Agent(starter) => {
                self.has_room_for_another(starter)?;
                self.within_own_limits(&start.duty)?;
                self.myself()?.watching.insert(start.agent);
                self.group_of(starter)?
            }
            Actor::Chat(starter) => {
                self.has_tokens_for_another()?;
                self.within_own_limits(&start.duty)?;
                starter.group
            }
        };

        if !self.book.choices(group).on {
            return refuse("Agents are off for this group. A person can switch them on in Groups.");
        }

        self.add(start, group, false)
    }

    fn import(&mut self, start: &Start) -> Result<(), Refusal> {
        self.only_a_person()?;
        if self.book.name(start.agent).is_some() {
            return Ok(());
        }

        self.add(start, start.group, true)
    }

    fn add(&mut self, start: &Start, group: Option<GroupId>, is_held: bool) -> Result<(), Refusal> {
        let name = line("a name", &start.name, LONGEST_NAME)?;
        let duty = checked(&start.duty)?;
        let instructions = instructions(&start.instructions)?;
        let waiting = if is_held {
            Vec::new()
        } else {
            vec![Wake::Started]
        };
        let agent = Agent {
            name,
            chat: start.chat,
            chat_on: None,
            old_chats: Vec::new(),
            chat_route: duty.route,
            next_at: duty.timer.map(|timer| timer.next_after(self.now)),
            duty,
            started_by: self.by.agent(),
            started_by_chat: self.by.chat(),
            started_at: self.now,
            paused: is_held,
            held: is_held,
            stopping: false,
            waiting,
            asked: None,
            wake_ups: Vec::new(),
            watching: BTreeSet::new(),
            claim: None,
            report: None,
            used: Used::default(),
            accounted: None,
            heads: None,
            archived: None,
        };
        let scope = Scope::Group(group);
        self.draft.put_agent(scope, start.agent, agent);
        self.draft
            .put(scope, Key::Instructions(start.agent), &instructions);
        Ok(())
    }

    fn has_room_for_another(&self, starter: AgentId) -> Result<(), Refusal> {
        let Some(agent) = self.book.agent(starter) else {
            return refuse("This chat is not an agent of Swarm.");
        };

        let most = agent.duty.may_start;
        let has = self.book.started_by(starter).len();
        if most == 0 {
            return refuse("Your duty does not let you start other agents.");
        }

        if has >= most as usize {
            return refuse(format!(
                "You may have started {most} at one time, and have {has}. Archive one that is \
                 done first."
            ));
        }

        self.has_tokens_for_another()
    }

    fn has_tokens_for_another(&self) -> Result<(), Refusal> {
        if self.book.may_use_more(self.now) {
            return Ok(());
        }

        refuse("All agents together have used their tokens for today. Try again after 00:00 UTC.")
    }

    /// What a chat without a duty may do at all. One of an agent is none, so the
    /// agent cannot get around its limits through it.
    fn without_a_duty(&self, starter: &WithoutDuty, action: &Action) -> Result<(), Refusal> {
        let is_for_starters = matches!(
            action,
            Action::Start(_)
                | Action::ChangeDuty { .. }
                | Action::Stop { .. }
                | Action::Resume { .. }
                | Action::Archive { .. }
                | Action::Restore { .. }
                | Action::Delete { .. }
                | Action::Say(_)
        );
        if self.book.is_of_an_agent(starter.chat) {
            return refuse("Only an agent with a duty in Swarm can do this.");
        }

        if !is_for_starters {
            return refuse(format!(
                "Only an agent with a duty in Swarm can do this. {WITHOUT_A_DUTY}"
            ));
        }

        Ok(())
    }

    /// Another folder would let a chat out of its sandbox through the agent it
    /// starts, so it gives machines only.
    fn on_machines_of_the_group(starter: &WithoutDuty, duty: &Duty) -> Result<(), Refusal> {
        if duty.works_on.is_empty() {
            return refuse("Name at least one machine that it works on.");
        }

        if duty.works_on.iter().any(|place| place.folder.is_some()) {
            return refuse(
                "It works in a folder. Only a person can give it this duty, in the Swarm window.",
            );
        }

        if duty.pushed.is_some() {
            return refuse(
                "Only an agent with a folder can wait for a pushed branch, and only a person can \
                 give it one. Leave the branch out.",
            );
        }

        let is_allowed = |place: &Place| starter.machines.contains(&place.machine);
        if !duty.works_on.iter().all(is_allowed) {
            return refuse("It works on a machine that your group may not use. Name another one.");
        }

        Ok(())
    }

    /// An agent gives no more than it has itself, so it cannot get around its
    /// limits through another.
    fn within_own_limits(&self, duty: &Duty) -> Result<(), Refusal> {
        if let Actor::Chat(starter) = self.by {
            return Self::on_machines_of_the_group(starter, duty);
        }

        let own = self.by.agent().and_then(|agent| self.book.agent(agent));
        let Some(own) = own.map(|agent| &agent.duty) else {
            return Ok(());
        };

        if duty.tokens_a_day > own.tokens_a_day {
            return refuse(format!(
                "Give it at most your own {} tokens a day.",
                own.tokens_a_day
            ));
        }

        if duty.may_start > own.may_start {
            return refuse(format!(
                "Let it start at most {} agents, as you may yourself.",
                own.may_start
            ));
        }

        let is_elsewhere = |place| !own.works_on.contains(place);
        if duty.works_on.iter().any(is_elsewhere) {
            return refuse(
                "It works on something that your own duty is not about. Only a person can give it \
                 this duty.",
            );
        }

        Ok(())
    }

    fn change_duty(
        &mut self,
        id: AgentId,
        duty: &Duty,
        group: Option<GroupId>,
        chat: ChatId,
    ) -> Result<(), Refusal> {
        let duty = checked(duty)?;
        self.reach(id)?;
        self.within_own_limits(&duty)?;
        let now = self.now;
        let before = self.group_of(id)?;
        if self.by != Actor::Person && group != before {
            return refuse("Only a person can move an agent to another group.");
        }

        let needs_new_chat = self.book.needs_new_chat(id, &duty, group);
        let agent = self.agent(id)?;
        let old = std::mem::replace(&mut agent.duty, duty);
        let duty = &agent.duty;
        if old.timer != duty.timer {
            agent.next_at = duty.timer.map(|timer| timer.next_after(now));
        }

        let route = (old.route, duty.route);
        let looks_elsewhere = old.pushed != duty.pushed || old.folder() != duty.folder();
        let changed_more = Duty {
            route: duty.route,
            ..old
        } != *duty;
        if looks_elsewhere {
            agent.heads = None;
        }

        if needs_new_chat {
            if agent.claim.is_some() {
                return refuse(format!(
                    "{} is in a round. Change its folder or group when the round has ended.",
                    agent.name
                ));
            }

            let old_chat = std::mem::replace(&mut agent.chat, chat);
            agent.old_chats.push(old_chat);
            agent.chat_on = None;
            agent.accounted = None;
            agent.chat_route = route.1;
        }

        if group != before {
            let moved = agent.clone();
            self.draft.put_agent(Scope::Group(group), id, moved);
            let instructions = self.book.instructions(id).to_owned();
            let key = Key::Instructions(id);
            self.draft.remove(Scope::Group(before), key);
            self.draft.put(Scope::Group(group), key, &instructions);
        }

        if route.0 != route.1 {
            let what = What::RouteChanged {
                from: route.0,
                to: route.1,
            };
            self.note(id, group, what);
        }

        if changed_more || group != before {
            self.note(id, group, What::DutyChanged);
        }

        Ok(())
    }

    fn change_instructions(&mut self, agent: AgentId, text: &str) -> Result<(), Refusal> {
        self.only_a_person()?;
        let scope = Scope::Group(self.group_of(agent)?);
        let instructions = instructions(text)?;
        self.draft
            .put(scope, Key::Instructions(agent), &instructions);
        Ok(())
    }

    fn pause(&mut self, id: AgentId) -> Result<(), Refusal> {
        let agent = self.agent(id)?;
        agent.held = true;
        if !agent.paused {
            agent.paused = true;
            agent.archived = None;
            let group = self.group_of(id)?;
            self.note(id, group, What::Paused);
        }

        Ok(())
    }

    fn resume(&mut self, id: AgentId) -> Result<(), Refusal> {
        self.reach(id)?;
        self.has_started(id, "resume")?;
        self.is_not_archived(id)?;
        let now = self.now;
        let by_agent = self.by != Actor::Person;
        let agent = self.agent(id)?;
        if agent.held && by_agent {
            return refuse("A person paused it. Only a person can let it go on.");
        }

        if agent.paused {
            agent.paused = false;
            agent.held = false;
            agent.next_at = agent.duty.timer.map(|timer| timer.next_after(now));
            agent.wake(Wake::Resumed);
            let group = self.group_of(id)?;
            self.note(id, group, What::Resumed);
        }

        Ok(())
    }

    fn run_now(&mut self, id: AgentId, asked: WakeUpId) -> Result<(), Refusal> {
        self.only_a_person()?;
        let now = self.now;
        let group = self.group_of(id)?;
        if self.agent(id)?.asked == Some(asked) {
            return Ok(());
        }

        self.is_not_archived(id)?;
        if !self.book.choices(group).on {
            return refuse("Agents are off for this group. Switch them on in Groups.");
        }

        if !self.book.may_use_more(now) {
            return refuse(
                "All agents together have used their tokens for today. Raise the limit in Usage \
                 and limits, or wait until 00:00 UTC.",
            );
        }

        let agent = self.agent(id)?;
        if !agent.may_use_more(now) {
            return refuse(format!(
                "{} has used its tokens for today. Raise its limit, or wait until 00:00 UTC.",
                agent.name
            ));
        }

        agent.asked = Some(asked);
        agent.wake(Wake::RunNow);
        Ok(())
    }

    fn stop(&mut self, id: AgentId) -> Result<(), Refusal> {
        for id in self.with_all_it_started(id)? {
            let was_paused = self.halt(id)?;
            if !was_paused {
                self.agent(id)?.archived = None;
                let group = self.group_of(id)?;
                self.note(id, group, What::Stopped);
            }
        }

        Ok(())
    }

    fn archive(&mut self, id: AgentId) -> Result<(), Refusal> {
        let agents = self.with_all_it_started(id)?;
        self.has_started(id, "archive")?;
        let (at, by_person) = (self.now, self.by == Actor::Person);
        for id in agents {
            let agent = self.agent(id)?;
            let archived = Archived {
                at,
                by_person,
                was_paused: agent.paused,
                was_held: agent.held,
                waiting: agent.waiting.clone(),
            };
            self.halt(id)?;
            let agent = self.agent(id)?;
            agent.archived = Some(archived);
            agent.held = true;
            let group = self.group_of(id)?;
            self.note(id, group, What::Archived);
        }

        Ok(())
    }

    /// An agent or a chat does not get at those that are in another group by now.
    fn with_all_it_started(&self, id: AgentId) -> Result<BTreeSet<AgentId>, Refusal> {
        self.reach(id)?;
        let group = self.group_of(id)?;
        let by_person = self.by == Actor::Person;
        let mut agents = self.book.with_all_it_started(id);
        agents.retain(|started| by_person || self.book.group_of(*started) == Some(group));
        Ok(agents)
    }

    /// Pauses the agent and stops its turn. Returns whether it was paused before.
    fn halt(&mut self, id: AgentId) -> Result<bool, Refusal> {
        let by_person = self.by == Actor::Person;
        let agent = self.agent(id)?;
        agent.held |= by_person;
        agent.stopping = agent.has_begun();
        agent.waiting.clear();
        Ok(std::mem::replace(&mut agent.paused, true))
    }

    fn undo_archive(&mut self, agents: &BTreeSet<AgentId>) -> Result<(), Refusal> {
        self.only_a_person()?;
        for id in agents {
            let Some(archived) = self.take_out_of_archive(*id)? else {
                continue;
            };

            let what = if archived.was_paused {
                What::Restored
            } else {
                What::Resumed
            };
            let agent = self.agent(*id)?;
            agent.paused = archived.was_paused;
            agent.held = archived.was_held;
            agent.waiting = archived.waiting;
            let group = self.group_of(*id)?;
            self.note(*id, group, what);
        }

        Ok(())
    }

    fn restore(&mut self, id: AgentId) -> Result<(), Refusal> {
        self.reach(id)?;
        self.has_started(id, "restore")?;
        let Some(archived) = self.take_out_of_archive(id)? else {
            return Ok(());
        };

        self.has_room_for_restored(id)?;
        let agent = self.agent(id)?;
        agent.held = archived.was_held || archived.by_person;
        agent.waiting.clear();
        let group = self.group_of(id)?;
        self.note(id, group, What::Restored);
        Ok(())
    }

    /// `None` if it is not archived.
    fn take_out_of_archive(&mut self, id: AgentId) -> Result<Option<Archived>, Refusal> {
        let agent = self.agent(id)?;
        if agent.is_archived() {
            Ok(agent.archived.take())
        } else {
            Ok(None)
        }
    }

    /// Otherwise an agent could have more than it may: it archives some, starts
    /// others and restores the first.
    fn has_room_for_restored(&self, id: AgentId) -> Result<(), Refusal> {
        let starter = self.book.agent(id).and_then(|agent| agent.started_by);
        let Some(starter) = starter.filter(|_| self.by != Actor::Person) else {
            return Ok(());
        };

        let Some(most) = self.book.agent(starter).map(|agent| agent.duty.may_start) else {
            return Ok(());
        };

        if self.book.started_by(starter).len() >= most as usize {
            return refuse(format!(
                "Its starter may have {most} agents at one time. Archive one that is done first."
            ));
        }

        Ok(())
    }

    fn delete(&mut self, id: AgentId) -> Result<(), Refusal> {
        if self.book.gone.contains_key(&id) {
            return Ok(());
        }

        self.reach(id)?;
        let Some(kept) = self.book.agents.get(&id) else {
            return refuse("There is no such agent. It may have been deleted.");
        };

        let agent = &kept.value;
        let mut chats = agent.old_chats.clone();
        chats.push(agent.chat);
        let gone = Gone {
            name: agent.name.clone(),
            chats,
            started_by: agent.started_by,
            started_by_chat: agent.started_by_chat,
            started_at: agent.started_at,
            at: self.now,
            used: agent.used,
        };
        self.draft.remove(kept.scope, Key::Agent(id));
        self.draft.remove(kept.scope, Key::Instructions(id));
        self.draft.put(kept.scope, Key::Gone(id), &gone);
        Ok(())
    }

    fn say(&mut self, say: &Say) -> Result<(), Refusal> {
        let said = self.book.messages.get(&say.talk);
        if said.is_some_and(|messages| messages.contains_key(&say.message)) {
            return Ok(());
        }

        let words = text("a message", &say.text, LONGEST_MESSAGE)?;
        let (scope, mut talk) = match (self.book.talks.get(&say.talk), &say.start) {
            (Some(kept), _) => (kept.scope, kept.value.clone()),
            (None, Some(new)) => self.new_talk(new)?,
            (None, None) => return refuse("There is no such talk. It may have been deleted."),
        };
        self.somebody_hears(&talk)?;

        if let Actor::Agent(by) = self.by {
            if !talk.members.contains(&by) {
                return refuse("You do not take part in this talk. Start one of your own.");
            }

            if talk.ended.is_some() {
                return refuse("This talk has ended. Start a new one.");
            }

            self.may_all_talk(by, &talk.members)?;
        }

        if let Actor::Chat(starter) = self.by {
            self.is_talk_of(starter, &talk)?;
        }

        talk.ended = None;
        talk.messages += 1;
        talk.last_at = self.now;
        let message = Message {
            from: self.by.agent(),
            from_chat: self.by.chat(),
            at: self.now,
            text: words,
            link: say.link,
        };
        self.draft.put(scope, Key::Talk(say.talk), &talk);
        self.draft
            .put(scope, Key::Message(say.talk, say.message), &message);
        for member in &talk.members {
            if self.by.agent() == Some(*member) {
                continue;
            }

            if let Some(agent) = self.draft.agent(*member) {
                agent.wake(Wake::Talk {
                    talk: say.talk,
                    since: Some(say.message),
                });
            }
        }

        Ok(())
    }

    fn somebody_hears(&self, talk: &Talk) -> Result<(), Refusal> {
        let others = talk
            .members
            .iter()
            .filter(|member| self.by.agent() != Some(**member))
            .filter_map(|member| self.book.agent(*member));
        let (archived, active): (Vec<_>, Vec<_>) = others.partition(|agent| agent.is_archived());
        if active.is_empty() && !archived.is_empty() {
            return refuse("Everyone else in this talk is archived, so nobody would read it.");
        }

        Ok(())
    }

    /// A chat without a duty says something only where it started the talk, and only
    /// while nobody hears it but agents that it started.
    fn is_talk_of(&self, starter: &WithoutDuty, talk: &Talk) -> Result<(), Refusal> {
        if talk.started_by_chat != Some(starter.chat) {
            return refuse(format!("You did not start this talk. {WITHOUT_A_DUTY}"));
        }

        if talk.ended.is_some() {
            return refuse("This talk has ended. Start a new one.");
        }

        talk.members
            .iter()
            .try_for_each(|member| self.reach(*member))
    }

    fn new_talk(&self, new: &NewTalk) -> Result<(Scope, Talk), Refusal> {
        let title = line("a title", &new.title, LONGEST_TITLE)?;
        let mut members = new.members.clone();
        members.extend(self.by.agent());
        for member in &members {
            self.group_of(*member)?;
            self.is_not_archived(*member)?;
        }

        let others = members
            .iter()
            .filter(|member| self.by != Actor::Agent(**member));
        let Some(first) = self.by.agent().or(others.clone().next().copied()) else {
            return refuse("Choose an agent to talk with.");
        };

        if others.count() == 0 {
            return refuse("Name another agent to talk with.");
        }

        for member in &members {
            self.may_all_talk(*member, &members)?;
        }

        let talk = Talk {
            title,
            members,
            started_by: self.by.agent(),
            started_by_chat: self.by.chat(),
            started_at: self.now,
            last_at: self.now,
            messages: 0,
            ended: None,
        };
        Ok((Scope::Group(self.group_of(first)?), talk))
    }

    fn may_all_talk(&self, one: AgentId, members: &BTreeSet<AgentId>) -> Result<(), Refusal> {
        let group = self.group_of(one)?;
        for member in members {
            let Some(other) = self.book.group_of(*member) else {
                continue;
            };

            if !self.book.may_talk(group, other) {
                let name = self.book.name(*member).unwrap_or("That agent");
                return refuse(format!(
                    "{name} is in a group that this one may not talk with. A person can change \
                     this in Groups."
                ));
            }
        }

        Ok(())
    }

    fn bring_in(&mut self, id: TalkId, agent: AgentId) -> Result<(), Refusal> {
        let (scope, mut talk) = self.talk_to_change(id)?;
        if !talk.members.insert(agent) {
            return Ok(());
        }

        self.may_all_talk(agent, &talk.members)?;
        self.is_not_archived(agent)?;
        self.agent(agent)?.wake(Wake::Talk {
            talk: id,
            since: None,
        });
        self.draft.put(scope, Key::Talk(id), &talk);
        Ok(())
    }

    fn end_talk(
        &mut self,
        id: TalkId,
        agreement: Option<&str>,
        memory: Option<MemoryId>,
    ) -> Result<(), Refusal> {
        let (scope, mut talk) = self.talk_to_change(id)?;
        if talk.ended.is_some() {
            return Ok(());
        }

        let agreement = agreement
            .map(|agreement| text("what was agreed", agreement, LONGEST_NOTE))
            .transpose()?;
        talk.ended = Some(Ended {
            at: self.now,
            by: self.by.agent(),
            memory: memory.filter(|_| agreement.is_some()),
            agreement,
        });
        self.draft.put(scope, Key::Talk(id), &talk);
        Ok(())
    }

    /// Its messages are cleared away by the server.
    fn delete_talk(&mut self, id: TalkId) -> Result<(), Refusal> {
        self.only_a_person()?;
        if let Some(kept) = self.book.talks.get(&id) {
            self.draft.remove(kept.scope, Key::Talk(id));
        }

        Ok(())
    }

    fn talk_to_change(&self, id: TalkId) -> Result<(Scope, Talk), Refusal> {
        let Some(kept) = self.book.talks.get(&id) else {
            return refuse("There is no such talk. It may have been deleted.");
        };

        let talk = &kept.value;
        let is_outsider = self
            .by
            .agent()
            .is_some_and(|agent| !talk.members.contains(&agent));
        if is_outsider {
            return refuse("You do not take part in this talk.");
        }

        Ok((kept.scope, talk.clone()))
    }

    fn wake_me(&mut self, wake_up: &WakeUp) -> Result<(), Refusal> {
        let note = text("a note", &wake_up.note, LONGEST_NOTE)?;
        let is_past = wake_up.at <= self.now;
        let wake_ups = &mut self.myself()?.wake_ups;
        if wake_ups.iter().any(|waiting| waiting.id == wake_up.id) {
            return Ok(());
        }

        if is_past {
            return refuse("Choose a time in the future.");
        }

        if wake_ups.len() >= MOST_WAKE_UPS {
            return refuse(format!(
                "You have {MOST_WAKE_UPS} wake-ups. Cancel one first."
            ));
        }

        wake_ups.push(WakeUp {
            id: wake_up.id,
            at: wake_up.at,
            note,
        });
        Ok(())
    }

    fn change_group(
        &mut self,
        group: Option<GroupId>,
        choices: &GroupChoices,
    ) -> Result<(), Refusal> {
        self.only_a_person()?;
        let mut choices = choices.clone();
        choices.talks_with.remove(&group);
        let before = self.book.choices(group);
        for other in before
            .talks_with
            .symmetric_difference(&choices.talks_with)
            .copied()
        {
            let mut theirs = self.book.choices(other);
            if choices.talks_with.contains(&other) {
                theirs.talks_with.insert(group);
            } else {
                theirs.talks_with.remove(&group);
            }

            self.draft.put(Scope::Group(other), Key::Group, &theirs);
        }

        self.draft.put(Scope::Group(group), Key::Group, &choices);
        Ok(())
    }

    fn only_a_person(&self) -> Result<(), Refusal> {
        match self.by {
            Actor::Person => Ok(()),
            Actor::Agent(_) | Actor::Chat(_) => {
                refuse("Only a person can do this, in the Swarm window.")
            }
        }
    }

    /// An agent acts only on agents of its own group, and a chat without a duty
    /// only on those of them that it started itself.
    fn reach(&self, agent: AgentId) -> Result<(), Refusal> {
        let group = self.group_of(agent)?;
        let own = match self.by {
            Actor::Person => return Ok(()),
            Actor::Agent(by) => self.group_of(by)?,
            Actor::Chat(starter) => starter.group,
        };
        if own != group {
            return refuse("That agent is in another group.");
        }

        let started_by = self.book.agent(agent).and_then(|it| it.started_by_chat);
        if matches!(self.by, Actor::Chat(starter) if started_by != Some(starter.chat)) {
            return refuse(format!("You did not start that agent. {WITHOUT_A_DUTY}"));
        }

        Ok(())
    }

    /// `what` is something that an agent may do only with those that came from it.
    fn has_started(&self, id: AgentId, what: &str) -> Result<(), Refusal> {
        match self.by {
            Actor::Agent(by) if !self.book.all_started_by(by).contains(&id) => {
                refuse(format!("You can only {what} an agent that you started."))
            }
            _ => Ok(()),
        }
    }

    fn is_not_archived(&self, id: AgentId) -> Result<(), Refusal> {
        match self.book.agent(id).filter(|agent| agent.is_archived()) {
            Some(agent) => refuse(format!("{} is archived. Restore it first.", agent.name)),
            None => Ok(()),
        }
    }

    fn group_of(&self, agent: AgentId) -> Result<Option<GroupId>, Refusal> {
        self.book
            .group_of(agent)
            .ok_or_else(|| Refusal("There is no such agent. It may have been deleted.".into()))
    }

    fn agent(&mut self, agent: AgentId) -> Result<&mut Agent, Refusal> {
        self.draft
            .agent(agent)
            .ok_or_else(|| Refusal("There is no such agent. It may have been deleted.".into()))
    }

    fn myself(&mut self) -> Result<&mut Agent, Refusal> {
        let agent = self.by.agent().and_then(|agent| self.draft.agent(agent));
        agent.ok_or_else(|| Refusal("Only an agent of Swarm can do this.".into()))
    }

    fn note(&mut self, agent: AgentId, group: Option<GroupId>, what: What) {
        let event = Event {
            agent,
            at: self.now,
            by: self.by.agent(),
            by_chat: self.by.chat(),
            what,
        };
        self.draft
            .put(Scope::Group(group), Key::Event(EventId::generate()), &event);
    }
}

fn checked(duty: &Duty) -> Result<Duty, Refusal> {
    let mut duty = duty.clone();
    duty.text = text("a duty", &duty.text, LONGEST_DUTY)?;
    duty.pushed = duty
        .pushed
        .map(|prefix| prefix.trim().to_owned())
        .filter(|prefix| !prefix.is_empty());
    if duty.timer.is_some_and(|timer| !timer.is_valid()) {
        return refuse("Choose a time between 5 minutes and a day.");
    }

    if duty.pushed.is_some() && duty.folder().is_none() {
        return refuse("Choose a folder with a repository, so that a push can be noticed.");
    }

    if duty.tokens_a_day == 0 {
        return refuse("Enter a limit of at least 1 token a day.");
    }

    Ok(duty)
}

fn instructions(text: &str) -> Result<String, Refusal> {
    let text = text.trim();
    if text.chars().count() > LONGEST_INSTRUCTIONS {
        return refuse(format!(
            "Shorten the instructions to {LONGEST_INSTRUCTIONS} characters."
        ));
    }

    Ok(text.to_owned())
}

/// For a name or a title. Line breaks in it could pass for the text around it.
fn line(what: &str, words: &str, longest: usize) -> Result<String, Refusal> {
    let words: Vec<&str> = words.split_whitespace().collect();
    text(what, &words.join(" "), longest)
}

fn text(what: &str, text: &str, longest: usize) -> Result<String, Refusal> {
    let text = text.trim();
    if text.is_empty() {
        return refuse(format!("Enter {what}."));
    }

    let length = text.chars().count();
    if length > longest {
        return refuse(format!(
            "Shorten {what} to {longest} characters. It has {length}."
        ));
    }

    Ok(text.to_owned())
}
