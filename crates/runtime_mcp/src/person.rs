//! The channels through which windows use a server's web API as the person who signed in,
//! as `docs-agent/mcp-extensions.md` describes them.

use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Poll, ready},
    time::Duration,
};

use futures::{SinkExt, StreamExt};
use http::{HeaderValue, Method, StatusCode, header};
use reqwest::redirect;
use runtime_protocol::{
    app::ChannelId,
    id::McpServerId,
    mcp::FromMcp,
    person::{
        FailedReason, FromWindow, LONGEST_PART, LONGEST_PATH, MOST_UNCONFIRMED_CHANGES,
        PARTS_AT_ONCE, Part, REQUESTS_AT_ONCE, RequestId, ToWindow,
    },
    raw::RawJson,
};
use serde_json::Value;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    time::{sleep, timeout},
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};
use tokio_websockets::{Limits, Message};
use url::Url;

use crate::{
    address::{self, Audience},
    chat::Shared,
    link::Link,
    server::{PersonUse, Server},
    socket::{self, NotOpened},
};

/// How much can wait on a channel, in each direction.
const MOST_WAITING: usize = 4 * 1024 * 1024;
/// Also the smallest message takes memory of its own.
const LEAST_COUNTED: usize = 1024;
const LONGEST_CHANGE: usize = 64 * 1024;
/// How long a server can take no part that is ready, or send no part there is room for.
const SERVER_SILENCE: Duration = Duration::from_secs(30);
const WINDOW_SILENCE: Duration = Duration::from_secs(2 * 60);
const ANSWER_STARTS: Duration = Duration::from_secs(90);
const ANSWER_STARTS_AFTER_BODY: Duration = Duration::from_secs(15 * 60);
/// How long a socket can be quiet before a ping, and then before it is given up.
const QUIET: Duration = Duration::from_secs(30);

const REMOVED: &str = "This MCP server was removed or its settings changed. Open it again";
const CHANGED: &str = "The sign-in or the server's settings changed. Open it again";
const SIGN_IN_ENDED: &str = "The sign-in ended. Sign in again in Runtime's settings";
const TOO_SLOW: &str = "The window did not keep up with this channel. Open it again";
const BROKE_THE_RULES: &str = "The window broke a rule of this channel. Open it again";
const UNREACHABLE: &str = "Runtime could not reach the server, or lost the connection to it";
const SERVER_SILENT: &str = "The server was silent for too long";
const WINDOW_SILENT: &str = "The window was silent for too long";

/// The channels that windows have open. Dropping it ends them all.
#[derive(Default)]
pub struct Windows {
    channels: HashMap<ChannelId, Channel>,
}

struct Channel {
    queue: mpsc::UnboundedSender<(RawJson, OwnedSemaphorePermit)>,
    room: Arc<Semaphore>,
    outlet: Arc<Outlet>,
    _task: AbortOnDropHandle<()>,
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.outlet.end();
    }
}

impl Windows {
    /// Never waits. Messages that follow are kept until the channel can act on them.
    pub fn open(&mut self, channel: ChannelId, server: McpServerId, shared: &Arc<Shared>) {
        self.channels.retain(|_, open| !open.outlet.is_closed());
        let (queue, queued) = mpsc::unbounded_channel();
        let outlet = Arc::new(Outlet {
            channel,
            link: Arc::clone(&shared.link),
            room: Arc::new(Semaphore::new(MOST_WAITING)),
            turn: Mutex::default(),
            over: CancellationToken::new(),
        });
        let running = run(Arc::clone(shared), server, Arc::clone(&outlet), queued);
        let open = Channel {
            queue,
            room: Arc::new(Semaphore::new(MOST_WAITING)),
            outlet,
            _task: AbortOnDropHandle::new(tokio::spawn(running)),
        };
        self.channels.insert(channel, open);
    }

    /// Never waits.
    pub fn receive(&self, channel: ChannelId, message: RawJson) {
        let Some(open) = self.channels.get(&channel) else {
            return;
        };
        let Some(room) = take_room(&open.room, message.as_str().len()) else {
            open.outlet.close(TOO_SLOW);
            return;
        };
        let _ = open.queue.send((message, room));
    }

