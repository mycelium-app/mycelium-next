use std::{
    collections::HashMap,
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use futures::future::join_all;
use http::{HeaderName, HeaderValue, StatusCode, header};
use rmcp::{
    ClientHandler, ClientLifecycleMode, ClientServiceExt, Peer, RoleClient, ServiceError,
    model::{
        CallToolRequest, CallToolRequestParams, CallToolResult, CancelledNotificationParam,
        ClientCapabilities, ClientConfig, ClientRequest, Implementation, JsonObject,
        ListToolsRequest, PaginatedRequestParams, ProgressNotificationParam, ProgressToken,
        ProtocolVersion, ServerResult, SubscriptionFilter,
    },
    service::{ClientInitializeError, NotificationContext, PeerRequestOptions, RunningService},
    transport::{
        StreamableHttpClientTransport, TokioChildProcess,
        auth::{AuthError, WWWAuthenticateParams},
        child_process::process_wrap::tokio::CommandWrap,
        streamable_http_client::{StreamableHttpClientTransportConfig, StreamableHttpError},
    },
};
use runtime_protocol::{
    id::{GroupId, McpServerId, Timestamp},
    mcp::{
        AccountStatus, Answer, AppServer, ChatOpened, EarlierLogin, ForRouters, FromMcp,
        HttpServer, InternalApp, McpServer, NamedGroup, PersonAccess, PersonState, ProgramServer,
        Question, RemainingSignIn, Reply, RouterStatus, Secret, ServerKind, ServerState,
        ServerStatus, SignInFor, Signing, ToolSummary,
    },
    mentions::Mention,
    raw::RawJson,
    signed_call::{self, Call, Origin, PrivateKey},
};
use serde_json::{Value, json};
use tokio::{
    io::AsyncReadExt,
    process::{ChildStderr, Command},
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::{
    sync::CancellationToken,
    task::{AbortOnDropHandle, TaskTracker},
};
use url::Url;
use uuid::Uuid;

use crate::{
    address::{self, AddressError, Audience},
    app_channel::AppChannel,
    error_text::{describe, hide, hide_address},
    extensions::{
        self, AddressRefused, Declared, InstructionsAddresses, Offers, PersonDeclaration,
        RouterDeclaration,
    },
    instructions::{self, End, Retry},
    link::Link,
    login::{
        self, Adopted, Login, LoginLock, LoginStore, Refreshed, SignIn, SignInAs, SignInError,
        Summary,
    },
    login_client::{LoginClient, SentToken},
    mentions::{self, Listener},
    router::{Account, Owners},
    tool::{KnownTool, NameError, ReadTools},
};

const NO_MCP_SERVER: &str = "There is no MCP server at this address. Enter the whole address, \
     as the server's instructions give it, such as https://mcp.example.com/mcp";
const CONNECTING_LASTS: Duration = Duration::from_secs(60);
const LOOKING_FOR_OFFERS_LASTS: Duration = Duration::from_secs(10);
/// How long a server has to show whether it still accepts a token.
const PROBING_LASTS: Duration = Duration::from_secs(5);
const LISTING_LASTS: Duration = Duration::from_secs(30);
const CALL_WAITS_FOR_CONNECTION: Duration = Duration::from_secs(10);
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_secs(60);
const MOST_TOOL_PAGES: usize = 100;
const CANCELLING_LASTS: Duration = Duration::from_secs(5);
const ERROR_OUTPUT_READ: usize = 8000;
const ERROR_OUTPUT_SHOWN: usize = 2000;
const BASIC_VARIABLES: [&str; 8] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "TMPDIR",
];

/// One MCP server, connected for as long as this value is not stopped.
///
/// All chats share the connection, as they share the login.
pub struct Server {
    waits: Waits,
    config: McpServer,
    /// Set for a server that is told which chat each call comes from.
    signing: Mutex<Option<Signing>>,
    following: Mutex<Following>,
    /// Lets one task at a time change what is followed.
    following_turn: tokio::sync::Mutex<()>,
    /// A person disconnected Runtime there, so its token never works again.
    disconnected: AtomicBool,
    /// Starts the name of each of its tools.
    name_for_agents: Result<String, NameError>,
    link: Arc<Link>,
    /// Shared by all servers.
    owners: Arc<Owners>,
    login: Option<LoginStore>,
    /// Where the server last was, which can differ from the address entered.
    found: Mutex<Option<Url>>,
    /// Set for a server that said it speaks only versions that start with `initialize`.
    older_version: Mutex<Option<ProtocolVersion>>,
    now: watch::Sender<Now>,
    sign_in: tokio::sync::Mutex<Option<SignIn>>,
    /// A sign-in that waits for a person to say whether it may replace the one in use,
    /// with the ID of that question.
    asked: Mutex<Option<AskedSignIn>>,
    /// The sign-ins that the newest list of servers gives to be ended.
    earlier: Mutex<Vec<EarlierLogin>>,
    /// The server became ready, or that list changed.
    earlier_due: Notify,
    /// Something may have changed: read the tools again, or connect again.
    recheck: Arc<Notify>,
    /// The login changed, so the connection in use has to go.
    reconnect: Notify,
    groups: Mutex<HashMap<Option<GroupId>, Arc<GroupSlot>>>,
    /// What stopping waits for.
    tasks: TaskTracker,
    /// The token for all groups, or the entered one, that the server last refused.
    refused_token: Mutex<Option<Secret>>,
    /// What this node tells each router. `None` until the server sends it.
    for_routers: watch::Receiver<Option<ForRouters>>,
    /// Tells the router's live connection that the ledger holds a mention.
    mentions_stored: mpsc::UnboundedSender<String>,
    /// What that connection takes, so that one after it carries on with it.
    mentions_to_accept: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<String>>>,
    stop: CancellationToken,
}

/// How long to wait where nothing else says when to go on.
#[derive(Clone, Copy)]
pub struct Waits {
    /// How long a person has to say whether a sign-in may replace another.
    pub answer: Duration,
    /// When to try again for earlier sign-ins that could not be handled.
    pub earlier: Duration,
    /// When to read the list of a router again that cannot say that it changed.
    pub reread: Duration,
}

/// What a channel of a window uses, as long as it stays open.
#[derive(Clone, PartialEq, Eq)]
pub struct PersonUse {
    /// The server's own address.
    pub server: Url,
    /// Where requests go, without a `/` at its end.
    pub api: String,
    pub live: Option<Url>,
    pub token: Secret,
    pub allow_private_addresses: bool,
}

/// What is known about the server at this moment.
#[derive(Clone)]
pub struct Now {
    pub state: ServerState,
    /// Also those of accounts that belong to another server.
    pub tools: Arc<Vec<KnownTool>>,
    pub accounts: Arc<Vec<Account>>,
    /// As the server last declared that it is a router. `None` without that extension.
    router: Option<RouterDeclaration>,
    /// Its description before a sign-in says that it is a router.
    described_router: bool,
    /// When the list of tools was last read, or the connection lost after that.
    answered_at: Option<Timestamp>,
    skipped: Vec<String>,
    is_connected: bool,
    /// What the server sent when it refused a request for lack of a login.
    challenge: Option<String>,
    /// The router answered 403 to the opening request of its live connection.
    mentions_need_sign_in: bool,
    offers_instructions: bool,
    /// As the server last declared them. `None` until then.
    instructions: Option<Result<InstructionsAddresses, AddressRefused>>,
    /// As the server last declared it for a person. `None` without that extension.
    person_declaration: Option<Result<PersonDeclaration, AddressRefused>>,
    /// What is true of the last connection. `None` while the saved values still count.
    person: Option<Option<Declared>>,
    /// From the description that was read when a login was needed.
    described: Option<Declared>,
    new_login: NewLogin,
}

impl Now {
    fn tried_new_login(&mut self) {
        if self.new_login == NewLogin::Trying {
            self.new_login = NewLogin::Tried;
        }
    }

    fn skipped(&self) -> Vec<String> {
        let mut skipped = self.skipped.clone();
        if let Some(Err(refused)) = &self.instructions {
            skipped.push(format!("instructions: {refused}"));
        }

        let person_refused = match &self.person_declaration {
            Some(Ok(declaration)) => declaration.left_out.as_slice(),
            Some(Err(refused)) => std::slice::from_ref(refused),
            None => &[],
        };
        let person_refused = person_refused.iter();
        skipped.extend(person_refused.map(|refused| format!("person: {refused}")));

        let router_refused = self.router.iter().flat_map(|router| &router.left_out);
        skipped.extend(router_refused.map(|refused| format!("router: {refused}")));

        skipped
    }

    fn is_router(&self) -> bool {
        self.router.is_some() || self.described_router || !self.accounts.is_empty()
    }

    fn instructions_addresses(&self) -> Option<&InstructionsAddresses> {
        self.instructions.as_ref()?.as_ref().ok()
    }
}

struct NotConnected {
    state: ServerState,
    /// The host may know a better address for its MCP server.
    is_maybe_elsewhere: bool,
}

impl From<ServerState> for NotConnected {
    fn from(state: ServerState) -> Self {
        Self {
            state,
            is_maybe_elsewhere: false,
        }
    }
}

/// How an address answered that gave no connection.
#[derive(PartialEq, Eq)]
enum Refusal {
    /// As a host does where it has no MCP server.
    NoMcpServer,
    /// As an MCP server does not, unless something is wrong with the request.
    Unclear,
    Other,
}

pub enum CallEnd {
    /// The server's result, as MCP describes it.
    Result(Value),
    /// The server refused the call, and says why.
    Refused(String),
    /// There is no result. The tool may have run.
    Failed(String),
    Cancelled,
}

type ProgressRoutes =
    Arc<Mutex<HashMap<ProgressToken, mpsc::UnboundedSender<ProgressNotificationParam>>>>;

#[derive(Default)]
struct Following {
    /// The groups of the network, if this node follows instructions.
    groups: Option<Vec<NamedGroup>>,
    follower: Option<Follower>,
    /// The router's live connection, for as long as it uses this token.
    mentions: Option<Mentions>,
}

struct Follower {
    token: Secret,
    groups: watch::Sender<Vec<NamedGroup>>,
    _task: AbortOnDropHandle<()>,
}

struct Mentions {
    token: Secret,
    _task: AbortOnDropHandle<()>,
}

/// How far the newest login has come.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NewLogin {
    Untried,
    /// A connection with it is being made or read.
    Trying,
    /// It is in use and what the server declares was read, or it gave no connection.
    Tried,
}

/// A sign-in that waits for a person to say whether it may replace the one in use.
struct AskedSignIn {
    /// The ID of that question.
    attempt: String,
    login: Login,
    asked_at: Instant,
}

/// What to do with a new sign-in for all groups.
enum Replacing {
    Ask,
    Save {
        is_new_sign_in: bool,
        kept_matches: bool,
    },
}

/// A group's own connection, so that a server cannot mix what it keeps for
/// different groups. It closes when nothing uses it any more.
pub struct GroupConnection {
    audience: Audience,
    peer: Peer<RoleClient>,
    progress: ProgressRoutes,
    sent: SentToken,
    /// The tools when they were last listed on this connection.
    listed: tokio::sync::Mutex<Option<Arc<Vec<KnownTool>>>>,
    close: CancellationToken,
}

impl Drop for GroupConnection {
    fn drop(&mut self) {
        self.close.cancel();
    }
}

