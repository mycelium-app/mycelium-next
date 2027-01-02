#![allow(clippy::unwrap_used, dead_code)]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    path::PathBuf,
    rc::Rc,
};

use artefacts_client::{
    API, AccessRequest, Artefact, Collection, Comment, Connection as Matching, Page, Sharing,
    Version,
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Decorations, ElementId, Pixels, TestAppContext, Tiling,
    VisualTestContext, Window,
    base::Root,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use jiff::{Timestamp as Moment, tz::TimeZone};
use runtime_client::{Answer, Connection, Request as ToRuntime, Update, desktop::Served};
use runtime_protocol::{
    app::{self, ChannelId},
    client::RequestError,
    command::{
        ChatSummary, Command, CommandError, ErrorReason, FromServer, HarnessSummary,
        MachineSummary, Reply as RuntimeReply, StartChat,
    },
    git::{
        Forge, FoundRepository, GIT_TOOL_NAMES, GIT_TOOLS, GitRules, GitTool, GitToolNames,
        GitTools, PushRule, Reply as NetworkReply, Repository as GitRepository,
        Request as NetworkRequest,
    },
    id::{
        AccountId, ChatId, GitToolId, GroupId, HarnessId, MachineId, McpServerId, ModelId,
        Position, RouteId, Tag, Term, Timestamp,
    },
    import::{SignIn, Status as ImportStatus},
    log::{ChatFolder, Entry, Event, Status},
    mcp::{PersonAccess, PersonState, ServerState, ServerStatus},
    notifications::Request as Notification,
    person::{self, Part, RequestId},
    raw::RawJson,
    settings::{
        Group, GroupPolicy, Machine, McpServer, McpServerKind, PlaceChoice, Role, Route,
        RouteChoice, RouteStep, Rule, SettingId,
    },
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::sync::{mpsc, oneshot};
use ui_chat::{chats::Chats, outbox::Outbox, view::SIZES};
use uuid::Uuid;
use workspaces_app::window::{self, WorkspacesWindow};
use workspaces_protocol::{
    TAG, files, git, import,
    message::{Change, FromWindow, Reply, Request, TerminalId, ToWindow},
    record::{Item, Key},
};

/// 28 December 2026, 22:00 UTC.
pub const NOW: u64 = 1_798_495_200_000;

/// The Git repository in the folder of every workspace.
pub struct Repository {
    pub state: git::State,
    pub diffs: Vec<git::FileDiff>,
    pub commits: Vec<git::CommitSummary>,
    pub branches: Vec<git::Branch>,
    pub stack: Vec<git::StackBranch>,
    pub pull_requests: Result<git::Reply, String>,
    /// The answers to the next changes. After them, each is answered with the state.
    pub answers: VecDeque<Result<git::Reply, String>>,
    /// Changes wait for [`World::finish_git`].
    pub holds: bool,
    pub asked: Vec<git::Request>,
    held: Vec<(ChannelId, u64)>,
}

impl Default for Repository {
    fn default() -> Self {
        Self {
            state: git::State::NoRepository,
            diffs: Vec::new(),
            commits: Vec::new(),
            branches: Vec::new(),
            stack: Vec::new(),
            pull_requests: Ok(git::Reply::PullRequests(None)),
            answers: VecDeque::new(),
            holds: false,
            asked: Vec::new(),
            held: Vec::new(),
        }
    }
}

impl Repository {
    /// `None` while it is held.
    fn answer(&mut self, request: git::Request) -> Option<Result<git::Reply, String>> {
        use git::{Reply, Request};
        self.asked.push(request.clone());
        Some(Ok(match request {
            Request::Read => Reply::State(self.state.clone()),
            Request::Diff { path, .. } => {
                let diff = self.diffs.iter().find(|diff| diff.path == path);
                let empty = git::FileDiff {
                    path,
                    old_path: None,
                    hunks: Vec::new(),
                    is_cut: false,
                    is_binary: false,
                };
                Reply::Diff(diff.cloned().unwrap_or(empty))
            }
            Request::DiffAll(_) | Request::ShowCommit { .. } => Reply::Diffs(self.diffs.clone()),
            Request::History { .. } => Reply::Commits {
                commits: self.commits.clone(),
                has_more: false,
            },
            Request::Branches => Reply::Branches(self.branches.clone()),
            Request::Stack => Reply::Stack(self.stack.clone()),
            Request::PullRequests => return Some(self.pull_requests.clone()),
            _ if self.holds => return None,
            _ => return Some(self.next_answer()),
        }))
    }

    fn next_answer(&mut self) -> Result<git::Reply, String> {
        let next = self.answers.pop_front();
        next.unwrap_or_else(|| Ok(git::Reply::State(self.state.clone())))
    }
}

/// Mycelium Artefacts as Runtime and the person have it. A change is taken and changes
/// nothing here. What is made is the first of the artefacts or pages.
#[derive(Default)]
pub struct Artefacts {
    /// The servers of Runtime.
    pub servers: Vec<ServerStatus>,
    pub collections: Vec<Collection>,
    pub access_requests: Vec<AccessRequest>,
    pub connections: Vec<Matching>,
    pub artefacts: Vec<Artefact>,
    pub pages: Vec<Page>,
    pub text: String,
    pub comments: Vec<Comment>,
    pub versions: Vec<Version>,
    pub sharing: Option<Sharing>,
    /// Every change is refused with this.
    pub refuses: Option<String>,
    /// Nothing can be read.
    pub is_out_of_order: bool,
    /// The channel closes right after the answer to a change.
    pub closes_after_change: bool,
    /// The method and path of each request, with its body.
    pub asked: Vec<(String, Vec<u8>)>,
    /// The sizes of the parts of the bodies.
    pub parts: Vec<usize>,
    /// The person channels that were opened, oldest first.
    pub opened: Vec<(ChannelId, McpServerId)>,
    /// Those that the window closed.
    pub closed: Vec<ChannelId>,
    follows: Vec<(ChannelId, RequestId)>,
    receiving: HashMap<(ChannelId, RequestId), Receiving>,
}

struct Receiving {
    method: String,
    path: String,
    length: u64,
    body: Vec<u8>,
}

impl Artefacts {
    fn answer(&self, method: &str, path: &str) -> (u16, Vec<u8>) {
        if method != "GET"
            && let Some(reason) = &self.refuses
        {
            let refusal = json!({ "code": "refused", "message": reason });
            return (403, serde_json::to_vec(&refusal).unwrap());
        }

        if method == "GET" && self.is_out_of_order {
            let refusal = json!({ "code": "broken", "message": "Artefacts is out of order" });
            return (500, serde_json::to_vec(&refusal).unwrap());
        }

        let path = path.split('?').next().unwrap_or_default();
        let parts: Vec<&str> = path.split('/').skip(1).collect();
        let answer = match (method, parts.as_slice()) {
            ("GET", ["collections"]) => json!(self.collections),
            ("GET", ["access-requests"]) => json!(self.access_requests),
            ("GET", ["connections"]) => json!(self.connections),
            ("GET", ["artefacts"]) => json!(self.artefacts),
            ("GET", ["pages"]) => json!(self.pages),
            ("GET", ["pages", _] | ["pages", _, "versions", _]) => json!({ "body": self.text }),
            ("GET", ["artefacts", _, "versions", _, _]) => {
                return (200, self.text.clone().into_bytes());
            }
            ("GET", [_, _, "versions"]) => json!(self.versions),
            ("GET", ["comments", _, _]) => json!(self.comments),
            ("GET", ["access", _, _]) => {
                json!({ "readers": self.sharing.as_ref().unwrap().access })
            }
            ("GET", ["addresses", _, _]) => json!(self.sharing.as_ref().unwrap().link),
            ("GET", ["groups"]) => json!(self.sharing.as_ref().unwrap().groups),
            ("POST", ["pages"]) => json!({ "id": self.pages[0].id }),
            ("POST", ["artefacts"] | ["artefacts", "upload"]) => {
                json!({ "id": self.artefacts[0].id })
            }
            ("POST", ["collections"]) => json!({ "id": Uuid::new_v4() }),
            _ => json!({}),
        };
        (200, serde_json::to_vec(&answer).unwrap())
    }
}

/// What a Git server answers about the repositories that it holds.
#[derive(Clone, Debug)]
pub enum Repositories {
    /// These addresses, held until the test lets them go.
    Held(Vec<&'static str>),
    Found(Vec<&'static str>),
    Refused(ErrorReason),
}

/// The window, with a Runtime and the servers of Workspaces that the test plays.
pub struct World {
    pub list: Vec<ChatSummary>,
    /// Empty if this machine is in no network.
    pub machines: Vec<MachineSummary>,
    /// The agents that Runtime knows.
    pub harnesses: Vec<HarnessSummary>,
    pub settings: Vec<(SettingId, RawJson)>,
    pub records: Vec<(Option<GroupId>, Key, Item)>,
    pub branches: Vec<(ChatId, String)>,
    pub folders: HashMap<String, Vec<String>>,
    pub git: Repository,
    /// What each Git server answers about its repositories.
    pub repositories: HashMap<GitToolId, Repositories>,
    /// The search that was asked of each Git server, in the order it was asked.
    pub searches: Vec<(GitToolId, String)>,
    pub artefacts: Artefacts,
    /// What is in each folder of a workspace, and the text of each file.
    pub tree: HashMap<String, Vec<files::Entry>>,
    pub texts: HashMap<String, String>,
    /// How many were opened. They count from 1.
    pub terminals: u64,
    /// The app that changes the settings of Runtime.
    pub settings_program: PathBuf,
    /// Every change is refused with this.
    pub refuses: Option<String>,
    /// Why no server can be opened.
    pub closed_for: Option<&'static str>,
    /// What Runtime says of the sign-in to Mycelium, the last one from then on.
    pub sign_ins: VecDeque<SignIn>,
    /// What the server answers about an import, one after the other.
    pub imports: VecDeque<Result<import::Answer, String>>,
    /// The chats of assistants that the window had started.
    pub starts: Vec<ChatId>,
    /// No request is answered while it is set.
    pub is_silent: bool,
    /// What the window asked of the servers, with the machine.
    pub asked: Vec<(Option<MachineId>, Request)>,
    /// What it asked of Runtime besides.
    pub commands: Vec<Command>,
    /// The desktops that the window opened, oldest first.
    pub desktops: Vec<Served>,
    /// Kept, because a dropped one looks like a lost connection.
    unanswered: Vec<oneshot::Sender<Answer>>,
    /// The answers to Git servers that wait for [`World::answer_repositories`].
    held_repositories: Vec<(GitToolId, String, oneshot::Sender<Answer>)>,
    channels: Vec<Option<MachineId>>,
    requests: mpsc::UnboundedReceiver<ToRuntime>,
    updates: mpsc::UnboundedSender<Update>,
    window: Option<AnyWindowHandle>,
    files: TempDir,
}

impl World {
    pub fn new(list: Vec<ChatSummary>) -> Self {
        let (_, requests) = mpsc::unbounded_channel();
        let (updates, _) = mpsc::unbounded_channel();
        Self {
            list,
            machines: Vec::new(),
            harnesses: Vec::new(),
            settings: Vec::new(),
            records: Vec::new(),
            branches: Vec::new(),
            folders: HashMap::new(),
            git: Repository::default(),
            repositories: HashMap::new(),
            searches: Vec::new(),
            artefacts: Artefacts::default(),
            tree: HashMap::from([(String::new(), Vec::new())]),
            texts: HashMap::new(),
            terminals: 0,
            settings_program: "/nowhere/runtime_app".into(),
            refuses: None,
            closed_for: None,
            sign_ins: VecDeque::new(),
            imports: VecDeque::new(),
            starts: Vec::new(),
            is_silent: false,
            asked: Vec::new(),
            commands: Vec::new(),
            desktops: Vec::new(),
            unanswered: Vec::new(),
            held_repositories: Vec::new(),
            channels: Vec::new(),
            requests,
            updates,
            window: None,
            files: tempfile::tempdir().unwrap(),
        }
    }

    /// Opens the window, and lets it connect.
    pub fn open(&mut self, width: Pixels, cx: &mut TestAppContext) {
        let (outbox, saving) = Outbox::open(self.files.path().join("unsent")).unwrap();
        cx.background_executor.spawn(saving).detach();
        let (connection, requests) = Connection::new();
        let (updates, received) = mpsc::unbounded_channel();
        self.requests = requests;
        self.updates = updates;
        let chats = cx.new(|cx| Chats::new(connection, received, outbox, Tag::new(TAG), cx));
        let look = self.files.path().join("appearance.json");
        cx.update(gpui_kit::init);
        cx.update(|cx| ui_appearance::init(look, SIZES, cx));
        cx.update(window::init);
        let settings = self.settings_program.clone();
        let now = Moment::from_millisecond(NOW.try_into().unwrap()).unwrap();
        let now = Rc::new(move || now.to_zoned_datetime(TimeZone::UTC));
        let window = cx.open_window(size(width, px(800.)), |window, cx| {
            let view = cx.new(|cx| WorkspacesWindow::new(chats, settings, now, window, cx));
            Root::new(view, window, cx)
        });
        self.window = Some(window.into());
        self.updates.send(Update::Connected).unwrap();
        self.settle(cx);
    }

    /// Adds the Git servers that chats may clone from, each with the address that it is
    /// known by and what the group may fetch from it. Returns their IDs in that order.
    pub fn git_tools(&mut self, tools: &[(&str, Rule)]) -> Vec<GitToolId> {
        let mut servers = BTreeMap::new();
        let mut ids = Vec::new();
        for (address, fetch) in tools {
            let rules = GitRules {
                fetch: *fetch,
                push: PushRule::Deny,
                delete: Rule::Deny,
            };
            let tool = GitTool {
                forge: Forge::GitHub,
                address: (*address).to_owned(),
                ssh_addresses: BTreeSet::new(),
                rules: BTreeMap::new(),
                no_group_rules: rules,
            };
            let id = GitToolId::generate();
            servers.insert(id, tool);
            ids.push(id);
        }

        let setting = RawJson::of(&GitTools(servers)).unwrap();
        self.settings
            .push((SettingId::Named(GIT_TOOLS.to_owned()), setting));
        ids
    }

    pub fn name_git_tool(&mut self, tool: GitToolId, name: &str) {
        let names = GitToolNames(BTreeMap::from([(tool, name.to_owned())]));
        let id = SettingId::Named(GIT_TOOL_NAMES.to_owned());
        self.settings.push((id, RawJson::of(&names).unwrap()));
    }

    /// Answers the Git servers that were held, and only that one if it is given.
    pub fn answer_repositories(&mut self, tool: Option<GitToolId>, cx: &mut TestAppContext) {
        let held = std::mem::take(&mut self.held_repositories);
        for (held_tool, search, answer) in held {
            let is_answered = tool.is_none_or(|tool| tool == held_tool);
            if !is_answered {
                self.held_repositories.push((held_tool, search, answer));
                continue;
            }

            let reply = self.repositories_reply(held_tool, &search);
            let _ = answer.send(reply);
        }

        self.settle(cx);
    }

    fn repositories_reply(
        &self,
        tool: GitToolId,
        search: &str,
    ) -> Result<RuntimeReply, RequestError> {
        let served = self.repositories.get(&tool).cloned();
        let found = match served {
            Some(Repositories::Refused(reason)) => {
                let message = "The server refused the repositories".to_owned();
                return Err(RequestError::Refused(CommandError { reason, message }));
            }
            Some(Repositories::Found(found) | Repositories::Held(found)) => found,
            None => Vec::new(),
        };
        let wanted = search.to_lowercase();
        let found: Vec<FoundRepository> = found
            .into_iter()
            .map(|address| found_repository(tool, address))
            .filter(|found| found.name.to_lowercase().contains(&wanted))
            .collect();
        let next = None;
        Ok(RuntimeReply::Git(NetworkReply::Repositories {
            found,
            next,
        }))
    }

    /// What the window told the server about what it has in front.
    pub fn told(&mut self) -> Vec<Notification> {
        let mut told = Vec::new();
        for command in std::mem::take(&mut self.commands) {
            if let Command::Notifications(request) = command {
                told.push(request);
            }
        }

        told
    }

    /// Answers what the window asks, until it asks nothing more.
    pub fn settle(&mut self, cx: &mut TestAppContext) {
        loop {
            cx.run_until_parked();
            let Ok(request) = self.requests.try_recv() else {
                return;
            };
            match request {
                ToRuntime::Command { command, answer } => self.answer(command, answer),
                ToRuntime::Desktop(served) => self.desktops.push(served),
                _ => {}
            }
        }
    }

    fn answer(&mut self, command: Command, answer: oneshot::Sender<Answer>) {
        let reply = match command {
            Command::FollowChats { .. } => RuntimeReply::Chats(self.list.clone()),
            Command::ListHarnesses => RuntimeReply::Harnesses(self.harnesses.clone()),
            Command::FollowNetwork => RuntimeReply::Done,
            Command::ListMachines => RuntimeReply::Machines(self.machines.clone()),
            Command::ReadSettings => RuntimeReply::Settings(self.settings.clone()),
            Command::App(app::Command::OpenChannel { machine, .. }) => {
                if let Some(reason) = self.closed_for {
                    let _ = answer.send(Err(RequestError::Refused(CommandError {
                        reason: ErrorReason::Unavailable,
                        message: reason.to_owned(),
                    })));
                    return;
                }

                self.channels.push(machine);
                let channel = ChannelId(self.channels.len().try_into().unwrap());
                RuntimeReply::App(app::Reply::ChannelOpened { channel })
            }
            Command::App(app::Command::Send { channel, message }) => {
                let _ = answer.send(Ok(RuntimeReply::Done));
                if self.is_person_channel(channel) {
                    self.serve_person(channel, message.read().unwrap());
                } else {
                    self.serve(channel, message.read().unwrap());
                }

                return;
            }
            Command::ImportChats(_) => {
                let sign_in = self.sign_ins.front().cloned().unwrap_or_default();
                if self.sign_ins.len() > 1 {
                    self.sign_ins.pop_front();
                }

                self.commands.push(command);
                RuntimeReply::ChatImport(ImportStatus {
                    sign_in,
                    ..ImportStatus::default()
                })
            }
            Command::ListMcpServers => RuntimeReply::McpServers(self.artefacts.servers.clone()),
            Command::Git(NetworkRequest::ListRepositories(search)) => {
                self.searches.push((search.tool, search.search.clone()));
                let held = matches!(
                    self.repositories.get(&search.tool),
                    Some(Repositories::Held(_))
                );
                if held {
                    self.held_repositories
                        .push((search.tool, search.search, answer));
                    return;
                }

                let reply = self.repositories_reply(search.tool, &search.search);
                let _ = answer.send(reply);
                return;
            }
            Command::App(app::Command::OpenPersonChannel { server }) => {
                self.channels.push(None);
                let channel = ChannelId(self.channels.len().try_into().unwrap());
                self.artefacts.opened.push((channel, server));
                RuntimeReply::App(app::Reply::ChannelOpened { channel })
            }
            Command::App(app::Command::CloseChannel { channel })
                if self.is_person_channel(channel) =>
            {
                self.artefacts.closed.push(channel);
                RuntimeReply::Done
            }
            other => {
                self.commands.push(other);
                self.unanswered.push(answer);
                return;
            }
        };
        let _ = answer.send(Ok(reply));
    }

    fn is_person_channel(&self, channel: ChannelId) -> bool {
        let mut opened = self.artefacts.opened.iter();
        opened.any(|(known, _)| *known == channel)
    }

    fn serve_person(&mut self, channel: ChannelId, message: person::FromWindow) {
        if self.is_silent {
            return;
        }

        match message {
            person::FromWindow::Follow { id } => {
                self.artefacts.follows.push((channel, id));
                self.say(channel, &person::ToWindow::Following { id });
            }
            person::FromWindow::Request {
                id,
                method,
                path,
                length,
                ..
            } => {
                let body = Vec::new();
                let receiving = Receiving {
                    method,
                    path,
                    length,
                    body,
                };
                self.artefacts.receiving.insert((channel, id), receiving);
                self.answer_person(channel, id);
            }
            person::FromWindow::Body { id, bytes } => {
                self.artefacts.parts.push(bytes.0.len());
                if let Some(receiving) = self.artefacts.receiving.get_mut(&(channel, id)) {
                    receiving.body.extend(bytes.0);
                }

                self.say(channel, &person::ToWindow::Received { id });
                self.answer_person(channel, id);
            }
            person::FromWindow::Cancel { id } => {
                self.artefacts
                    .follows
                    .retain(|follow| *follow != (channel, id));
                self.artefacts.receiving.remove(&(channel, id));
            }
            person::FromWindow::Received { .. } => {}
        }
    }

    /// Answers a request once its whole body is there.
    fn answer_person(&mut self, channel: ChannelId, id: RequestId) {
        let receiving = self.artefacts.receiving.get(&(channel, id));
        let is_whole = receiving.is_some_and(|it| it.body.len() as u64 >= it.length);
        if !is_whole {
            return;
        }

        let Receiving {
            method, path, body, ..
        } = self.artefacts.receiving.remove(&(channel, id)).unwrap();
        let (status, answer) = self.artefacts.answer(&method, &path);
        let closes = self.artefacts.closes_after_change && method != "GET";
        self.artefacts
            .asked
            .push((format!("{method} {path}"), body));
        let (content_type, length) = (None, None);
        let begin = person::ToWindow::Answer {
            id,
            status,
            content_type,
            length,
        };
        self.say(channel, &begin);
        let bytes = Part(answer);
        self.say(channel, &person::ToWindow::Body { id, bytes });
        self.say(channel, &person::ToWindow::Finished { id });
        if closes {
            let reason = None;
            self.receive(FromServer::App(app::Event::ChannelClosed {
                channel,
                reason,
            }));
        }
    }

    fn serve(&mut self, channel: ChannelId, FromWindow { id, request }: FromWindow) {
        let place = usize::try_from(channel.0).unwrap() - 1;
        let on = self.channels[place].clone();
        self.asked.push((on, request.clone()));
        if self.is_silent {
            return;
        }

        let result = match request {
            Request::Follow => {
                for (group, key, item) in self.records.clone() {
                    self.say(channel, &ToWindow::Item { group, key, item });
                }

                Ok(Reply::Done)
            }
            Request::StartAssistant { assistant, .. } => match &self.refuses {
                Some(reason) => Err(reason.clone()),
                None => {
                    let chat = assistant.first_chat();
                    self.starts.push(chat);
                    Ok(Reply::Started { chat })
                }
            },
            Request::Change(_) => match &self.refuses {
                Some(reason) => Err(reason.clone()),
                None => Ok(Reply::Done),
            },
            Request::Branches { chats } => {
                let mut branches = self.branches.clone();
                branches.retain(|(chat, _)| chats.contains(chat));
                Ok(Reply::Branches(branches))
            }
            Request::Folders { path } => {
                let path = path.unwrap_or_else(|| "/home/sam".to_owned());
                match self.folders.get(&path) {
                    Some(folders) => Ok(Reply::Folders {
                        folders: folders.clone(),
                        path,
                    }),
                    None => Err(format!("There is no folder {path}")),
                }
            }
            Request::OpenTerminal { .. } => {
                self.terminals += 1;
                Ok(Reply::Terminal(TerminalId(self.terminals)))
            }
            Request::Watch { .. }
            | Request::Type { .. }
            | Request::Resize { .. }
            | Request::Shown { .. }
            | Request::CloseTerminal { .. } => Ok(Reply::Done),
            Request::Git { request, .. } => match self.git.answer(request) {
                Some(answer) => answer.map(Reply::Git),
                None => {
                    self.git.held.push((channel, id));
                    return;
                }
            },
            Request::FindToImport | Request::Import(_) => {
                let answer = self.imports.pop_front();
                let answer = answer.unwrap_or(Err("The test does not answer this".to_owned()));
                answer.map(Reply::Import)
            }
            Request::Files { request, .. } => self.read_files(request).map(Reply::Files),
            _ => Err("The test does not answer this".to_owned()),
        };
        self.say(channel, &ToWindow::Answer { id, result });
    }

    fn read_files(&self, request: files::Request) -> Result<files::Reply, String> {
        match request {
            files::Request::List { path } => {
                let entries = self.tree.get(&path).cloned();
                entries
                    .map(files::Reply::Entries)
                    .ok_or("It is gone".to_owned())
            }
            files::Request::Preview { path } => {
                let text = self.texts.get(&path).cloned().ok_or("It is gone")?;
                let is_cut = false;
                Ok(files::Reply::Preview(files::Preview::Text { text, is_cut }))
            }
            files::Request::Read { path, from } => {
                let text = self.texts.get(&path).ok_or("It is gone")?;
                let rest = text.as_bytes().get(usize::try_from(from).unwrap()..);
                Ok(files::Reply::Part {
                    bytes: BASE64.encode(rest.unwrap_or_default()),
                    size: u64::try_from(text.len()).unwrap(),
                })
            }
        }
    }

    /// Answers the changes to Git that were held.
    pub fn finish_git(&mut self, cx: &mut TestAppContext) {
        for (channel, id) in std::mem::take(&mut self.git.held) {
            let result = self.git.next_answer().map(Reply::Git);
            self.say(channel, &ToWindow::Answer { id, result });
        }

        self.settle(cx);
    }

    pub fn say(&self, channel: ChannelId, message: &impl Serialize) {
        self.receive(FromServer::App(app::Event::Message {
            channel,
            message: RawJson::of(message).unwrap(),
        }));
    }

    pub fn receive(&self, message: FromServer) {
        self.updates.send(Update::Message(message)).unwrap();
    }

    /// Adds these entries to the log of a chat, from this position.
    pub fn log(&self, chat: ChatId, first: u64, events: Vec<Event>) {
        let entries = (first..).zip(events).map(|(position, event)| Entry {
            position: Position(position),
            term: Term::FIRST,
            at: Timestamp(NOW),
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        });
        self.receive(FromServer::Entries {
            chat,
            entries: entries.collect(),
        });
    }

    /// Refuses the last command that the window asked and nobody has answered.
    pub fn refuse_last(&mut self, message: &str) {
        let Some(answer) = self.unanswered.pop() else {
            return;
        };

        let error = CommandError {
            reason: ErrorReason::Unavailable,
            message: message.to_owned(),
        };
        let _ = answer.send(Err(RequestError::Refused(error)));
    }

    /// Every channel to a server of Workspaces closes.
    pub fn close_servers(&mut self, cx: &mut TestAppContext) {
        let channels = (1..=self.channels.len()).map(|id| ChannelId(id.try_into().unwrap()));
        for channel in channels.filter(|channel| !self.is_person_channel(*channel)) {
            let reason = None;
            self.receive(FromServer::App(app::Event::ChannelClosed {
                channel,
                reason,
            }));
        }

        self.settle(cx);
    }

    pub fn reconnect(&mut self, cx: &mut TestAppContext) {
        let lost = runtime_client::Lost {
            reason: "Runtime was restarted".to_owned(),
            remedy: None,
        };
        self.updates.send(Update::Disconnected(lost)).unwrap();
        self.settle(cx);
        self.updates.send(Update::Connected).unwrap();
        self.settle(cx);
    }

    /// Does something, and answers what the window asks because of it.
    pub fn act<R>(
        &mut self,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> R {
        self.settle(cx);
        let result = cx.update_window(self.window.unwrap(), |_, window, cx| {
            window.render_frame(cx);
            act(window, cx)
        });
        self.settle(cx);
        result.unwrap()
    }

    pub fn sees(&mut self, label: &str, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, _| !window.find_all_by_label(label).is_empty())
    }

    /// What the window tells a screen reader.
    pub fn heard(&mut self, cx: &mut TestAppContext) -> Map<String, Value> {
        VisualTestContext::from_window(self.window.unwrap(), cx)
            .simulate_accessibility_activation();
        let tree = self.act(cx, |window, _| window.debug_a11y_tree_json());
        let mut tree: Value = serde_json::from_str(&tree.unwrap()).unwrap();
        let nodes = tree["nodes"].as_object_mut().unwrap();
        nodes
            .iter_mut()
            .map(|(id, node)| {
                let mut told = node["aria"].take();
                told["children"] = node["children"].take();
                (id.clone(), told)
            })
            .collect()
    }

    /// The window draws its own buttons to close it and so on. Returns where they begin.
    pub fn draw_window_buttons(&mut self, cx: &mut TestAppContext) -> Pixels {
        let tiling = Tiling::tiled();
        let decorations = Decorations::Client { tiling };
        cx.simulate_window_decorations_change(self.window.unwrap(), decorations);
        self.act(cx, |window, _| {
            window.find_by_label("Minimize").bounds().left()
        })
    }

    /// Which of these are not there, or not whole inside the window.
    pub fn cut_off<'a>(
        &mut self,
        labels: &[&'a str],
        width: Pixels,
        cx: &mut TestAppContext,
    ) -> Vec<&'a str> {
        self.act(cx, |window, _| {
            let is_cut = |label: &str| {
                let found = window.find_all_by_label(label);
                let is_inside = found.iter().all(|found| {
                    let bounds = found.bounds();
                    bounds.left() >= px(0.) && bounds.right() <= width
                });
                found.is_empty() || !is_inside
            };
            let labels = labels.iter().copied();
            labels.filter(|label| is_cut(label)).collect()
        })
    }

    pub fn open_workspace(&mut self, chat: ChatId, cx: &mut TestAppContext) {
        let id = ElementId::Name(format!("workspace-{chat}").into());
        self.act(cx, |window, cx| window.click(id, cx));
    }

    pub fn click(&mut self, label: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| {
            let place = window.find_by_label(label).bounds().center();
            window.drag(place, place, cx);
        });
    }

    pub fn type_text(&mut self, text: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.input(text, cx));
    }

    pub fn press(&mut self, key: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.press(key, cx));
    }

    /// Puts a machine into the network.
    pub fn add_machine(&mut self, (summary, setting): (MachineSummary, Setting)) {
        self.machines.push(summary);
        self.settings.push(setting);
    }

    /// This machine is atlas, and Runtime has a server of Artefacts that the person
    /// signed in to.
    pub fn sign_in(&mut self) {
        self.add_machine(machine("atlas", true, Role::ControlPlane));
        self.artefacts.servers = vec![server(PersonState::SignedIn)];
    }

    /// Gives a server of Runtime its name.
    pub fn name_server(&mut self, server: McpServerId, name: &str) {
        let kind = McpServerKind::Http {
            allow_private_addresses: false,
            client_id: None,
            mentions: false,
        };
        let name = name.to_owned();
        let setting = RawJson::of(&McpServer { name, kind }).unwrap();
        self.settings.push((SettingId::McpServer(server), setting));
    }

    /// The bodies of the requests to Artefacts with this method and path, as JSON.
    pub fn sent(&self, line: &str) -> Vec<Value> {
        let asked = self.artefacts.asked.iter();
        let bodies = asked.filter(|(asked, _)| asked == line);
        bodies
            .map(|(_, body)| serde_json::from_slice(body).unwrap_or(Value::Null))
            .collect()
    }

    /// Artefacts says that something changed.
    pub fn change_artefacts(&mut self, cx: &mut TestAppContext) {
        for (channel, id) in self.artefacts.follows.clone() {
            let text = json!({ "type": "page" }).to_string();
            self.say(channel, &person::ToWindow::Changed { id, text });
        }

        self.settle(cx);
    }

    /// The changes that the window asked for, oldest first.
    pub fn changes(&self) -> Vec<Change> {
        let changes = self.asked.iter().filter_map(|(_, request)| match request {
            Request::Change(change) => Some(change.clone()),
            _ => None,
        });
        changes.collect()
    }
}

