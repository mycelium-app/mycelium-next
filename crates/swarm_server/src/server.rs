//! Carries out what [`rounds`](crate::rounds) decides.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use runtime_client::app::{Runtime, Tools};
use runtime_protocol::{
    app::{self, Address, AgentInputs, ChannelId, OpenedBy, Scope, Started},
    client::RequestError,
    command::{
        ChatSummary, Command, ErrorReason, FollowFrom, FromServer, MachineSummary, Reply,
        RunningTurn, StartChat,
    },
    id::{ChatId, GroupId, MachineId, Position, PromptId, Tag},
    log::{ChatFolder, Entry, Status},
    raw::RawJson,
    settings::{LimitChoices, PlaceChoice},
};
use serde_json::json;
use swarm_protocol::{
    TAG, agent::Agent, history::Outcome, id::AgentId, key::Key, time::MINUTE, window::Reach,
};
use tokio::{sync::mpsc, time::interval};

use crate::{
    keeper::{Keeper, now},
    prompt::of_round,
    pushes,
    rounds::{
        account, claim, due, give_up, give_up_on_machine, has_chat, has_route, has_stopped,
        leave_machine, may_start, new_chat, see_heads, take_over, tidy,
    },
    tools::SwarmTools,
    turns::Reader,
    windows::{News, Window},
};

const LOOK_EVERY: Duration = Duration::from_secs(5);
const LOOK_FOR_PUSHES_EVERY: Duration = Duration::from_secs(60);
const TIDY_EVERY: Duration = Duration::from_secs(60 * 60);
/// How long a round is tried again while Runtime says that it cannot start.
const LONGEST_START: u64 = 10 * MINUTE;
/// How long a round waits for a machine that is offline and that the duty leaves out.
const LONGEST_ABSENCE: u64 = 10 * MINUTE;
/// How many turns go into one write.
const MOST_TURNS: usize = 40;

/// Runs until Runtime closes the connection.
pub async fn run(runtime: Runtime, mut events: mpsc::UnboundedReceiver<FromServer>) {
    let keeper = Arc::new(Keeper::new(runtime));
    let tools: Arc<dyn Tools> = Arc::new(SwarmTools::new(keeper.clone()));
    let mut server = Server {
        keeper,
        tools,
        me: None,
        reach: Reach::NoNetwork,
        machines: None,
        followed: BTreeMap::new(),
        sent: BTreeSet::new(),
        windows: BTreeMap::new(),
    };
    let mut look = interval(LOOK_EVERY);
    let mut look_for_pushes = interval(LOOK_FOR_PUSHES_EVERY);
    let mut tidy = interval(TIDY_EVERY);
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => server.take(event).await,
                None => return,
            },
            _ = look.tick() => server.look_at_all().await,
            _ = look_for_pushes.tick() => server.look_for_pushes(),
            _ = tidy.tick() => server.tidy().await,
        }
    }
}

struct Server {
    keeper: Arc<Keeper>,
    tools: Arc<dyn Tools>,
    /// `None` while there is no network, and then nothing runs.
    me: Option<MachineId>,
    reach: Reach,
    /// `None` until Runtime has said it.
    machines: Option<Vec<MachineSummary>>,
    /// The chats of agents that run on this machine, by what their logs say.
    followed: BTreeMap<ChatId, Reader>,
    /// Prompts that Runtime has taken and that may not be in the log yet.
    sent: BTreeSet<PromptId>,
    windows: BTreeMap<ChannelId, mpsc::UnboundedSender<News>>,
}

impl Server {
    async fn take(&mut self, event: FromServer) {
        match event {
            FromServer::App(event) => self.take_app_event(event).await,
            FromServer::ChatChanged(summary) => {
                let chat = summary.chat;
                self.keeper.chats().insert(chat, summary);
                self.look_at_chat(chat).await;
            }
            FromServer::ChatGone { chat } => {
                self.keeper.chats().remove(&chat);
                self.followed.remove(&chat);
                self.look_at_chat(chat).await;
            }
            FromServer::Entries { chat, entries } => {
                self.read(chat, &entries);
                self.look_at_chat(chat).await;
            }
            FromServer::Rewound { chat, to } => self.rewind(chat, to).await,
            FromServer::NetworkChanged => {
                self.read_machines().await;
                self.tell_windows(&News::NetworkChanged);
            }
            _ => {}
        }
    }