struct GroupSlot {
    /// Ends every connection made in this slot, also one still being made.
    closed: CancellationToken,
    /// Locked while the connection is being made, so that calls share one.
    connection: tokio::sync::Mutex<Option<Arc<GroupConnection>>>,
}

type Connected = RunningService<RoleClient, Handler>;

impl Server {
    /// Starts connecting. The task ends some time after [`Server::stop`], once
    /// a local program has stopped.
    pub fn start(
        config: McpServer,
        name_for_agents: Result<String, NameError>,
        link: Arc<Link>,
        owners: Arc<Owners>,
        tools_changed: watch::Sender<u64>,
        for_routers: watch::Receiver<Option<ForRouters>>,
        waits: Waits,
    ) -> (Arc<Self>, JoinHandle<()>) {
        let login = match &config.kind {
            ServerKind::Http(http) => Some(LoginStore::new(
                config.id,
                http.address.clone(),
                Arc::clone(&link),
                http.login.clone(),
            )),
            _ => None,
        };
        let earlier = match &config.kind {
            ServerKind::Http(http) => http.earlier_logins.clone(),
            _ => Vec::new(),
        };
        let signing = match &config.kind {
            ServerKind::Http(http) => http.signing.clone(),
            ServerKind::App(app) => Some(Signing {
                network: app.network.clone(),
                key: app.key.clone(),
            }),
            ServerKind::Program(_) => None,
        };
        let (mentions_stored, mentions_to_accept) = mpsc::unbounded_channel();
        let server = Arc::new(Self {
            waits,
            refused_token: Mutex::default(),
            signing: Mutex::new(signing),
            following: Mutex::default(),
            following_turn: tokio::sync::Mutex::default(),
            disconnected: AtomicBool::new(false),
            config,
            name_for_agents,
            link,
            owners,
            login,
            found: Mutex::default(),
            older_version: Mutex::default(),
            now: watch::Sender::new(Now {
                state: ServerState::Connecting,
                tools: Arc::default(),
                accounts: Arc::default(),
                router: None,
                described_router: false,
                answered_at: None,
                skipped: Vec::new(),
                is_connected: false,
                challenge: None,
                mentions_need_sign_in: false,
                offers_instructions: false,
                instructions: None,
                person_declaration: None,
                person: None,
                described: None,
                new_login: NewLogin::Untried,
            }),
            sign_in: tokio::sync::Mutex::default(),
            asked: Mutex::default(),
            earlier: Mutex::new(earlier),
            earlier_due: Notify::new(),
            recheck: Arc::default(),
            reconnect: Notify::new(),
            groups: Mutex::default(),
            tasks: TaskTracker::new(),
            for_routers,
            mentions_stored,
            mentions_to_accept: Arc::new(tokio::sync::Mutex::new(mentions_to_accept)),
            stop: CancellationToken::new(),
        });
        server.tasks.spawn(Arc::clone(&server).end_earlier_logins());
        let task = tokio::spawn(Arc::clone(&server).run(tools_changed));
        (server, task)
    }

    /// Follows the instructions of a server that a person gave a token for, or signed in
    /// to for all groups, once it declares them, or stops with `None`.
    pub async fn follow_instructions(self: &Arc<Self>, groups: Option<&[NamedGroup]>) {
        self.following().groups = groups.map(<[NamedGroup]>::to_vec);
        self.update_following().await;
    }

    /// The names of the machines that reach this router, as it may show them.
    fn machines(&self, all: &ForRouters) -> Vec<String> {
        let named = all.machines.get(&self.config.id);

        mentions::machines(named.map(Vec::as_slice).unwrap_or_default())
    }

    /// Starts, changes or stops following to match the groups and the token.
    async fn update_following(self: &Arc<Self>) {
        if !matches!(self.config.kind, ServerKind::Http(_)) {
            return;
        }

        let _turn = self.following_turn.lock().await;
        let token = self.token_for_all_groups().await;
        let is_older_sign_in = match &self.login {
            Some(store) => token.is_none() && store.current().await.is_some(),
            None => false,
        };
        let mut following = self.following();
        let is_over = self.stop.is_cancelled() || self.disconnected.load(Ordering::SeqCst);
        let token = token.filter(|_| !is_over);
        match &token {
            Some(token) => self.update_mentions(&mut following, token),
            None => {
                following.mentions = None;
                self.set_mentions_need_sign_in(is_older_sign_in);
            }
        }

        let (Some(groups), Some(token)) = (following.groups.clone(), token) else {
            following.follower = None;
            return;
        };
        if let Some(follower) = &following.follower
            && follower.token == token
        {
            follower.groups.send_if_modified(|current| {
                let is_changed = *current != groups;
                *current = groups;
                is_changed
            });
            return;
        }

        let (current, changes) = watch::channel(groups);
        let is_known = self.signing().is_some();
        let passing_on = Arc::clone(self).pass_on_instructions(token.clone(), is_known, changes);
        following.follower = Some(Follower {
            token,
            groups: current,
            _task: AbortOnDropHandle::new(tokio::spawn(passing_on)),
        });
    }

    /// Starts the live connection for this token, unless one already has it.
    fn update_mentions(self: &Arc<Self>, following: &mut Following, token: &Secret) {
        let is_running = following
            .mentions
            .as_ref()
            .is_some_and(|mentions| mentions.token == *token);
        if is_running {
            return;
        }

        self.set_mentions_need_sign_in(false);
        let running = Arc::clone(self).pass_on_mentions(token.clone());
        following.mentions = Some(Mentions {
            token: token.clone(),
            _task: AbortOnDropHandle::new(tokio::spawn(running)),
        });
    }

    fn set_mentions_need_sign_in(&self, next: bool) {
        self.now.send_if_modified(|now| {
            let is_changed = now.mentions_need_sign_in != next;
            now.mentions_need_sign_in = next;
            is_changed
        });
    }

    /// Keeps the router's mentions coming for as long as its token lasts. A 401 is
    /// refreshed once, and a 403 waits for another sign-in.
    async fn pass_on_mentions(self: Arc<Self>, token: Secret) {
        let ServerKind::Http(http) = &self.config.kind else {
            return;
        };
        let server = self.config.id;
        let http = http.clone();
        let pass_on = |mention: Mention| {
            self.link.send(FromMcp::Mentioned {
                router: server,
                mention: Box::new(mention),
            });
        };
        let mut now = self.now.subscribe();
        let mut routers = self.for_routers.clone();
        let mut listener = Listener::new(Arc::clone(&self.mentions_to_accept));
        let mut retry = Retry::first();
        let mut token = token;
        let mut refused: Option<Secret> = None;
        loop {
            let is_refused = refused.as_ref() == Some(&token);
            let live = match is_refused {
                true => None,
                false => live_of(&now.borrow()),
            };
            let state = self.router_state(routers.borrow().as_ref());
            let (Some(live), Some(state)) = (live, state) else {
                tokio::select! {
                    () = self.stop.cancelled() => return,
                    changed = now.changed() => if changed.is_err() { return },
                    changed = routers.changed() => if changed.is_err() { return },
                }
                continue;
            };

            let (told, changes) = watch::channel(state);
            let keeping = Arc::clone(&self).keep_router_state(told);
            let keeping = AbortOnDropHandle::new(tokio::spawn(keeping));
            let Some(source) = mentions::Source::new(&http, &token, live.clone()) else {
                eprintln!("runtime_mcp: the live connection of {server} cannot be opened");
                return;
            };
            let ended = tokio::select! {
                end = mentions::follow(&source, changes, &mut listener, &pass_on) => Some(end),
                () = self.stop.cancelled() => None,
                _ = now.wait_for(|now| live_of(now) != Some(live.clone())) => None,
            };
            drop(keeping);
            let Some(ended) = ended else {
                if self.stop.is_cancelled() {
                    return;
                }

                continue;
            };

            match ended {
                mentions::End::NotSignedInForMentions => {
                    self.set_mentions_need_sign_in(true);
                    refused = Some(token.clone());
                }
                mentions::End::TokenEnded => {
                    let current = self.token_for_all_groups().await;
                    match current.filter(|current| *current != token) {
                        Some(current) => token = current,
                        None => {
                            self.end_token(token);
                            return;
                        }
                    }
                }
                mentions::End::Refused => match self.refresh_after(&token).await {
                    Refreshed::Token(next) => token = next,
                    Refreshed::NotNow => sleep(retry.after(Duration::ZERO)).await,
                    Refreshed::Ended => {
                        self.end_token(token);
                        return;
                    }
                },
            }
        }
    }

    /// Keeps the state that the router is told current. Equal states are not told again.
    async fn keep_router_state(self: Arc<Self>, told: watch::Sender<mentions::State>) {
        let mut routers = self.for_routers.clone();
        loop {
            let next = self.router_state(routers.borrow().as_ref());
            if let Some(next) = next {
                told.send_if_modified(|current| {
                    let is_changed = *current != next;
                    *current = next;
                    is_changed
                });
            }

            tokio::select! {
                () = self.stop.cancelled() => return,
                changed = routers.changed() => if changed.is_err() { return },
            }
        }
    }

    /// What this node tells the router, once it declared a live address and the server
    /// sent what this node is to say.
    fn router_state(&self, all: Option<&ForRouters>) -> Option<mentions::State> {
        let ServerKind::Http(http) = &self.config.kind else {
            return None;
        };
        let network = http.network.as_ref()?.network.clone();
        let all = all?;

        Some(mentions::State {
            network,
            machines: self.machines(all),
            groups: all.groups.clone(),
            mentions: all.mentions.contains(&self.config.id),
        })
    }

    /// The entered token, or the one of a sign-in for all groups.
    async fn token_for_all_groups(&self) -> Option<Secret> {
        let ServerKind::Http(http) = &self.config.kind else {
            return None;
        };
        match (&http.token, &self.login) {
            (Some(token), _) => Some(token.clone()),
            (None, Some(store)) => {
                let login = store.current().await;
                login.and_then(|login| login.network_token())
            }
            (None, None) => None,
        }
    }

    /// Asks for another token after the router refused the one in use.
    async fn refresh_after(&self, refused: &Secret) -> Refreshed {
        let (ServerKind::Http(http), Some(store)) = (&self.config.kind, self.connecting_login())
        else {
            return Refreshed::Ended;
        };
        if !store.refreshes().await {
            return Refreshed::Ended;
        }

        let Ok(entered) = Url::parse(http.address.expose()) else {
            return Refreshed::NotNow;
        };
        let signed_in_at = store.signed_in_at().await;
        let address = signed_in_at.unwrap_or(entered);
        let Ok((manager, _)) = store.manager(&address, http).await else {
            return Refreshed::NotNow;
        };

        store.refresh_after(refused, &manager).await
    }

    /// The router's live connection told this node that the token ended, or it refused
    /// a refresh: a person has to sign in again.
    fn end_token(&self, token: Secret) {
        *self.refused_token() = Some(token);
        self.disconnected.store(true, Ordering::SeqCst);
        self.connect_again();
    }

    /// The ledger holds this mention, so the router may delete it.
    pub fn mention_stored(&self, id: String) {
        let _ = self.mentions_stored.send(id);
    }