    /// The window's end is closed, so nothing more is sent on it.
    pub fn close(&mut self, channel: ChannelId) {
        self.channels.remove(&channel);
    }
}

fn take_room(room: &Arc<Semaphore>, size: usize) -> Option<OwnedSemaphorePermit> {
    let size = u32::try_from(size.max(LEAST_COUNTED)).ok()?;
    Arc::clone(room).try_acquire_many_owned(size).ok()
}

/// Sends to the window. Nothing follows the message that closes the channel.
struct Outlet {
    channel: ChannelId,
    link: Arc<Link>,
    room: Arc<Semaphore>,
    turn: Mutex<()>,
    over: CancellationToken,
}

impl Outlet {
    fn send(&self, message: &ToWindow) {
        let Ok(message) = RawJson::of(message) else {
            return;
        };
        let turn = self.turn();
        if self.over.is_cancelled() {
            return;
        }

        let Some(room) = take_room(&self.room, message.as_str().len()) else {
            self.close_in(&turn, TOO_SLOW);
            return;
        };
        let channel = self.channel;
        self.link
            .send_counted(FromMcp::ToPerson { channel, message }, room);
    }

    fn close(&self, reason: &str) {
        let turn = self.turn();
        self.close_in(&turn, reason);
    }

    fn close_in(&self, _turn: &MutexGuard<'_, ()>, reason: &str) {
        if self.over.is_cancelled() {
            return;
        }

        self.over.cancel();
        self.link.send(FromMcp::ClosePerson {
            channel: self.channel,
            reason: reason.to_owned(),
        });
    }

    /// Closes without telling the window.
    fn end(&self) {
        let _turn = self.turn();
        self.over.cancel();
    }