    async fn take_app_event(&mut self, event: app::Event) {
        match event {
            app::Event::Started(started) => self.start(started).await,
            app::Event::Record(record) => {
                self.keeper.has_changed(&record);
                let key = record.address.key.parse();
                self.tell_windows(&News::Changed(record));
                if let Ok(Key::Agent(agent)) = key {
                    self.look_at(agent).await;
                }
            }
            app::Event::RecordGone { address, version } => {
                self.keeper.is_gone(&address, version);
                self.tell_windows(&News::Gone(address));
            }
            app::Event::StoreInReach(true) => self.load().await,
            app::Event::StoreInReach(false) => self.set_reach(Reach::OutOfReach),
            app::Event::ChannelOpened { channel, by } => self.open(channel, by),
            app::Event::Message { channel, message } => {
                if let Some(window) = self.windows.get(&channel) {
                    let _ = window.send(News::Said(message));
                }
            }
            app::Event::ChannelClosed { channel, .. } => {
                self.windows.remove(&channel);
            }
        }
    }

    async fn start(&mut self, started: Started) {
        self.me = started.network.map(|network| network.machine);
        self.followed.clear();
        self.keeper.forget();
        self.windows.clear();
        if self.me.is_none() {
            self.set_reach(Reach::NoNetwork);
            return;
        }

        self.set_reach(Reach::OutOfReach);
        self.read_machines().await;
        let _ = self.keeper.runtime.request(Command::FollowNetwork).await;
        self.load().await;
    }

    /// Nothing is decided before every record and chat is here. A missing record
    /// could be the limit that keeps a round from starting, and a missing chat
    /// would count as deleted.
    async fn load(&mut self) {
        if self.me.is_none() || self.reach == Reach::Store {
            return;
        }

        let runtime = &self.keeper.runtime;
        let tags = BTreeSet::from([Tag::new(TAG)]);
        let chats = runtime.request(Command::FollowChats { tags }).await;
        let Ok(Reply::Chats(chats)) = chats else {
            return;
        };

        let chats = chats.into_iter().map(|summary| (summary.chat, summary));
        *self.keeper.chats() = chats.collect();
        let follow = app::Command::Follow {
            scope: None,
            prefix: String::new(),
        };
        let followed = runtime.request(Command::App(follow)).await;
        if followed.is_err() {
            return;
        }

        let Ok(records) = runtime.list(None, "").await else {
            return;
        };

        for record in &records {
            self.keeper.has_changed(record);
        }

        self.keeper.has_read_everything();
        for record in records {
            self.tell_windows(&News::Changed(record));
        }

        self.set_reach(Reach::Store);
    }

    fn set_reach(&mut self, reach: Reach) {
        if self.reach != reach {
            self.reach = reach;
            self.tell_windows(&News::Reach(reach));
        }
    }

    async fn read_machines(&mut self) {
        let machines = self.keeper.runtime.request(Command::ListMachines).await;
        if let Ok(Reply::Machines(machines)) = machines {
            let names = machines.iter();
            let names = names.map(|one| (one.machine.clone(), one.name.clone()));
            *self.keeper.machines() = names.collect();
            self.machines = Some(machines);
        }
    }

    fn open(&mut self, channel: ChannelId, by: OpenedBy) {
        match by {
            OpenedBy::Window(machine) => self.open_window(channel, machine),
            OpenedBy::Phone { through, .. } => self.open_window(channel, Some(through)),
            OpenedBy::Mcp => {
                let runtime = self.keeper.runtime.clone();
                let tools = self.tools.clone();
                tokio::spawn(async move { runtime.serve_tools(channel, tools).await });
            }
            OpenedBy::Server(_) => {
                let runtime = self.keeper.runtime.clone();
                let close = Command::App(app::Command::CloseChannel { channel });
                tokio::spawn(async move { runtime.request(close).await });
            }
        }
    }

