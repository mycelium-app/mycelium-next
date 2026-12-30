#![allow(clippy::unwrap_used, dead_code)]

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    rc::Rc,
};

use artefacts_client::{Artefact, Comment, Page, Sharing, Target, Version};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Decorations, ElementId, Pixels, TestAppContext, Tiling,
    Window,
    base::Root,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use jiff::{Timestamp as Moment, tz::TimeZone};
use runtime_client::{Answer, Connection, Request as ToRuntime, Update, desktop::Served};
use runtime_protocol::{
    app::{self, ChannelId},
    command::{ChatSummary, Command, FromServer, MachineSummary, Reply as RuntimeReply},
    id::{ChatId, GroupId, MachineId, Tag, Timestamp},
    log::{ChatFolder, Status},
    raw::RawJson,
    settings::{Machine, PlaceChoice, Role, SettingId},
};
use tempfile::TempDir;
use tokio::sync::{mpsc, oneshot};
use ui_chat::{chats::Chats, outbox::Outbox, view::SIZES};
use uuid::Uuid;
use workspaces_app::window::{self, WorkspacesWindow};
use workspaces_protocol::{
    TAG, artefacts, files, git,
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

/// What the person has in Artefacts. Whatever changes it is taken in as well. What is
/// made is the first of the artefacts or pages.
#[derive(Default)]
pub struct Artefacts {
    /// `None` answers that it is not connected.
    pub connected: Option<artefacts::Connected>,
    pub artefacts: Vec<Artefact>,
    pub pages: Vec<Page>,
    pub text: String,
    pub comments: Vec<Comment>,
    pub versions: Vec<Version>,
    pub sharing: Option<Sharing>,
    /// Every change is refused with this.
    pub refuses: Option<String>,
    pub asked: Vec<artefacts::Request>,
}

impl Artefacts {
    fn answer(&mut self, request: artefacts::Request) -> Result<artefacts::Reply, String> {
        use artefacts::{Reply, Request, State};
        self.asked.push(request.clone());
        Ok(match request {
            Request::Read => Reply::State(match &self.connected {
                Some(connected) => State::Connected(connected.clone()),
                None => State::NotConnected,
            }),
            Request::Artefacts { from } => {
                Reply::Artefacts(self.artefacts.iter().skip(from).cloned().collect())
            }
            Request::Pages { from } => {
                Reply::Pages(self.pages.iter().skip(from).cloned().collect())
            }
            Request::Show(_) => Reply::Text {
                text: self.text.clone(),
                is_cut: false,
            },
            Request::Comments(_) => Reply::Comments(self.comments.clone()),
            Request::Versions(_) => Reply::Versions(self.versions.clone()),
            Request::Sharing(_) => Reply::Sharing(self.sharing.clone().unwrap()),
            changes => {
                if let Some(reason) = &self.refuses {
                    return Err(reason.clone());
                }

                match changes {
                    Request::NewPage(_) => Reply::Made(Target::Page(self.pages[0].id)),
                    Request::NewArtefact { .. } | Request::Upload { .. } => {
                        Reply::Made(Target::Artefact(self.artefacts[0].id))
                    }
                    Request::NewCollection { .. } => Reply::MadeCollection(Uuid::new_v4()),
                    Request::Share { .. } | Request::Publish { .. } | Request::NameLink { .. } => {
                        Reply::Sharing(self.sharing.clone().unwrap())
                    }
                    _ => Reply::Done,
                }
            }
        })
    }
}

/// The window, with a Runtime and the servers of Workspaces that the test plays.
pub struct World {
    pub list: Vec<ChatSummary>,
    /// Empty if this machine is in no network.
    pub machines: Vec<MachineSummary>,
    pub settings: Vec<(SettingId, RawJson)>,
    pub records: Vec<(Option<GroupId>, Key, Item)>,
    pub branches: Vec<(ChatId, String)>,
    pub folders: HashMap<String, Vec<String>>,
    pub git: Repository,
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
            settings: Vec::new(),
            records: Vec::new(),
            branches: Vec::new(),
            folders: HashMap::new(),
            git: Repository::default(),
            artefacts: Artefacts::default(),
            tree: HashMap::from([(String::new(), Vec::new())]),
            texts: HashMap::new(),
            terminals: 0,
            settings_program: "/nowhere/runtime_app".into(),
            refuses: None,
            starts: Vec::new(),
            is_silent: false,
            asked: Vec::new(),
            commands: Vec::new(),
            desktops: Vec::new(),
            unanswered: Vec::new(),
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
            Command::ListHarnesses => RuntimeReply::Harnesses(Vec::new()),
            Command::FollowNetwork => RuntimeReply::Done,
            Command::ListMachines => RuntimeReply::Machines(self.machines.clone()),
            Command::ReadSettings => RuntimeReply::Settings(self.settings.clone()),
            Command::App(app::Command::OpenChannel { machine, .. }) => {
                self.channels.push(machine);
                let channel = ChannelId(self.channels.len().try_into().unwrap());
                RuntimeReply::App(app::Reply::ChannelOpened { channel })
            }
            Command::App(app::Command::Send { channel, message }) => {
                let _ = answer.send(Ok(RuntimeReply::Done));
                self.serve(channel, message.read().unwrap());
                return;
            }
            other => {
                self.commands.push(other);
                self.unanswered.push(answer);
                return;
            }
        };
        let _ = answer.send(Ok(reply));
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
            Request::Artefacts(request) => self.artefacts.answer(request).map(Reply::Artefacts),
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
            files::Request::Read { .. } => Err("The test does not answer this".to_owned()),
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

    pub fn say(&self, channel: ChannelId, message: &ToWindow) {
        self.receive(FromServer::App(app::Event::Message {
            channel,
            message: RawJson::of(message).unwrap(),
        }));
    }

    pub fn receive(&self, message: FromServer) {
        self.updates.send(Update::Message(message)).unwrap();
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

    /// The changes that the window asked for, oldest first.
    pub fn changes(&self) -> Vec<Change> {
        let changes = self.asked.iter().filter_map(|(_, request)| match request {
            Request::Change(change) => Some(change.clone()),
            _ => None,
        });
        changes.collect()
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
    }
}

pub fn machine(name: &str, is_this_machine: bool, role: Role) -> (MachineSummary, Setting) {
    let id = MachineId::new(format!("{name}-id"));
    let summary = MachineSummary {
        machine: id.clone(),
        name: name.to_owned(),
        is_this_machine,
        is_online: true,
        version: None,
        joined_at: None,
        offline_since: None,
        links: Vec::new(),
        chats: None,
        sandbox_gaps: Vec::new(),
        harness_versions: Default::default(),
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