/// A window on atlas that can start chats in No Group.
pub fn ready_to_start(list: Vec<ChatSummary>) -> World {
    let route = RouteId::generate();
    let everyday = Route {
        name: "Everyday".to_owned(),
        steps: vec![RouteStep {
            choices: vec![RouteChoice {
                harness: HarnessId::new("claude"),
                model: ModelId::new("large"),
                account: AccountId::generate(),
                effort: None,
            }],
        }],
    };
    let (atlas, setting) = machine("atlas", true, Role::ControlPlane);
    let group = Group {
        name: "No Group".to_owned(),
        icon: String::new(),
        colour: String::new(),
        machines: [atlas.machine.clone()].into(),
        move_when_offline: false,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: [route].into(),
        default_route: Some(route),
        tools: Default::default(),
        server_rules: Default::default(),
        readers: Default::default(),
    };
    let mut world = World::new(list);
    world.add_machine((atlas, setting));
    world.settings.extend([
        (SettingId::Route(route), RawJson::of(&everyday).unwrap()),
        (SettingId::Group(None), RawJson::of(&group).unwrap()),
    ]);
    world
}

/// The chat that the window started first.
pub fn started(world: &World) -> &StartChat {
    let mut starts = world.commands.iter().filter_map(|command| match command {
        Command::StartChat(start) => Some(start),
        _ => None,
    });
    starts.next().unwrap()
}

