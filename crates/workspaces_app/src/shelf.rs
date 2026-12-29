//! What the window knows of Mycelium Artefacts, and signing in to it.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    thread,
};

use artefacts_client::{
    AccessRequest, Address, Comment, Content, LARGEST_UPLOAD, Level, Place, SignIn, Target,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui_kit::*;
use runtime_protocol::{id::GroupId, mcp::Secret};
use tokio::{runtime::Builder, select, sync::oneshot};
use ui_artefacts::{
    draw::Shown,
    library::{Library, ids_in},
};
use ui_chat::chats::Chats;
use uuid::Uuid;
use workspaces_protocol::{
    artefacts::{Connected, MOST_LISTED, Reply, Request, State, UPLOAD_PART},
    message,
};

use crate::servers::{ODD_ANSWER, Said, Servers};

const NO_BROWSER: &str = "The sign-in stopped. Try again";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// It was not read yet.
    Unknown,
    /// For a person to read.
    Unreadable(SharedString),
    NotConnected,
    /// The connection was removed in Artefacts.
    SignedOut(Address),
    Connected,
}

/// Something new is there, and can be opened.
pub struct Made(pub Target);

/// Something the person did was refused, and no longer shows.
pub struct NotDone {
    pub title: &'static str,
    pub message: String,
    pub deed: Deed,
}

/// Something the person did, to try again.
#[derive(Clone)]
pub enum Deed {
    Request(Request),
    Upload {
        file: PathBuf,
        collection: Option<Uuid>,
    },
}

pub struct Shelf {
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    status: Status,
    library: Library,
    address: Option<Address>,
    /// The group of Artefacts that stands for a group of the network.
    groups: HashMap<GroupId, Uuid>,
    access_requests: Vec<AccessRequest>,
    /// Requests that the person just answered.
    decided: HashSet<Uuid>,
    /// Whether something new is being made, and what it is once that is known.
    making: Option<Option<Target>>,
    is_ready: bool,
    is_reading: bool,
    /// Something changed while it was read.
    is_stale: bool,
    signing_in: Option<Task<()>>,
    problem: Option<SharedString>,
}

impl EventEmitter<Made> for Shelf {}
impl EventEmitter<NotDone> for Shelf {}

type Answered = Result<Reply, String>;

impl Shelf {
    pub fn new(chats: Entity<Chats>, servers: Entity<Servers>, cx: &mut Context<Self>) -> Self {
        cx.observe(&servers, |this, servers, cx| {
            let is_ready = servers.read(cx).is_ready();
            if is_ready && !this.is_ready {
                this.read(cx);
            }

            this.is_ready = is_ready;
        })
        .detach();
        cx.subscribe(&servers, |this, _, said: &Said, cx| {
            if *said == Said::ArtefactsChanged {
                this.read(cx);
            }
        })
        .detach();
        Self {
            chats,
            servers,
            status: Status::Unknown,
            library: Library::default(),
            address: None,
            groups: HashMap::new(),
            access_requests: Vec::new(),
            decided: HashSet::new(),
            making: None,
            is_ready: false,
            is_reading: false,
            is_stale: false,
            signing_in: None,
            problem: None,
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn library(&self) -> &Library {
        &self.library
    }

    /// The group of Artefacts that stands for this one.
    pub fn group(&self, group: Option<GroupId>) -> Option<Uuid> {
        self.groups.get(&group?).copied()
    }

    pub fn is_signing_in(&self) -> bool {
        self.signing_in.is_some()
    }

    /// Why the person was not signed in.
    pub fn problem(&self) -> Option<&SharedString> {
        self.problem.as_ref()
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
        if let Some(address) = &self.address {
            cx.open_url(&address.page_of(target));
        }
    }

    pub fn link_to(&self, target: Target) -> Option<String> {
        self.address.as_ref().map(|address| address.page_of(target))
    }

    /// Has the browser download the newest version of an artefact.
    pub fn download(&self, artefact: Uuid, cx: &mut App) {
        if let Some((address, artefact)) =
            self.address.as_ref().zip(self.library.artefact(artefact))
        {
            cx.open_url(&address.file_of(artefact.id, artefact.latest_version));
        }
    }

    /// Reads everything again. What is known stays until then.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        if self.is_reading {
            self.is_stale = true;
            return;
        }

        self.is_reading = true;
        cx.spawn(async move |this, cx| {
            let read = read_all(&this, cx).await;
            let _ = this.update(cx, |this, cx| this.finish_reading(read, cx));
        })
        .detach();
    }

