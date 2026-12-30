use std::{
    collections::HashMap,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use http::{HeaderName, HeaderValue};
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
        auth::{AuthClient, AuthError, WWWAuthenticateParams},
        child_process::process_wrap::tokio::CommandWrap,
        streamable_http_client::{StreamableHttpClientTransportConfig, StreamableHttpError},
    },
};
use runtime_protocol::{
    id::GroupId,
    mcp::{
        AppServer, ChatOpened, FromMcp, HttpServer, InternalApp, McpServer, NamedGroup,
        ProgramServer, Reply, Secret, ServerKind, ServerState, ServerStatus, Signing,
    },
    raw::RawJson,
    signed_call::{self, Call, Origin, PrivateKey},
};
use serde_json::Value;
use tokio::{
    io::AsyncReadExt,
    process::{ChildStderr, Command},
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::{
    sync::CancellationToken,
    task::{AbortOnDropHandle, TaskTracker},
};
use url::Url;

use crate::{
    address::{self, AddressError, Audience},
    app_channel::AppChannel,
    error_text::{describe, hide, hide_address},
    extensions::{self, AddressRefused, InstructionsAddresses},
    instructions::{self, End},
    link::Link,
    login::{Adopted, LoginStore, SignIn, SignInError},
    tool::{KnownTool, NameError, ReadTools},
};

const NO_MCP_SERVER: &str = "There is no MCP server at this address. Enter the whole address, \
     as the server's instructions give it, such as https://mcp.example.com/mcp";
const CONNECTING_LASTS: Duration = Duration::from_secs(60);
const LOOKING_FOR_OFFERS_LASTS: Duration = Duration::from_secs(10);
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
    config: McpServer,
    /// Set for a server that is told which chat each call comes from.
    signing: Mutex<Option<Signing>>,
    following: Mutex<Option<Following>>,
    /// A person disconnected Runtime there, so its token never works again.
    disconnected: CancellationToken,
    /// Starts the name of each of its tools.
    name_for_agents: Result<String, NameError>,
    link: Arc<Link>,
    login: Option<LoginStore>,
    /// Where the server last was, which can differ from the address entered.
    found: Mutex<Option<Url>>,
    now: watch::Sender<Now>,
    sign_in: tokio::sync::Mutex<Option<SignIn>>,
    /// Something may have changed: read the tools again, or connect again.
    recheck: Arc<Notify>,
    /// The login changed, so the connection in use has to go.
    reconnect: Notify,
    groups: Mutex<HashMap<Option<GroupId>, Arc<GroupSlot>>>,
    group_tasks: TaskTracker,
    stop: CancellationToken,
}

/// What is known about the server at this moment.
#[derive(Clone)]
pub struct Now {
    pub state: ServerState,
    pub tools: Arc<Vec<KnownTool>>,
    skipped: Vec<String>,
    is_connected: bool,
    /// What the server sent when it refused a request for lack of a login.
    challenge: Option<String>,
    offers_instructions: bool,
    /// As the server last declared them. `None` until then.
    instructions: Option<Result<InstructionsAddresses, AddressRefused>>,
}

