//! What the window knows about the agents. Every action shows at once, and the
//! server confirms it or it is taken back.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    time::Duration,
};

use gpui_kit::{App, AppContext, Context, Entity, EventEmitter, Hsla, rgb};
use runtime_protocol::{
    app::Kind,
    command::{ChatSummary, Command, Reply},
    id::{AppId, ChatId, GroupId, MachineId, McpServerId, RouteId, Timestamp},
    log,
    raw::RawJson,
    settings::{Group, Rule, SettingId},
};
use swarm_protocol::{
    TAG,
    action::{Action, Actor, act},
    agent::Agent,
    book::{Book, Kept},
    id::{AgentId, TalkId},
    window::{FromServer, FromWindow, Reach},
};
use ui_appearance::group_colour;
use ui_chat::{
    chats::{Chats, Membership},
    network::Network,
    transcript::Item,
};

use crate::{
    channel::{Channel, Heard, To},
    moment::{Filter, shows},
    words::{self, State},
};

/// How long an action may take before the window says that it is not done yet.
const SLOW: Duration = Duration::from_millis(500);
const NO_GROUP: u32 = 0xa3a7b1;
const START_AGENT: &str = "start_agent";

pub type Clock = Rc<dyn Fn() -> Timestamp>;

/// Something a person did, to be done again.
#[derive(Clone, Debug, PartialEq)]
pub enum Deed {
    Act(Action),
    /// Whether the agents of a group may start others.
    SetStartRule(Option<GroupId>, Rule),
}

/// It was not done, and no longer shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    pub deed: Deed,
    pub message: String,
}

struct Asked {
    request: u64,
    action: Action,
    at: Timestamp,
    is_slow: bool,
}

pub struct Swarm {
    chats: Entity<Chats>,
    channel: Entity<Channel<FromServer>>,
    clock: Clock,
    /// What the server said last.
    confirmed: Book,
    /// What it is saying, until it has said everything.
    arriving: Option<Book>,
    has_arrived: bool,
    /// Actions that the server has not confirmed, in order.
    asked: Vec<Asked>,
    /// What there is once all of them are confirmed.
    expected: Option<Book>,
    requests: u64,
    reach: Option<Reach>,
    unreachable: Option<String>,
    /// The rules for starting agents that Runtime does not have yet.
    rules: BTreeMap<Option<GroupId>, Rule>,
    /// Chats of other apps that messages name. `None` if it is not known, or gone.
    linked: BTreeMap<ChatId, Option<ChatSummary>>,
}

impl EventEmitter<Refused> for Swarm {}

impl Swarm {
    pub fn new(chats: Entity<Chats>, clock: Clock, cx: &mut Context<Self>) -> Self {
        let channel = cx.new(|cx| Channel::new(chats.clone(), AppId::new(TAG), To::Any, cx));
        cx.subscribe(&channel, |this, _, heard: &Heard<FromServer>, cx| {
            this.hear(heard.clone(), cx);
        })
        .detach();
        cx.observe(&chats, |this, _, cx| {
            this.watch_working_agents(cx);
            this.forget_saved_rules(cx);
            cx.notify();
        })
        .detach();
        Self {
            chats,
            channel,
            clock,
            confirmed: Book::default(),
            arriving: None,
            has_arrived: false,
            asked: Vec::new(),
            expected: None,
            requests: 0,
            reach: None,
            unreachable: None,
            rules: BTreeMap::new(),
            linked: BTreeMap::new(),
        }
    }

    pub fn chats(&self) -> &Entity<Chats> {
        &self.chats
    }

    pub fn now(&self) -> Timestamp {
        (self.clock)()
    }

    pub fn book(&self) -> &Book {
        self.expected.as_ref().unwrap_or(&self.confirmed)
    }

    /// The instructions of an agent as the server has them.
    pub fn saved_instructions(&self, agent: AgentId) -> &str {
        self.confirmed.instructions(agent)
    }

    /// Whether the server has sent everything once.
    pub fn has_arrived(&self) -> bool {
        self.has_arrived
    }

