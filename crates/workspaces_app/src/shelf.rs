//! What the window knows of Mycelium Artefacts, which it uses as the person through a
//! channel of Mycelium Runtime.

use std::{
    collections::{HashMap, HashSet},
    fs, mem,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use artefacts_client::{
    API, AccessRequest, Address, Client, Comment, Connection, Content, Kind, LARGEST_PICTURE,
    LARGEST_UPLOAD, Level, Line, Place, Problem, Target,
};
use gpui_kit::*;
use runtime_client::Answer;
use runtime_protocol::{
    app::{self, ChannelId},
    client::RequestError,
    command::{Command, MachineSummary, Reply as RuntimeReply},
    id::{GroupId, McpServerId},
    mcp::{PersonAccess, PersonState, ServerStatus},
    person::ToWindow,
};
use ui_artefacts::{
    draw::Shown,
    library::{Library, ids_in},
};
use ui_chat::{
    chats::{Chats, Link as RuntimeLink, Membership, NetworkRead},
    touch,
};
use uuid::Uuid;
use workspaces_protocol::message::{self, Change, What};

use crate::{
    artefacts::{self, Reply, Request},
    servers::{ODD_ANSWER, Servers},
};

const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
const LONGEST_TEXT: usize = 256 * 1024;
/// What an older Runtime says to a command that it does not have.
const UNKNOWN_COMMAND: &str = "does not understand the request";
/// A phone has no app that changes the settings of Runtime.
const ON_A_COMPUTER: &str = "You can do that on a computer, in the settings of Mycelium Runtime.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// It was not read yet.
    Unknown,
    /// For a person to read.
    Unreadable(SharedString),
    /// The person cannot use it here as things are.
    Away(Notice),
    Connected,
}

/// Why it cannot be used here, and what a person can do about that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: SharedString,
    pub sentence: Option<SharedString>,
    pub button: Option<NoticeButton>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeButton {
    /// The settings of Runtime for this server, or for all of them.
    Settings(Option<McpServerId>),
    /// The service at this address.
    Browser(SharedString),
}

impl NoticeButton {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Settings(_) => "Open Runtime's settings",
            Self::Browser(_) => "Open in the browser",
        }
    }
}

/// The person wants to see the settings of Runtime.
pub struct OpenSettings(pub Option<McpServerId>);

/// Something new is there, and can be opened.
pub struct Made(pub Target);

/// What was read of Artefacts no longer counts, perhaps because someone else signed in.
pub struct Forgotten;

/// What was typed for Artefacts has to go: the person who typed it is not known to be the one
/// who is signed in now.
pub struct AnotherPerson;

/// Something the person did was refused, and no longer shows.
pub struct NotDone {
    pub title: &'static str,
    pub message: String,
    pub deed: Deed,
    /// Only for them it can be tried again.
    pub person: Person,
}

/// Who used Artefacts. It is another one after each [`AnotherPerson`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Person(u64);

/// Something the person did, to try again.
#[derive(Clone)]
pub enum Deed {
    Request(Request),
    Upload {
        file: PathBuf,
        collection: Option<Uuid>,
    },
}

/// The server of Runtime that is used.
struct Found {
    id: McpServerId,
    /// `Artefacts`, unless there are several and they have to be told apart.
    name: SharedString,
    access: PersonAccess,
}

enum Channel {
    Closed,
    Opening,
    Open {
        id: ChannelId,
        line: Line,
        since: Instant,
    },
}

struct Everything {
    library: Library,
    access_requests: Vec<AccessRequest>,
    connections: Vec<Connection>,
}

pub struct Shelf {
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    library: Library,
    /// The group of Artefacts that stands for a group of the network.
    groups: HashMap<GroupId, Uuid>,
    access_requests: Vec<AccessRequest>,
    /// Requests that the person just answered.
    decided: HashSet<Uuid>,
    /// Whether something new is being made, and what it is once that is known.
    making: Option<Option<Target>>,
    is_connected: bool,
    /// Goes up when the connection to Runtime is new or lost.
    connection: u64,
    /// Only the answer to the newest listing of the servers counts.
    listings: u64,
    is_listed: bool,
    /// Why the servers were not listed.
    refusal: Option<SharedString>,
    server: Option<Found>,
    channel: Channel,
    /// Goes up whenever a channel is opened or given up.
    openings: u64,
    /// Channels that closed before Runtime's answer named them.
    closed_early: HashSet<ChannelId>,
    following: Option<Task<()>>,
    wait: Duration,
    /// Waits to open the channel again.
    again: Option<Task<()>>,
    is_reading: bool,
    /// Reads again after a failure.
    reading_again: Option<Task<()>>,
    reading_wait: Duration,
    /// Something changed while it was read.
    is_stale: bool,
    /// Whether everything was read since the person could use it.
    is_read: bool,
    /// The connections of the person at the last reading, which nobody else has. `None` if
    /// nobody is signed in or nothing was read of them.
    connections: Option<HashSet<Uuid>>,
    person: Person,
    readings: u64,
    /// Why it could not be opened or read.
    problem: Option<SharedString>,
    /// Whether there is a mark of an old sign-in, and whether the records can be changed.
    records: (bool, bool),
    /// The connection to Runtime on which the mark was removed.
    forgotten_on: Option<u64>,
}