    fn is_closed(&self) -> bool {
        self.over.is_cancelled()
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn run(
    shared: Arc<Shared>,
    server: McpServerId,
    outlet: Arc<Outlet>,
    queued: mpsc::UnboundedReceiver<(RawJson, OwnedSemaphorePermit)>,
) {
    tokio::select! {
        () = serve_window(&shared, server, &outlet, queued) => {}
        () = outlet.over.cancelled() => {}
    }
}

/// Acts on what the window sends, until something closes the channel.
async fn serve_window(
    shared: &Shared,
    server: McpServerId,
    outlet: &Arc<Outlet>,
    mut queued: mpsc::UnboundedReceiver<(RawJson, OwnedSemaphorePermit)>,
) {
    shared.configured().await;
    let Some(server) = shared.server(&server) else {
        outlet.close("This MCP server is not set up any more");
        return;
    };
    let mut now = server.changes();
    let logins = server.login_changes();
    let used = server.person_use();
    let (used, mut logins) = match (used, logins) {
        (Ok(used), Some(logins)) => (used, logins),
        (Err(reason), _) => return outlet.close(reason),
        (Ok(_), None) => return outlet.close(REMOVED),
    };
    let bearer = HeaderValue::from_str(&format!("Bearer {}", used.token.expose()));
    let Ok(mut bearer) = bearer else {
        return outlet.close(SIGN_IN_ENDED);
    };
    bearer.set_sensitive(true);
    let allow_private = used.allow_private_addresses;
    let client = address::client_builder(&used.server, allow_private, Audience::default())
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .http1_only()
        .build();
    let Ok(client) = client else {
        return outlet.close(UNREACHABLE);
    };
    let mut window = Window {
        outlet: Arc::clone(outlet),
        server: Arc::clone(&server),
        used,
        bearer,
        client,
        highest: None,
        requests: HashMap::new(),
        follow: None,
    };
    loop {
        tokio::select! {
            biased;
            () = server.stopped() => return outlet.close(REMOVED),
            Ok(()) = now.changed() => window.check_use(),
            Ok(()) = logins.changed() => window.check_use(),
            message = queued.recv() => {
                let Some((message, _room)) = message else {
                    return;
                };
                window.receive(&message);
            }
        }
    }
}

/// An open channel.
struct Window {
    outlet: Arc<Outlet>,
    server: Arc<Server>,
    used: PersonUse,
    bearer: HeaderValue,
    client: reqwest::Client,
    /// The highest ID that started something.
    highest: Option<RequestId>,
    requests: HashMap<RequestId, Running>,
    follow: Option<Running>,
}

/// A request or a follow. Dropping it ends its task, and with that what it has open.
struct Running {
    voice: Arc<Voice>,
    upload: Option<Upload>,
    _task: AbortOnDropHandle<()>,
}

struct Upload {
    parts: mpsc::Sender<Vec<u8>>,
    length: u64,
    progress: Arc<watch::Sender<Progress>>,
}

/// How many bytes of a body the window gave, and how many were taken for sending.
#[derive(Clone, Copy, Default)]
struct Progress {
    given: u64,
    taken: u64,
}

impl Progress {
    /// How long the answer may still take to start while nothing else happens, and what
    /// to say after that.
    fn wait(self, length: u64) -> (Duration, &'static str) {
        if self.taken < self.given {
            (SERVER_SILENCE, SERVER_SILENT)
        } else if self.given < length {
            (WINDOW_SILENCE, WINDOW_SILENT)
        } else if length == 0 {
            (ANSWER_STARTS, SERVER_SILENT)
        } else {
            (ANSWER_STARTS_AFTER_BODY, SERVER_SILENT)
        }
    }
}

impl Window {
    fn check_use(&self) {
        match self.server.person_use() {
            Ok(used) if used == self.used => {}
            Ok(_) => self.outlet.close(CHANGED),
            Err(reason) => self.outlet.close(reason),
        }
    }

    fn receive(&mut self, message: &RawJson) {
        let Ok(message) = message.read::<FromWindow>() else {
            if has_known_name(message) {
                self.outlet.close(BROKE_THE_RULES);
            }

            return;
        };
        self.requests.retain(|_, running| !running.voice.is_over());
        self.follow.take_if(|running| running.voice.is_over());
        match message {
            FromWindow::Request {
                id,
                method,
                path,
                content_type,
                length,
            } => {
                if self.starts(id) {
                    self.request(id, &method, &path, content_type, length);
                }
            }
            FromWindow::Body { id, bytes } => self.take_part(id, bytes.0),
            FromWindow::Received { id } => {
                if let Some(running) = self.running(id) {
                    running.voice.confirm();
                }
            }
            FromWindow::Follow { id } => {
                if self.starts(id) {
                    self.follow(id);
                }
            }
            FromWindow::Cancel { id } => {
                let cancelled = self.requests.remove(&id);
                let cancelled =
                    cancelled.or_else(|| self.follow.take_if(|running| running.voice.id == id));
                if let Some(running) = cancelled {
                    running
                        .voice
                        .fail(FailedReason::Cancelled, "It was cancelled");
                }
            }
        }
    }

    /// Whether `id` is higher than all before. Closes the channel if not.
    fn starts(&mut self, id: RequestId) -> bool {
        let is_higher = self.highest.is_none_or(|highest| id > highest);
        if is_higher {
            self.highest = Some(id);
        } else {
            self.outlet.close(BROKE_THE_RULES);
        }

        is_higher
    }

    fn running(&self, id: RequestId) -> Option<&Running> {
        let follow = self.follow.as_ref();
        self.requests
            .get(&id)
            .or_else(|| follow.filter(|running| running.voice.id == id))
    }

    fn refuse(&self, id: RequestId, message: &str) {
        self.outlet.send(&ToWindow::Failed {
            id,
            reason: FailedReason::Refused,
            message: message.to_owned(),
        });
    }

    fn request(
        &mut self,
        id: RequestId,
        method: &str,
        path: &str,
        content_type: Option<String>,
        length: u64,
    ) {
        let methods = [
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ];
        let Some(method) = methods.into_iter().find(|known| known.as_str() == method) else {
            return self.refuse(id, "Runtime does not send requests of this kind");
        };
        let Some(address) = target(&self.used.api, path) else {
            return self.refuse(id, "Runtime does not send requests with this path");
        };
        let content_type = content_type.map(|value| HeaderValue::from_str(&value));
        let Ok(content_type) = content_type.transpose() else {
            return self.refuse(id, "The content type cannot be sent");
        };
        if self.requests.len() >= REQUESTS_AT_ONCE {
            return self.refuse(id, "Too many requests run at once");
        }

        let has_body = length > 0 || ![Method::GET, Method::DELETE].contains(&method);
        let mut request = self
            .client
            .request(method, address)
            .header(header::AUTHORIZATION, self.bearer.clone())
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }

        if has_body {
            request = request.header(header::CONTENT_LENGTH, length);
        }

        let voice = Voice::new(&self.outlet, id);
        let progress = Arc::new(watch::Sender::new(Progress::default()));
        let upload = (length > 0).then(|| {
            let (parts, queued) = mpsc::channel(PARTS_AT_ONCE);
            let body = upload_body(queued, length, Arc::clone(&voice), Arc::clone(&progress));
            let upload = Upload {
                parts,
                length,
                progress: Arc::clone(&progress),
            };
            (upload, body)
        });
        let (upload, request) = match upload {
            Some((upload, body)) => (Some(upload), request.body(body)),
            None => (None, request),
        };
        let exchange = Exchange {
            server: Arc::clone(&self.server),
            used: self.used.clone(),
            voice: Arc::clone(&voice),
        };
        let guard = voice.over.clone().drop_guard();
        let running = async move {
            let _guard = guard;
            exchange.request(request, length, progress).await;
        };
        let running = Running {
            voice,
            upload,
            _task: AbortOnDropHandle::new(tokio::spawn(running)),
        };
        self.requests.insert(id, running);
    }

    fn take_part(&self, id: RequestId, part: Vec<u8>) {
        if self.highest.is_none_or(|highest| id > highest) {
            return self.outlet.close(BROKE_THE_RULES);
        }

        let Some(running) = self.requests.get(&id) else {
            return;
        };
        if running.voice.is_answered() {
            return;
        }

        let Some(upload) = &running.upload else {
            return self.outlet.close(BROKE_THE_RULES);
        };
        let size = part.len() as u64;
        let left = upload.length - upload.progress.borrow().given;
        if part.is_empty() || part.len() > LONGEST_PART || size > left {
            return self.outlet.close(BROKE_THE_RULES);
        }

        upload
            .progress
            .send_modify(|progress| progress.given += size);
        if let Err(mpsc::error::TrySendError::Full(_)) = upload.parts.try_send(part) {
            self.outlet.close(BROKE_THE_RULES);
        }
    }

    fn follow(&mut self, id: RequestId) {
        let Some(live) = self.used.live.clone() else {
            return self.refuse(id, "This server does not offer live changes");
        };
        if self.follow.is_some() {
            return self.refuse(id, "The live changes are followed already");
        }

        let voice = Voice::new(&self.outlet, id);
        let exchange = Exchange {
            server: Arc::clone(&self.server),
            used: self.used.clone(),
            voice: Arc::clone(&voice),
        };
        let client = self.client.clone();
        let bearer = self.bearer.clone();
        let running = async move { exchange.follow(client, live, bearer).await };
        self.follow = Some(Running {
            voice,
            upload: None,
            _task: AbortOnDropHandle::new(tokio::spawn(running)),
        });
    }
}

/// A message that a newer window knows and this version does not is left alone.
fn has_known_name(message: &RawJson) -> bool {
    let Ok(value) = message.read::<Value>() else {
        return false;
    };
    let name = match &value {
        Value::Object(members) => members.keys().next().map(String::as_str),
        value => value.as_str(),
    };
    matches!(
        name,
        Some("request" | "body" | "received" | "follow" | "cancel")
    )
}

/// Where a request for `path` goes. `None` if it could lead anywhere but below `api`.
fn target(api: &str, path: &str) -> Option<Url> {
    let before_query = path.split('?').next()?.to_ascii_lowercase();
    let is_refused = path.len() > LONGEST_PATH
        || !path.starts_with('/')
        || path.contains('#')
        || before_query.contains("%2f")
        || before_query.contains("%5c");
    if is_refused {
        return None;
    }

    let address = format!("{api}{path}");
    let read = Url::parse(&address).ok()?;
    (read.as_str() == address).then_some(read)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Open,
    /// No part of the request's body is confirmed any more.
    Answered,
    /// Nothing more is said about this ID.
    Over,
}

/// What is said about one ID.
struct Voice {
    outlet: Arc<Outlet>,
    id: RequestId,
    stage: Mutex<Stage>,
    /// The size of each part or change that the window has not confirmed.
    unconfirmed: watch::Sender<VecDeque<usize>>,
    /// Cancelled once nothing runs for this ID any more.
    over: CancellationToken,
}

impl Voice {
    fn new(outlet: &Arc<Outlet>, id: RequestId) -> Arc<Self> {
        Arc::new(Self {
            outlet: Arc::clone(outlet),
            id,
            stage: Mutex::new(Stage::Open),
            unconfirmed: watch::Sender::default(),
            over: CancellationToken::new(),
        })
    }