    /// `None` until the server has said.
    pub fn reach(&self) -> Option<Reach> {
        self.reach
    }

    /// Why no server can be reached.
    pub fn unreachable(&self) -> Option<&str> {
        self.unreachable.as_deref()
    }

    /// Whether an action like this one takes longer than usual.
    pub fn is_slow(&self, is_like: impl Fn(&Action) -> bool) -> bool {
        let mut asked = self.asked.iter();
        asked.any(|asked| asked.is_slow && is_like(&asked.action))
    }

    /// Why the action would be refused.
    pub fn check(&self, action: &Action) -> Result<(), String> {
        let planned = act(self.book(), Actor::Person, action, self.now());
        planned.map(drop).map_err(|refusal| refusal.to_string())
    }

    pub fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        if let Err(message) = self.check(&action) {
            let deed = Deed::Act(action);
            cx.emit(Refused { deed, message });
            return;
        }

        self.requests += 1;
        let request = self.requests;
        self.asked.push(Asked {
            request,
            action,
            at: self.now(),
            is_slow: false,
        });
        self.expect();
        self.send(request, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = this.update(cx, |this, cx| {
                let mut asked = this.asked.iter_mut();
                if let Some(asked) = asked.find(|asked| asked.request == request) {
                    asked.is_slow = true;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn repeat(&mut self, deed: Deed, cx: &mut Context<Self>) {
        match deed {
            Deed::Act(action) => self.act(action, cx),
            Deed::SetStartRule(group, rule) => self.set_start_rule(group, rule, cx),
        }
    }

    fn send(&self, request: u64, cx: &mut Context<Self>) {
        let mut asked = self.asked.iter();
        if let Some(asked) = asked.find(|asked| asked.request == request) {
            let message = FromWindow::Act {
                request,
                action: asked.action.clone(),
            };
            self.channel
                .update(cx, |channel, cx| channel.send(&message, cx));
        }
    }

    /// Works out what there is once every action is confirmed.
    fn expect(&mut self) {
        if self.asked.is_empty() {
            self.expected = None;
            return;
        }

        let mut expected = self.confirmed.clone();
        for asked in &self.asked {
            if let Ok(changes) = act(&expected, Actor::Person, &asked.action, asked.at) {
                expected.apply(&changes, u64::MAX);
            }
        }

        self.expected = Some(expected);
    }

    fn hear(&mut self, heard: Heard<FromServer>, cx: &mut Context<Self>) {
        match heard {
            Heard::Opened => {
                self.unreachable = None;
                self.linked.retain(|_, known| known.is_some());
                self.arriving = Some(Book::default());
                self.channel
                    .update(cx, |channel, cx| channel.send(&FromWindow::Open, cx));
                let requests: Vec<u64> = self.asked.iter().map(|asked| asked.request).collect();
                for request in requests {
                    self.send(request, cx);
                }
            }
            Heard::Unreachable(reason) => self.unreachable = Some(reason),
            Heard::Said(FromServer::Records {
                changed,
                gone,
                more,
            }) => {
                let book = self.arriving.as_mut().unwrap_or(&mut self.confirmed);
                for record in &changed {
                    book.put(record);
                }

                for address in &gone {
                    book.remove(address);
                }

                if more {
                    self.channel
                        .update(cx, |channel, cx| channel.send(&FromWindow::Next, cx));
                } else if let Some(book) = self.arriving.take() {
                    self.confirmed = book;
                    self.has_arrived = true;
                }

                self.expect();
                self.watch_working_agents(cx);
            }
            Heard::Said(FromServer::Reach(reach)) => self.reach = Some(reach),
            Heard::Said(FromServer::Done { request }) => {
                self.settle(request);
            }
            Heard::Said(FromServer::Refused { request, message }) => {
                if let Some(asked) = self.settle(request) {
                    let deed = Deed::Act(asked.action);
                    cx.emit(Refused { deed, message });
                }
            }
            Heard::Said(FromServer::Files { .. } | FromServer::File { .. }) => {}
        }

        cx.notify();
    }

    fn settle(&mut self, request: u64) -> Option<Asked> {
        let mut asked = self.asked.iter();
        let at = asked.position(|asked| asked.request == request)?;
        let settled = self.asked.remove(at);
        self.expect();
        Some(settled)
    }

    /// The agents to list: first those that need the person, then those at work,
    /// then by when they go on, with the paused ones last.
    pub fn agents(&self, filter: Filter, cx: &App) -> Vec<(AgentId, &Kept<Agent>, State)> {
        let agents = self.book().agents.iter();
        let mut agents: Vec<_> = agents
            .filter(|(_, kept)| shows(filter, kept.scope))
            .map(|(id, kept)| (*id, kept, self.state(*id, &kept.value, cx)))
            .collect();
        agents.sort_by_cached_key(|(_, kept, state)| {
            let next_at = kept.value.next_at.unwrap_or(Timestamp(u64::MAX));
            (state.mark, next_at, kept.value.name.to_lowercase())
        });
        agents
    }

    pub fn state(&self, id: AgentId, agent: &Agent, cx: &App) -> State {
        let chats = self.chats.read(cx);
        let status = chats.summary(agent.chat).map(|summary| summary.status);
        let items = chats
            .chat(agent.chat)
            .filter(|chat| chat.transcript.running().is_some())
            .map(|chat| chat.transcript.items());
        let doing = items.and_then(|items| {
            items.iter().rev().find_map(|item| match item {
                Item::Tool(tool) => tool.title.lines().next(),
                _ => None,
            })
        });
        words::state(self.book(), id, agent, status, doing, self.now())
    }

    /// Follows the chats of agents at work, to say what they do.
    fn watch_working_agents(&self, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        let agents = self.book().agents.values();
        let working: BTreeSet<_> = agents
            .map(|kept| kept.value.chat)
            .filter(|chat| {
                let summary = chats.summary(*chat);
                let is_working = summary.is_some_and(|summary| {
                    matches!(summary.status, log::Status::Working | log::Status::Waiting)
                });
                is_working && chats.chat(*chat).is_none()
            })
            .collect();
        for chat in working {
            self.chats.update(cx, |chats, cx| chats.watch(chat, cx));
        }
    }

    /// A chat that a message names, if the agents of this group may read it.
    pub fn linked_chat<'a>(
        &'a self,
        chat: ChatId,
        group: Option<GroupId>,
        cx: &'a App,
    ) -> Option<&'a ChatSummary> {
        let own = self.chats.read(cx).summary(chat);
        let summary = own.or_else(|| self.linked.get(&chat)?.as_ref())?;
        let owner = self.network(cx)?.group(summary.group);
        let is_reader = owner.is_some_and(|owner| owner.readers.contains(&group));
        (summary.group == group || is_reader).then_some(summary)
    }

    /// Reads what the chats are called that messages of the talk name. Without
    /// `again` only if one of them was not read yet.
    pub fn read_linked(&mut self, talk: TalkId, again: bool, cx: &mut Context<Self>) {
        let messages = self.book().messages.get(&talk).into_iter().flatten();
        let own = self.chats.read(cx);
        let named: Vec<ChatId> = messages
            .filter_map(|(_, kept)| kept.value.link)
            .filter(|chat| own.summary(*chat).is_none())
            .filter(|chat| again || !self.linked.contains_key(chat))
            .collect();
        if named.is_empty() {
            return;
        }

        for chat in &named {
            self.linked.entry(*chat).or_default();
        }

        let tags = BTreeSet::new();
        let all = own.connection().request(Command::ListChats { tags });
        cx.spawn(async move |this, cx| {
            let Ok(Reply::Chats(all)) = all.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let mut all: BTreeMap<_, _> =
                    all.into_iter().map(|chat| (chat.chat, chat)).collect();
                for chat in named {
                    this.linked.insert(chat, all.remove(&chat));
                }

                cx.notify();
            });
        })
        .detach();
    }