    /// A phone may open every group, so the machine it is connected through limits it.
    fn open_window(&mut self, channel: ChannelId, machine: Option<MachineId>) {
        let (sender, news) = mpsc::unbounded_channel();
        self.windows.insert(channel, sender);
        let keeper = self.keeper.clone();
        let window = Window::new(keeper, channel, machine, self.me.clone(), self.reach);
        tokio::spawn(window.serve(news));
    }

    fn tell_windows(&mut self, news: &News) {
        self.windows
            .retain(|_, window| window.send(news.clone()).is_ok());
    }

    fn read(&mut self, chat: ChatId, entries: &[Entry]) {
        if let Some(reader) = self.followed.get_mut(&chat) {
            for entry in entries {
                reader.read(entry);
            }
        }
    }

    /// Drops what an owner that was cut off had written after `to`. What replaces
    /// it follows by itself, and what was before it is read again.
    async fn rewind(&mut self, chat: ChatId, to: Option<Position>) {
        if !self.followed.contains_key(&chat) {
            return;
        }

        let agent = {
            let book = self.keeper.book();
            let id = book.agent_of(chat);
            id.and_then(|id| book.agent(id).cloned())
        };
        let claim = agent.as_ref().and_then(|agent| agent.claim.as_ref());
        if let Some(claim) = claim {
            self.sent.remove(&claim.prompt);
        }

        let accounted = agent.and_then(|agent| agent.accounted);
        if to <= accounted.map(|mark| mark.position) {
            self.followed.insert(chat, Reader::after(to));
        } else {
            self.followed.remove(&chat);
            self.look_at_chat(chat).await;
        }
    }

    async fn look_at_all(&mut self) {
        let agents: Vec<AgentId> = self.keeper.book().agents.keys().copied().collect();
        for agent in agents {
            self.look_at(agent).await;
        }

        self.delete_chats().await;
    }

    async fn look_at_chat(&mut self, chat: ChatId) {
        let agent = self.keeper.book().agent_of(chat);
        if let Some(agent) = agent {
            self.look_at(agent).await;
        }
    }

    /// Does the next thing there is to do for an agent. Whatever it changes brings
    /// an event, and with it another look.
    ///
    /// Runtime cannot always say which machine runs a chat, such as right after it was
    /// out of contact. What was noted for the agent counts then, or its next round would
    /// begin in a chat of another machine.
    async fn look_at(&mut self, id: AgentId) {
        if self.reach != Reach::Store {
            return;
        }

        let Some(me) = self.me.clone() else {
            return;
        };
        let agent = self.keeper.book().agent(id).cloned();
        let Some(agent) = agent else {
            return;
        };

        let summary = self.keeper.chats().get(&agent.chat).cloned();
        let runs_on = |summary: &ChatSummary| summary.machine.clone().or(agent.chat_on.clone());
        match (summary, &agent.chat_on) {
            (Some(summary), on) if runs_on(&summary).is_none_or(|on| on == me) => {
                if on.as_ref() == Some(&me) {
                    self.look_at_own_chat(id, &agent, &summary, &me).await;
                } else {
                    let chat = agent.chat;
                    let _ = self
                        .keeper
                        .write(|book| Ok(has_chat(book, id, chat, &me)))
                        .await;
                }
            }
            (Some(_), _) => {
                self.followed.remove(&agent.chat);
                self.leave_offline_machine(id, &agent, &me).await;
            }
            (None, None) => self.start_round(id, &agent, None, &me).await,
            (None, Some(on)) if *on == me => self.replace_chat(id, &agent).await,
            (None, Some(_)) => self.leave_offline_machine(id, &agent, &me).await,
        }
    }