    fn say(&self, message: &ToWindow) {
        let stage = self.stage();
        if *stage != Stage::Over {
            self.outlet.send(message);
        }
    }

    fn answer(&self, message: &ToWindow) {
        let mut stage = self.stage();
        if *stage == Stage::Open {
            *stage = Stage::Answered;
            self.outlet.send(message);
        }
    }

    fn take_part(&self) {
        let stage = self.stage();
        if *stage == Stage::Open {
            self.outlet.send(&ToWindow::Received { id: self.id });
        }
    }

    fn finish(&self) {
        self.end(&ToWindow::Finished { id: self.id });
    }

    fn fail(&self, reason: FailedReason, message: &str) {
        self.end(&ToWindow::Failed {
            id: self.id,
            reason,
            message: message.to_owned(),
        });
    }

    fn end(&self, message: &ToWindow) {
        let mut stage = self.stage();
        if *stage != Stage::Over {
            *stage = Stage::Over;
            self.outlet.send(message);
            self.over.cancel();
        }
    }

    fn confirm(&self) {
        self.unconfirmed.send_modify(|unconfirmed| {
            unconfirmed.pop_front();
        });
    }

    fn is_answered(&self) -> bool {
        *self.stage() != Stage::Open
    }

    fn is_over(&self) -> bool {
        *self.stage() == Stage::Over
    }