impl EventEmitter<Made> for Shelf {}
impl EventEmitter<Forgotten> for Shelf {}
impl EventEmitter<AnotherPerson> for Shelf {}
impl EventEmitter<NotDone> for Shelf {}
impl EventEmitter<OpenSettings> for Shelf {}

type Answered = Result<Reply, String>;

impl Shelf {
    pub fn new(chats: Entity<Chats>, servers: Entity<Servers>, cx: &mut Context<Self>) -> Self {
        cx.observe(&chats, |this, _, cx| this.follow_runtime(cx))
            .detach();
        cx.subscribe(&chats, |this, _, _: &NetworkRead, cx| {
            this.settle(cx);
            this.list_servers(cx);
        })
        .detach();
        cx.subscribe(&chats, |this, _, event: &app::Event, cx| {
            this.hear(event, cx);
        })
        .detach();
        cx.observe(&servers, |this, _, cx| {
            let records = (this.had_sign_in(cx), this.servers.read(cx).is_ready());
            if records != this.records {
                this.records = records;
                this.forget_old_sign_in(cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            chats,
            servers,
            library: Library::default(),
            groups: HashMap::new(),
            access_requests: Vec::new(),
            decided: HashSet::new(),
            making: None,
            is_connected: false,
            connection: 0,
            listings: 0,
            is_listed: false,
            refusal: None,
            server: None,
            channel: Channel::Closed,
            openings: 0,
            closed_early: HashSet::new(),
            following: None,
            wait: FIRST_WAIT,
            again: None,
            is_reading: false,
            reading_again: None,
            reading_wait: FIRST_WAIT,
            is_stale: false,
            is_read: false,
            connections: None,
            person: Person::default(),
            readings: 0,
            problem: None,
            records: (false, false),
            forgotten_on: None,
        }
    }

    pub fn status(&self, cx: &App) -> Status {
        let chats = self.chats.read(cx);
        let refusal = self.refusal.clone();
        let network = match chats.network() {
            Membership::In(network) => network,
            Membership::Alone => {
                let alone = "Artefacts needs a network, also for one machine. Start one in the settings of Runtime";
                return Status::Unreadable(refusal.unwrap_or_else(|| alone.into()));
            }
            Membership::Unknown => return refusal.map_or(Status::Unknown, Status::Unreadable),
        };
        if !self.is_listed {
            return refusal.map_or(Status::Unknown, Status::Unreadable);
        }

        let may_use_sign_in = self.may_change_settings(cx);
        let is_phone = touch::is_on(cx);
        let online = chats.machines().iter().filter(|machine| machine.is_online);
        let able = online.filter(|machine| network.may_change_settings(&machine.machine));
        let able = able.min_by_key(|machine| machine.name.to_lowercase());
        let able = able.map(|machine| machine.name.as_str());
        let Some(server) = &self.server else {
            let sentence = match able {
                _ if may_use_sign_in && is_phone => Some(ON_A_COMPUTER.to_owned()),
                _ if may_use_sign_in => None,
                Some(machine) => Some(format!(
                    "You can do that on {machine}, which can change settings."
                )),
                None => Some("You can do that on a machine that can change settings.".to_owned()),
            };
            let button = may_use_sign_in && !is_phone;
            let button = button.then_some(NoticeButton::Settings(None));
            return away(
                "Add Artefacts to Mycelium Runtime".to_owned(),
                sentence,
                button,
            );
        };

        let name = &server.name;
        if !may_use_sign_in {
            let (title, sentence) = match able {
                _ if is_phone => (
                    format!("{name} can't open on this phone"),
                    "It uses your own sign-in. On a computer, open Network in the settings of \
                     Mycelium Runtime and let this phone change settings.",
                ),
                Some(machine) => (
                    format!("{name} opens on {machine}"),
                    "Only machines that can change settings use your sign-in.",
                ),
                None => (
                    format!("{name} can't open here"),
                    "Only machines that can change settings use your sign-in, and none can be \
                     reached now.",
                ),
            };
            let button = self
                .address()
                .map(|address| NoticeButton::Browser(address.origin().into()));
            return away(title, Some(sentence.to_owned()), button);
        }

        if is_phone && server.access.state != PersonState::SignedIn {
            return away(
                format!("Sign in to {name}"),
                Some(ON_A_COMPUTER.to_owned()),
                None,
            );
        }

        let settings = Some(NoticeButton::Settings(Some(server.id)));
        match server.access.state {
            PersonState::Expired => {
                let sentence = "Artefacts was disconnected.".to_owned();
                away(format!("Sign in to {name}"), Some(sentence), settings)
            }
            PersonState::NotSignedIn if self.had_sign_in(cx) => {
                let sentence = "Mycelium Runtime now keeps one sign-in for all your machines.";
                let title = format!("Sign in to {name} once more");
                away(title, Some(sentence.to_owned()), settings)
            }
            PersonState::NotSignedIn => away(format!("Sign in to {name}"), None, settings),
            PersonState::SignedIn if self.is_read => Status::Connected,
            PersonState::SignedIn => self
                .problem
                .clone()
                .map_or(Status::Unknown, Status::Unreadable),
        }
    }

    pub fn press(&mut self, button: &NoticeButton, cx: &mut Context<Self>) {
        match button {
            NoticeButton::Settings(server) => cx.emit(OpenSettings(*server)),
            NoticeButton::Browser(address) => cx.open_url(address),
        }
    }

    pub fn library(&self) -> &Library {
        &self.library
    }

    /// Goes up each time everything was read.
    pub fn readings(&self) -> u64 {
        self.readings
    }

    /// The group of Artefacts that stands for this one.
    pub fn group(&self, group: Option<GroupId>) -> Option<Uuid> {
        self.groups.get(&group?).copied()
    }

    /// Whether an artefact or a page is being made, which opens then.
    pub fn is_making(&self) -> bool {
        self.making.is_some()
    }

    /// The requests that a tool of an agent made, by what it answered.
    pub fn asked_in(&self, text: &str) -> Vec<&AccessRequest> {
        let named: HashSet<Uuid> = ids_in(text).collect();
        let waiting = self.access_requests.iter();
        waiting
            .filter(|request| named.contains(&request.id) && !self.decided.contains(&request.id))
            .collect()
    }

    pub fn open_in_browser(&self, target: Target, cx: &mut App) {
        if let Some(address) = self.address() {
            cx.open_url(&address.page_of(target));
        }
    }

    pub fn link_to(&self, target: Target) -> Option<String> {
        self.address().map(|address| address.page_of(target))
    }

    /// Has the browser download the newest version of an artefact.
    pub fn download(&self, artefact: Uuid, cx: &mut App) {
        if let Some((address, artefact)) = self.address().zip(self.library.artefact(artefact)) {
            cx.open_url(&address.file_of(artefact.id, artefact.latest_version));
        }
    }

    /// Lists the servers and reads everything again. What is known stays until then.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        self.again = None;
        self.reading_wait = FIRST_WAIT;
        self.list_servers(cx);
        self.read_library(cx);
    }

    fn read_library(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client() else {
            return;
        };

        if self.is_reading {
            self.is_stale = true;
            return;
        }

        self.is_reading = true;
        let opening = self.openings;
        cx.spawn(async move |this, cx| {
            let read = read_all(&client).await;
            let _ = this.update(cx, |this, cx| this.finish_reading(opening, read, cx));
        })
        .detach();
    }

    fn finish_reading(
        &mut self,
        opening: u64,
        read: Result<Everything, Problem>,
        cx: &mut Context<Self>,
    ) {
        self.is_reading = false;
        if self.openings == opening {
            match read {
                Ok(everything) => {
                    let Everything {
                        library,
                        access_requests,
                        connections,
                    } = everything;
                    let theirs: HashSet<_> = connections
                        .iter()
                        .filter_map(|connection| connection.id)
                        .collect();
                    let known = self.connections.replace(theirs.clone());
                    if !self.is_read && known.is_some_and(|known| known.is_disjoint(&theirs)) {
                        self.change_person(cx);
                    }

                    let ours = match self.chats.read(cx).network() {
                        Membership::In(network) => network.groups(),
                        Membership::Unknown | Membership::Alone => &[],
                    };
                    let matches = connections
                        .into_iter()
                        .flat_map(|connection| connection.groups);
                    self.groups = matches
                        .filter_map(|matched| {
                            let group: GroupId = matched.external_id.parse().ok()?;
                            let is_ours = ours.iter().any(|(known, _)| *known == Some(group));
                            is_ours.then_some((group, matched.group_id?))
                        })
                        .collect();
                    self.library = library;
                    self.decided
                        .retain(|id| access_requests.iter().any(|request| request.id == *id));
                    self.access_requests = access_requests;
                    self.is_read = true;
                    self.readings += 1;
                    self.problem = None;
                    self.reading_again = None;
                    self.reading_wait = FIRST_WAIT;
                }
                Err(Problem::Closed) => {}
                Err(problem) => {
                    self.problem = Some(problem.to_string().into());
                    self.read_later(cx);
                }
            }
        }

        if mem::take(&mut self.is_stale) {
            self.read_library(cx);
        } else if self.is_read
            && let Some(Some(made)) = self.making
        {
            self.making = None;
            cx.emit(Made(made));
        }

        cx.notify();
    }

    fn read_later(&mut self, cx: &mut Context<Self>) {
        let wait = self.reading_wait;
        self.reading_wait = (wait * 2).min(LONGEST_WAIT);
        self.reading_again = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(waited) = this.reading_again.take() {
                    waited.detach();
                }

                this.read_library(cx);
            });
        }));
    }

    pub fn ask(&self, request: Request) -> impl Future<Output = Answered> + use<> {
        let answer = self.send(request);
        async move { answer.await.map_err(said) }
    }

    fn send(&self, request: Request) -> impl Future<Output = Result<Reply, Problem>> + use<> {
        let client = self.client_of_person();
        async move {
            let client = client.ok_or(Problem::Closed)?;
            artefacts::answer(&client, request).await
        }
    }

    pub fn show(&self, content: &Content) -> impl Future<Output = Result<Shown, String>> + use<> {
        let target = match content {
            Content::Page(id) | Content::PageVersion { page: id, .. } => Target::Page(*id),
            Content::Text { artefact, .. }
            | Content::Picture { artefact, .. }
            | Content::Thumbnail { artefact, .. } => Target::Artefact(*artefact),
        };
        let kind = self.library.entry(target).map(|entry| entry.kind);
        let is_markdown = matches!(kind, Some(Kind::Page | Kind::Markdown));
        let client = self.client_of_person();
        let content = content.clone();
        async move {
            let client = client.ok_or_else(closed)?;
            let bytes = client.content(&content).await.map_err(said)?;
            match content {
                Content::Page(_) | Content::PageVersion { .. } | Content::Text { .. } => {
                    let text = String::from_utf8_lossy(&bytes);
                    let end = text.floor_char_boundary(LONGEST_TEXT);
                    let is_cut = end < text.len();
                    let text = SharedString::from(text[..end].to_owned());
                    Ok(if is_markdown {
                        Shown::Markdown { text, is_cut }
                    } else {
                        Shown::Text { text, is_cut }
                    })
                }
                Content::Picture { .. } | Content::Thumbnail { .. } => {
                    if u64::try_from(bytes.len()).map_or(true, |size| size > LARGEST_PICTURE) {
                        let large = "This picture is too large to show here. Open it in Artefacts";
                        return Err(large.to_owned());
                    }

                    let format = picture_format(&bytes);
                    let format = format.ok_or_else(|| "This picture cannot be shown".to_owned())?;
                    Ok(Shown::Picture(Image::from_bytes(format, bytes).into()))
                }
            }
        }
    }

    pub fn comments(
        &self,
        target: Target,
    ) -> impl Future<Output = Result<Vec<Comment>, String>> + use<> {
        let client = self.client_of_person();
        async move {
            let client = client.ok_or_else(closed)?;
            client.comments(target).await.map_err(said)
        }
    }

    pub fn comment(&self, target: Target, body: String) -> impl Future<Output = Answered> + use<> {
        self.ask(Request::Comment { target, body })
    }

    pub fn star(&mut self, target: Target, is_starred: bool, cx: &mut Context<Self>) {
        self.act(Request::Star { target, is_starred }, cx);
    }

    /// `None` declines it.
    pub fn decide(&mut self, request: Uuid, allowed: Option<Level>, cx: &mut Context<Self>) {
        self.act(Request::Decide { request, allowed }, cx);
    }

    /// Shows what the person did at once, and takes it back if it is refused.
    pub fn act(&mut self, request: Request, cx: &mut Context<Self>) {
        let before = changed_by(&request).map(|target| self.library.part(target));
        self.expect(&request);
        cx.notify();
        let (answer, person) = (self.send(request.clone()), self.person);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.person != person {
                    return;
                }

                match answer {
                    Ok(Reply::Made(made)) => {
                        this.making = Some(Some(made));
                        this.read_library(cx);
                    }
                    Ok(Reply::MadeCollection(collection_id)) => {
                        let place = Place {
                            collection_id,
                            parent_id: None,
                        };
                        this.act(Request::NewPage(place), cx);
                    }
                    Ok(_) => {}
                    Err(problem) => {
                        if let Some(before) = before.filter(|_| this.is_read) {
                            this.library.put_back(before);
                        }

                        this.refused(request, problem, cx);
                    }
                }

                cx.notify();
            });
        })
        .detach();
    }

    fn expect(&mut self, request: &Request) {
        match request {
            Request::Star { target, is_starred } => self.library.star(*target, *is_starred),
            Request::Rename { target, title } => self.library.rename(*target, title),
            Request::MovePage { page, place } => self.library.move_page(*page, *place),
            Request::MoveArtefact {
                artefact,
                collection,
            } => self.library.move_artefact(*artefact, *collection),
            Request::Delete(target) => self.library.remove(*target),
            Request::Decide { request, .. } => {
                self.decided.insert(*request);
            }
            Request::NewPage(_) | Request::NewArtefact { .. } => self.making = Some(None),
            _ => {}
        }
    }

    fn refused(&mut self, request: Request, problem: Problem, cx: &mut Context<Self>) {
        let title = match &request {
            Request::Star { .. } => "The star was not changed",
            Request::Rename { .. } => "The title was not changed",
            Request::MovePage { .. } => "The page was not moved",
            Request::MoveArtefact { .. } => "The artefact was not moved",
            Request::Delete(Target::Page(_)) => "The page was not deleted",
            Request::Delete(Target::Artefact(_)) => "The artefact was not deleted",
            Request::Restore { .. } => "The version was not restored",
            Request::NewCollection { .. } => "The collection was not made",
            Request::NewPage(_) => {
                self.making = None;
                "The page was not made"
            }
            Request::NewArtefact { .. } => {
                self.making = None;
                "The artefact was not made"
            }
            Request::Decide { request, .. } => {
                self.decided.remove(request);
                "The request was not answered"
            }
            _ => "This was not done",
        };
        cx.emit(NotDone {
            title: title_of(&problem, title),
            message: said(problem),
            deed: Deed::Request(request),
            person: self.person,
        });
    }

    pub fn person(&self) -> Person {
        self.person
    }

    /// Does nothing if someone else did it.
    pub fn try_again(&mut self, deed: Deed, person: Person, cx: &mut Context<Self>) {
        if self.person != person {
            return;
        }

        match deed {
            Deed::Request(request) => self.act(request, cx),
            Deed::Upload { file, collection } => self.upload(file, collection, cx),
        }
    }

    /// Makes an artefact of a file, and opens it.
    pub fn upload(&mut self, file: PathBuf, collection: Option<Uuid>, cx: &mut Context<Self>) {
        self.making = Some(None);
        cx.notify();
        let (client, person) = (self.client_of_person(), self.person);
        let reading = file.clone();
        let read = cx
            .background_executor()
            .spawn(async move { read_file(&reading) });
        cx.spawn(async move |this, cx| {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let name = name.into_owned();
            let made = async {
                let bytes = read.await;
                let bytes = bytes.map_err(|message| Problem::Failed { message })?;
                let client = client.ok_or(Problem::Closed)?;
                client.upload(&name, collection, bytes).await
            };
            let made = made.await;
            let _ = this.update(cx, |this, cx| {
                if this.person != person {
                    return;
                }

                match made {
                    Ok(made) => {
                        this.making = Some(Some(made));
                        this.read_library(cx);
                    }
                    Err(problem) => {
                        this.making = None;
                        cx.emit(NotDone {
                            title: title_of(&problem, "The file was not uploaded"),
                            message: said(problem),
                            deed: Deed::Upload { file, collection },
                            person,
                        });
                    }
                }

                cx.notify();
            });
        })
        .detach();
    }

    fn follow_runtime(&mut self, cx: &mut Context<Self>) {
        let is_connected = *self.chats.read(cx).link() == RuntimeLink::Connected;
        if is_connected == self.is_connected {
            return;
        }

        self.is_connected = is_connected;
        self.connection += 1;
        self.listings += 1;
        self.closed_early.clear();
        self.again = None;
        self.hang_up();
        self.forget(cx);
        cx.notify();
    }

    fn list_servers(&mut self, cx: &mut Context<Self>) {
        if !self.is_connected {
            return;
        }

        self.listings += 1;
        let listing = self.listings;
        let connection = self.chats.read(cx).connection();
        let answer = connection.request(Command::ListMcpServers);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.listings == listing {
                    this.listed(answer, cx);
                }
            });
        })
        .detach();
    }

    fn listed(&mut self, answer: Answer, cx: &mut Context<Self>) {
        match answer {
            Ok(RuntimeReply::McpServers(servers)) => {
                let found = chosen(servers, self.chats.read(cx).network());
                let before = self.server.as_ref().map(|server| server.id);
                if before != found.as_ref().map(|server| server.id) {
                    self.clear(cx);
                }

                self.server = found;
                self.is_listed = true;
                self.refusal = None;
            }
            Ok(_) => self.refusal = Some(ODD_ANSWER.into()),
            Err(RequestError::Refused(error)) => self.refusal = Some(error.message.into()),
            Err(RequestError::Disconnected) => return,
        }

        self.settle(cx);
    }

    /// Opens the channel if the person may use it, and gives everything up if not.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let is_signed_in = self.is_signed_in();
        if !is_signed_in || !self.may_change_settings(cx) {
            self.clear(cx);
        } else if matches!(self.channel, Channel::Closed)
            && self.again.is_none()
            && self.is_connected
        {
            self.open(cx);
        }

        self.forget_old_sign_in(cx);
        cx.notify();
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.server.as_ref().map(|server| server.id) else {
            return;
        };

        self.channel = Channel::Opening;
        self.openings += 1;
        let (connection, opening) = (self.connection, self.openings);
        let answer = self.request(app::Command::OpenPersonChannel { server }, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.connection == connection {
                    this.opened(opening, answer, cx);
                }
            });
        })
        .detach();
    }

    fn opened(&mut self, opening: u64, answer: Answer, cx: &mut Context<Self>) {
        let is_wanted = self.openings == opening;
        match answer {
            Ok(RuntimeReply::App(app::Reply::ChannelOpened { channel })) => {
                if !is_wanted {
                    return self.close_channel(channel, cx);
                }

                if self.closed_early.remove(&channel) {
                    self.channel = Channel::Closed;
                    self.open_later(cx);
                    self.list_servers(cx);
                } else {
                    let connection = self.chats.read(cx).connection().clone();
                    let line = Line::new(connection, channel);
                    self.channel = Channel::Open {
                        id: channel,
                        line: line.clone(),
                        since: cx.background_executor().now(),
                    };
                    self.follow_changes(Client::new(line), cx);
                }
            }
            answer if is_wanted => {
                self.channel = Channel::Closed;
                let problem: SharedString = match answer {
                    Err(RequestError::Refused(error))
                        if error.message.contains(UNKNOWN_COMMAND) =>
                    {
                        "Update Mycelium Runtime to use Artefacts here".into()
                    }
                    Err(RequestError::Refused(error)) => error.message.into(),
                    Err(RequestError::Disconnected) => return,
                    Ok(_) => ODD_ANSWER.into(),
                };
                self.problem = Some(problem);
                self.open_later(cx);
                self.list_servers(cx);
            }
            _ => {}
        }

        cx.notify();
    }

    fn open_later(&mut self, cx: &mut Context<Self>) {
        let wait = self.wait;
        self.wait = (wait * 2).min(LONGEST_WAIT);
        self.again = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(waited) = this.again.take() {
                    waited.detach();
                }

                this.settle(cx);
            });
        }));
    }

    /// Ends the channel on this side, and returns it if it was open.
    fn hang_up(&mut self) -> Option<ChannelId> {
        self.openings += 1;
        let channel = mem::replace(&mut self.channel, Channel::Closed);
        let Channel::Open { id, line, .. } = channel else {
            return None;
        };
        line.close();
        self.following = None;
        Some(id)
    }

    fn close_channel(&self, channel: ChannelId, cx: &App) {
        drop(self.request(app::Command::CloseChannel { channel }, cx));
    }

    /// Closes the channel and forgets what was read through it.
    fn clear(&mut self, cx: &mut Context<Self>) {
        if let Some(channel) = self.hang_up() {
            self.close_channel(channel, cx);
        }

        self.again = None;
        self.wait = FIRST_WAIT;
        self.connections = None;
        self.forget(cx);
    }

    /// The next channel can be for another person, so nothing of this one stays.
    fn forget(&mut self, cx: &mut Context<Self>) {
        if self.is_read {
            cx.emit(Forgotten);
        }

        if self.connections.is_none() {
            self.change_person(cx);
        }

        self.reading_again = None;
        self.reading_wait = FIRST_WAIT;
        self.library = Library::default();
        self.groups.clear();
        self.access_requests.clear();
        self.decided.clear();
        self.making = None;
        self.is_read = false;
        self.problem = None;
    }

    fn change_person(&mut self, cx: &mut Context<Self>) {
        self.person.0 += 1;
        self.making = None;
        cx.emit(AnotherPerson);
    }

    fn request(&self, command: app::Command, cx: &App) -> impl Future<Output = Answer> + use<> {
        let connection = self.chats.read(cx).connection();
        connection.request(Command::App(command))
    }

    fn hear(&mut self, event: &app::Event, cx: &mut Context<Self>) {
        match event {
            app::Event::Message { channel, message } => {
                if let Channel::Open { id, line, .. } = &self.channel
                    && id == channel
                {
                    match message.read::<ToWindow>() {
                        Ok(message) => line.hear(message),
                        Err(error) => log::warn!("A message of Runtime cannot be read: {error}"),
                    }
                }
            }
            app::Event::ChannelClosed { channel, reason } => {
                let since = match &self.channel {
                    Channel::Open { id, since, .. } if id == channel => Some(*since),
                    _ => None,
                };
                if let Some(since) = since {
                    if cx.background_executor().now() - since >= LONGEST_WAIT {
                        self.wait = FIRST_WAIT;
                    }

                    let was_read = self.is_read;
                    self.hang_up();
                    self.forget(cx);
                    if !was_read {
                        self.problem = reason.clone().map(SharedString::from);
                    }

                    self.open_later(cx);
                    self.list_servers(cx);
                    cx.notify();
                } else if matches!(self.channel, Channel::Opening) {
                    self.closed_early.insert(*channel);
                }
            }
            _ => {}
        }
    }

    /// Reads everything after each change, for as long as the channel is open.
    fn follow_changes(&mut self, client: Client, cx: &mut Context<Self>) {
        self.following = Some(cx.spawn(async move |this, cx| {
            let mut wait = FIRST_WAIT;
            let mut has_read = false;
            loop {
                let since = cx.background_executor().now();
                let Ok(mut changes) = client.follow() else {
                    return;
                };
                let problem = loop {
                    if let Err(problem) = changes.next().await {
                        break problem;
                    }

                    has_read = true;
                    if this.update(cx, Self::read_library).is_err() {
                        return;
                    }
                };
                drop(changes);
                if problem == Problem::Closed {
                    return;
                }

                if !has_read {
                    has_read = true;
                    if this.update(cx, Self::read_library).is_err() {
                        return;
                    }
                }

                if cx.background_executor().now() - since >= LONGEST_WAIT {
                    wait = FIRST_WAIT;
                }

                cx.background_executor().timer(wait).await;
                wait = (wait * 2).min(LONGEST_WAIT);
            }
        }));
    }

    fn client(&self) -> Option<Client> {
        let Channel::Open { line, .. } = &self.channel else {
            return None;
        };
        Some(Client::new(line.clone()))
    }

    /// `None` until a reading has shown who is signed in.
    fn client_of_person(&self) -> Option<Client> {
        self.client().filter(|_| self.is_read)
    }

    fn address(&self) -> Option<Address> {
        self.server.as_ref()?.access.origin.parse().ok()
    }

    fn is_signed_in(&self) -> bool {
        let server = self.server.as_ref();
        server.is_some_and(|server| server.access.state == PersonState::SignedIn)
    }

    fn may_change_settings(&self, cx: &App) -> bool {
        let chats = self.chats.read(cx);
        let Membership::In(network) = chats.network() else {
            return false;
        };
        this_machine(chats).is_some_and(|here| network.may_change_settings(&here.machine))
    }

    /// Whether this machine had a sign-in of its own.
    fn had_sign_in(&self, cx: &App) -> bool {
        let records = self.servers.read(cx).records();
        let here = this_machine(self.chats.read(cx));
        here.is_some_and(|here| records.had_artefacts_sign_in(&here.machine))
    }

    /// Once the person has signed in, the mark of the old sign-in has no use.
    fn forget_old_sign_in(&mut self, cx: &mut Context<Self>) {
        let is_done = self.forgotten_on == Some(self.connection);
        if is_done
            || !self.is_signed_in()
            || !self.had_sign_in(cx)
            || !self.servers.read(cx).is_ready()
        {
            return;
        }

        let Some(here) = this_machine(self.chats.read(cx)) else {
            return;
        };
        let machine = here.machine.clone();
        self.forgotten_on = Some(self.connection);
        let what = What::ForgetArtefactsSignIn { machine };
        let change = message::Request::Change(Change { group: None, what });
        let answer = self
            .servers
            .update(cx, |servers, cx| servers.ask_home(change, cx));
        cx.spawn(async move |_, _| drop(answer.await)).detach();
    }
}