    /// A chat on a machine that the duty leaves out is given up by that machine,
    /// once its turns are in the history. This is for one that is offline.
    async fn leave_offline_machine(&self, id: AgentId, agent: &Agent, me: &MachineId) {
        let Some(on) = agent.chat_on.as_ref().filter(|_| agent.has_to_leave()) else {
            return;
        };

        let Some(machines) = &self.machines else {
            return;
        };

        let known = machines.iter().find(|known| known.machine == *on);
        let is_online = known.is_some_and(|known| known.is_online);
        if is_online || !agent.duty.may_run_on(me) {
            return;
        }

        let Some(claim) = &agent.claim else {
            self.leave_machine(id, agent.chat).await;
            return;
        };

        let since = known.and_then(|known| known.offline_since);
        if since.unwrap_or(claim.at).0 + LONGEST_ABSENCE <= now().0 {
            let _ = self
                .keeper
                .write(|book| Ok(give_up_on_machine(book, id, claim.prompt, now())))
                .await;
        }
    }

    async fn leave_machine(&self, id: AgentId, old: ChatId) {
        let new = ChatId::generate();
        let _ = self
            .keeper
            .write(|book| Ok(leave_machine(book, id, old, new)))
            .await;
    }

    /// Goes on in a new chat after the agent's was deleted.
    async fn replace_chat(&self, id: AgentId, agent: &Agent) {
        let (old, new) = (agent.chat, ChatId::generate());
        let has_round = agent.claim.is_some();
        let _ = self
            .keeper
            .write(|book| {
                Ok(if has_round {
                    let reason = "Its conversation was deleted.";
                    give_up(book, id, Outcome::Stopped, reason, now())
                } else {
                    new_chat(book, id, old, new)
                })
            })
            .await;
    }

    async fn look_at_own_chat(
        &mut self,
        id: AgentId,
        agent: &Agent,
        summary: &ChatSummary,
        me: &MachineId,
    ) {
        match self.followed.get(&agent.chat) {
            Some(reader) if reader.is_up_to_date() => {}
            Some(_) => return,
            None => return self.follow(agent).await,
        }

        if agent.chat_route != agent.duty.route {
            self.change_route(id, agent).await;
        }

        let is_still = matches!(summary.status, Status::Idle | Status::Failed);
        if !is_still {
            if agent.stopping {
                self.stop(agent).await;
            }

            return;
        }

        let ended = self
            .followed
            .get_mut(&agent.chat)
            .and_then(Reader::take)
            .filter(|(turns, _)| !turns.is_empty());
        if let Some((turns, mark)) = ended {
            let mut turns = turns.chunks(MOST_TURNS).peekable();
            while let Some(some) = turns.next() {
                let mark = turns.peek().is_none().then_some(mark);
                let kept = self
                    .keeper
                    .write(|book| Ok(account(book, id, some, mark, now())))
                    .await;
                if kept.is_err() {
                    self.followed.remove(&agent.chat);
                    return;
                }
            }

            return;
        }

        self.start_round(id, agent, Some(summary), me).await;
    }

    async fn follow(&mut self, agent: &Agent) {
        let from = agent.accounted.map_or(FollowFrom::Start, FollowFrom::After);
        let chat = agent.chat;
        let follow = Command::Follow { chat, from };
        let followed = self.keeper.runtime.request(follow).await;
        if let Ok(Reply::Following { newest, .. }) = followed {
            let mut reader = Reader::after(agent.accounted.map(|mark| mark.position));
            reader.expect(newest);
            self.followed.insert(chat, reader);
        }
    }

    async fn change_route(&self, id: AgentId, agent: &Agent) {
        let set = Command::SetRoute {
            chat: agent.chat,
            route: agent.duty.route,
            agent: None,
        };
        let changed = self.keeper.runtime.request(set).await;
        if changed.is_ok() {
            let _ = self.keeper.write(|book| Ok(has_route(book, id))).await;
        }
    }

    async fn stop(&self, agent: &Agent) {
        let reader = self.followed.get(&agent.chat);
        let claim = agent.claim.as_ref();
        let claimed = claim.map(|claim| RunningTurn::Prompt(claim.prompt));
        if let Some(turn) = reader.and_then(Reader::running).or(claimed) {
            let _ = self.keeper.runtime.request(turn.stop(agent.chat)).await;
        }
    }