    async fn pass_on_instructions(
        self: Arc<Self>,
        token: Secret,
        mut is_known: bool,
        groups: watch::Receiver<Vec<NamedGroup>>,
    ) {
        let ServerKind::Http(http) = &self.config.kind else {
            return;
        };
        let server = self.config.id;
        let address = &http.address;
        let pass_on = |instructions| {
            self.link.send(FromMcp::Instructions {
                server,
                address: address.clone(),
                instructions,
            });
        };
        let mut now = self.now.subscribe();
        let mut token = token;
        let started_with = token.clone();
        let mut retry = Retry::first();
        let end = loop {
            let addresses = {
                let can_start = |now: &Now| {
                    let is_revoked = is_known && now.state == ServerState::NeedsLogin;
                    now.instructions_addresses().is_some() || is_revoked
                };
                let Ok(now) = now.wait_for(can_start).await else {
                    return;
                };
                now.instructions_addresses().cloned()
            };
            let Some(addresses) = addresses else {
                break End::Disconnected;
            };
            let follow = instructions::follow(
                http.clone(),
                token.clone(),
                addresses.clone(),
                &mut is_known,
                groups.clone(),
                &pass_on,
            );
            let ended = tokio::select! {
                end = follow => Some(end),
                _ = now.wait_for(|now| now.instructions_addresses() != Some(&addresses)) => None,
            };
            let Some(end) = ended else {
                continue;
            };
            if end != End::Disconnected {
                break end;
            }

            match self.refresh_after(&token).await {
                Refreshed::Token(next) => token = next,
                Refreshed::NotNow => sleep(retry.after(Duration::ZERO)).await,
                Refreshed::Ended => break end,
            }
        };
        if end == End::Disconnected {
            let following = self.following();
            let follower = following.follower.as_ref();
            if follower.is_none_or(|follower| follower.token != started_with) {
                return;
            }

            *self.refused_token() = Some(token);
            self.disconnected.store(true, Ordering::SeqCst);
            drop(following);
            self.connect_again();
            self.link.send(FromMcp::InstructionsDisconnected {
                server,
                address: address.clone(),
            });
        }
    }

    fn refused_token(&self) -> MutexGuard<'_, Option<Secret>> {
        self.refused_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn following(&self) -> MutexGuard<'_, Following> {
        self.following
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn signing(&self) -> Option<Signing> {
        let signing = self.signing.lock().unwrap_or_else(PoisonError::into_inner);
        signing.clone()
    }

    pub fn stop(&self) {
        self.stop.cancel();
        let mut following = self.following();
        following.follower = None;
        following.mentions = None;
        drop(following);
        self.close_groups();
    }

    pub fn id(&self) -> McpServerId {
        self.config.id
    }

    /// As the person typed it.
    pub fn name(&self) -> &str {
        &self.config.name
    }

    pub fn kind(&self) -> &ServerKind {
        &self.config.kind
    }

    pub fn now(&self) -> Now {
        self.now.borrow().clone()
    }

    /// The tools that chats can use: the server's own, and those of its accounts that
    /// belong to it.
    pub fn offered_tools(&self) -> Vec<KnownTool> {
        self.offered_of(&self.now.borrow())
    }

    fn offered_of(&self, now: &Now) -> Vec<KnownTool> {
        let is_offered = |tool: &&KnownTool| self.owners.belongs_to(tool.id.server, self.config.id);
        now.tools.iter().filter(is_offered).cloned().collect()
    }

    /// The other accounts that a call names in its inputs, each once and with its name.
    /// The error says which input does not name an account of this router.
    pub fn other_accounts(
        &self,
        tool: &KnownTool,
        arguments: Option<&JsonObject>,
    ) -> Result<Vec<(McpServerId, String)>, String> {
        let now = self.now.borrow();
        let mut others: Vec<(McpServerId, String)> = Vec::new();
        for input in &tool.account_arguments {
            let value = arguments.and_then(|arguments| arguments.get(input));
            let Some(value) = value.filter(|value| !value.is_null()) else {
                continue;
            };
            let account = value.as_str().and_then(|text| {
                let id: McpServerId = text.parse().ok()?;
                let is_exact = id.to_string() == text;
                let is_ours = is_exact && self.owners.belongs_to(id, self.config.id);
                now.accounts
                    .iter()
                    .find(|account| is_ours && account.id == id)
            });
            let Some(account) = account else {
                return Err(format!(
                    "The input {input} has to be the ID of an account of {}",
                    self.config.name
                ));
            };
            let is_named = others.iter().any(|(id, _)| *id == account.id);
            if account.id != tool.id.server && !is_named {
                others.push((account.id, account.name.clone()));
            }
        }

        Ok(others)
    }

    /// Whether `config` describes this same server, and agents still call it
    /// the same. Takes over its login if so.
    pub async fn keep_for(
        &self,
        config: &McpServer,
        name_for_agents: &Result<String, NameError>,
    ) -> bool {
        if self.name_for_agents != *name_for_agents
            || without_login(&self.config) != without_login(config)
        {
            return false;
        }

        if let ServerKind::Http(http) = &config.kind {
            let mut signing = self.signing.lock().unwrap_or_else(PoisonError::into_inner);
            *signing = http.signing.clone();
        }

        if let (Some(store), ServerKind::Http(http)) = (&self.login, &config.kind) {
            let adopted = store.adopt(http.login.clone()).await;
            let token = self.token_for_all_groups().await;
            let is_untried = token.is_some() && token != *self.refused_token();
            let is_waiting = {
                let now = self.now.borrow();
                !now.is_connected && now.state != ServerState::Connecting
            };
            if adopted == Adopted::OtherLogin {
                self.start_over();
            } else if adopted == Adopted::Refreshed {
                if is_untried {
                    self.disconnected.store(false, Ordering::SeqCst);
                }

                if is_waiting {
                    self.connect_again();
                }
            }

            if adopted != Adopted::Nothing {
                self.earlier_due.notify_one();
            }
        }

        if let ServerKind::Http(http) = &config.kind {
            let mut earlier = self.earlier();
            if *earlier != http.earlier_logins {
                earlier.clone_from(&http.earlier_logins);
                self.earlier_due.notify_one();
            }
        }

        true
    }

    fn earlier(&self) -> MutexGuard<'_, Vec<EarlierLogin>> {
        self.earlier.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn changes(&self) -> watch::Receiver<Now> {
        self.now.subscribe()
    }

    pub fn login_changes(&self) -> Option<watch::Receiver<Summary>> {
        self.login.as_ref().map(LoginStore::changes)
    }

    /// Waits until the server is removed or replaced.
    pub async fn stopped(&self) {
        self.stop.cancelled().await;
    }

    /// Waits until the first attempt to connect has ended, either way.
    pub async fn settled(&self) {
        let mut now = self.now.subscribe();
        tokio::select! {
            _ = now.wait_for(|now| now.state != ServerState::Connecting) => {}
            () = self.stop.cancelled() => {}
        }
    }

    /// Waits until the newest login is in use, with what the server declares read, or
    /// has given no connection. `false` if the server is stopped first. A server with an
    /// entered token never gets there: a list without the token replaces it.
    pub async fn took_up_login(&self) -> bool {
        let has_token = self.has_entered_token();
        let mut now = self.now.subscribe();
        let taken_up = now.wait_for(|now| {
            !has_token && now.new_login == NewLogin::Tried && now.state != ServerState::Connecting
        });
        tokio::select! {
            biased;
            () = self.stop.cancelled() => false,
            _ = taken_up => true,
        }
    }

    pub fn try_again(&self) {
        self.recheck.notify_one();
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    fn has_entered_token(&self) -> bool {
        matches!(&self.config.kind, ServerKind::Http(http) if http.token.is_some())
    }

    /// Lets go of a group's connection. Calls that still run keep it open.
    pub fn release(&self, group: Option<GroupId>) {
        self.groups().remove(&group);
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each is a part of the one call that a chat makes"
    )]
    pub async fn call(
        &self,
        connection: &GroupConnection,
        chat: &ChatOpened,
        tool: &str,
        arguments: Option<JsonObject>,
        is_approved: bool,
        progress: mpsc::UnboundedSender<ProgressNotificationParam>,
        cancelled: &CancellationToken,
    ) -> CallEnd {
        if let Err(state) = self.learn_headers(connection, tool).await {
            return CallEnd::Failed(why_unusable(&state));
        }

        let peer = &connection.peer;
        let mut params = CallToolRequestParams::new(tool.to_owned());
        params.arguments = arguments;
        if let Some(signing) = self.signing() {
            let Some(audience) = connection.audience.get() else {
                return CallEnd::Refused("Missing MCP address".to_owned());
            };
            let Ok(key) = PrivateKey::from_jwk(&signing.key) else {
                return CallEnd::Refused("Check the network signing key".to_owned());
            };
            let Ok(arguments) = params.arguments.as_ref().map(RawJson::of).transpose() else {
                return CallEnd::Refused("Cannot sign these arguments".to_owned());
            };
            let call = Call {
                network: &signing.network,
                audience: &audience,
                tool,
                arguments: arguments.as_ref(),
            };
            let origin = Origin {
                chat: chat.chat.to_string(),
                group: chat.group.map(|group| group.to_string()),
                agent: chat.agent.clone(),
                approved: is_approved,
            };
            let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
                return CallEnd::Refused("Check the system clock".to_owned());
            };
            let Ok(signature) = key.sign(&call, &origin, now.as_secs()) else {
                return CallEnd::Refused("Cannot sign this call".to_owned());
            };

            params
                .meta
                .get_or_insert_default()
                .insert(signed_call::KEY.to_owned(), Value::String(signature));
        }