fn away(title: String, sentence: Option<String>, button: Option<NoticeButton>) -> Status {
    Status::Away(Notice {
        title: title.into(),
        sentence: sentence.map(SharedString::from),
        button,
    })
}

fn this_machine(chats: &Chats) -> Option<&MachineSummary> {
    let mut machines = chats.machines().iter();
    machines.find(|machine| machine.is_this_machine)
}

/// The server with the web API of Artefacts. Signed in ones come first, then by name.
fn chosen(servers: Vec<ServerStatus>, network: &Membership) -> Option<Found> {
    let found = servers.into_iter().filter_map(|status| {
        let set = match network {
            Membership::In(network) => network.mcp_server_name(status.server),
            Membership::Unknown | Membership::Alone => None,
        };
        let name = set.map(str::to_owned);
        let name = name.or_else(|| status.app.map(|app| app.name));
        let access = status.person.filter(|person| person.api == API)?;
        Some(Found {
            id: status.server,
            name: name.unwrap_or_else(|| "Artefacts".to_owned()).into(),
            access,
        })
    });
    let mut found: Vec<Found> = found.collect();
    found.sort_by_key(|server| {
        let is_signed_in = server.access.state == PersonState::SignedIn;
        (!is_signed_in, server.name.to_lowercase())
    });
    let has_several = found.len() > 1;
    let mut first = found.into_iter().next()?;
    if !has_several {
        first.name = "Artefacts".into();
    }

    Some(first)
}