    fn finish_reading(&mut self, read: Result<(State, Library), String>, cx: &mut Context<Self>) {
        self.is_reading = false;
        match read {
            Ok((State::Connected(connected), library)) => {
                let Connected {
                    address,
                    collections,
                    access_requests,
                    groups,
                } = connected;
                self.status = Status::Connected;
                self.address = Some(address);
                self.library = Library {
                    collections,
                    ..library
                };
                self.groups = groups.into_iter().collect();
                self.decided
                    .retain(|id| access_requests.iter().any(|request| request.id == *id));
                self.access_requests = access_requests;
            }
            Ok((state, _)) => {
                self.library = Library::default();
                self.access_requests.clear();
                self.status = match state {
                    State::SignedOut(address) => Status::SignedOut(address),
                    State::NotConnected | State::Connected(_) => Status::NotConnected,
                };
            }
            Err(_) if self.status == Status::Connected => {}
            Err(message) => self.status = Status::Unreadable(message.into()),
        }

        if std::mem::take(&mut self.is_stale) {
            self.read(cx);
        } else if let Some(Some(made)) = self.making {
            self.making = None;
            cx.emit(Made(made));
        }

        cx.notify();
    }

    pub fn ask(
        &self,
        request: Request,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Answered> + use<> {
        let request = message::Request::Artefacts(request);
        let answer = self
            .servers
            .update(cx, |servers, cx| servers.ask_home(request, cx));
        async {
            match answer.await? {
                message::Reply::Artefacts(reply) => Ok(reply),
                _ => Err(ODD_ANSWER.to_owned()),
            }
        }
    }

    pub fn show(
        &self,
        content: &Content,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Result<Shown, String>> + use<> {
        let target = match content {
            Content::Page(id) | Content::PageVersion { page: id, .. } => Target::Page(*id),
            Content::Text { artefact, .. }
            | Content::Picture { artefact, .. }
            | Content::Thumbnail { artefact, .. } => Target::Artefact(*artefact),
        };
        let kind = self.library.entry(target).map(|entry| entry.kind);
        let is_markdown = matches!(
            kind,
            Some(artefacts_client::Kind::Page | artefacts_client::Kind::Markdown)
        );
        let answer = self.ask(Request::Show(content.clone()), cx);
        async move {
            match answer.await? {
                Reply::Text { text, is_cut } => {
                    let text = SharedString::from(text);
                    Ok(if is_markdown {
                        Shown::Markdown { text, is_cut }
                    } else {
                        Shown::Text { text, is_cut }
                    })
                }
                Reply::Picture(bytes) => {
                    let unreadable = || "This picture cannot be shown".to_owned();
                    let bytes = STANDARD.decode(bytes).map_err(|_| unreadable())?;
                    let format = picture_format(&bytes).ok_or_else(unreadable)?;
                    Ok(Shown::Picture(Image::from_bytes(format, bytes).into()))
                }
                _ => Err(ODD_ANSWER.to_owned()),
            }
        }
    }

    pub fn comments(
        &self,
        target: Target,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Result<Vec<Comment>, String>> + use<> {
        let answer = self.ask(Request::Comments(target), cx);
        async {
            match answer.await? {
                Reply::Comments(comments) => Ok(comments),
                _ => Err(ODD_ANSWER.to_owned()),
            }
        }
    }

    pub fn comment(
        &self,
        target: Target,
        body: String,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Answered> + use<> {
        self.ask(Request::Comment { target, body }, cx)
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
        let answer = self.ask(request.clone(), cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(Reply::Made(made)) => {
                        this.making = Some(Some(made));
                        this.read(cx);
                    }
                    Ok(Reply::MadeCollection(collection_id)) => {
                        let place = Place {
                            collection_id,
                            parent_id: None,
                        };
                        this.act(Request::NewPage(place), cx);
                    }
                    Ok(_) => {}
                    Err(message) => {
                        if let Some(before) = before {
                            this.library.put_back(before);
                        }

                        this.refused(request, message, cx);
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

    fn refused(&mut self, request: Request, message: String, cx: &mut Context<Self>) {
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
            title,
            message,
            deed: Deed::Request(request),
        });
    }

    pub fn try_again(&mut self, deed: Deed, cx: &mut Context<Self>) {
        match deed {
            Deed::Request(request) => self.act(request, cx),
            Deed::Upload { file, collection } => self.upload(file, collection, cx),
        }
    }

    /// Makes an artefact of a file, and opens it.
    pub fn upload(&mut self, file: PathBuf, collection: Option<Uuid>, cx: &mut Context<Self>) {
        self.making = Some(None);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let made = send_file(&this, &file, collection, cx).await;
            let _ = this.update(cx, |this, cx| {
                match made {
                    Ok(made) => {
                        this.making = Some(Some(made));
                        this.read(cx);
                    }
                    Err(message) => {
                        this.making = None;
                        cx.emit(NotDone {
                            title: "The file was not uploaded",
                            message,
                            deed: Deed::Upload { file, collection },
                        });
                    }
                }

                cx.notify();
            });
        })
        .detach();
    }

    /// Has the person sign in with the browser. It ends a sign-in that was not
    /// finished.
    pub fn connect(&mut self, address: Address, cx: &mut Context<Self>) {
        self.problem = None;
        let machines = self.chats.read(cx).machines();
        let here = machines.iter().find(|machine| machine.is_this_machine);
        let device = here.map(|machine| machine.name.clone()).unwrap_or_default();
        let (page, granted) = sign_in(address.clone(), device);
        self.signing_in = Some(cx.spawn(async move |this, cx| {
            let connected = async {
                let page = page.await.map_err(|_| NO_BROWSER.to_owned())??;
                cx.update(|cx| cx.open_url(&page));
                let token = granted.await.map_err(|_| NO_BROWSER.to_owned())??;
                let connect = Request::Connect { address, token };
                let answer = this.update(cx, |this, cx| this.ask(connect, cx));
                answer.map_err(|error| error.to_string())?.await
            };
            let connected = connected.await;
            let _ = this.update(cx, |this, cx| {
                this.signing_in = None;
                match connected {
                    Ok(_) => this.read(cx),
                    Err(message) => this.problem = Some(message.into()),
                }

                cx.notify();
            });
        }));
        cx.notify();
    }
}

async fn send_file(
    shelf: &WeakEntity<Shelf>,
    file: &Path,
    collection: Option<Uuid>,
    cx: &mut AsyncApp,
) -> Result<Target, String> {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let name = name.into_owned();
    let file = file.to_owned();
    let read = cx
        .background_executor()
        .spawn(async move { read_file(&file) });
    let bytes = read.await?;
    let upload = Uuid::new_v4();
    let mut ask = async |request: Request| {
        let answer = shelf.update(cx, |shelf, cx| shelf.ask(request, cx));
        answer.map_err(|error| error.to_string())?.await
    };
    for part in bytes.chunks(UPLOAD_PART) {
        let bytes = STANDARD.encode(part);
        ask(Request::UploadPart { upload, bytes }).await?;
    }

    let made = Request::Upload {
        upload,
        name,
        collection,
    };
    match ask(made).await? {
        Reply::Made(made) => Ok(made),
        _ => Err(ODD_ANSWER.to_owned()),
    }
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

async fn read_all(
    shelf: &WeakEntity<Shelf>,
    cx: &mut AsyncApp,
) -> Result<(State, Library), String> {
    let mut ask = async |request: Request| {
        let answer = shelf.update(cx, |shelf, cx| shelf.ask(request, cx));
        answer.map_err(|error| error.to_string())?.await
    };
    let Reply::State(state) = ask(Request::Read).await? else {
        return Err(ODD_ANSWER.to_owned());
    };
    let mut library = Library::default();
    if !matches!(state, State::Connected(_)) {
        return Ok((state, library));
    }

    loop {
        let from = library.artefacts.len();
        let Reply::Artefacts(part) = ask(Request::Artefacts { from }).await? else {
            return Err(ODD_ANSWER.to_owned());
        };
        let is_last = part.len() < MOST_LISTED;
        library.artefacts.extend(part);
        if is_last {
            break;
        }
    }

    loop {
        let from = library.pages.len();
        let Reply::Pages(part) = ask(Request::Pages { from }).await? else {
            return Err(ODD_ANSWER.to_owned());
        };
        let is_last = part.len() < MOST_LISTED;
        library.pages.extend(part);
        if is_last {
            return Ok((state, library));
        }
    }
}

type Awaited<T> = oneshot::Receiver<Result<T, String>>;

/// The page to open, and then the token. It gives up when nobody waits for the
/// token any more.
fn sign_in(address: Address, device: String) -> (Awaited<String>, Awaited<Secret>) {
    let (opens, page) = oneshot::channel();
    let (mut grants, granted) = oneshot::channel();
    thread::spawn(move || {
        let runtime = match Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(error) => {
                let _ = opens.send(Err(error.to_string()));
                return;
            }
        };
        runtime.block_on(async {
            let started = match SignIn::start(address, &device).await {
                Ok(started) => started,
                Err(problem) => {
                    let _ = opens.send(Err(problem.to_string()));
                    return;
                }
            };
            let _ = opens.send(Ok(started.page().to_owned()));
            let finished = select! {
                finished = started.finish() => finished,
                () = grants.closed() => return,
            };
            let _ = grants.send(finished.map_err(|problem| problem.to_string()));
        });
    });
    (page, granted)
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