/// Has the app that changes settings write down what it was started with.
pub fn record_settings(world: &mut World) -> (TempDir, PathBuf) {
    use std::{fs, os::unix::fs::PermissionsExt};

    let folder = tempfile::tempdir().unwrap();
    let (said, app) = (folder.path().join("said"), folder.path().join("settings"));
    let made = std::process::Command::new("mkfifo")
        .arg(&said)
        .status()
        .unwrap();
    assert!(made.success());
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", said.display());
    fs::write(&app, script).unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
    world.settings_program = app;
    (folder, said)
}

/// A repository of a Git server, with its name as the server gives it.
pub fn found_repository(tool: GitToolId, address: &str) -> FoundRepository {
    let repository = GitRepository {
        tool,
        address: address.to_owned(),
    };
    let path = address.split_once("://").map_or(address, |(_, rest)| rest);
    let name = path.split_once('/').map_or("", |(_, name)| name);
    FoundRepository {
        repository,
        name: name.to_owned(),
    }
}

/// A workspace that was last active some minutes ago.
pub fn workspace(title: &str, folder: &str, status: Status, minutes: u64) -> ChatSummary {
    ChatSummary {
        chat: ChatId::generate(),
        title: Some(title.to_owned()),
        group: None,
        machine: None,
        place: PlaceChoice::default(),
        folder: ChatFolder::Chosen(folder.to_owned()),
        path: Some(folder.to_owned()),
        agent: None,
        tags: [Tag::new(TAG)].into(),
        status,
        last_active: Timestamp(NOW - minutes * 60_000),
        archived: false,
        repository: None,
    }
}