async fn read_all(client: &Client) -> Result<Everything, Problem> {
    let (collections, access_requests, connections, artefacts, pages) = tokio::try_join!(
        client.collections(),
        client.access_requests(),
        client.connections(),
        client.artefacts(),
        client.pages(),
    )?;
    Ok(Everything {
        library: Library {
            artefacts,
            pages,
            collections,
        },
        access_requests,
        connections,
    })
}

fn closed() -> String {
    Problem::Closed.to_string()
}

fn title_of(problem: &Problem, not_done: &'static str) -> &'static str {
    match problem {
        Problem::Unsure { .. } => "This may not have been done",
        _ => not_done,
    }
}

fn said(problem: Problem) -> String {
    problem.to_string()
}

fn read_file(file: &Path) -> Result<Vec<u8>, String> {
    let about = fs::metadata(file).map_err(|error| error.to_string())?;
    if !about.is_file() {
        return Err("Choose a file".to_owned());
    }

    if about.len() == 0 {
        return Err("This file is empty".to_owned());
    }

    if usize::try_from(about.len()).map_or(true, |size| size > LARGEST_UPLOAD) {
        return Err("This file is larger than 40 MB".to_owned());
    }

    fs::read(file).map_err(|error| error.to_string())
}

/// What of the library a request changes.
fn changed_by(request: &Request) -> Option<Target> {
    match request {
        Request::Star { target, .. } | Request::Rename { target, .. } | Request::Delete(target) => {
            Some(*target)
        }
        Request::MovePage { page, .. } => Some(Target::Page(*page)),
        Request::MoveArtefact { artefact, .. } => Some(Target::Artefact(*artefact)),
        _ => None,
    }
}

fn picture_format(bytes: &[u8]) -> Option<ImageFormat> {
    let starts = |start: &[u8]| bytes.starts_with(start);
    if starts(b"\x89PNG") {
        Some(ImageFormat::Png)
    } else if starts(b"\xff\xd8\xff") {
        Some(ImageFormat::Jpeg)
    } else if starts(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(ImageFormat::Webp)
    } else {
        None
    }
}