    /// Every control plane node knows the agents of every group, and only the machines of
    /// a group run them. A chat that there is already moves to one of those by itself.
    async fn may_start_chat(&self, id: AgentId) -> bool {
        let group = self.keeper.book().group_of(id);
        match group {
            Some(group) => self.keeper.runtime.may_run(group).await.unwrap_or(false),
            None => false,
        }
    }

    /// Claims a round that is due, and starts a round that is claimed.
    async fn start_round(
        &mut self,
        id: AgentId,
        agent: &Agent,
        summary: Option<&ChatSummary>,
        me: &MachineId,
    ) {
        let claim = agent.claim.as_ref();
        let reader = self.followed.get(&agent.chat);
        let has_begun = claim.is_some_and(|claim| {
            let is_in_chat = reader.is_some_and(|reader| reader.has(claim.prompt));
            self.sent.contains(&claim.prompt) || is_in_chat
        });
        let has_to_stop = agent.stopping && summary.is_some();
        if !agent.duty.may_run_on(me) && !has_to_stop {
            if summary.is_some() && !has_begun {
                self.leave_machine(id, agent.chat).await;
            }

            return;
        }

        if summary.is_none() && !agent.stopping && !self.may_start_chat(id).await {
            return;
        }

        let Some(claimed) = claim else {
            if agent.stopping {
                let _ = self.keeper.write(|book| Ok(has_stopped(book, id))).await;
            } else {
                self.claim_round(id, me).await;
            }

            return;
        };

        if has_begun || !may_start(claimed, me, now()) {
            return;
        }

        if agent.stopping {
            let reason = "Stopped before it began.";
            let _ = self
                .keeper
                .write(|book| Ok(give_up(book, id, Outcome::Stopped, reason, now())))
                .await;
            return;
        }

        if claimed.machine != *me {
            let _ = self
                .keeper
                .write(|book| Ok(take_over(book, id, me, now())))
                .await;
            return;
        }

        let sent = self.send(id, agent, claimed.prompt, summary).await;
        match sent {
            Ok(()) => {
                self.sent.insert(claimed.prompt);
            }
            Err(error) if may_work_later(&error) && now().0 < claimed.at.0 + LONGEST_START => {}
            Err(error) if summary.is_none() && is_taken(&error) => {
                let (old, new) = (agent.chat, ChatId::generate());
                let _ = self
                    .keeper
                    .write(|book| Ok(new_chat(book, id, old, new)))
                    .await;
            }
            Err(error) => {
                let reason = error.to_string();
                let _ = self
                    .keeper
                    .write(|book| Ok(give_up(book, id, Outcome::Failed, &reason, now())))
                    .await;
            }
        }
    }

    async fn claim_round(&mut self, id: AgentId, me: &MachineId) {
        let prompt = PromptId::generate();
        let written = self
            .keeper
            .write(|book| {
                let now = now();
                let wakes = due(book, id, true, now);
                if wakes.is_empty() {
                    return Ok(Vec::new());
                }

                Ok(claim(book, id, wakes, prompt, me, now))
            })
            .await;
        let agent = self.keeper.book().agent(id).cloned();
        if written.is_ok_and(|written| !written.is_empty())
            && let Some(agent) = agent
        {
            let summary = self.keeper.chats().get(&agent.chat).cloned();
            Box::pin(self.start_round(id, &agent, summary.as_ref(), me)).await;
        }
    }

    async fn send(
        &self,
        id: AgentId,
        agent: &Agent,
        prompt: PromptId,
        summary: Option<&ChatSummary>,
    ) -> Result<(), RequestError> {
        let runtime = &self.keeper.runtime;
        if summary.is_none() {
            let group = self.keeper.book().group_of(id).flatten();
            runtime
                .request(Command::StartChat(chat_of(id, agent, group)))
                .await?;
        }

        let text = {
            let book = self.keeper.book();
            let wakes = agent.claim.as_ref().map(|claim| claim.wakes.as_slice());
            let machines = self.keeper.machines().clone();
            of_round(
                &book,
                id,
                agent,
                wakes.unwrap_or_default(),
                &machines,
                now(),
            )
        };
        let content = RawJson::of(&json!([{ "type": "text", "text": text }]));
        let content = content.expect("a prompt is plain JSON");
        runtime
            .request(Command::SendPrompt {
                chat: agent.chat,
                prompt,
                content,
            })
            .await?;
        Ok(())
    }