    fn stage(&self) -> MutexGuard<'_, Stage> {
        self.stage.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The body of a request, given part by part. It fails instead of ending if not all of it
/// arrives, so that it never looks complete.
fn upload_body(
    mut parts: mpsc::Receiver<Vec<u8>>,
    length: u64,
    voice: Arc<Voice>,
    progress: Arc<watch::Sender<Progress>>,
) -> reqwest::Body {
    let mut left = length;
    let mut over = Box::pin(voice.over.clone().cancelled_owned());
    let stream = futures::stream::poll_fn(move |context| {
        if left == 0 {
            return Poll::Ready(None);
        }

        let is_over = over.as_mut().poll(context).is_ready();
        if !is_over {
            while let Some(part) = ready!(parts.poll_recv(context)) {
                if voice.is_answered() {
                    continue;
                }

                let size = part.len() as u64;
                left = left.saturating_sub(size);
                progress.send_modify(|progress| progress.taken += size);
                voice.take_part();
                return Poll::Ready(Some(Ok(part)));
            }
        }

        Poll::Ready(Some(Err(io::Error::other("the body did not arrive whole"))))
    });
    reqwest::Body::wrap_stream(stream)
}

/// What the task of one request or follow works with.
struct Exchange {
    server: Arc<Server>,
    used: PersonUse,
    voice: Arc<Voice>,
}

impl Exchange {
    async fn request(
        &self,
        request: reqwest::RequestBuilder,
        length: u64,
        progress: Arc<watch::Sender<Progress>>,
    ) {
        let voice = &self.voice;
        let checked = address::check_as_written(&self.used.api, self.used.allow_private_addresses);
        if checked.is_err() {
            return voice.fail(FailedReason::Unreachable, UNREACHABLE);
        }

        let mut progress = progress.subscribe();
        let sending = request.send();
        tokio::pin!(sending);
        let answer = loop {
            let (wait, silent) = progress.borrow_and_update().wait(length);
            tokio::select! {
                answer = &mut sending => break answer,
                Ok(()) = progress.changed() => {}
                () = sleep(wait) => return voice.fail(FailedReason::TooSlow, silent),
            }
        };
        let Ok(mut answer) = answer else {
            return voice.fail(FailedReason::Unreachable, UNREACHABLE);
        };
        if answer.status() == StatusCode::UNAUTHORIZED {
            return self.token_ended();
        }

        let mut encodings = answer.headers().get_all(header::CONTENT_ENCODING).iter();
        if encodings.any(|encoding| !encoding.as_bytes().eq_ignore_ascii_case(b"identity")) {
            return voice.fail(
                FailedReason::BadAnswer,
                "The server compressed its answer, which Runtime does not accept",
            );
        }

        let content_type = answer.headers().get(header::CONTENT_TYPE);
        let content_type = content_type.and_then(|value| value.to_str().ok());
        voice.answer(&ToWindow::Answer {
            id: voice.id,
            status: answer.status().as_u16(),
            content_type: content_type.map(str::to_owned),
            length: answer.content_length(),
        });
        loop {
            if !self.has_room().await {
                return voice.fail(FailedReason::TooSlow, WINDOW_SILENT);
            }

            let chunk = match timeout(SERVER_SILENCE, answer.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => return voice.finish(),
                Ok(Err(_)) => return voice.fail(FailedReason::Unreachable, UNREACHABLE),
                Err(_) => return voice.fail(FailedReason::TooSlow, SERVER_SILENT),
            };
            for part in chunk.chunks(LONGEST_PART) {
                if !self.has_room().await {
                    return voice.fail(FailedReason::TooSlow, WINDOW_SILENT);
                }

                voice
                    .unconfirmed
                    .send_modify(|unconfirmed| unconfirmed.push_back(part.len()));
                voice.say(&ToWindow::Body {
                    id: voice.id,
                    bytes: Part(part.to_vec()),
                });
            }
        }
    }