pub fn machine(name: &str, is_this_machine: bool, role: Role) -> (MachineSummary, Setting) {
    let id = MachineId::new(format!("{name}-id"));
    let summary = MachineSummary {
        machine: id.clone(),
        name: name.to_owned(),
        is_this_machine,
        is_online: true,
        is_resting: false,
        version: None,
        joined_at: None,
        offline_since: None,
        links: Vec::new(),
        chats: None,
        sandbox_gaps: Vec::new(),
        harness_versions: Default::default(),
        updates: None,
    };
    let setting = Machine {
        name: name.to_owned(),
        role,
        can_change_settings: true,
        vnc: false,
    };
    let setting = (SettingId::Machine(id), RawJson::of(&setting).unwrap());
    (summary, setting)
}

pub type Setting = (SettingId, RawJson);

/// A server of Runtime with the web API of Artefacts.
pub fn server(state: PersonState) -> ServerStatus {
    let person = PersonAccess {
        api: API.to_owned(),
        origin: "https://artefacts.example.com".to_owned(),
        state,
        match_groups: None,
        deletes_matches: false,
        removed_at: None,
    };
    ServerStatus {
        server: McpServerId::generate(),
        app: None,
        shown_address: None,
        state: ServerState::Ready,
        tools: Vec::new(),
        skipped: Vec::new(),
        offers_instructions: false,
        has_saved_instructions: false,
        is_client_refused: false,
        has_client_secret: false,
        signed_in_for: None,
        person: Some(person),
        old_sign_in_remains: None,
        router: None,
        account: None,
        lost_mentions: None,
    }
}