    /// The chats of agents that were deleted.
    async fn delete_chats(&self) {
        let left: Vec<ChatId> = {
            let book = self.keeper.book();
            let chats = self.keeper.chats();
            let gone = book.gone.values().flat_map(|kept| &kept.value.chats);
            gone.filter(|chat| {
                let on = chats.get(*chat).map(|summary| &summary.machine);
                on.is_some_and(|on| on.is_none() || *on == self.me)
            })
            .copied()
            .collect()
        };
        for chat in left {
            let _ = self
                .keeper
                .runtime
                .request(Command::DeleteChat { chat })
                .await;
        }
    }

    async fn tidy(&self) {
        if self.reach != Reach::Store {
            return;
        }

        loop {
            let changes = tidy(&self.keeper.book(), now());
            if changes.is_empty() {
                return;
            }

            let cleared = self.keeper.write(|book| Ok(tidy(book, now()))).await;
            if cleared.is_err() {
                return;
            }
        }
    }

    /// Looks at the repositories of the chats on this machine, beside everything
    /// else.
    fn look_for_pushes(&self) {
        let looked_at: Vec<(AgentId, ChatId, String)> = {
            let book = self.keeper.book();
            let agents = book.agents.iter().filter(|(_, kept)| !kept.value.paused);
            agents
                .filter(|(_, kept)| self.me.is_some() && kept.value.chat_on == self.me)
                .filter_map(|(id, kept)| {
                    let agent = &kept.value;
                    Some((*id, agent.chat, agent.duty.pushed.clone()?))
                })
                .collect()
        };
        for (id, chat, prefix) in looked_at {
            let keeper = self.keeper.clone();
            tokio::spawn(async move { look_for_push(&keeper, id, chat, &prefix).await });
        }
    }
}

async fn look_for_push(keeper: &Keeper, id: AgentId, chat: ChatId, prefix: &str) {
    let Some(heads) = pushes::heads(&keeper.runtime, chat, prefix).await else {
        return;
    };

    let _ = keeper
        .write(|book| {
            let agent = book.agent(id);
            let is_as_before = agent.is_some_and(|agent| {
                agent.duty.pushed.as_deref() == Some(prefix) && agent.chat == chat
            });
            Ok(if is_as_before {
                see_heads(book, id, heads.clone())
            } else {
                Vec::new()
            })
        })
        .await;
}

fn chat_of(id: AgentId, agent: &Agent, group: Option<GroupId>) -> StartChat {
    let folder = agent
        .duty
        .folder()
        .map_or(ChatFolder::Throwaway, |(_, folder)| {
            ChatFolder::Chosen(folder.to_owned())
        });
    let instructions = Address {
        scope: Scope::Group(group),
        key: Key::Instructions(id).to_string(),
    };
    StartChat {
        chat: agent.chat,
        group,
        folder,
        tags: BTreeSet::from([Tag::new(TAG)]),
        route: agent.duty.route,
        agent: None,
        limits: LimitChoices::default(),
        place: PlaceChoice::default(),
        inputs: AgentInputs {
            instructions: Some(instructions),
            environment: None,
        },
        repository: None,
    }
}

/// The chat was deleted, or another machine has one with its ID.
fn is_taken(error: &RequestError) -> bool {
    let RequestError::Refused(error) = error else {
        return false;
    };
    matches!(
        error.reason,
        ErrorReason::ChatDeleted | ErrorReason::Conflict
    )
}

fn may_work_later(error: &RequestError) -> bool {
    match error {
        RequestError::Refused(error) => error.reason == ErrorReason::Unavailable,
        RequestError::Disconnected => true,
    }
}