    /// Waits until another part of the answer may be on the way. `false` if the window
    /// confirms none for too long.
    async fn has_room(&self) -> bool {
        let mut unconfirmed = self.voice.unconfirmed.subscribe();
        let room = unconfirmed.wait_for(|unconfirmed| unconfirmed.len() < PARTS_AT_ONCE);
        timeout(WINDOW_SILENCE, room).await.is_ok()
    }

    async fn follow(&self, client: reqwest::Client, live: Url, bearer: HeaderValue) {
        let voice = &self.voice;
        let limits = Limits::default().max_payload_len(Some(LONGEST_CHANGE));
        let allow_private = self.used.allow_private_addresses;
        let opening = socket::open(&client, &live, bearer, allow_private, limits);
        let mut socket = match timeout(ANSWER_STARTS, opening).await {
            Ok(Ok(socket)) => socket,
            Ok(Err(NotOpened::Answered(StatusCode::UNAUTHORIZED))) => return self.token_ended(),
            Ok(Err(NotOpened::Answered(
                status @ (StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            ))) => {
                voice.answer(&ToWindow::Answer {
                    id: voice.id,
                    status: status.as_u16(),
                    content_type: None,
                    length: Some(0),
                });
                return voice.finish();
            }
            Ok(Err(_)) => return voice.fail(FailedReason::Unreachable, UNREACHABLE),
            Err(_) => return voice.fail(FailedReason::TooSlow, SERVER_SILENT),
        };

        voice.say(&ToWindow::Following { id: voice.id });
        let mut is_pinged = false;
        loop {
            let message = match timeout(QUIET, socket.next()).await {
                Ok(Some(Ok(message))) => message,
                Ok(Some(Err(tokio_websockets::Error::PayloadTooLong { .. }))) => {
                    return voice.fail(
                        FailedReason::BadAnswer,
                        "The server sent a live change that is too long",
                    );
                }
                Ok(_) => return voice.fail(FailedReason::Unreachable, UNREACHABLE),
                Err(_) if !is_pinged => {
                    is_pinged = true;
                    let ping = timeout(QUIET, socket.send(Message::ping(Vec::new()))).await;
                    if !matches!(ping, Ok(Ok(()))) {
                        return voice.fail(FailedReason::Unreachable, UNREACHABLE);
                    }

                    continue;
                }
                Err(_) => return voice.fail(FailedReason::TooSlow, SERVER_SILENT),
            };
            is_pinged = false;
            if let Some((code, _)) = message.as_close() {
                if u16::from(code) == socket::TOKEN_ENDED {
                    return self.token_ended();
                }

                return voice.fail(FailedReason::Unreachable, UNREACHABLE);
            }

            let Some(text) = message.as_text() else {
                continue;
            };
            let change = ToWindow::Changed {
                id: voice.id,
                text: text.to_owned(),
            };
            let sent = RawJson::of(&change).map_or(0, |sent| sent.as_str().len());
            let size = sent.max(LEAST_COUNTED);
            let waiting: usize = voice.unconfirmed.borrow().iter().sum();
            if waiting + size > MOST_UNCONFIRMED_CHANGES {
                return voice.fail(FailedReason::TooSlow, WINDOW_SILENT);
            }

            voice
                .unconfirmed
                .send_modify(|unconfirmed| unconfirmed.push_back(size));
            voice.say(&change);
        }
    }

    /// Closes this channel at once. The others close as the login changes.
    fn token_ended(&self) {
        self.server.end_person_token(self.used.token.clone());
        self.voice.outlet.close(SIGN_IN_ENDED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const API: &str = "https://notes.example.com/api";

    #[test]
    fn a_path_is_added_to_the_address_as_it_is() {
        for path in [
            "/",
            "/notes",
            "/notes/",
            "//example.org/x",
            "/@example.org",
            "/a%20b?name=a%2Fb%5Cc%27",
            "/notes?",
            "/?to=//example.org/..",
        ] {
            let read = target(API, path);
            assert_eq!(
                read.map(String::from),
                Some(format!("{API}{path}")),
                "{path}"
            );
        }
    }

    #[test]
    fn a_path_that_could_lead_elsewhere_or_would_be_changed_is_refused() {
        for path in [
            "",
            "notes",
            "@example.org",
            "?a=1",
            "/..",
            "/../secrets",
            "/a/./b",
            "/%2e%2e/secrets",
            "/.%2E",
            "/a\\b",
            "/\\example.org",
            "/a b",
            "/a\tb",
            "/a\nb",
            "/a ",
            "/a#b",
            "/?a#b",
            "/a%2Fb",
            "/a%2fb",
            "/a%5Cb",
            "/a%5cb",
            "/?name='",
            "/é",
        ] {
            assert_eq!(target(API, path), None, "{path:?}");
        }

        let longest = format!("/{}", "a".repeat(LONGEST_PATH - 1));
        assert!(target(API, &longest).is_some());
        assert_eq!(target(API, &format!("{longest}a")), None);
    }

    #[test]
    fn the_time_an_answer_may_take_depends_on_who_is_waited_for() {
        let after = |given, taken, length| Progress { given, taken }.wait(length).0;

        assert_eq!(after(0, 0, 0), Duration::from_secs(90));
        assert_eq!(after(5, 0, 9), Duration::from_secs(30));
        assert_eq!(after(5, 5, 9), Duration::from_secs(2 * 60));
        assert_eq!(after(0, 0, 9), Duration::from_secs(2 * 60));
        assert_eq!(after(9, 5, 9), Duration::from_secs(30));
        assert_eq!(after(9, 9, 9), Duration::from_secs(15 * 60));
    }
}