        let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));
        let sent = peer
            .send_request_with_option(request, PeerRequestOptions::no_options())
            .await;
        let handle = match sent {
            Ok(handle) => handle,
            Err(error) => return self.call_failed(tool, &error),
        };
        let request_id = handle.id.clone();
        let _route = ProgressRoute::open(
            &connection.progress,
            handle.progress_token.clone(),
            progress,
        );
        let answered = tokio::select! {
            answered = handle.await_response() => answered,
            () = cancelled.cancelled() => {
                let reason = Some("The agent no longer needs the result".to_owned());
                let taken_back = CancelledNotificationParam::new(Some(request_id), reason);
                let _ = timeout(CANCELLING_LASTS, peer.notify_cancelled(taken_back)).await;
                return CallEnd::Cancelled;
            }
        };
        let end = match answered {
            Ok(result) => read_call_result(result),
            Err(error) => self.call_failed(tool, &error),
        };
        let has_worked = matches!(&end, CallEnd::Result(result) if result["isError"] != true);
        if !has_worked && connection.audience.may_be_outdated() && self.signing().is_some() {
            self.release(chat.group);
        }

        end
    }

    /// Opens the connection if the group has none. Says why if it cannot.
    pub async fn connection_of(
        &self,
        group: Option<GroupId>,
    ) -> Result<Arc<GroupConnection>, String> {
        loop {
            self.wait_until_usable().await?;
            let slot = self.slot_of(group);
            let mut connection = slot.connection.lock().await;
            if let Some(connection) = connection.as_ref()
                && !slot.closed.is_cancelled()
                && !connection.peer.is_transport_closed()
            {
                return Ok(Arc::clone(connection));
            }

            let opened = tokio::select! {
                biased;
                () = slot.closed.cancelled() => {
                    if self.stop.is_cancelled() {
                        return Err("It is not set up any more".to_owned());
                    }

                    continue;
                }
                opened = timeout(CONNECTING_LASTS, self.open()) => opened,
            };
            let connected = opened
                .unwrap_or_else(|_| Err(did_not_answer()))
                .map_err(|state| {
                    self.recheck.notify_one();
                    why_unusable(&state)
                })?;
            let opened = self.hold(connected, slot.closed.child_token());
            *connection = Some(Arc::clone(&opened));
            return Ok(opened);
        }
    }

    /// `rmcp` takes the inputs that belong in headers from a list of tools that came over
    /// the same connection, and a server refuses a call without them.
    async fn learn_headers(
        &self,
        connection: &GroupConnection,
        tool: &str,
    ) -> Result<(), ServerState> {
        let tools = Arc::clone(&self.now.borrow().tools);
        let mut named = tools.iter().filter(|known| known.offered_name == tool);
        if !named.any(KnownTool::has_inputs_in_headers) {
            return Ok(());
        }

        let mut listed = connection.listed.lock().await;
        if listed.as_ref() != Some(&tools) {
            self.read_tools(&connection.peer, &connection.sent).await?;
            *listed = Some(tools);
        }

        Ok(())
    }

    fn slot_of(&self, group: Option<GroupId>) -> Arc<GroupSlot> {
        let mut groups = self.groups();
        let slot = groups.entry(group).or_insert_with(|| {
            Arc::new(GroupSlot {
                closed: self.stop.child_token(),
                connection: tokio::sync::Mutex::default(),
            })
        });
        Arc::clone(slot)
    }

    /// Keeps a connection open until its last user lets go of it, or `close`.
    fn hold(&self, connected: Connected, close: CancellationToken) -> Arc<GroupConnection> {
        let held = GroupConnection {
            audience: connected.service().audience.clone(),
            peer: connected.peer().clone(),
            progress: Arc::clone(&connected.service().progress),
            sent: connected.service().sent.clone(),
            listed: tokio::sync::Mutex::default(),
            close: close.clone(),
        };
        self.tasks.spawn(async move {
            let connection = connected.cancellation_token();
            let ended = connected.waiting();
            tokio::pin!(ended);
            tokio::select! {
                _ = &mut ended => return,
                () = close.cancelled() => connection.cancel(),
            }

            let _ = ended.await;
        });
        Arc::new(held)
    }

    fn groups(&self) -> MutexGuard<'_, HashMap<Option<GroupId>, Arc<GroupSlot>>> {
        self.groups.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes them all, also under calls that still run.
    fn close_groups(&self) {
        let groups = std::mem::take(&mut *self.groups());
        groups.values().for_each(|slot| slot.closed.cancel());
    }

    async fn wait_until_usable(&self) -> Result<(), String> {
        if matches!(self.now.borrow().state, ServerState::Unreachable(_)) {
            self.recheck.notify_one();
        }

        let mut now = self.now.subscribe();
        let settled = now.wait_for(|now| {
            now.is_connected
                || matches!(
                    now.state,
                    ServerState::NeedsLogin
                        | ServerState::NeedsPermissions { .. }
                        | ServerState::PrivateAddress { .. }
                        | ServerState::Invalid(_)
                )
        });
        let waited = timeout(CALL_WAITS_FOR_CONNECTION, settled).await;
        let is_connected = matches!(&waited, Ok(Ok(now)) if now.is_connected);
        drop(waited);
        if is_connected {
            Ok(())
        } else {
            Err(why_unusable(&self.now.borrow().state))
        }
    }

    fn call_failed(&self, tool: &str, error: &ServiceError) -> CallEnd {
        if let ServiceError::McpError(error) = error {
            return CallEnd::Refused(self.hide_secrets(&error.message));
        }

        if let Some(challenge) = error.auth_challenge() {
            let permissions = self.missing_permissions(challenge);
            if !permissions.is_empty() {
                let text = lacks_permissions(&permissions);
                self.update(|now| {
                    now.state = ServerState::NeedsPermissions {
                        permissions,
                        tool: Some(tool.to_owned()),
                    };
                    now.challenge = Some(challenge.to_owned());
                });
                return CallEnd::Failed(text);
            }
        }

        self.recheck.notify_one();
        if is_login_missing(error.is_authorization_required(), error) {
            return CallEnd::Failed(
                "It no longer accepts Runtime's login. A person has to sign in again".to_owned(),
            );
        }

        CallEnd::Failed(self.explain(error))
    }

    /// Permissions the server asks for when it answers 403.
    fn missing_permissions(&self, challenge: &str) -> Vec<String> {
        let ServerKind::Http(http) = &self.config.kind else {
            return Vec::new();
        };
        let Ok(address) = Url::parse(http.address.expose()) else {
            return Vec::new();
        };
        let challenge = WWWAuthenticateParams::parse(challenge, &address);
        if !challenge.is_insufficient_scope() {
            return Vec::new();
        }

        let scopes = challenge.scope.unwrap_or_default();
        scopes.split_whitespace().map(str::to_owned).collect()
    }

    pub async fn start_sign_in(
        &self,
        return_address: String,
        more_permissions: Vec<String>,
        sign_in_for: Option<SignInFor>,
    ) -> Result<Reply, SignInError> {
        let (ServerKind::Http(settings), Some(store)) = (&self.config.kind, &self.login) else {
            return Err(SignInError::NotUsed);
        };
        self.end_asked(|_| true).await?;
        self.settled().await;
        let state = self.now().state;
        let is_found = matches!(
            state,
            ServerState::Ready | ServerState::NeedsLogin | ServerState::NeedsPermissions { .. }
        );
        if !is_found {
            self.recheck.notify_one();
            return Err(SignInError::NotConnected(why_unusable(&state)));
        }

        let entered =
            address::check(settings.address.expose(), settings.allow_private_addresses).await?;
        let address = self.found().clone().unwrap_or(entered);
        let challenge = self.now.borrow().challenge.clone();
        let sign_in_for = match sign_in_for {
            None if !more_permissions.is_empty() => store.sign_in_for().await,
            sign_in_for => sign_in_for,
        };
        let offers = self.offers().await;
        let is_router = match &offers {
            Some(offers) => offers.router,
            None => self.now.borrow().is_router(),
        };
        let for_routers = self.for_routers.borrow().clone();
        let machines = for_routers.map(|all| self.machines(&all));
        let sign_in_as = match (is_router, sign_in_for) {
            (true, _) => SignInAs::Router {
                machines: machines.unwrap_or_default(),
            },
            (false, Some(SignInFor::Network)) => {
                SignInAs::Network(offers.and_then(|offers| offers.person))
            }
            (false, sign_in_for) => SignInAs::Other(sign_in_for),
        };
        let mut current = self.sign_in.lock().await;
        *current = None;
        self.end_asked(|_| true).await?;
        let started = SignIn::start(
            address,
            settings,
            store,
            challenge.as_deref(),
            return_address.clone(),
            more_permissions,
            sign_in_as,
        )
        .await;
        let sign_in = match started {
            Ok(sign_in) => sign_in,
            Err(SignInError::NeedsClient) => return Ok(Reply::NeedsClient { return_address }),
            Err(error) => return Err(error),
        };
        let address = sign_in.address().to_owned();
        *current = Some(sign_in);
        Ok(Reply::SignInStarted { address })
    }

    pub async fn finish_sign_in(
        self: &Arc<Self>,
        returned_to: &Secret,
    ) -> Result<Reply, SignInError> {
        self.settled().await;
        if self.now().state == no_mcp_server() {
            return Err(SignInError::NotConnected(NO_MCP_SERVER.to_owned()));
        }

        let mut current = self.sign_in.lock().await;
        let (Some(sign_in), Some(store), ServerKind::Http(http)) =
            (current.as_ref(), &self.login, &self.config.kind)
        else {
            return Err(SignInError::Expired);
        };
        let refused = self.refused_token().clone();
        let (lock, exchanged) = sign_in.exchange(returned_to, store).await?;
        let login = match exchanged {
            Ok(login) => login,
            Err(incomplete) => {
                let error = sign_in.not_signed_in_error();
                return Err(self.refuse(&incomplete, error).await);
            }
        };
        let saved = store.in_ledger().await;
        let old = saved.as_ref().and_then(login::read_login);
        let network_token = old.as_ref().and_then(login::Login::network_token);
        let in_use = http.token.clone().or(network_token);
        let had_ended = in_use.is_some() && in_use == refused;
        let (is_new_sign_in, reply) = if login.sign_in_for() == Some(SignInFor::Network) {
            match self.how_to_replace(http, old, had_ended).await {
                Replacing::Ask => {
                    *current = None;
                    let attempt = self.ask_to_replace(login);
                    return Ok(Reply::AsksToReplace { attempt });
                }
                Replacing::Save {
                    is_new_sign_in,
                    kept_matches,
                } => (is_new_sign_in, Reply::SignedIn { kept_matches }),
            }
        } else {
            let replaces_network =
                old.is_some_and(|old| old.sign_in_for() == Some(SignInFor::Network));
            (replaces_network && !had_ended, Reply::Done)
        };
        *current = None;
        let is_new_sign_in = is_new_sign_in || http.token.is_some();
        self.take_into_use(store, lock, login, is_new_sign_in)
            .await?;
        self.update_following().await;
        Ok(reply)
    }

    /// Saves a new sign-in and connects with it. One that the ledger did not take is
    /// ended at the server. One that it may have taken is left as it is.
    async fn take_into_use(
        &self,
        store: &LoginStore,
        lock: LoginLock,
        mut login: Login,
        is_new_sign_in: bool,
    ) -> Result<(), SignInError> {
        let declared = self.now.borrow().person.clone().flatten();
        if declared.is_some() {
            login.person = declared;
        }

        let mut lock = lock;
        let saved = store.replace(&login, is_new_sign_in).await;
        if let Err(error) = saved {
            drop(lock);
            let locked_again = store.lock().await;
            lock = locked_again.map_err(|_| SignInError::MaybeSaved)?;
            let saved = store.in_ledger().await;
            let in_ledger = saved.as_ref().and_then(login::read_login);
            let is_saved = in_ledger.and_then(|saved| saved.access_token()) == login.access_token();
            if !is_saved {
                return Err(self.refuse(&login, error.into()).await);
            }
        }

        self.start_over();
        drop(lock);
        Ok(())
    }

    /// Ends a sign-in that `error` keeps from being used.
    async fn refuse(&self, login: &Login, error: SignInError) -> SignInError {
        match self.end_unused(login).await {
            Some(remains) => error.and_not_ended(&remains),
            None => error,
        }
    }

    /// Ends a sign-in that was never in use, and has the ledger record what is left of
    /// it. `Some` if something is left that the ledger did not take.
    async fn end_unused(&self, login: &Login) -> Option<RemainingSignIn> {
        let ServerKind::Http(http) = &self.config.kind else {
            return None;
        };
        let remains = login::end(login, http).await?;
        let secret = login.to_secret();
        let recording = self.forget_login(&http.address, &secret, Some(remains.clone()));
        let is_recorded = recording.await;
        (!is_recorded).then_some(remains)
    }

    /// Tries the login in use once, to tell whether the new one is the same person's.
    async fn how_to_replace(
        &self,
        http: &HttpServer,
        old: Option<Login>,
        had_ended: bool,
    ) -> Replacing {
        let replaced = Replacing::Save {
            is_new_sign_in: true,
            kept_matches: false,
        };
        if had_ended || (old.is_none() && http.token.is_none()) {
            return Replacing::Save {
                is_new_sign_in: false,
                kept_matches: false,
            };
        }

        let can_refresh = http.token.is_none() && old.as_ref().is_some_and(Login::refreshes);
        let network_token = old.and_then(|old| old.network_token());
        let Some(in_use) = http.token.clone().or(network_token) else {
            return replaced;
        };
        let mut status = self.status_with(http, &in_use).await;
        if status.is_none() {
            status = self.status_with(http, &in_use).await;
        }

        if status == Some(StatusCode::UNAUTHORIZED) && !can_refresh {
            Replacing::Save {
                is_new_sign_in: false,
                kept_matches: true,
            }
        } else {
            Replacing::Ask
        }
    }

    /// What the MCP address answers to a first request with `token`.
    async fn status_with(&self, http: &HttpServer, token: &Secret) -> Option<StatusCode> {
        let found = self.found().clone();
        let address = found.or_else(|| Url::parse(http.address.expose()).ok())?;
        let allow_private = http.allow_private_addresses;
        let client = address::http_client(&address, allow_private, Audience::default()).ok()?;
        let initialize = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": ProtocolVersion::LATEST_WITH_INITIALIZE,
                "capabilities": {},
                "clientInfo": { "name": "mycelium-runtime", "version": env!("CARGO_PKG_VERSION") },
            },
        });
        let mut request = client
            .post(address)
            .bearer_auth(token.expose())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(initialize.to_string())
            .timeout(PROBING_LASTS);
        for (name, value) in read_headers(http).ok()? {
            request = request.header(name, value);
        }

        let answer = request.send().await;
        answer.ok().map(|answer| answer.status())
    }

    /// Holds a sign-in until the person answers, and returns the ID of the question.
    fn ask_to_replace(self: &Arc<Self>, login: Login) -> String {
        let attempt = Uuid::new_v4().to_string();
        *self.asked() = Some(AskedSignIn {
            attempt: attempt.clone(),
            login,
            asked_at: Instant::now(),
        });
        let server = Arc::clone(self);
        let unanswered = attempt.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                () = sleep(server.waits.answer) => {}
                () = server.stop.cancelled() => {}
            }

            let ended = server.end_asked(|held| held.attempt == unanswered).await;
            if let Err(error) = ended {
                eprintln!("runtime_mcp: a sign-in that nobody answered for: {error}");
            }
        });
        attempt
    }

    pub async fn replace_sign_in(
        self: &Arc<Self>,
        attempt: &str,
        replace: bool,
    ) -> Result<Reply, SignInError> {
        let is_answered = |held: &AskedSignIn| {
            held.attempt == attempt && held.asked_at.elapsed() < self.waits.answer
        };
        if !replace {
            let is_ended = self.end_asked(is_answered).await?;
            return is_ended
                .then_some(Reply::Done)
                .ok_or(SignInError::NoAttempt);
        }

        let store = self.login.as_ref().ok_or(SignInError::NoAttempt)?;
        let lock = store.lock().await?;
        let login = self.take_asked(is_answered);
        let login = login.ok_or(SignInError::NoAttempt)?;
        self.take_into_use(store, lock, login, true).await?;
        self.update_following().await;
        Ok(Reply::SignedIn {
            kept_matches: false,
        })
    }

    pub async fn cancel_sign_in(&self) -> Result<(), SignInError> {
        *self.sign_in.lock().await = None;
        self.end_asked(|_| true).await?;
        Ok(())
    }

    fn asked(&self) -> MutexGuard<'_, Option<AskedSignIn>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The held sign-in, if `is_wanted` says so.
    fn take_asked(&self, is_wanted: impl Fn(&AskedSignIn) -> bool) -> Option<Login> {
        let mut asked = self.asked();
        let taken = asked.take_if(|held| is_wanted(held));
        taken.map(|held| held.login)
    }

    /// Ends a held sign-in at the server. `false` if there was none to end.
    async fn end_asked(
        &self,
        is_wanted: impl Fn(&AskedSignIn) -> bool,
    ) -> Result<bool, SignInError> {
        let Some(login) = self.take_asked(is_wanted) else {
            return Ok(false);
        };
        match self.end_unused(&login).await {
            Some(remains) => Err(SignInError::not_ended(&remains)),
            None => Ok(true),
        }
    }

    /// The server ended this person's token. Saves that, also if the channel that saw
    /// it is gone by then.
    pub fn end_person_token(self: &Arc<Self>, token: Secret) {
        let Some(store) = self.login.clone() else {
            return;
        };
        let server = Arc::clone(self);
        self.tasks.spawn(async move {
            let ended = store.end_person_token(token).await;
            if let Err(error) = ended {
                eprintln!(
                    "runtime_mcp: the end of a sign-in was not saved: {}",
                    server.explain(&error)
                );
            }
        });
    }

    /// Ends every sign-in of this server, also while it cannot be reached.
    pub async fn end_sign_in(self: &Arc<Self>) -> Result<Reply, String> {
        let (ServerKind::Http(http), Some(store)) = (&self.config.kind, &self.login) else {
            return Ok(Reply::SignInEnded { remains: None });
        };
        let mut waiting = self.sign_in.lock().await;
        *waiting = None;
        let locked = store.lock().await;
        let lock = locked.map_err(|error| self.explain(&error))?;
        let asked = self.take_asked(|_| true);
        let saved = store.in_ledger().await;
        let in_use = saved.map(|login| EarlierLogin {
            address: http.address.clone(),
            login,
        });
        let others: Vec<EarlierLogin> = lock
            .earlier_logins
            .iter()
            .filter(|entry| in_use.as_ref().is_none_or(|used| used.login != entry.login))
            .cloned()
            .collect();
        let ending_in_use = async {
            match &in_use {
                Some(entry) => login::end_earlier(entry, http).await,
                None => None,
            }
        };
        let ending_asked = async {
            match &asked {
                Some(login) => login::end(login, http).await,
                None => None,
            }
        };
        let (in_use_remains, asked_remains, earlier) = tokio::join!(
            ending_in_use,
            ending_asked,
            join_all(others.iter().map(|entry| login::end_earlier(entry, http))),
        );

        let mut is_forgotten = true;
        if let Some(entry) = &in_use {
            let forgotten = self.forget_login(&entry.address, &entry.login, None);
            is_forgotten &= forgotten.await;
        }

        for (entry, remains) in others.iter().zip(&earlier) {
            let forgotten = self.forget_login(&entry.address, &entry.login, remains.clone());
            is_forgotten &= forgotten.await;
        }

        if !is_forgotten {
            return Err("The sign-in could not be removed from Runtime. Try again".to_owned());
        }

        store.forget().await;
        self.start_over();
        drop(lock);
        self.update_following().await;
        let remains = in_use_remains
            .or_else(|| earlier.into_iter().flatten().next())
            .or(asked_remains);
        Ok(Reply::SignInEnded { remains })
    }

    /// Whether the ledger has forgotten it.
    async fn forget_login(
        &self,
        address: &Secret,
        login: &Secret,
        remains: Option<RemainingSignIn>,
    ) -> bool {
        let question = Question::ForgetLogin {
            server: self.config.id,
            address: address.clone(),
            login: login.clone(),
            remains,
        };
        let answer = self.link.ask(question).await;
        answer == Answer::LoginSaved
    }

    /// Ends the sign-ins that others have replaced, once the server works.
    async fn end_earlier_logins(self: Arc<Self>) {
        let (Some(store), ServerKind::Http(http)) = (&self.login, &self.config.kind) else {
            return;
        };
        let mut is_left = false;
        loop {
            tokio::select! {
                () = self.earlier_due.notified() => {}
                () = sleep(self.waits.earlier), if is_left => {}
                () = self.stop.cancelled() => return,
            }

            is_left = false;
            let listed = self.earlier().clone();
            for entry in listed {
                if !self.is_ready_with_newest_login() || self.stop.is_cancelled() {
                    break;
                }

                let Ok(lock) = store.lock().await else {
                    is_left = true;
                    break;
                };
                if store.take_other_login().await {
                    self.start_over();
                    self.update_following().await;
                    break;
                }

                if !self.is_ready_with_newest_login() || !lock.earlier_logins.contains(&entry) {
                    continue;
                }

                let saved = store.in_ledger().await;
                let is_about_to_return =
                    saved.is_none() && http.token.is_none() && entry.address == http.address;
                let used = saved.as_ref().filter(|_| http.token.is_none());
                let used = used.and_then(login::read_login);
                let in_use = used.and_then(|login| login.access_token());
                let token = login::read_login(&entry.login).and_then(|old| old.access_token());
                let has_token_in_use = in_use.is_some() && in_use == token;
                if is_about_to_return || has_token_in_use {
                    continue;
                }

                let remains = login::end_earlier(&entry, http).await;
                let forgotten = self.forget_login(&entry.address, &entry.login, remains);
                is_left |= !forgotten.await;
            }
        }
    }

    fn is_ready_with_newest_login(&self) -> bool {
        let now = self.now.borrow();
        now.is_connected && now.state == ServerState::Ready && now.new_login != NewLogin::Untried
    }

    /// Leaves behind what belonged to the login before, and connects with the new one.
    fn start_over(&self) {
        if self.stop.is_cancelled() {
            return;
        }

        let mut following = self.following();
        following.follower = None;
        self.disconnected.store(false, Ordering::SeqCst);
        drop(following);
        self.update(|now| {
            now.state = ServerState::Connecting;
            now.is_connected = false;
            now.challenge = None;
            now.new_login = NewLogin::Untried;
        });
        self.connect_again();
    }

    fn connect_again(&self) {
        self.reconnect.notify_one();
    }

    /// The server that the login is for can come back.
    async fn has_login_for_another_place(&self) -> bool {
        let Some(store) = self.connecting_login() else {
            return false;
        };
        let signed_in_at = store.signed_in_at().await;
        signed_in_at.is_some() && signed_in_at != *self.found()
    }

    /// The login for the MCP connection. An entered token is used instead, as long as
    /// there is one.
    fn connecting_login(&self) -> Option<&LoginStore> {
        self.login.as_ref().filter(|_| !self.has_entered_token())
    }

    async fn run(self: Arc<Self>, tools_changed: watch::Sender<u64>) {
        let publishing = tokio::spawn(Arc::clone(&self).publish(tools_changed));
        let mut retry = FIRST_RETRY;
        while !self.stop.is_cancelled() {
            self.now.send_if_modified(|now| {
                if now.new_login == NewLogin::Untried {
                    now.new_login = NewLogin::Trying;
                }

                false
            });
            let connected = tokio::select! {
                connected = self.connect() => connected,
                () = self.stop.cancelled() => break,
            };
            let lost = match connected {
                Ok((connected, tools)) => {
                    retry = FIRST_RETRY;
                    let is_read = self.read_extensions(connected.peer());
                    if !is_read {
                        self.update(Now::tried_new_login);
                    }

                    let server = Arc::clone(&self);
                    let _keeping = is_read.then(|| {
                        let keeping = async move { server.keep_person().await };
                        AbortOnDropHandle::new(tokio::spawn(keeping))
                    });
                    let lost = self.follow(connected, tools).await;
                    self.close_groups();
                    lost
                }
                Err(state) => state,
            };
            if self.stop.is_cancelled() {
                break;
            }

            if lost == ServerState::Connecting {
                self.update(|now| {
                    now.state = lost;
                    now.is_connected = false;
                    now.challenge = None;
                });
                continue;
            }

            let can_change_by_itself = lost == no_mcp_server()
                || (lost == ServerState::NeedsLogin && self.has_login_for_another_place().await)
                || matches!(
                    lost,
                    ServerState::Unreachable(_) | ServerState::PrivateAddress { .. }
                );
            self.update(|now| {
                if now.is_connected {
                    now.answered_at = Some(time_now());
                }

                now.state = lost;
                now.is_connected = false;
                now.tried_new_login();
            });
            tokio::select! {
                () = self.stop.cancelled() => {}
                () = self.recheck.notified() => {}
                () = self.reconnect.notified() => {}
                () = tokio::time::sleep(retry), if can_change_by_itself => {
                    retry = LONGEST_RETRY.min(retry * 2);
                }
            }
        }

        publishing.abort();
        self.close_groups();
        self.tasks.close();
        self.tasks.wait().await;
    }

    /// Tells the server and the chats what changed.
    async fn publish(self: Arc<Self>, tools_changed: watch::Sender<u64>) {
        let mut now = self.now.subscribe();
        let mut owners = self.owners.subscribe();
        let mut logins = self.login_changes();
        let mut told: Option<ServerStatus> = None;
        let mut told_accounts: Option<Vec<ServerStatus>> = None;
        let mut told_tools: Vec<KnownTool> = Vec::new();
        loop {
            let (status, tools, accounts) = {
                if let Some(logins) = &mut logins {
                    logins.mark_unchanged();
                }

                owners.mark_unchanged();
                let now = now.borrow_and_update();
                let accounts = now.answered_at.map(|_| self.account_statuses(&now));
                (self.status_of(&now), self.offered_of(&now), accounts)
            };
            if self.stop.is_cancelled() {
                return;
            }

            let is_router = status.router.is_some();
            if told.as_ref() != Some(&status) {
                self.link.send(FromMcp::ServerChanged(status.clone()));
                told = Some(status);
            }

            if told_tools != tools {
                tools_changed.send_modify(|revision| *revision += 1);
                told_tools = tools;
            }

            if let Some(accounts) = accounts
                && told_accounts.as_ref() != Some(&accounts)
                && (!accounts.is_empty()
                    || told_accounts.is_some()
                    || is_router
                    || self.owners.has_accounts(self.config.id))
            {
                self.link.send(FromMcp::AccountsChanged {
                    router: self.config.id,
                    accounts: accounts.clone(),
                });
                told_accounts = Some(accounts);
            }

            let login_changed = async {
                match &mut logins {
                    Some(logins) => logins.changed().await,
                    None => std::future::pending().await,
                }
            };
            let changed = tokio::select! {
                changed = now.changed() => changed,
                changed = owners.changed() => changed,
                changed = login_changed => changed,
            };
            if changed.is_err() {
                return;
            }
        }
    }

    /// The status to show. It describes the login that the MCP connection uses: none
    /// while a token is entered.
    pub fn status_of(&self, now: &Now) -> ServerStatus {
        let login = self.login.as_ref().map(LoginStore::summary);
        let mut login = login.unwrap_or_default();
        if self.has_entered_token() {
            login.sign_in_for = None;
            login.person_token = None;
        }

        ServerStatus {
            signed_in_for: login.sign_in_for,
            person: self.person_access(now, login),
            old_sign_in_remains: None,
            router: self.router_status(now),
            account: None,
            lost_mentions: None,
            server: self.config.id,
            shown_address: self.shown_address(),
            app: match &self.config.kind {
                ServerKind::App(app) => Some(InternalApp {
                    app: app.app.clone(),
                    name: self.config.name.clone(),
                }),
                _ => None,
            },
            is_client_refused: false,
            has_client_secret: matches!(&self.config.kind, ServerKind::Http(http) if http.client.as_ref().is_some_and(|client| client.client_secret.is_some())),
            state: now.state.clone(),
            tools: summaries_of(now, self.config.id),
            skipped: self.skipped_of(now),
            offers_instructions: now.offers_instructions,
            has_saved_instructions: false,
        }
    }

    fn skipped_of(&self, now: &Now) -> Vec<String> {
        let mut skipped = now.skipped();
        let elsewhere = now
            .accounts
            .iter()
            .filter(|account| !self.owners.belongs_to(account.id, self.config.id));
        skipped.extend(elsewhere.map(|account| {
            format!(
                "{}: its ID belongs to another server, so its tools are left out",
                account.name
            )
        }));
        skipped
    }

    fn router_status(&self, now: &Now) -> Option<RouterStatus> {
        let ServerKind::Http(http) = &self.config.kind else {
            return None;
        };
        if !now.is_router() {
            return None;
        }

        let declared = now.router.as_ref();
        let page = match declared {
            Some(declared) => declared.page.clone(),
            None => extensions::origin_page(&Url::parse(http.address.expose()).ok()?),
        };

        let offers_mentions = declared.is_some_and(|declared| declared.live.is_some());
        Some(RouterStatus {
            page,
            offers_mentions,
            mentions_need_sign_in: offers_mentions && now.mentions_need_sign_in,
            last_answered_at: now.answered_at,
            reached_through: Vec::new(),
        })
    }

    /// One status for each account that belongs to this router, as a server of its own.
    fn account_statuses(&self, now: &Now) -> Vec<ServerStatus> {
        now.accounts
            .iter()
            .filter(|account| self.owners.belongs_to(account.id, self.config.id))
            .map(|account| ServerStatus {
                server: account.id,
                app: None,
                router: None,
                account: Some(AccountStatus {
                    router: self.config.id,
                    name: account.name.clone(),
                    service: account.service.clone(),
                    icon: account.icon.clone(),
                    state: account.state,
                    expires_at: account.expires_at,
                }),
                lost_mentions: None,
                shown_address: None,
                state: now.state.clone(),
                tools: summaries_of(now, account.id),
                skipped: Vec::new(),
                offers_instructions: false,
                has_saved_instructions: false,
                is_client_refused: false,
                has_client_secret: false,
                signed_in_for: None,
                person: None,
                old_sign_in_remains: None,
            })
            .collect()
    }

    fn person_access(&self, now: &Now, login: Summary) -> Option<PersonAccess> {
        let ServerKind::Http(http) = &self.config.kind else {
            return None;
        };
        let declared = declared_for_a_person(now, login.person)?;
        let state = match login.sign_in_for {
            Some(SignInFor::Network) if login.person_token.is_some() => PersonState::SignedIn,
            Some(SignInFor::Network) => PersonState::Expired,
            _ => PersonState::NotSignedIn,
        };
        let entered = Url::parse(http.address.expose()).ok()?;

        Some(PersonAccess {
            api: declared.api,
            origin: entered.origin().ascii_serialization(),
            state,
            match_groups: declared
                .addresses
                .and_then(|addresses| addresses.match_groups),
            deletes_matches: declared.deletes_matches,
            removed_at: declared.removed_at,
        })
    }

    /// Whether a window can use this server as the person who signed in, and with what.
    /// The error says to a person why not.
    pub fn person_use(&self) -> Result<PersonUse, &'static str> {
        let not_offered = "This server does not offer this to a person";
        let ServerKind::Http(http) = &self.config.kind else {
            return Err(not_offered);
        };
        let login = self.login.as_ref().map(LoginStore::summary);
        let login = login.unwrap_or_default();
        let declared = declared_for_a_person(&self.now.borrow(), login.person);
        let declared = declared.ok_or(not_offered)?;
        if http.token.is_some() {
            return Err(
                "A token was entered for this server. Sign in for all groups to use it yourself",
            );
        }

        if login.sign_in_for != Some(SignInFor::Network) {
            return Err("Nobody is signed in for all groups. Sign in in Runtime's settings");
        }

        let token = login.person_token;
        let token = token.ok_or("The sign-in ended. Sign in again in Runtime's settings")?;
        let unknown = "Runtime does not know this server's addresses yet. Try again";
        let addresses = declared.addresses.ok_or(unknown)?;
        let entered = Url::parse(http.address.expose()).map_err(|_| unknown)?;
        let api = Url::parse(&addresses.api).map_err(|_| unknown)?;
        let live = addresses.live.map(|live| Url::parse(&live));
        let live = live.transpose().map_err(|_| unknown)?;
        let signed_in_at = login.signed_in_at.map(|place| Url::parse(&place));
        let signed_in_at = signed_in_at.transpose().map_err(|_| unknown)?;
        let is_elsewhere = [Some(&api), live.as_ref(), signed_in_at.as_ref()]
            .into_iter()
            .flatten()
            .any(|place| place.origin() != entered.origin());
        if is_elsewhere {
            return Err("The address of this server changed. Sign in again in Runtime's settings");
        }

        Ok(PersonUse {
            server: entered,
            api: addresses.api,
            live,
            token,
            allow_private_addresses: http.allow_private_addresses,
        })
    }

    /// Where the server is, without anything that can be a key. `None` for a program.
    fn shown_address(&self) -> Option<String> {
        let ServerKind::Http(http) = &self.config.kind else {
            return None;
        };
        address::shown(&Url::parse(http.address.expose()).ok()?)
    }

    fn update(&self, change: impl FnOnce(&mut Now)) {
        self.now.send_modify(change);
    }

    async fn connect(&self) -> Result<(Connected, ReadTools), ServerState> {
        if let Err(reason) = &self.name_for_agents {
            return Err(ServerState::Invalid(reason.to_string()));
        }

        if self.disconnected.load(Ordering::SeqCst) {
            return Err(ServerState::NeedsLogin);
        }

        let attempt = async {
            let connected = self.open().await?;
            let sent = &connected.service().sent;
            let tools = self.read_tools(connected.peer(), sent).await?;
            Ok((connected, tools))
        };
        let connected = timeout(CONNECTING_LASTS, attempt)
            .await
            .unwrap_or_else(|_| Err(did_not_answer()));
        if matches!(connected, Err(ServerState::NeedsLogin)) {
            self.look_for_offers().await;
        }

        connected
    }

    /// Reads what the server says without a login, so that a person can be asked for
    /// the right one.
    async fn look_for_offers(&self) {
        let Some(offers) = self.offers().await else {
            return;
        };
        self.update(|now| {
            now.offers_instructions |= offers.instructions;
            now.described_router = offers.router;
            now.described = offers.person.map(|person| person.declared);
            if now.described.is_some() && now.person == Some(None) {
                now.person = None;
            }
        });
    }

    async fn offers(&self) -> Option<Offers> {
        let ServerKind::Http(http) = &self.config.kind else {
            return None;
        };
        let looking = async {
            let allow_private = http.allow_private_addresses;
            let address = address::check(http.address.expose(), allow_private).await;
            let address = address.ok()?;
            let client = address::http_client(&address, allow_private, Audience::default());
            extensions::offers(&client.ok()?, &address).await
        };
        let offers = timeout(LOOKING_FOR_OFFERS_LASTS, looking).await;
        offers.ok().flatten()
    }

    /// Whether the capabilities could be read.
    fn read_extensions(&self, peer: &Peer<RoleClient>) -> bool {
        let ServerKind::Http(http) = &self.config.kind else {
            return false;
        };
        let Ok(address) = Url::parse(http.address.expose()) else {
            return false;
        };
        let Some(info) = peer.peer_info() else {
            return false;
        };
        let instructions = extensions::instructions(&info.capabilities, &address);
        let person = extensions::person(&info.capabilities, &address);
        let router = extensions::router(&info.capabilities, &address);
        self.update(|now| {
            now.router = router;
            now.offers_instructions = instructions.is_some();
            now.instructions = instructions;
            now.person_declaration = person;
        });
        true
    }

    /// Takes in what the server declares for a person now, and saves it with the login.
    async fn keep_person(&self) {
        let declaration = self.now.borrow().person_declaration.clone();
        let declared = match declaration {
            Some(Ok(declaration)) => {
                let offers = self.offers().await;
                let offer = offers.and_then(|offers| offers.person);
                offer.map(|offer| {
                    Some(Declared {
                        addresses: Some(declaration.addresses),
                        ..offer.declared
                    })
                })
            }
            _ => Some(None),
        };
        self.update(|now| {
            if let Some(declared) = &declared {
                now.person = Some(declared.clone());
            }

            now.tried_new_login();
        });
        let (Some(declared), Some(store)) = (declared, &self.login) else {
            return;
        };
        let saved = store.save_ended().await;
        let kept = match saved {
            Ok(()) => store.keep_declared(declared).await,
            failed => failed,
        };
        if let Err(error) = kept {
            eprintln!(
                "runtime_mcp: what a server declares was not saved: {}",
                self.explain(&error)
            );
        }
    }

    async fn open(&self) -> Result<Connected, ServerState> {
        let knew_older_version = self.older_version().is_some();
        let opened = self.open_once().await;
        let learnt_older_version = !knew_older_version && self.older_version().is_some();
        if opened.is_err() && learnt_older_version {
            return self.open_once().await;
        }

        opened
    }

    async fn open_once(&self) -> Result<Connected, ServerState> {
        match &self.config.kind {
            ServerKind::Http(http) => self.connect_http(http).await,
            ServerKind::Program(program) => self.connect_program(program).await,
            ServerKind::App(app) => self.connect_app(app).await,
        }
    }

    fn older_version(&self) -> MutexGuard<'_, Option<ProtocolVersion>> {
        self.older_version
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn connect_http(&self, http: &HttpServer) -> Result<Connected, ServerState> {
        let invalid = |reason: String| ServerState::Invalid(self.hide_secrets(&reason));
        let entered = address::check(http.address.expose(), http.allow_private_addresses)
            .await
            .map_err(|error| match error {
                AddressError::Private(host) => ServerState::PrivateAddress { host },
                error => invalid(error.to_string()),
            })?;
        let audience = Audience::default();
        let client = address::http_client(&entered, http.allow_private_addresses, audience.clone())
            .map_err(|error| invalid(describe(&error)))?;
        let signed_in_at = match self.connecting_login() {
            Some(store) => store.signed_in_at().await,
            None => None,
        };
        let known = signed_in_at.or_else(|| self.found().clone());
        let known = known.filter(|known| *known != entered && known.origin() == entered.origin());
        if let Some(known) = known {
            let connected = self
                .connect_to(&known, client.clone(), http, &audience)
                .await;
            if !is_maybe_elsewhere(&connected) {
                *self.found() = Some(known);
                return connected.map_err(|failed| failed.state);
            }
        }

        let connected = self
            .connect_to(&entered, client.clone(), http, &audience)
            .await;
        if !is_maybe_elsewhere(&connected) {
            *self.found() = Some(entered);
            return connected.map_err(|failed| failed.state);
        }

        let Some(named) = address::named_by_host(&client, &entered).await else {
            return connected.map_err(|failed| failed.state);
        };
        let connected = self.connect_to(&named, client, http, &audience).await;
        if !is_maybe_elsewhere(&connected) {
            *self.found() = Some(named);
        }

        connected.map_err(|failed| failed.state)
    }

    fn found(&self) -> MutexGuard<'_, Option<Url>> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn connect_to(
        &self,
        address: &Url,
        client: reqwest::Client,
        http: &HttpServer,
        audience: &Audience,
    ) -> Result<Connected, NotConnected> {
        audience.set(address);
        let invalid = |reason: String| ServerState::Invalid(self.hide_secrets(&reason));
        let headers = read_headers(http).map_err(invalid)?;
        let mut settings =
            StreamableHttpClientTransportConfig::with_uri(address.as_str()).custom_headers(headers);
        settings.auth_header = http.token.as_ref().map(|token| token.expose().to_owned());

        let Some(store) = self.connecting_login() else {
            let transport = StreamableHttpClientTransport::with_client(client, settings);
            let sent = SentToken::new(http.token.clone());
            return self.serve(transport, audience.clone(), sent).await;
        };
        let (manager, network_token) =
            store
                .manager(address, http)
                .await
                .map_err(|error| match error {
                    AuthError::AuthorizationRequired
                    | AuthError::AuthorizationServerMismatch { .. } => {
                        ServerState::NeedsLogin.into()
                    }
                    AuthError::AuthorizationServerMissingIssuer { .. } => NotConnected {
                        state: ServerState::Unreachable(
                            "It does not say where a person signs in".to_owned(),
                        ),
                        is_maybe_elsewhere: true,
                    },
                    error => NotConnected::from(ServerState::Unreachable(self.explain(&error))),
                })?;
        let sent = SentToken::new(network_token);
        let client = LoginClient::new(client, manager, store.clone(), sent.clone());
        let transport = StreamableHttpClientTransport::with_client(client, settings);
        self.serve(transport, audience.clone(), sent).await
    }

    async fn connect_app(&self, app: &AppServer) -> Result<Connected, ServerState> {
        let channel = AppChannel::open(&self.link, &app.app);
        let closed_because = channel.closed_because();
        let audience = Audience::of_app(signed_call::audience_of(&app.app));
        let served = self.serve(channel, audience, SentToken::default()).await;
        served.map_err(|failed| match closed_because.get() {
            Some(reason) => ServerState::Unreachable(reason.clone()),
            None => failed.state,
        })
    }

    async fn connect_program(&self, program: &ProgramServer) -> Result<Connected, ServerState> {
        let mut command = Command::new(&program.command);
        command.args(&program.arguments).env_clear();
        for name in BASIC_VARIABLES {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }

        for (name, value) in &program.environment {
            command.env(name, value.expose());
        }

        let started = TokioChildProcess::builder(CommandWrap::from(command))
            .stderr(Stdio::piped())
            .spawn();
        let (process, error_output) = started.map_err(|error| {
            ServerState::Unreachable(format!("{} did not start: {error}", program.command))
        })?;
        let last_words = error_output.map(|output| tokio::spawn(read_last_words(output)));
        let served = self
            .serve(process, Audience::default(), SentToken::default())
            .await
            .map_err(|failed| failed.state);
        match (served, last_words) {
            (Err(ServerState::Unreachable(reason)), Some(last_words)) => {
                let words = timeout(Duration::from_secs(1), last_words).await;
                let words = words.ok().and_then(Result::ok).unwrap_or_default();
                let words = self.hide_secrets(words.trim());
                let start = words.len().saturating_sub(ERROR_OUTPUT_SHOWN);
                let shown = &words[words.ceil_char_boundary(start)..];
                Err(ServerState::Unreachable(format!(
                    "{reason}. It last wrote: {shown}"
                )))
            }
            (served, _) => served,
        }
    }

    /// `sent` holds the token that goes with each request over `transport`.
    async fn serve<T, E, A>(
        &self,
        transport: T,
        audience: Audience,
        sent: SentToken,
    ) -> Result<Connected, NotConnected>
    where
        T: rmcp::transport::IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let (listen_again, retries) = mpsc::channel(1);
        let older_version = self.older_version().clone();
        let lifecycle = match older_version {
            Some(_) => ClientLifecycleMode::Initialize,
            None => ClientLifecycleMode::Auto {
                preferred_versions: vec![ProtocolVersion::LATEST],
                legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
            },
        };
        let was_older = older_version.is_some();
        let handler = Handler {
            older_version,
            audience,
            listen_again,
            tools_changed: Arc::clone(&self.recheck),
            progress: ProgressRoutes::default(),
            sent: sent.clone(),
            is_listening: Arc::default(),
        };
        let connected = handler.serve_with_lifecycle(transport, lifecycle).await;
        let connected = connected.map_err(|error: ClientInitializeError| {
            let error = match error {
                ClientInitializeError::LegacyFallbackFailed { fallback, .. } => *fallback,
                error => error,
            };
            let offered = newest_with_initialize(&error).filter(|_| !was_older);
            if was_older || offered.is_some() {
                *self.older_version() = offered;
            }

            let refusal = Refusal::of(&error);
            let state = if refusal == Refusal::NoMcpServer {
                no_mcp_server()
            } else {
                self.lost(
                    &error,
                    error.is_authorization_required(),
                    error.auth_challenge(),
                    &sent,
                )
            };
            NotConnected {
                state,
                is_maybe_elsewhere: refusal != Refusal::Other,
            }
        })?;
        self.refused_token()
            .take_if(|refused| sent.get().as_ref() == Some(&*refused));
        tokio::spawn(pass_on_announcements(
            connected.peer().clone(),
            Arc::clone(&self.recheck),
            Arc::clone(&connected.service().is_listening),
            retries,
        ));
        Ok(connected)
    }

    /// The state that an error which ended the connection leads to.
    fn lost(
        &self,
        error: &dyn std::error::Error,
        needs_login: bool,
        challenge: Option<&str>,
        sent: &SentToken,
    ) -> ServerState {
        if let Some(challenge) = challenge {
            self.update(|now| now.challenge = Some(challenge.to_owned()));
            let permissions = self.missing_permissions(challenge);
            if !permissions.is_empty() {
                return ServerState::NeedsPermissions {
                    permissions,
                    tool: None,
                };
            }
        }

        if is_login_missing(needs_login, error) {
            if let Some(sent) = sent.get() {
                *self.refused_token() = Some(sent);
            }

            ServerState::NeedsLogin
        } else {
            ServerState::Unreachable(self.explain(error))
        }
    }

    /// `sent` as for [`Self::serve`].
    async fn read_tools(
        &self,
        peer: &Peer<RoleClient>,
        sent: &SentToken,
    ) -> Result<ReadTools, ServerState> {
        let mut definitions = Vec::new();
        let mut cursor = None;
        for _ in 0..MOST_TOOL_PAGES {
            let params = PaginatedRequestParams::default().with_cursor(cursor.take());
            let request = ListToolsRequest::with_param(params);
            let options = PeerRequestOptions::with_timeout(LISTING_LASTS);
            let asked = peer
                .send_request_with_option(ClientRequest::ListToolsRequest(request), options)
                .await;
            let answered = match asked {
                Ok(handle) => handle.await_response().await,
                Err(error) => Err(error),
            };
            let page = answered.map_err(|error| {
                self.lost(
                    &error,
                    error.is_authorization_required(),
                    error.auth_challenge(),
                    sent,
                )
            })?;
            let mut page = serde_json::to_value(page).unwrap_or_default();
            let Value::Array(tools) = page["tools"].take() else {
                return Err(ServerState::Unreachable(
                    "Its list of tools cannot be read".to_owned(),
                ));
            };
            definitions.extend(tools);
            cursor = page["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }

        Ok(ReadTools::from_definitions(
            &self.config,
            self.name_for_agents.as_deref().unwrap_or_default(),
            definitions,
        ))
    }

    /// Keeps the list of tools current until the connection is gone.
    async fn follow(&self, connected: Connected, tools: ReadTools) -> ServerState {
        let peer = connected.peer().clone();
        let sent = connected.service().sent.clone();
        let is_listening = Arc::clone(&connected.service().is_listening);
        let listen_again = connected.service().listen_again.clone();
        let connection = connected.cancellation_token();
        let ended = connected.waiting();
        tokio::pin!(ended);
        self.show_tools(tools);
        let next = loop {
            let is_router = self.now.borrow().is_router();
            tokio::select! {
                () = self.stop.cancelled() => break ServerState::Connecting,
                () = self.reconnect.notified() => break ServerState::Connecting,
                _ = &mut ended => {
                    return ServerState::Unreachable("The connection ended".to_owned());
                }
                () = self.recheck.notified() => {}
                () = sleep(self.waits.reread), if is_router => {
                    if is_listening.load(Ordering::SeqCst) {
                        continue;
                    }

                    let _ = listen_again.try_send(());
                }
            }
            let tools = tokio::select! {
                tools = self.read_tools(&peer, &sent) => tools,
                () = self.stop.cancelled() => break ServerState::Connecting,
            };
            match tools {
                Ok(tools) => self.show_tools(tools),
                Err(state) => break state,
            }
        };
        connection.cancel();
        let _ = ended.await;
        next
    }

    fn show_tools(&self, read: ReadTools) {
        let mut has_connected = false;
        self.update(|now| {
            if !matches!(now.state, ServerState::NeedsPermissions { .. }) || !now.is_connected {
                now.state = ServerState::Ready;
            }

            now.tools = Arc::new(read.tools);
            now.accounts = Arc::new(read.accounts);
            now.answered_at = Some(time_now());
            now.skipped = read.skipped;
            has_connected = !now.is_connected;
            now.is_connected = true;
        });
        if has_connected {
            self.earlier_due.notify_one();
        }
    }

    fn explain(&self, error: &dyn std::error::Error) -> String {
        let mut text = self.hide_secrets(&describe(error));
        text.truncate(text.floor_char_boundary(ERROR_OUTPUT_SHOWN));
        text
    }

    pub fn hide_secrets(&self, text: &str) -> String {
        match &self.config.kind {
            ServerKind::Program(program) => hide(text, program.environment.values()),
            ServerKind::App(app) => hide(text, [&app.key]),
            ServerKind::Http(http) => {
                let of_logins = self.login.as_ref().map(LoginStore::secrets);
                let of_logins = of_logins.unwrap_or_default();
                let client = http.client.as_ref();
                let client_secret = client.and_then(|client| client.client_secret.as_ref());
                let secrets = http.headers.values().chain(&http.token);
                let text = hide(text, secrets.chain(client_secret).chain(&of_logins));
                match Url::parse(http.address.expose()) {
                    Ok(address) => hide_address(&text, &address),
                    Err(_) => text,
                }
            }
        }
    }
}

/// Where the mentions of a router come from, once it declared that.
fn live_of(now: &Now) -> Option<Url> {
    let router = now.router.as_ref()?;

    router.live.clone()
}

/// What the server declares for a person: what is true of the last connection, or else
/// what was saved with the login or read before a sign-in.
fn declared_for_a_person(now: &Now, saved: Option<Declared>) -> Option<Declared> {
    match &now.person {
        Some(known) => known.clone(),
        None => saved.or_else(|| now.described.clone()),
    }
}

/// The tools of the server itself, or of one of its accounts.
fn summaries_of(now: &Now, owner: McpServerId) -> Vec<ToolSummary> {
    let of_owner = now.tools.iter().filter(|tool| tool.id.server == owner);
    of_owner.map(KnownTool::summary).collect()
}

fn time_now() -> Timestamp {
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp(u64::try_from(since_1970.as_millis()).unwrap_or(u64::MAX))
}

fn without_login(config: &McpServer) -> McpServer {
    let mut config = config.clone();
    if let ServerKind::Http(http) = &mut config.kind {
        http.login = None;
        http.signing = None;
        http.earlier_logins.clear();
        http.accounts.clear();
    }

    config
}

fn read_headers(http: &HttpServer) -> Result<HashMap<HeaderName, HeaderValue>, String> {
    let mut headers = HashMap::new();
    for (name, value) in &http.headers {
        let header: HeaderName = name
            .parse()
            .map_err(|_| format!("{name:?} is not a valid header name"))?;
        let mut value = HeaderValue::from_str(value.expose()).map_err(|_| {
            format!("The value of the header {name} has characters that cannot be sent")
        })?;
        value.set_sensitive(true);
        headers.insert(header, value);
    }

    Ok(headers)
}

/// The newest version with `initialize` that both sides speak, after a server refused
/// the version without it.
fn newest_with_initialize(error: &ClientInitializeError) -> Option<ProtocolVersion> {
    let ClientInitializeError::NoCompatibleProtocolVersion {
        server_supported, ..
    } = error
    else {
        return None;
    };
    let mut newest_first = ProtocolVersion::KNOWN_VERSIONS.iter().rev();
    let shared =
        newest_first.find(|version| version.has_initialize() && server_supported.contains(version));
    shared.cloned()
}

fn no_mcp_server() -> ServerState {
    ServerState::Invalid(NO_MCP_SERVER.to_owned())
}

fn is_maybe_elsewhere(connected: &Result<Connected, NotConnected>) -> bool {
    matches!(connected, Err(failed) if failed.is_maybe_elsewhere)
}

impl Refusal {
    fn of(error: &ClientInitializeError) -> Self {
        let ClientInitializeError::TransportError { error, .. } = error else {
            return Self::Other;
        };
        let error = error
            .error
            .downcast_ref::<StreamableHttpError<reqwest::Error>>();
        match error {
            Some(StreamableHttpError::UnexpectedContentType(_)) => Self::NoMcpServer,
            Some(StreamableHttpError::Client(error)) if error.is_redirect() => Self::Unclear,
            Some(StreamableHttpError::UnexpectedServerResponse(answer)) => {
                let status = answer
                    .strip_prefix("HTTP ")
                    .and_then(|answer| answer.get(..3)?.parse::<u16>().ok());
                match status {
                    Some(404 | 405 | 410) => Self::NoMcpServer,
                    Some(401 | 403 | 408 | 429) => Self::Other,
                    Some(400..=499) => Self::Unclear,
                    _ => Self::Other,
                }
            }
            _ => Self::Other,
        }
    }
}

fn did_not_answer() -> ServerState {
    ServerState::Unreachable("It did not answer in time".to_owned())
}

fn why_unusable(state: &ServerState) -> String {
    match state {
        ServerState::NeedsLogin => {
            "It needs a person to sign in to it in Runtime's settings".to_owned()
        }
        ServerState::NeedsPermissions { permissions, .. } => lacks_permissions(permissions),
        ServerState::PrivateAddress { .. } => {
            "It is on a private network. A person has to confirm that in Runtime's settings"
                .to_owned()
        }
        ServerState::Invalid(reason) | ServerState::Unreachable(reason) => reason.clone(),
        ServerState::Connecting | ServerState::Ready => "It is still connecting".to_owned(),
    }
}

fn lacks_permissions(permissions: &[String]) -> String {
    format!(
        "Runtime's login lacks these permissions: {}. A person has to grant them",
        permissions.join(", ")
    )
}

/// A server can refuse a request without saying how to sign in.
fn is_login_missing(known: bool, error: &dyn std::error::Error) -> bool {
    known || describe(error).contains("HTTP 401")
}

fn read_call_result(result: ServerResult) -> CallEnd {
    let cannot_use =
        |what: &str| CallEnd::Failed(format!("It {what}, which Runtime does not support"));
    match result {
        ServerResult::InputRequiredResult(_) => cannot_use("asked for more input"),
        ServerResult::CreateTaskResult(_) => cannot_use("started a task to check on later"),
        ServerResult::EmptyResult(_) => {
            CallEnd::Result(serde_json::to_value(CallToolResult::default()).unwrap_or_default())
        }
        result => {
            let mut value = serde_json::to_value(result).unwrap_or_default();
            match value.as_object_mut() {
                Some(fields) => {
                    fields.remove("resultType");
                    fields
                        .entry("content")
                        .or_insert_with(|| Value::Array(Vec::new()));
                    CallEnd::Result(value)
                }
                None => CallEnd::Failed("Its result cannot be read".to_owned()),
            }
        }
    }
}

/// Newer servers announce changes only to those who ask for it.
async fn pass_on_announcements(
    peer: Peer<RoleClient>,
    recheck: Arc<Notify>,
    is_listening: Arc<AtomicBool>,
    mut retries: mpsc::Receiver<()>,
) {
    let Some(info) = peer.peer_info() else {
        return;
    };
    let tools = info.capabilities.tools.as_ref();
    let announces = tools.is_some_and(|tools| tools.list_changed == Some(true));
    if !announces || info.protocol_version.has_initialize() {
        return;
    }

    loop {
        let filter = SubscriptionFilter::builder().tools_list_changed().build();

        if let Ok(mut subscription) = peer.listen(filter).await {
            is_listening.store(true, Ordering::SeqCst);

            while matches!(subscription.next().await, Ok(Some(_))) {
                recheck.notify_one();
            }

            is_listening.store(false, Ordering::SeqCst);
        }

        if retries.recv().await.is_none() || peer.is_transport_closed() {
            return;
        }
    }
}

async fn read_last_words(mut output: ChildStderr) -> String {
    let mut kept: Vec<u8> = Vec::new();
    let mut buffer = [0; 1024];
    while let Ok(count) = output.read(&mut buffer).await {
        if count == 0 {
            break;
        }

        kept.extend_from_slice(&buffer[..count]);
        let surplus = kept.len().saturating_sub(ERROR_OUTPUT_READ);
        kept.drain(..surplus);
    }

    String::from_utf8_lossy(&kept).into_owned()
}

/// Runtime's side of the conversation with a server.
#[derive(Clone)]
struct Handler {
    older_version: Option<ProtocolVersion>,
    audience: Audience,
    tools_changed: Arc<Notify>,
    progress: ProgressRoutes,
    sent: SentToken,
    /// The server takes `subscriptions/listen`, so it says when its list changed.
    is_listening: Arc<AtomicBool>,
    listen_again: mpsc::Sender<()>,
}

impl ClientHandler for Handler {
    fn get_info(&self) -> ClientConfig {
        let mut config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("mycelium-runtime", env!("CARGO_PKG_VERSION")),
        );
        let supported = [
            extensions::INSTRUCTIONS,
            extensions::PERSON,
            extensions::ROUTER,
        ]
        .map(|name| (name.to_owned(), JsonObject::new()));
        config.capabilities.extensions = Some(supported.into());
        if let Some(version) = &self.older_version {
            config.protocol_version = version.clone();
        }

        config
    }

    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.tools_changed.notify_one();
    }

    async fn on_progress(
        &self,
        progress: ProgressNotificationParam,
        _: NotificationContext<RoleClient>,
    ) {
        let routes = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(route) = routes.get(&progress.progress_token) {
            let _ = route.send(progress);
        }
    }
}

/// Sends the progress of one call to the chat that made it.
struct ProgressRoute {
    routes: ProgressRoutes,
    token: ProgressToken,
}

impl ProgressRoute {
    fn open(
        routes: &ProgressRoutes,
        token: ProgressToken,
        to: mpsc::UnboundedSender<ProgressNotificationParam>,
    ) -> Self {
        let route = Self {
            routes: Arc::clone(routes),
            token,
        };
        let mut open = routes.lock().unwrap_or_else(PoisonError::into_inner);
        open.insert(route.token.clone(), to);
        drop(open);
        route
    }
}

impl Drop for ProgressRoute {
    fn drop(&mut self) {
        let mut open = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        open.remove(&self.token);
    }
}