    pub fn network<'a>(&self, cx: &'a App) -> Option<&'a Network> {
        match self.chats.read(cx).network() {
            Membership::In(network) => Some(network),
            Membership::Unknown | Membership::Alone => None,
        }
    }

    /// The groups, by name with No Group last.
    pub fn groups(&self, cx: &App) -> Vec<(Option<GroupId>, Group)> {
        self.network(cx)
            .map(|network| network.groups().to_vec())
            .unwrap_or_default()
    }

    pub fn group_name(&self, group: Option<GroupId>, cx: &App) -> String {
        let known = self.network(cx).and_then(|network| network.group(group));
        known.map_or_else(
            || {
                if group.is_some() {
                    "Unknown group"
                } else {
                    "No Group"
                }
                .to_owned()
            },
            |group| group.name.clone(),
        )
    }

    pub fn colour(&self, group: Option<GroupId>, cx: &App) -> Hsla {
        let known = group.and_then(|group| self.network(cx)?.group(Some(group)));
        known.map_or_else(|| rgb(NO_GROUP).into(), |group| group_colour(&group.colour))
    }

    pub fn machine_name(&self, machine: &MachineId, cx: &App) -> String {
        let chats = self.chats.read(cx);
        let name = chats.machine_name(machine).map(ToOwned::to_owned);
        name.unwrap_or_else(|| "a machine out of reach".to_owned())
    }

    /// The route an agent runs on next. A person may have chosen another one in
    /// its chat than its duty names.
    pub fn route(&self, id: AgentId, cx: &App) -> Option<RouteId> {
        let kept = self.book().agents.get(&id)?;
        let agent = &kept.value;
        let chat = self.chats.read(cx).chat(agent.chat);
        let is_passed_on = agent.chat_route == agent.duty.route;
        let in_chat = chat
            .and_then(|chat| chat.next_route())
            .and_then(|next| next.route)
            .filter(|_| is_passed_on);
        let group = kept.group();
        let network = self.network(cx);
        in_chat
            .or(agent.duty.route)
            .or_else(|| network?.default_route(group))
    }

    pub fn route_name(&self, route: Option<RouteId>, cx: &App) -> String {
        let known = route.and_then(|route| self.network(cx)?.route(route));
        known.map_or_else(|| "No route".to_owned(), |route| route.name.clone())
    }

    /// Whether the agents of a group may start others.
    pub fn start_rule(&self, group: Option<GroupId>, cx: &App) -> Rule {
        let saved = || {
            let network = self.network(cx)?;
            Some(saved_rule(network.group(group)?))
        };
        let chosen = self.rules.get(&group).copied();
        chosen.or_else(saved).unwrap_or(Kind::Start.start_rule())
    }

    pub fn set_start_rule(&mut self, group: Option<GroupId>, rule: Rule, cx: &mut Context<Self>) {
        let network = self.network(cx);
        let Some(mut changed) = network.and_then(|network| network.group(group)).cloned() else {
            return;
        };

        let rules = changed.tools.entry(server()).or_default();
        rules.insert(START_AGENT.to_owned(), rule);
        self.rules.insert(group, rule);
        let value = RawJson::of(&changed).expect("a group is plain JSON");
        let change = Command::ChangeSettings {
            changes: vec![(SettingId::Group(group), Some(value))],
        };
        let answer = self.chats.read(cx).connection().request(change);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                let is_newest = this.rules.get(&group) == Some(&rule);
                if let Err(error) = answer
                    && is_newest
                {
                    this.rules.remove(&group);
                    cx.emit(Refused {
                        deed: Deed::SetStartRule(group, rule),
                        message: error.to_string(),
                    });
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn forget_saved_rules(&mut self, cx: &App) {
        let mut rules = std::mem::take(&mut self.rules);
        if let Some(network) = self.network(cx) {
            rules.retain(|group, rule| {
                let saved = network.group(*group).map(saved_rule);
                saved.is_some_and(|saved| saved != *rule)
            });
        }

        self.rules = rules;
    }
}

fn server() -> McpServerId {
    McpServerId::of_app(&AppId::new(TAG))
}

fn saved_rule(group: &Group) -> Rule {
    group.tool_rule(server(), START_AGENT, Some(Kind::Start))
}