impl Now {
    fn skipped(&self) -> Vec<String> {
        let mut skipped = self.skipped.clone();
        if let Some(Err(refused)) = &self.instructions {
            skipped.push(format!("instructions: {refused}"));
        }

        skipped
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

/// The groups that a server's instructions are followed for.
type Following = (watch::Sender<Vec<NamedGroup>>, AbortOnDropHandle<()>);

/// A group's own connection, so that a server cannot mix what it keeps for
/// different groups. It closes when nothing uses it any more.
pub struct GroupConnection {
    audience: Audience,
    peer: Peer<RoleClient>,
    progress: ProgressRoutes,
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
        tools_changed: watch::Sender<u64>,
    ) -> (Arc<Self>, JoinHandle<()>) {
        let login = match &config.kind {
            ServerKind::Http(http) if http.token.is_none() => Some(LoginStore::new(
                config.id,
                http.address.clone(),
                Arc::clone(&link),
                http.login.clone(),
            )),
            _ => None,
        };
        let signing = match &config.kind {
            ServerKind::Http(http) => http.signing.clone(),
            ServerKind::App(app) => Some(Signing {
                network: app.network.clone(),
                key: app.key.clone(),
            }),
            ServerKind::Program(_) => None,
        };
        let server = Arc::new(Self {
            signing: Mutex::new(signing),
            following: Mutex::default(),
            disconnected: CancellationToken::new(),
            config,
            name_for_agents,
            link,
            login,
            found: Mutex::default(),
            now: watch::Sender::new(Now {
                state: ServerState::Connecting,
                tools: Arc::default(),
                skipped: Vec::new(),
                is_connected: false,
                challenge: None,
                offers_instructions: false,
                instructions: None,
            }),
            sign_in: tokio::sync::Mutex::default(),
            recheck: Arc::default(),
            reconnect: Notify::new(),
            groups: Mutex::default(),
            group_tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
        });
        let task = tokio::spawn(Arc::clone(&server).run(tools_changed));
        (server, task)
    }

    /// Follows the instructions of a server that a person gave a token for, once it
    /// declares them, or stops with `None`.
    pub fn follow_instructions(self: &Arc<Self>, groups: Option<&[NamedGroup]>) {
        let mut following = self.following();
        let ServerKind::Http(http) = &self.config.kind else {
            return;
        };
        let Some(groups) = groups else {
            *following = None;
            return;
        };
        if http.token.is_none() || self.disconnected.is_cancelled() {
            return;
        }

        if let Some((current, _)) = following.as_ref() {
            current.send_if_modified(|current| {
                let is_changed = current != groups;
                *current = groups.to_vec();
                is_changed
            });
            return;
        }

        let (current, changes) = watch::channel(groups.to_vec());
        let is_known = self.signing().is_some();
        let task = tokio::spawn(Arc::clone(self).pass_on_instructions(is_known, changes));
        *following = Some((current, AbortOnDropHandle::new(task)));
    }

    async fn pass_on_instructions(
        self: Arc<Self>,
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
                addresses.clone(),
                &mut is_known,
                groups.clone(),
                &pass_on,
            );
            tokio::select! {
                end = follow => break end,
                _ = now.wait_for(|now| now.instructions_addresses() != Some(&addresses)) => {}
            }
        };
        if end == End::Disconnected {
            self.disconnected.cancel();
            self.connect_again();
            self.link.send(FromMcp::InstructionsDisconnected {
                server,
                address: address.clone(),
            });
        }
    }

    fn following(&self) -> MutexGuard<'_, Option<Following>> {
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
        *self.following() = None;
        self.close_groups();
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
            let was_missing = self.now.borrow().state == ServerState::NeedsLogin;
            if adopted == Adopted::OtherLogin || (adopted == Adopted::Refreshed && was_missing) {
                self.connect_again();
            }
        }

        true
    }

    /// Waits until the first attempt to connect has ended, either way.
    pub async fn settled(&self) {
        let mut now = self.now.subscribe();
        tokio::select! {
            _ = now.wait_for(|now| now.state != ServerState::Connecting) => {}
            () = self.stop.cancelled() => {}
        }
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
            close: close.clone(),
        };
        self.group_tasks.spawn(async move {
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
    ) -> Result<Reply, SignInError> {
        let (ServerKind::Http(settings), Some(store)) = (&self.config.kind, &self.login) else {
            return Err(SignInError::NotUsed);
        };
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
        let mut current = self.sign_in.lock().await;
        *current = None;
        let started = SignIn::start(
            address,
            settings,
            store,
            challenge.as_deref(),
            return_address.clone(),
            more_permissions,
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

    pub async fn finish_sign_in(&self, returned_to: &Secret) -> Result<(), SignInError> {
        self.settled().await;
        if self.now().state == no_mcp_server() {
            return Err(SignInError::NotConnected(NO_MCP_SERVER.to_owned()));
        }

        let mut current = self.sign_in.lock().await;
        let (Some(sign_in), Some(store)) = (current.as_ref(), &self.login) else {
            return Err(SignInError::Expired);
        };
        sign_in.finish(returned_to, store).await?;
        *current = None;
        self.connect_again();
        Ok(())
    }

    pub async fn cancel_sign_in(&self) {
        *self.sign_in.lock().await = None;
    }

    fn connect_again(&self) {
        self.reconnect.notify_one();
    }

    /// The server that the login is for can come back.
    async fn has_login_for_another_place(&self) -> bool {
        let Some(store) = &self.login else {
            return false;
        };
        let signed_in_at = store.signed_in_at().await;
        signed_in_at.is_some() && signed_in_at != *self.found()
    }

    async fn run(self: Arc<Self>, tools_changed: watch::Sender<u64>) {
        let publishing = tokio::spawn(Arc::clone(&self).publish(tools_changed));
        let mut retry = FIRST_RETRY;
        while !self.stop.is_cancelled() {
            let connected = tokio::select! {
                connected = self.connect() => connected,
                () = self.stop.cancelled() => break,
            };
            let lost = match connected {
                Ok((connected, tools)) => {
                    retry = FIRST_RETRY;
                    self.read_extensions(connected.peer());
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
                now.state = lost;
                now.is_connected = false;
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
        self.group_tasks.close();
        self.group_tasks.wait().await;
    }

    /// Tells the server and the chats what changed.
    async fn publish(self: Arc<Self>, tools_changed: watch::Sender<u64>) {
        let mut now = self.now.subscribe();
        let mut told: Option<ServerStatus> = None;
        let mut told_tools: Arc<Vec<KnownTool>> = Arc::default();
        loop {
            let (status, tools) = {
                let now = now.borrow_and_update();
                let status = ServerStatus {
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
                    tools: now.tools.iter().map(KnownTool::summary).collect(),
                    skipped: now.skipped(),
                    offers_instructions: now.offers_instructions,
                    has_saved_instructions: false,
                };
                (status, Arc::clone(&now.tools))
            };
            if told.as_ref() != Some(&status) {
                self.link.send(FromMcp::ServerChanged(status.clone()));
                told = Some(status);
            }

            if told_tools != tools {
                tools_changed.send_modify(|revision| *revision += 1);
                told_tools = tools;
            }

            if now.changed().await.is_err() {
                return;
            }
        }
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

        if self.disconnected.is_cancelled() {
            return Err(ServerState::NeedsLogin);
        }

        let attempt = async {
            let connected = self.open().await?;
            let tools = self.read_tools(connected.peer()).await?;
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
        let ServerKind::Http(http) = &self.config.kind else {
            return;
        };
        let looking = async {
            let allow_private = http.allow_private_addresses;
            let address = address::check(http.address.expose(), allow_private).await;
            let address = address.ok()?;
            let client = address::http_client(&address, allow_private, Audience::default());
            Some(extensions::offers_instructions(&client.ok()?, &address).await)
        };
        let offers = timeout(LOOKING_FOR_OFFERS_LASTS, looking).await;
        if matches!(offers, Ok(Some(true))) {
            self.update(|now| now.offers_instructions = true);
        }
    }

    fn read_extensions(&self, peer: &Peer<RoleClient>) {
        let ServerKind::Http(http) = &self.config.kind else {
            return;
        };
        let Ok(address) = Url::parse(http.address.expose()) else {
            return;
        };
        let info = peer.peer_info();
        let instructions =
            info.and_then(|info| extensions::instructions(&info.capabilities, &address));
        self.update(|now| {
            now.offers_instructions = instructions.is_some();
            now.instructions = instructions;
        });
    }

    async fn open(&self) -> Result<Connected, ServerState> {
        match &self.config.kind {
            ServerKind::Http(http) => self.connect_http(http).await,
            ServerKind::Program(program) => self.connect_program(program).await,
            ServerKind::App(app) => self.connect_app(app).await,
        }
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
        let signed_in_at = match &self.login {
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

        let Some(store) = &self.login else {
            let transport = StreamableHttpClientTransport::with_client(client, settings);
            return self.serve(transport, audience.clone()).await;
        };
        let manager = store
            .manager(address, http)
            .await
            .map_err(|error| match error {
                AuthError::AuthorizationRequired => ServerState::NeedsLogin,
                error => ServerState::Unreachable(self.explain(&error)),
            })?;
        let client = AuthClient::new(client, manager);
        let transport = StreamableHttpClientTransport::with_client(client, settings);
        self.serve(transport, audience.clone()).await
    }

    async fn connect_app(&self, app: &AppServer) -> Result<Connected, ServerState> {
        let channel = AppChannel::open(&self.link, &app.app);
        let closed_because = channel.closed_because();
        let audience = Audience::of_app(signed_call::audience_of(&app.app));
        let served = self.serve(channel, audience).await;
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
            .serve(process, Audience::default())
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

    async fn serve<T, E, A>(
        &self,
        transport: T,
        audience: Audience,
    ) -> Result<Connected, NotConnected>
    where
        T: rmcp::transport::IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let handler = Handler {
            audience,
            tools_changed: Arc::clone(&self.recheck),
            progress: ProgressRoutes::default(),
        };
        let lifecycle = ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::LATEST],
            legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
        };
        let connected = handler.serve_with_lifecycle(transport, lifecycle).await;
        let connected = connected.map_err(|error: ClientInitializeError| {
            let error = match error {
                ClientInitializeError::LegacyFallbackFailed { fallback, .. } => *fallback,
                error => error,
            };
            let refusal = Refusal::of(&error);
            let state = if refusal == Refusal::NoMcpServer {
                no_mcp_server()
            } else {
                self.lost(
                    &error,
                    error.is_authorization_required(),
                    error.auth_challenge(),
                )
            };
            NotConnected {
                state,
                is_maybe_elsewhere: refusal != Refusal::Other,
            }
        })?;
        tokio::spawn(pass_on_announcements(
            connected.peer().clone(),
            Arc::clone(&self.recheck),
        ));
        Ok(connected)
    }

    /// The state that an error which ended the connection leads to.
    fn lost(
        &self,
        error: &dyn std::error::Error,
        needs_login: bool,
        challenge: Option<&str>,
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
            ServerState::NeedsLogin
        } else {
            ServerState::Unreachable(self.explain(error))
        }
    }

    async fn read_tools(&self, peer: &Peer<RoleClient>) -> Result<ReadTools, ServerState> {
        let mut definitions = Vec::new();
        let mut cursor = None;
        for _ in 0..MOST_TOOL_PAGES {
            let params = PaginatedRequestParams::default().with_cursor(cursor.take());
            let request = ListToolsRequest::with_param(params);
            let options = PeerRequestOptions::with_timeout(LISTING_LASTS);
            let sent = peer
                .send_request_with_option(ClientRequest::ListToolsRequest(request), options)
                .await;
            let answered = match sent {
                Ok(handle) => handle.await_response().await,
                Err(error) => Err(error),
            };
            let page = answered.map_err(|error| {
                self.lost(
                    &error,
                    error.is_authorization_required(),
                    error.auth_challenge(),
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
        let connection = connected.cancellation_token();
        let ended = connected.waiting();
        tokio::pin!(ended);
        self.show_tools(tools);
        let next = loop {
            let check = tokio::select! {
                () = self.stop.cancelled() => break ServerState::Connecting,
                () = self.reconnect.notified() => break ServerState::Connecting,
                _ = &mut ended => {
                    return ServerState::Unreachable("The connection ended".to_owned());
                }
                () = self.recheck.notified() => self.read_tools(&peer),
            };
            let tools = tokio::select! {
                tools = check => tools,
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
        self.update(|now| {
            if !matches!(now.state, ServerState::NeedsPermissions { .. }) || !now.is_connected {
                now.state = ServerState::Ready;
            }

            now.tools = Arc::new(read.tools);
            now.skipped = read.skipped;
            now.is_connected = true;
        });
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
                let text = hide(text, http.headers.values().chain(&http.token));
                match Url::parse(http.address.expose()) {
                    Ok(address) => hide_address(&text, &address),
                    Err(_) => text,
                }
            }
        }
    }
}

fn without_login(config: &McpServer) -> McpServer {
    let mut config = config.clone();
    if let ServerKind::Http(http) = &mut config.kind {
        http.login = None;
        http.signing = None;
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
async fn pass_on_announcements(peer: Peer<RoleClient>, recheck: Arc<Notify>) {
    let Some(info) = peer.peer_info() else {
        return;
    };
    let tools = info.capabilities.tools.as_ref();
    let announces = tools.is_some_and(|tools| tools.list_changed == Some(true));
    if !announces || info.protocol_version.has_initialize() {
        return;
    }

    let filter = SubscriptionFilter::builder().tools_list_changed().build();
    let Ok(mut subscription) = peer.listen(filter).await else {
        return;
    };
    while matches!(subscription.next().await, Ok(Some(_))) {
        recheck.notify_one();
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
    audience: Audience,
    tools_changed: Arc<Notify>,
    progress: ProgressRoutes,
}

impl ClientHandler for Handler {
    fn get_info(&self) -> ClientConfig {
        let mut config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("mycelium-runtime", env!("CARGO_PKG_VERSION")),
        );
        let supported = (extensions::INSTRUCTIONS.to_owned(), JsonObject::new());
        config.capabilities.extensions = Some([supported].into());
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
