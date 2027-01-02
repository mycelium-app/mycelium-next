use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    future::{pending, ready},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use futures_util::{
    StreamExt,
    future::{BoxFuture, join_all},
    stream::FuturesUnordered,
};
use runtime_access::{ChatPolicy, Move, OwnedChat, Rules, StoredSettings};
use runtime_ledger::{
    Facts, Ledger, LedgerError, LedgerKey, NewChat, NewOwner, Outgoing, Refusal,
    renewal::{self, Asked, RENEW_EVERY, Renewal, RenewalRequest},
    voter,
};
use runtime_log::{Batch, ChatState, Held, HeldSession, SessionBatch};
use runtime_mesh::{
    Incoming, Invitation, JoinCode, JoinError, Joining, MAX_MESSAGE, Mesh, Priority, RelayAddress,
    SecretKey, Stream, public_relays,
};
use runtime_protocol::{
    account::{Login, ModelList, OfferedModel},
    app::OpenedBy,
    bao::{self as protocol_bao, BaoTools},
    command::{CommandError, ErrorReason, MachineSummary, RelayStatus, SecretChange},
    git::{self as protocol_git, GitTools},
    id::{
        AccountId, AppId, BaoToolId, ChatId, GitToolId, GroupId, MachineId, McpServerId, RouteId,
        Term, Timestamp,
    },
    log::{AgentChoice, ChatFolder},
    mcp::{McpSecrets, Secret},
    notifications::{NoticeQuestion, Notifications},
    raw::RawJson,
    settings::{
        self, Account, AccountKind, ApiFormat, Group, GroupPolicy, LimitChoices, Machine,
        PlaceChoice, Relays, Role, Rule, SettingId,
    },
    updates::Updates,
};
use runtime_proxy::messages::{Provider, Question};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{
        Mutex, MutexGuard, OnceCell, RwLock, RwLockReadGuard, RwLockWriteGuard, Semaphore, mpsc,
        oneshot, watch,
    },
    task::JoinSet,
    time::{Instant, interval, sleep, timeout},
};
use tokio_util::io::SyncIoBridge;

use self::git::{
    KnownLogin,
    activity::Activity,
    choice::{Choices, GitChoice},
};
use crate::{
    blocking::blocking,
    chat::Change,
    clock::now,
    copies::Copies,
    copying::{LogCopy, SessionFilesCopy},
    copying_folders::{CopySender, FolderCopy},
    files::write_private,
    harness_settings::check_harness_settings,
    held::HeldChanges,
    left_chats::LeftChats,
    mentions::StartForMention,
    meter::Meter,
    models::nobody_can_read_them,
    moves::{Fetch, Holding},
    news::{AllNews, NewsOfChats},
    providers::ModelRequest,
    refusal::{on_its_way, refusal},
    rights::{OutOfReach, Right, Rights},
    routing::{Report, Routing},
    updates::OwnUpdates,
};

mod accounts;
mod apps;
mod backup;
pub mod bao;
mod channels;
pub mod git;
mod instructions;
mod live;
mod mentions;
mod role;
mod stores;
mod tools;
mod updates;

pub use accounts::router_of;
pub use apps::AppInputs;
use apps::{READ_IDENTITY, READ_INPUTS};
pub use backup::{BackupQuestion, LedgerCopy, Plan, StartOver};
use channels::{AppServers, CHANNEL, asks_from};
pub use channels::{ChannelArriving, ChannelEnd, FromOther, ToOther};
pub use live::{Elsewhere, LiveNews, refused_by};
use mentions::START_FOR_MENTION;
pub use mentions::{Outlook, WaitingMentions, Waits};
use role::{LET_GO, role_in};
use stores::{Attempt, Followed, STORE, STORE_NEWS};
pub use stores::{FollowingStore, Query};
use tools::{
    CHANGE_AGAIN, FIND_ADDRESSES, LIST_MCP_SERVERS, LOCK_LOGIN, MCP, PERSON_CHANNEL, TOOLS, Tools,
};
pub use tools::{FromChat, FromTools, OpenTools, ToChat, ToTools, ToolsStream};
use updates::{Orders, UPDATE_MACHINE, UPDATES};

const WELCOME: &str = "welcome";
const SETTINGS: &str = "settings";
const CHANGE_SETTINGS: &str = "change_settings";
const CHANGE_SETTINGS_BASED_ON: &str = "change_settings_based_on";
const RENEW: &str = "renew";
const CHANGE_CHAT: &str = "change_chat";
const DELETED_CHATS: &str = "deleted_chats";
const COPY_LOG: &str = "copy_log";
const COPY_SESSION: &str = "copy_session";
const COPY_FOLDER: &str = "copy_folder";
const PASS_ON: &str = "pass_on";
const DESKTOP: &str = "desktop";
const OWNER: &str = "owner";
const HOLDING: &str = "holding";
/// The same two questions with the state of the ledger that the asking machine has seen.
const OWNER_SINCE: &str = "owner_since";
const HOLDING_SINCE: &str = "holding_since";
const FETCH_LOG: &str = "fetch_log";
const FETCH_SESSION: &str = "fetch_session";
const FETCH_FOLDER: &str = "fetch_folder";
const FOLDER_SIZE: &str = "folder_size";
const NEWS: &str = "news";
const LOOK_FOR_CHATS: &str = "look_for_chats";
const MODEL_REQUEST: &str = "model_request";
const GIT_REQUEST: &str = "git_request";
/// The same where several tools have the address. A machine that does not know of a choice
/// must not take it, because it would use another tool than a person allowed.
const CHOSEN_GIT_REQUEST: &str = "chosen_git_request";
const CHOOSE_GIT_TOOL: &str = "choose_git_tool";
const GIT_REFUSED: &str = "git_refused";
const BAO_REQUEST: &str = "bao_request";
const CHOOSE_BAO_TOOL: &str = "choose_bao_tool";
const BAO_REFUSED: &str = "bao_refused";
/// The setting that holds the network's own relays.
const RELAYS: &str = "relays";
const SIGN_IN: &str = "sign_in";
const SIGN_OUT: &str = "sign_out";
const CHECK_LOGIN: &str = "check_login";
const READ_MODELS: &str = "read_models";
const KEEP_MODELS: &str = "keep_models";
const SET_SECRET: &str = "set_secret";
const REPORT: &str = "report";
const BACKUP: &str = "backup";
const NOTICE: &str = "notice";
/// What a phone opens to use this machine. Its app speaks the protocol of the socket on it.
const VIEWER: &str = "viewer";
const LOOK_FOR_MEMBERS_EVERY: Duration = Duration::from_secs(1);
const REPORT_EVERY: Duration = Duration::from_secs(10);
const TAKE_REQUEST_WITHIN: Duration = Duration::from_secs(10);
const REPORTS_APART: Duration = Duration::from_secs(1);
/// An agent can take a minute and a half to say its first word.
const READ_MODELS_WITHIN: Duration = Duration::from_secs(120);
const SIGN_IN_BEGINS_WITHIN: Duration = Duration::from_secs(60);
const ANSWER_REPORT_WITHIN: Duration = Duration::from_secs(5);
const TELL_ARBITERS_EVERY: Duration = Duration::from_secs(60);
const TELL_ARBITERS_AGAIN_AFTER: Duration = Duration::from_secs(5);
/// Few, because an arbiter of an older version never answers.
const QUICK_TELLINGS_AGAIN: u32 = 12;
const TELL_ARBITER_WITHIN: Duration = Duration::from_secs(5);
const COPIES_WAITING: usize = 16;
/// Less than another machine lets the news count.
const NEWS_AGAIN_AFTER: Duration = Duration::from_secs(5);
const HEAR_NEWS_WITHIN: Duration = Duration::from_secs(2);
/// How long a change is passed on again while its chat moves.
const MOVED_WITHIN: Duration = Duration::from_secs(30 * 60);
/// How long a machine waits until its ledger has what another machine saw in its own.
const CATCHES_UP_WITHIN: Duration = Duration::from_secs(10);
/// How long a node waits for its own ledger before it asks the others who runs a chat.
const OWN_LEDGER_WITHIN: Duration = Duration::from_secs(1);
/// How long the other control plane nodes have to say who runs a chat after one did not
/// know it, or was behind.
const OTHERS_KNOW_WITHIN: Duration = Duration::from_secs(2);
const PASS_ON_AGAIN: Duration = Duration::from_millis(200);
const ASK_AGAIN: Duration = Duration::from_secs(1);
/// A transfer can fail just before the connection counts as lost.
const LOSS_NOTICED_WITHIN: Duration = Duration::from_secs(1);
/// Less than a control plane node waits for a slow disk, which another one would wait for too.
const ASK_NO_OTHER_AFTER: Duration = Duration::from_secs(30);
const ANSWER_SETTINGS_WITHIN: Duration = Duration::from_secs(60);
pub(crate) const PASSED_ON_WITHIN: Duration = Duration::from_secs(60);
const WELCOME_WITHIN: Duration = Duration::from_secs(60);
const NEW_NODE_HAS_SETTINGS_WITHIN: Duration = Duration::from_secs(30);

pub type SettingChanges = Vec<(SettingId, Option<RawJson>)>;
type Answer<T> = Result<T, CommandError>;

/// This machine's part in a network of machines. It is in none until it creates
/// or joins one, and until then it cannot be reached.
#[derive(Clone)]
pub struct Network(Arc<Shared>);

struct Shared {
    folder: PathBuf,
    uses_public_relays: bool,
    /// The `runtime_mcp` program.
    mcp: PathBuf,
    running: watch::Sender<Option<Running>>,
    changing: Mutex<()>,
    /// Told of each change to what this machine may run.
    rights: watch::Sender<()>,
    /// Told of each change to the settings, and when the network changes.
    settings: watch::Sender<()>,
    gone: watch::Sender<Gone>,
    /// When each phone last did not answer a call.
    silent: watch::Sender<Gone>,
    out_of_reach: OutOfReach,
    /// Held while a chat is added to the ledger, so that many do not compete.
    recording: Mutex<()>,
    left: LeftChats,
    is_leaving: AtomicBool,
    handing_over: StdMutex<BTreeSet<ChatId>>,
    /// Held to read while this machine gets a chat, so that none is missed when
    /// it leaves.
    gaining_chat: RwLock<()>,
    copies: mpsc::Sender<CopyArriving>,
    routing: Routing,
    updates: OwnUpdates,
    servers: AppServers,
    news: Arc<AllNews>,
    held: HeldChanges,
}

/// When the connection to each machine that is not connected any more was lost.
pub type Gone = BTreeMap<MachineId, Timestamp>;

struct Running {
    place: Arc<Place>,
    _tasks: JoinSet<()>,
}

/// One machine's place in its network.
struct Place {
    mesh: Arc<Mesh>,
    saved: Saved,
    file: PathBuf,
    public_relays: Vec<RelayAddress>,
    /// Only on a control plane node.
    ledger: Option<Ledger>,
    tools: Tools,
    /// Opened once a chat uses a Git server or OpenBao.
    git_activity: OnceCell<Activity>,
    /// What this control plane node knows of the logins of Git servers.
    git_logins: StdMutex<BTreeMap<GitToolId, KnownLogin>>,
    /// Which of several tools at one address this control plane node found to be right.
    git_choices: StdMutex<Choices>,
    /// Tokens without a tool, and since when this machine knows of each.
    unused_tokens: StdMutex<BTreeMap<String, Instant>>,
    /// What this control plane node knows of the tokens of OpenBao.
    bao_tokens: StdMutex<BTreeMap<BaoToolId, bao::KnownToken>>,
    /// Held while a mention is stored, so that no account gets more than it may.
    storing_mentions: Mutex<()>,
    told: watch::Sender<Told>,
    /// What this machine can still read of the stores of apps when it is cut off.
    followed: StdMutex<BTreeMap<AppId, Arc<StdMutex<Followed>>>>,
    settings: watch::Sender<()>,
    gone: watch::Sender<Gone>,
    /// Closed once this machine leaves, so that nothing saves the place again.
    taking_in: Semaphore,
    /// Questions of each machine that wait until this node has caught up.
    waiting_to_refuse: StdMutex<BTreeMap<MachineId, Arc<Semaphore>>>,
    rights: Arc<Rights>,
    copies: mpsc::Sender<CopyArriving>,
    routing: Routing,
    updates: OwnUpdates,
    orders: Orders,
    servers: AppServers,
    news: Arc<AllNews>,
}

/// What a machine needs to be in its network again after a restart.
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    secret: [u8; 32],
    /// Only on a control plane node.
    ledger_key: Option<[u8; 32]>,
    /// The machine that let this one in.
    contact: Option<MachineId>,
    #[serde(default)]
    joined_at: Option<Timestamp>,
    told: Told,
}

/// The settings as a control plane node last told them. No secret is among them.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    at: u64,
    settings: Vec<(SettingId, RawJson)>,
}

#[derive(Serialize, Deserialize)]
struct Welcome {
    ledger_key: Option<[u8; 32]>,
    told: Told,
}

/// What a machine asks the control plane to record about a chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatChange {
    /// The asking machine owns it from now on, unless it exists already.
    Create {
        group: Option<GroupId>,
        /// `None` from a machine with an older version.
        #[serde(default)]
        has_folder: Option<bool>,
        #[serde(default)]
        place: PlaceChoice,
    },
    /// A person on the asking machine chose where and under which policy it runs.
    SetPlace {
        place: PlaceChoice,
    },
    /// The asking machine has given it up in `term`.
    Move {
        term: Term,
        to: MachineId,
    },
    /// The asking machine owns it and is about to send a copy.
    Share {
        with: MachineId,
    },
    Delete,
    /// The asking machine has no copy any more.
    ConfirmDeleted,
}

impl ChatChange {
    pub fn create(group: Option<GroupId>, folder: &ChatFolder, place: PlaceChoice) -> Self {
        Self::Create {
            group,
            has_folder: Some(has_folder(folder)),
            place,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatChanged {
    Done,
    /// Somebody deleted the chat, so every copy has to go.
    IsDeleted,
    /// Another machine owns it, or did after this one.
    IsElsewhere,
}

/// Whose desktop another machine asks for, whether the server of an app asks, and the phone
/// that asks through that machine. An older machine answers nothing about a phone.
#[derive(Serialize, Deserialize)]
struct OpenDesktop(
    ChatId,
    bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] Option<MachineId>,
);

/// A question from the machine that owns a chat to one that has a copy.
pub struct CopyArriving {
    pub from: MachineId,
    pub copy: Arriving,
}

pub enum Arriving {
    Log(LogCopy, CopyReply),
    Session(SessionFilesCopy, CopyReply),
    Folder(FolderCopy, FolderStream),
    /// What a client of the other machine asks of a chat that runs here.
    Change(ChatId, Change, CopyReply),
    /// With the state of the ledger that the other machine has seen.
    Holding(ChatId, u64, CopyReply),
    Desktop(ChatId, OpenedBy, Stream),
    ModelRequest(ModelRequest, ModelStream),
    GitRequest(git::GitRequest, ModelStream),
    Git(protocol_git::Request, CopyReply),
    GitChoice(GitChoice, CopyReply),
    BaoRequest(bao::BaoRequest, ModelStream),
    Bao(protocol_bao::Request, CopyReply),
    BaoChoice(bao::BaoChoice, CopyReply),
    Backup(BackupQuestion, CopyReply),
    Notice(NoticeQuestion, CopyReply),
    Phone(Stream),
    SignIn(Login, Stream),
    SignOut(Login, CopyReply),
    CheckLogin(settings::Login, CopyReply),
    Mention(StartForMention, CopyReply),
    ReadModels(AccountId, CopyReply),
    FetchLog(Fetch<Held>, CopyReply),
    FetchSession(Fetch<HeldSession>, CopyReply),
    FetchFolder(Fetch<Option<String>>, FolderStream),
    FolderSize(Fetch<Option<String>>, CopyReply),
}

pub struct CopyReply(Stream);

impl CopyReply {
    pub async fn answer(self, held: Answer<impl Serialize>) {
        if let Some(answer) = encode(&held) {
            let _ = self.0.answer(&answer).await;
        }
    }
}

/// Brings the copy of a folder, and takes the answer afterwards.
pub struct FolderStream {
    stream: Option<Stream>,
}

impl FolderStream {
    pub async fn receive(&mut self, copies: Copies, copy: String) -> Answer<()> {
        let Some(Stream { send, recv }) = self.stream.take() else {
            return Err(internal("The folder was read already"));
        };
        let (recv, received) = blocking(move || {
            let mut from = SyncIoBridge::new(recv);
            let received = copies.receive(&copy, &mut from);
            (from.into_inner(), received)
        })
        .await;
        self.stream = Some(Stream { send, recv });
        received.map_err(|error| internal(error.to_string()))
    }

    /// Sends the newest copy to a machine that has the copy `held`.
    pub async fn send(mut self, copy: &CopySender, held: Option<String>) -> Result<()> {
        let reading = copy.copies();
        let newest = blocking(move || reading.newest()).await?;
        let Some(stream) = &mut self.stream else {
            return Ok(());
        };
        let answer = serde_json::to_vec(&Answer::Ok(&newest))?;
        write_message(&mut stream.send, &answer).await?;
        if let (Some(newest), Some(stream)) = (newest, self.stream) {
            let mut sent = copy.send(newest, held, stream.send).await?;
            sent.shutdown().await?;
        }

        Ok(())
    }

    pub async fn answer(self, held: Answer<Option<String>>) {
        if let (Some(stream), Some(answer)) = (self.stream, encode(&held)) {
            let _ = stream.answer(&answer).await;
        }
    }
}

/// Carries a chat's model request to a control plane node, and the reply back.
pub struct ModelStream(pub Stream);

impl ModelStream {
    /// Tells the other machine whether its request may follow.
    pub async fn accept(&mut self, allowed: &Answer<()>) -> Result<()> {
        write_message(&mut self.0.send, &serde_json::to_vec(allowed)?).await
    }
}

/// A network that was found, and waits for the person to compare the pictures.
pub struct FoundNetwork {
    pub joining: Joining,
    mesh: Mesh,
    secret: SecretKey,
    relays: Vec<RelayAddress>,
}

impl Network {
    /// Goes back to the network this machine is in, if there is one. The second
    /// value gives the copies that other machines send.
    pub async fn open(
        data_folder: &Path,
        mcp: PathBuf,
        uses_public_relays: bool,
        version: &str,
    ) -> Result<(Self, mpsc::Receiver<CopyArriving>)> {
        let (copies, arriving) = mpsc::channel(COPIES_WAITING);
        let folder = data_folder.join("network");
        let left = data_folder.join("left_chats.json");
        let left = blocking(move || LeftChats::open(left)).await?;
        let routing = Routing::open(folder.join("usage.json"), version).await;
        let network = Self(Arc::new(Shared {
            folder,
            uses_public_relays,
            mcp,
            running: watch::Sender::default(),
            changing: Mutex::default(),
            rights: watch::Sender::default(),
            settings: watch::Sender::default(),
            gone: watch::Sender::default(),
            silent: watch::Sender::default(),
            out_of_reach: OutOfReach::default(),
            recording: Mutex::default(),
            left,
            is_leaving: AtomicBool::new(false),
            handing_over: StdMutex::default(),
            gaining_chat: RwLock::default(),
            copies,
            updates: OwnUpdates::new(routing.clone()),
            routing,
            servers: AppServers::default(),
            news: Arc::default(),
            held: HeldChanges::default(),
        }));
        if network.0.left.is_leaving() {
            network.delete_place().await?;
        }

        let file = network.file();
        let saved: Option<Saved> = blocking(move || match fs::read(&file) {
            Ok(saved) => serde_json::from_slice(&saved)
                .map(Some)
                .with_context(|| format!("{} cannot be read", file.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        })
        .await?;
        if let Some(saved) = saved {
            let secret = SecretKey::from_bytes(&saved.secret);
            if saved.ledger_key.is_none() {
                network.delete_ledger(&secret.machine()).await?;
            }

            let mesh = network.reach(secret).await?;
            network.run(mesh.into(), None, saved, None).await?;
        }

        Ok((network, arriving))
    }

    /// Makes this machine the first control plane node of a new network.
    pub async fn create(&self, name: String) -> Answer<()> {
        let _changing = self.0.changing.lock().await;
        self.refuse_second_network()?;
        let secret = SecretKey::generate();
        let me = secret.machine();
        let machine = Machine {
            name,
            role: Role::ControlPlane,
            can_change_settings: true,
            vnc: false,
        };
        let settings = BTreeMap::from([
            (SettingId::Machine(me.clone()), json(&machine)?),
            (
                SettingId::Group(None),
                json(&no_group(BTreeSet::from([me])))?,
            ),
        ]);
        let saved = Saved {
            secret: secret.to_bytes(),
            ledger_key: Some(*LedgerKey::generate().as_bytes()),
            contact: None,
            joined_at: Some(now()),
            told: Told::default(),
        };
        let started = async {
            let mesh = self.reach(secret).await?;
            self.run(mesh.into(), None, saved, Some(settings)).await
        };
        started.await.map_err(|error| failed(&error))
    }

    /// Lets machines ask to join, until the invitation is dropped.
    pub fn invite(&self) -> Answer<Invitation> {
        let place = self.place()?;
        place
            .rules()
            .may_change_settings(place.mesh.machine())
            .map_err(not_allowed)?;
        if place.ledger.is_none() {
            return Err(refusal(
                ErrorReason::Unavailable,
                "Only a control plane node can invite machines. Use one of those",
            ));
        }

        Ok(place.mesh.invite(place.own_relays()))
    }

    /// Lets a machine in, once the person has confirmed the pictures here.
    /// Returns after the other side has confirmed too.
    pub async fn admit(&self, joining: Joining, name: String, role: Role) -> Answer<()> {
        let place = self.place()?;
        let machine = joining.confirm().await.map_err(not_joined)?;
        let network = self.clone();
        let let_in = tokio::spawn(async move {
            let _changing = network.0.changing.lock().await;
            place.let_in(machine, name, role).await
        });
        let_in.await.map_err(|error| internal(error.to_string()))?
    }

    /// Finds the network that a code belongs to.
    pub async fn find(&self, code: &str, name: Option<&str>) -> Answer<FoundNetwork> {
        self.refuse_second_network()?;
        let code: JoinCode = code.parse().map_err(not_joined)?;
        let secret = SecretKey::generate();
        let mesh = self.reach(secret.clone()).await;
        let mesh = mesh.map_err(|error| failed(&error))?;
        mesh.set_network(runtime_mesh::Network {
            machines: BTreeSet::new(),
            called: BTreeSet::new(),
            relays: code.relays().to_vec(),
            public_relays: self.public_relays(),
        });
        let joining = mesh.join(&code, name).await.map_err(not_joined)?;
        Ok(FoundNetwork {
            joining,
            mesh,
            secret,
            relays: code.relays().to_vec(),
        })
    }

    /// Joins a network once the person has confirmed the pictures here. Returns
    /// after the other side has let this machine in. Dropping it before the
    /// other side has confirmed cancels, and tells the other machine.
    pub async fn join(&self, found: FoundNetwork) -> Answer<()> {
        let FoundNetwork {
            joining,
            mesh,
            secret,
            relays,
        } = found;
        let network = self.clone();
        let (still_wanted, cancelled) = oneshot::channel::<()>();
        let joined = tokio::spawn(async move {
            let confirmed = tokio::select! {
                confirmed = joining.confirm() => confirmed,
                _ = cancelled => Err(JoinError::NotConfirmed),
            };
            match confirmed {
                Ok(contact) => network.enter(mesh, secret, relays, contact).await,
                Err(error) => {
                    mesh.close().await;
                    Err(not_joined(error))
                }
            }
        });
        let joined = joined.await;
        drop(still_wanted);
        joined.map_err(|error| internal(error.to_string()))?
    }

    /// Takes the place that `contact` gives this machine.
    async fn enter(
        &self,
        mesh: Mesh,
        secret: SecretKey,
        relays: Vec<RelayAddress>,
        contact: MachineId,
    ) -> Answer<()> {
        let _changing = self.0.changing.lock().await;
        self.refuse_second_network()?;
        mesh.set_network(runtime_mesh::Network {
            machines: BTreeSet::from([contact.clone()]),
            called: BTreeSet::new(),
            relays,
            public_relays: self.public_relays(),
        });
        let welcome = timeout(WELCOME_WITHIN, async {
            loop {
                let answer: Option<Option<Welcome>> = ask(&mesh, &contact, WELCOME, &()).await;
                match answer.flatten() {
                    Some(welcome) => return welcome,
                    None => sleep(ASK_AGAIN).await,
                }
            }
        });
        let welcome = welcome.await.map_err(|_| {
            refusal(
                ErrorReason::Unavailable,
                "The other machine did not let this one in. Ask for a new code and try again",
            )
        })?;
        let saved = Saved {
            secret: secret.to_bytes(),
            ledger_key: welcome.ledger_key,
            contact: Some(contact),
            joined_at: Some(now()),
            told: welcome.told,
        };
        let joined = self.run(mesh.into(), None, saved, None).await;
        joined.map_err(|error| failed(&error))
    }

    /// Every machine of the network, by name.
    pub fn machines(&self) -> Vec<MachineSummary> {
        let Ok(place) = self.place() else {
            return Vec::new();
        };
        let links = place.mesh.links().borrow().clone();
        let gone = place.gone.borrow().clone();
        let told = place.told.borrow().clone();
        let silent = self.0.silent.borrow().clone();
        let mut resting = place.viewers();
        resting.retain(|id| match (silent.get(id), gone.get(id)) {
            (Some(silent), Some(gone)) => silent < gone,
            (silent, _) => silent.is_none(),
        });
        let machines = told.settings.iter().filter_map(|(id, value)| {
            let SettingId::Machine(id) = id else {
                return None;
            };
            let is_this_machine = id == place.mesh.machine();
            let is_online = is_this_machine || links.contains_key(id);
            let about = match is_this_machine {
                true => place.routing.about_this_machine(place.mesh.machine_links()),
                false => place.routing.about(id).unwrap_or_default(),
            };
            Some(MachineSummary {
                machine: id.clone(),
                name: value
                    .read::<Machine>()
                    .map_or_else(|_| id.to_string(), |machine| machine.name),
                is_this_machine,
                is_online,
                is_resting: !is_online && resting.contains(id),
                version: about.version,
                joined_at: about.joined_at,
                offline_since: gone.get(id).copied().filter(|_| !is_online),
                links: about.links,
                chats: is_online.then_some(about.chats),
                sandbox_gaps: about.sandbox_gaps,
                harness_versions: about.harness_versions,
                updates: about.updates,
            })
        });
        let mut machines: Vec<_> = machines.collect();
        machines.sort_by(|one, other| one.name.cmp(&other.name));
        machines
    }

    /// The network's own relays as the settings name them, and whether each lets
    /// this machine in now.
    pub async fn relays(&self) -> Answer<Vec<RelayStatus>> {
        let place = self.place()?;
        let named = relays_in(&place.told.borrow().settings).addresses;
        let found = place.mesh.relays().await;
        let statuses = named.into_iter().map(|address| {
            let relay = address.parse::<RelayAddress>().ok();
            let relay = relay.map(|it| it.to_string());
            let is_online = found
                .iter()
                .any(|it| it.is_online && relay.as_ref() == Some(&it.address));
            RelayStatus { address, is_online }
        });
        Ok(statuses.collect())
    }

    pub(crate) async fn desktop_stream(
        &self,
        chat: ChatId,
        is_server: bool,
        phone: Option<&MachineId>,
    ) -> Answer<Option<Stream>> {
        if self.machine().is_none() || matches!(self.right(chat), Right::Owned { .. }) {
            return Ok(None);
        }

        let place = self.place()?;
        let owner = place.find_owner(chat, place.rights.seen()).await?;
        if owner == *place.mesh.machine() {
            return Ok(None);
        }

        let question = OpenDesktop(chat, is_server, phone.cloned());
        let opening = async {
            let mut stream = place.mesh.open(&owner, DESKTOP, Priority::Normal).await?;
            write_message(&mut stream.send, &serde_json::to_vec(&question)?).await?;
            let reply = read_message(&mut stream.recv).await?;
            let accepted: Answer<()> = serde_json::from_slice(&reply)?;

            anyhow::Ok(accepted.map(|()| Some(stream)))
        };

        match timeout(TAKE_REQUEST_WITHIN, opening).await {
            Ok(Ok(answer)) => answer,
            _ => Err(no_answer_from(&place.name_of(&owner))),
        }
    }

    pub(crate) fn desktop_enabled(&self) -> bool {
        let Ok(place) = self.place() else {
            return false;
        };

        place
            .settings_of(place.mesh.machine())
            .is_some_and(|machine| machine.vnc)
    }

    pub(crate) fn check_role(&self, by: &OpenedBy) -> Answer<()> {
        self.place()?.check_role(by)
    }

    pub fn settings(&self) -> Answer<Vec<(SettingId, RawJson)>> {
        Ok(self.place()?.told.borrow().settings.clone())
    }

    pub fn rules(&self) -> Answer<Rules> {
        Ok(self.place()?.rules())
    }

    /// Whether the group may use a tool of any MCP server. Some of an app, and of Runtime
    /// itself, are allowed until a person says otherwise.
    pub fn has_tools(&self, group: Option<GroupId>) -> bool {
        let apps = self.0.servers.installed();
        let apps = apps.borrow();
        self.group(group).is_some_and(|group| {
            let of_tools = group.tools.values().flat_map(BTreeMap::values);
            let mut rules = of_tools.chain(group.server_rules.values());
            let mut apps = apps.keys().map(McpServerId::of_app);
            rules.any(|rule| *rule != Rule::Deny)
                || apps.any(|app| group.server_rules.get(&app) != Some(&Rule::Deny))
        })
    }

    pub fn default_route(&self, group: Option<GroupId>) -> Option<RouteId> {
        self.group(group)?.default_route
    }

    fn group(&self, group: Option<GroupId>) -> Option<Group> {
        let settings = self.settings().ok()?;
        let mut settings = settings.iter();
        let (_, group) = settings.find(|(id, _)| *id == SettingId::Group(group))?;
        group.read().ok()
    }

    pub fn routing(&self) -> &Routing {
        &self.0.routing
    }

    /// Tells a machine what this one knows of its accounts, before it gets a chat
    /// that may use them.
    pub async fn report_to(&self, machine: &MachineId) {
        if let Ok(place) = self.place() {
            place.report_to(machine, &place.report()).await;
        }
    }

    /// Changes all of these settings or none. None if one in `based_on` has another value
    /// by now, or if every control plane node in reach is too old to check that.
    pub async fn change_settings(
        &self,
        changes: SettingChanges,
        based_on: SettingChanges,
    ) -> Answer<()> {
        let place = self.place()?;
        if place.takes_part() {
            let me = place.mesh.machine();
            let changed = place.change_settings(me, changes, &based_on, None).await;
            return changed.map(drop);
        }

        let told = if based_on.is_empty() {
            place.ask_control_plane(CHANGE_SETTINGS, &changes).await?
        } else {
            let question = (changes, based_on);
            place
                .ask_control_plane(CHANGE_SETTINGS_BASED_ON, &question)
                .await?
        };
        let taken_in = place.take_in(told).await;
        taken_in.map_err(|error| failed(&error))
    }

    /// Has the control plane keep a secret, or forget it.
    pub async fn set_secret(&self, change: SecretChange) -> Answer<()> {
        let place = self.place()?;
        if place.takes_part() {
            return place.set_secret(place.mesh.machine(), change).await;
        }

        place.ask_control_plane(SET_SECRET, &change).await
    }

    /// Finds a control plane node that takes the request. The request itself
    /// follows on the stream.
    pub async fn open_model_request(&self, request: ModelRequest) -> Answer<ModelStream> {
        self.open_on_control_plane(MODEL_REQUEST, &request).await
    }

    async fn open_on_control_plane(
        &self,
        name: &str,
        request: &impl Serialize,
    ) -> Answer<ModelStream> {
        let place = self.place()?;
        let mut result = Err(out_of_contact());
        for node in self.other_control_plane_nodes() {
            let opened = async {
                let opened = place.mesh.open(&node, name, Priority::Normal);
                let mut stream = opened.await?;
                write_message(&mut stream.send, &serde_json::to_vec(request)?).await?;
                let allowed = read_message(&mut stream.recv).await?;
                let allowed: Answer<()> = serde_json::from_slice(&allowed)?;
                anyhow::Ok(allowed.map(|()| ModelStream(stream)))
            };
            match timeout(TAKE_REQUEST_WITHIN, opened).await {
                Ok(Ok(Err(error))) if is_worth_asking_another(&error) => result = Err(error),
                Ok(Ok(answer)) => return answer,
                Ok(Err(_)) | Err(_) => {}
            }
        }

        result
    }

    /// Whether a person at that machine may sign agents in and out on this one.
    pub fn may_sign_in_here(&self, machine: &MachineId) -> Answer<()> {
        let rules = self.rules()?;
        rules.may_change_settings(machine).map_err(not_allowed)
    }

    /// Starts a sign-in on another machine. What the person writes and what the
    /// agent answers follow on the stream.
    pub async fn open_sign_in(&self, machine: &MachineId, login: &Login) -> Answer<Stream> {
        let place = self.place()?;
        let opened = async {
            let mut stream = place.mesh.open(machine, SIGN_IN, Priority::Normal).await?;
            write_message(&mut stream.send, &serde_json::to_vec(login)?).await?;
            let begun = read_message(&mut stream.recv).await?;
            let begun: Answer<()> = serde_json::from_slice(&begun)?;
            anyhow::Ok(begun.map(|()| stream))
        };
        match timeout(SIGN_IN_BEGINS_WITHIN, opened).await {
            Ok(Ok(begun)) => begun,
            Ok(Err(_)) | Err(_) => Err(no_answer_from(&place.name_of(machine))),
        }
    }

    /// `None` if the machine did not answer, or refused.
    pub async fn ask_about_notice<A: DeserializeOwned>(
        &self,
        machine: &MachineId,
        question: &NoticeQuestion,
    ) -> Option<A> {
        let place = self.place().ok()?;
        let answer: Option<Answer<A>> = ask(&place.mesh, machine, NOTICE, question).await;
        answer?.ok()
    }

    pub async fn sign_out_there(&self, machine: &MachineId, login: &Login) -> Answer<()> {
        let place = self.place()?;
        let answer = ask(&place.mesh, machine, SIGN_OUT, login).await;
        answer.unwrap_or_else(|| Err(no_answer_from(&place.name_of(machine))))
    }

    /// Whether a sandboxed command would find a login on another machine.
    pub async fn check_login_there(
        &self,
        machine: &MachineId,
        login: &settings::Login,
    ) -> Answer<()> {
        let place = self.place()?;
        let answer = ask(&place.mesh, machine, CHECK_LOGIN, login).await;
        answer.unwrap_or_else(|| Err(no_answer_from(&place.name_of(machine))))
    }

    pub fn may_read_models(&self, machine: &MachineId) -> Answer<()> {
        let rules = self.rules()?;
        rules.may_change_settings(machine).map_err(not_allowed)
    }

    /// Asks the machines that can use the account, one after another.
    pub async fn read_models_elsewhere(&self, account: AccountId) -> Answer<Vec<OfferedModel>> {
        let place = self.place()?;
        let kind = self.account_kind(account)?;
        let machines = match &kind {
            AccountKind::Subscription { .. } => self.signed_in_elsewhere(account),
            AccountKind::Free { .. } => {
                let links = place.mesh.links();
                links.borrow().keys().cloned().collect()
            }
            AccountKind::ApiKey { .. } => self.other_control_plane_nodes(),
        };
        let mut result = Err(nobody_can_read_them(&kind));
        for machine in machines {
            let asked = ask(&place.mesh, &machine, READ_MODELS, &account);
            match timeout(READ_MODELS_WITHIN, asked).await {
                Ok(Some(Ok(models))) => return Ok(models),
                Ok(Some(Err(error))) => result = Err(error),
                Ok(None) | Err(_) => result = Err(no_answer_from(&place.name_of(&machine))),
            }
        }

        result
    }

    /// Has the control plane keep the list, unless it has the same models.
    pub async fn keep_models(&self, account: AccountId, list: &ModelList) -> Answer<()> {
        let place = self.place()?;
        if place.takes_part() {
            return place.keep_models(account, list).await;
        }

        place.ask_control_plane(KEEP_MODELS, &(account, list)).await
    }

    /// The key of an account and where it goes, on a control plane node.
    pub fn saved_provider(&self, account: AccountId) -> Answer<Provider> {
        saved_provider(&*self.place()?.facts()?, account)
    }

    /// Every account whose key this control plane node can use.
    pub fn saved_providers(&self) -> Vec<(AccountId, Provider)> {
        let Ok(place) = self.place() else {
            return Vec::new();
        };
        let Ok(facts) = place.facts() else {
            return Vec::new();
        };
        let accounts = facts.settings.keys().filter_map(|id| match id {
            SettingId::Account(account) => Some(*account),
            _ => None,
        });
        let providers =
            accounts.map(|account| Some((account, saved_provider(&facts, account).ok()?)));
        providers.flatten().collect()
    }

    /// Whether that machine runs the chat, as far as this control plane node
    /// knows.
    pub fn may_request_model(&self, machine: &MachineId, request: ModelRequest) -> Answer<()> {
        let facts = self.place()?.facts()?;
        let chat = owned_chat(&facts, request.chat, request.term)?;
        let rules = rules(&facts.settings);
        let access = rules.identify(machine, &chat, request.term);
        access.map(drop).map_err(not_allowed)
    }

    /// The key for a chat's request, on a control plane node.
    pub fn provider(
        &self,
        machine: &MachineId,
        request: ModelRequest,
        question: &Question,
    ) -> Answer<Provider> {
        let facts = self.place()?.facts()?;
        let chat = owned_chat(&facts, request.chat, request.term)?;
        let rules = rules(&facts.settings);
        let access = rules.identify(machine, &chat, request.term);
        let access = access.map_err(not_allowed)?;
        for model in &question.models {
            access
                .may_use_model(request.account, model)
                .map_err(not_allowed)?;
        }

        let account = api_account(&facts, request.account)?;
        let ApiAccount { formats, .. } = account;
        if question.models.is_empty() || !formats.contains(&question.format) {
            return Err(refusal(
                ErrorReason::NotAllowed,
                "This account does not take such a request",
            ));
        }

        saved_provider(&facts, request.account)
    }

    /// Records a change to a chat for this machine.
    pub async fn change_chat(&self, chat: ChatId, change: ChatChange) -> Answer<ChatChanged> {
        let place = self.place()?;
        let changed = if place.takes_part() {
            place
                .change_chat(place.mesh.machine(), chat, change.clone())
                .await
        } else {
            let question = (chat, &change);
            let answers = place.control_plane().into_iter().map(|node| {
                let (place, question) = (&place, &question);
                async move {
                    ask::<_, Answer<ChatChanged>>(&place.mesh, &node, CHANGE_CHAT, question).await
                }
            });
            let mut answers: FuturesUnordered<_> = answers.collect();
            let mut result = Err(out_of_contact());
            while let Some(answer) = answers.next().await {
                match answer {
                    Some(Err(error)) if is_worth_asking_another(&error) => {
                        result = Err(error);
                    }
                    Some(answer) => {
                        result = answer;
                        break;
                    }
                    None => {}
                }
            }

            result
        };
        let changes_right = matches!(
            change,
            ChatChange::Create { .. } | ChatChange::SetPlace { .. } | ChatChange::Move { .. }
        );
        if changed == Ok(ChatChanged::Done) && changes_right {
            place.renew_right().await?;
        }

        changed
    }

    /// Only on a control plane node.
    pub async fn set_place_for(
        &self,
        phone: &MachineId,
        chat: ChatId,
        chosen: PlaceChoice,
    ) -> Answer<ChatChanged> {
        let place = self.place()?;
        let change = ChatChange::SetPlace { place: chosen };
        let changed = place.change_chat(phone, chat, change).await?;
        if changed == ChatChanged::Done {
            place.renew_right().await?;
        }

        Ok(changed)
    }

    /// Adds a chat that is older than this machine's place in the network. Only
    /// one is added at a time. A policy that was chosen for it here holds here only.
    pub async fn record(
        &self,
        chat: ChatId,
        group: Option<GroupId>,
        folder: &ChatFolder,
        mut place: PlaceChoice,
    ) -> Answer<ChatChanged> {
        let _recording = self.0.recording.lock().await;
        place.machine = place.policy.and_then(|_| self.machine());
        self.change_chat(chat, ChatChange::create(group, folder, place))
            .await
    }

    /// The machine and the policy that a person chose for a chat. In a network only the
    /// control plane says so, because any machine that had the chat wrote its log.
    pub fn chosen_place(&self, chat: ChatId, state: &ChatState) -> Answer<PlaceChoice> {
        let recorded = self.recorded(chat, state)?;
        Ok(recorded.map_or_else(|| state.place.clone(), |recorded| recorded.place))
    }

    /// The machine that a person chose for the chat, if the chat runs nowhere else. That
    /// does not count while the group does not allow the machine.
    pub fn only_machine(&self, chat: ChatId, state: &ChatState) -> Answer<Option<MachineId>> {
        let chosen = self.chosen_place(chat, state)?.machine;
        let Ok(place) = self.place() else {
            return Ok(chosen);
        };
        let rules = place.rules();
        Ok(chosen.filter(|machine| !is_unticked(&rules, state.group, machine)))
    }

    /// Whether the group stopped allowing this machine.
    pub fn is_unticked(&self, group: Option<GroupId>) -> bool {
        let place = self.place();
        place.is_ok_and(|place| is_unticked(&place.rules(), group, place.mesh.machine()))
    }

    /// The policy that applies in place of the group's on the machine that a person chose
    /// for the chat, or on any if none was chosen. If the ledger does not know whether the
    /// chat was started in a folder, that is the stricter of the group's two, because the
    /// chat's log could say what suits whoever wrote it.
    pub fn chosen_policy(&self, chat: ChatId, state: &ChatState) -> Answer<Option<GroupPolicy>> {
        let recorded = self.recorded(chat, state)?;
        let place = recorded.as_ref().map_or(&state.place, |it| &it.place);
        self.policy_in_place(recorded.as_ref(), state, place.policy)
    }

    fn policy_in_place(
        &self,
        recorded: Option<&renewal::OwnedChat>,
        state: &ChatState,
        chosen: Option<GroupPolicy>,
    ) -> Answer<Option<GroupPolicy>> {
        let is_kind_known = recorded.is_none_or(|recorded| {
            let kind = recorded.kind;
            kind.is_some_and(|kind| kind.has_folder.is_some())
        });
        if chosen.is_some() || is_kind_known {
            return Ok(chosen);
        }

        let stricter = self.policies()?.stricter_policy(state.group);
        stricter.map(Some).map_err(not_allowed)
    }

    /// Records which chats of earlier versions were started in a folder, as the logs of a
    /// control plane node say when it first runs this version. After that only the ledger
    /// counts, also on a machine that becomes a control plane node later.
    pub async fn record_folder_kinds(&self, chats: &[(ChatId, ChatState)]) -> Result<()> {
        let done = self.0.folder.join("folder-kinds-recorded");
        let is_done = done.clone();
        if blocking(move || is_done.exists()).await {
            return Ok(());
        }

        let place = self.place().map_err(|error| anyhow!(error.message))?;
        if let Some(ledger) = &place.ledger {
            let kinds = chats
                .iter()
                .map(|(chat, state)| (*chat, has_folder(&state.folder)));
            ledger.record_folder_kinds(&kinds.collect()).await?;
        }

        blocking(move || write_private(&done, b"")).await
    }

    /// The term from which on it counts what a person allowed for the whole chat. `None`
    /// is from its start.
    pub fn answers_since(&self, chat: ChatId, state: &ChatState) -> Answer<Option<Term>> {
        let recorded = self.recorded(chat, state)?;
        Ok(recorded.and_then(|recorded| recorded.answers_since))
    }

    /// What the control plane says about a chat, or `None` if this machine is in no
    /// network. Refuses a chat whose log names another group or kind of folder, which
    /// could give it a looser policy.
    fn recorded(&self, chat: ChatId, state: &ChatState) -> Answer<Option<renewal::OwnedChat>> {
        let Ok(place) = self.place() else {
            return Ok(None);
        };
        let facts = place.facts().ok();
        let known = facts.and_then(|facts| {
            let known = facts.chats.get(&chat)?;
            Some(renewal::OwnedChat::new(chat, known))
        });
        let told = place.rights.owned_chat(chat);
        let newest = known.into_iter().chain(told).rev();
        let newest = newest.max_by_key(|recorded| recorded.term);
        let recorded = newest.ok_or_else(|| {
            refusal(
                ErrorReason::Unavailable,
                "The control plane has not said yet how this chat may run",
            )
        })?;
        let has_folder = has_folder(&state.folder);
        let is_same = recorded.kind.is_none_or(|kind| {
            kind.group == state.group && kind.has_folder.is_none_or(|had| had == has_folder)
        });
        if !is_same {
            return Err(refusal(
                ErrorReason::Conflict,
                "This chat's messages name another group or kind of folder than the control plane has recorded. A machine that had the chat may have changed them, so it does not run",
            ));
        }

        Ok(Some(recorded))
    }

    /// The machine that runs a chat, as far as this one knows.
    pub fn owner_of(&self, chat: ChatId) -> Option<MachineId> {
        let place = self.place().ok()?;
        let facts = place.facts().ok();
        let recorded = facts.and_then(|facts| Some(facts.chats.get(&chat)?.owner.clone()));
        let is_here = || place.rights.owned_chat(chat).is_some();
        recorded.or_else(|| is_here().then(|| place.mesh.machine().clone()))
    }

    /// The newest term of a chat in the ledger here.
    pub fn term_of(&self, chat: ChatId) -> Option<Term> {
        Some(self.known_chat(chat).ok()?.term)
    }

    /// Whether `machine` runs a chat. If the ledger here does not say so, this waits
    /// until it does, at most for `within`.
    pub async fn is_owner_within(
        &self,
        machine: &MachineId,
        chat: ChatId,
        within: Duration,
    ) -> bool {
        let Ok(place) = self.place() else {
            return false;
        };
        let mut news = place.ledger.as_ref().map(Ledger::changes);
        let becomes_owner = async {
            while self.owner_of(chat).as_ref() != Some(machine) {
                let Some(news) = &mut news else {
                    return false;
                };
                if !news.next().await {
                    return false;
                }
            }

            true
        };

        timeout(within, becomes_owner).await.unwrap_or(false)
    }

    /// The machine that runs a chat that may be opened here. Asks the control
    /// plane if this machine is not part of it.
    pub async fn find_owner(&self, chat: ChatId) -> Answer<MachineId> {
        let place = self.place()?;
        place.find_owner(chat, place.rights.seen()).await
    }

    /// The group that the control plane has for a chat, as far as this machine knows. A log
    /// only says what the machine that wrote it claims.
    pub fn recorded_group(&self, chat: ChatId) -> Option<Option<GroupId>> {
        let place = self.place().ok()?;
        let facts = place.facts().ok();
        let recorded = facts.and_then(|facts| Some(facts.chats.get(&chat)?.group));
        recorded.or_else(|| Some(place.rights.owned_chat(chat)?.kind?.group))
    }

    pub fn news(&self) -> &AllNews {
        &self.0.news
    }

    pub fn held(&self) -> &HeldChanges {
        &self.0.held
    }

    /// Hears of a chat that this machine was given just now.
    pub async fn renew_right(&self) -> Answer<()> {
        self.place()?.renew_right().await
    }

    /// Tells every other machine the news of the chats that run here, and again and again as
    /// long as there are some. Never returns.
    pub async fn spread_news(&self) {
        let mut known = self.news().follow();
        let mut told = NewsOfChats::new();
        let mut again_at = Instant::now();
        loop {
            self.news().forget_old();
            let mut news = known.borrow_and_update().own.clone();
            let owned: BTreeSet<_> = self.owned().into_iter().collect();
            news.retain(|chat, news| owned.contains(&(*chat, news.term)));
            let is_due = !news.is_empty() && again_at <= Instant::now();
            if (news != told || is_due)
                && let Ok(place) = self.place()
            {
                place.tell_news(&news).await;
                told = news;
                again_at = Instant::now() + NEWS_AGAIN_AFTER;
            }

            tokio::select! {
                _ = known.changed() => {}
                () = sleep(NEWS_AGAIN_AFTER) => {}
            }
        }
    }

    pub fn out_of_reach(&self) -> &OutOfReach {
        &self.0.out_of_reach
    }

    /// The machines that keep a copy of a group's chats that run here.
    pub fn copy_targets(&self, group: Option<GroupId>) -> BTreeSet<MachineId> {
        let Ok(place) = self.place() else {
            return BTreeSet::new();
        };
        let rules = place.rules();
        let nodes = place.control_plane().into_iter();
        nodes
            .filter(|node| node != place.mesh.machine() && rules.may_host(group, node).is_ok())
            .collect()
    }

    /// Whether a group's chats go to another machine when theirs is lost.
    pub fn moves_when_offline(&self, group: Option<GroupId>) -> bool {
        let reason = Move::MachineLost {
            keep_working_offline: false,
        };
        self.place()
            .and_then(|place| {
                place
                    .rules()
                    .hosts(group, None, reason)
                    .map_err(not_allowed)
            })
            .is_ok_and(|hosts| hosts.len() > 1)
    }

    pub async fn wait_until_online(&self, machine: &MachineId) {
        let links = self.place().map(|place| place.mesh.links());
        let Ok(mut links) = links else {
            return pending().await;
        };
        if links
            .wait_for(|links| links.contains_key(machine))
            .await
            .is_err()
        {
            pending().await
        }
    }

    pub fn is_online(&self, machine: &MachineId) -> bool {
        self.place()
            .is_ok_and(|place| place.mesh.links().borrow().contains_key(machine))
    }

    /// Whether a machine that something just failed with is still online a moment later.
    pub async fn stays_online(&self, machine: &MachineId) -> bool {
        let links = self.place().map(|place| place.mesh.links());
        let Ok(mut links) = links else {
            return false;
        };
        let lost = links.wait_for(|links| !links.contains_key(machine));
        timeout(LOSS_NOTICED_WITHIN, lost).await.is_err()
    }

    pub async fn send_copy(&self, machine: &MachineId, copy: &LogCopy) -> Answer<Held> {
        let place = self.place()?;
        let answer: Option<Answer<Held>> = ask(&place.mesh, machine, COPY_LOG, copy).await;
        answer.unwrap_or_else(|| Err(no_answer()))
    }

    pub async fn send_session(
        &self,
        machine: &MachineId,
        copy: &SessionFilesCopy,
    ) -> Answer<HeldSession> {
        let place = self.place()?;
        let answer: Option<Answer<HeldSession>> =
            ask(&place.mesh, machine, COPY_SESSION, copy).await;
        answer.unwrap_or_else(|| Err(no_answer()))
    }

    /// Asks what a machine holds of a chat's folder, after sending it the copy
    /// that `question` names. `held` is what it had before.
    pub async fn send_folder(
        &self,
        machine: &MachineId,
        question: &FolderCopy,
        copy: &CopySender,
        held: Option<String>,
        meter: &Meter,
    ) -> Answer<Option<String>> {
        let place = self.place()?;
        let sent = async {
            let opened = place.mesh.open(machine, COPY_FOLDER, Priority::Low);
            let Stream { mut send, mut recv } = opened.await?;
            write_message(&mut send, &serde_json::to_vec(question)?).await?;
            if let Some(wanted) = question.copy.clone() {
                let sent = copy.send(wanted, held, meter.count(send)).await?;
                send = sent.into_inner();
            }

            send.shutdown().await?;

            let answer = read_message(&mut recv).await?;
            anyhow::Ok(serde_json::from_slice(&answer)?)
        };
        sent.await.unwrap_or_else(|error: anyhow::Error| {
            Err(refusal(
                ErrorReason::Unavailable,
                format!("The copy was not sent: {error:#}"),
            ))
        })
    }

    /// Whether a person on that machine may read and use a group's chats.
    pub fn may_open(&self, group: Option<GroupId>, machine: &MachineId) -> Answer<()> {
        let rules = self.place()?.rules();
        rules.may_open(group, machine).map_err(not_allowed)
    }

    /// Whether this group is open to every machine that `by` names.
    pub fn may_open_by(&self, group: Option<GroupId>, by: &OpenedBy) -> Answer<()> {
        match by {
            OpenedBy::Window(Some(machine)) | OpenedBy::Server(machine) => {
                self.may_open(group, machine)
            }
            OpenedBy::Phone { phone, through } => {
                self.may_open(group, phone)?;
                self.may_open(group, through)
            }
            OpenedBy::Window(None) | OpenedBy::Mcp => Ok(()),
        }
    }

    /// Wakes when a machine connects, goes or is reached in another way.
    pub fn follow_links(&self) -> watch::Receiver<Gone> {
        self.0.gone.subscribe()
    }

    /// Wakes each time [`Network::may_open_here`] may have changed.
    pub fn follow_settings(&self) -> watch::Receiver<()> {
        self.0.settings.subscribe()
    }

    /// Whether a person on this machine may read the log that it has of a chat of this group.
    /// It may not if that log is an old one, because the group does not allow this machine to
    /// have it. In no network there is nobody to forbid it.
    pub fn may_open_here(&self, chat: ChatId, group: Option<GroupId>) -> Answer<()> {
        let Some(machine) = self.machine() else {
            return Ok(());
        };
        if self.0.left.contains(chat) {
            return Ok(());
        }

        let place = self.place()?;
        let rules = place.rules();
        let is_here = place.rights.owned_chat(chat).is_some() || self.is_handing_over(chat);
        let may_open = match is_here {
            true => rules.may_open_chat(group, &machine, &machine),
            false if is_unticked(&rules, group, &machine) => rules.may_host(group, &machine),
            false => rules.may_open(group, &machine),
        };
        may_open.map_err(not_allowed)
    }

    /// Whether a person at a phone may read a chat of this machine. This machine has to be
    /// allowed to hold it too, because otherwise its copy is an old one.
    pub fn may_open_at_phone(
        &self,
        phone: &MachineId,
        chat: ChatId,
        group: Option<GroupId>,
    ) -> Answer<()> {
        if self.0.left.contains(chat) {
            return Err(refusal(
                ErrorReason::NotAllowed,
                "This chat is not in the network of the phone",
            ));
        }

        let group = self.recorded_group(chat).unwrap_or(group);
        self.may_open_here(chat, group)?;
        self.may_open(group, phone)
    }

    /// Whether a machine may use the chats of this one as a phone does. A control plane node
    /// reads those that it may not keep.
    pub fn admit_phone(&self, machine: &MachineId) -> Answer<()> {
        let place = self.place()?;
        if place.control_plane().contains(machine) {
            return Ok(());
        }

        place.ledger()?;
        if self.is_viewer(machine) {
            return Ok(());
        }

        Err(refusal(
            ErrorReason::NotAllowed,
            "Only a machine with the role Viewer can use another machine's chats",
        ))
    }

    /// Whether a person at a phone may start a chat in this group and place.
    pub fn may_start_at_phone(
        &self,
        phone: &MachineId,
        group: Option<GroupId>,
        chosen: &PlaceChoice,
    ) -> Answer<()> {
        let place = self.place()?;
        let rules = place.rules();
        let here = place.mesh.machine();
        rules.may_open(group, phone).map_err(not_allowed)?;
        rules.may_host(group, here).map_err(not_allowed)?;
        let before = PlaceChoice::default();
        let allowed = rules.may_place(phone, group, &before, false, chosen);
        allowed.map(drop).map_err(not_allowed)
    }

    pub fn is_viewer(&self, machine: &MachineId) -> bool {
        self.place()
            .is_ok_and(|place| place.viewers().contains(machine))
    }

    /// The phones that may open this group's chats, also those that are not connected.
    pub fn phones(&self, group: Option<GroupId>) -> Vec<MachineId> {
        let Ok(place) = self.place() else {
            return Vec::new();
        };
        let rules = place.rules();
        let phones = place.viewers().into_iter();
        phones
            .filter(|phone| rules.may_open(group, phone).is_ok())
            .collect()
    }

    /// Connects to a phone that rests. Returns whether it can be asked something now.
    pub async fn call(&self, phone: &MachineId) -> bool {
        let Ok(place) = self.place() else {
            return false;
        };
        let is_there = place.mesh.call(phone).await.is_ok();
        if !is_there {
            self.0.silent.send_modify(|silent| {
                silent.insert(phone.clone(), now());
            });
        }

        is_there
    }

    /// The groups that let the agent of `chat` read their chats, too. Its own group is one of them
    /// only if it lists itself. None while the chat's machine is one that its group stopped
    /// allowing. Only a control plane node knows.
    pub fn groups_open_to(&self, chat: ChatId) -> Answer<BTreeSet<Option<GroupId>>> {
        let place = self.place()?;
        let facts = place.facts()?;
        let caller = owned_chat(&facts, chat, Term::FIRST)?;
        let rules = rules(&facts.settings);
        let may_host = rules.may_host(caller.group, &caller.owner);
        may_host.map_err(not_allowed)?;
        let access = rules.identify(&caller.owner, &caller, caller.term);
        let access = access.map_err(not_allowed)?;
        let mut groups = place.open_groups();
        groups.retain(|group| access.may_read_group(*group).is_ok());
        Ok(groups)
    }

    /// Has the machine that runs the chat make a change, and returns its answer.
    /// Nothing is kept here, so a change that was not made is refused. Follows a chat that
    /// moves meanwhile.
    pub async fn pass_on(&self, chat: ChatId, change: &Change) -> Answer<()> {
        let until = Instant::now() + MOVED_WITHIN;
        loop {
            let place = self.place()?;
            let owner = place.find_owner(chat, place.rights.seen()).await?;
            let answer = place.pass_on_to(&owner, chat, change).await;
            let is_unavailable =
                matches!(&answer, Err(error) if error.reason == ErrorReason::Unavailable);
            if !is_unavailable || Instant::now() > until {
                return answer;
            }

            let is_moving = self.is_arriving(chat);
            let now = place.find_owner(chat, place.rights.seen()).await;
            let has_moved = now.is_ok_and(|now| now != owner);
            if !has_moved && !(is_moving && self.is_online(&owner)) {
                return answer;
            }

            sleep(PASS_ON_AGAIN).await;
        }
    }

    pub async fn holding(&self, node: &MachineId, chat: ChatId) -> Answer<Holding> {
        let place = self.place()?;
        let answer: Option<Answer<Holding>> = place
            .ask_since([HOLDING_SINCE, HOLDING], node, chat, place.rights.seen())
            .await;
        answer.unwrap_or_else(|| Err(no_answer()))
    }

    /// The next entries of a chat that this machine owns now and lacks.
    pub async fn fetch_log(
        &self,
        node: &MachineId,
        question: &Fetch<Held>,
    ) -> Answer<Option<Batch>> {
        let place = self.place()?;
        let answer: Option<Answer<Option<Batch>>> =
            ask(&place.mesh, node, FETCH_LOG, question).await;
        answer.unwrap_or_else(|| Err(no_answer()))
    }

    /// The next part of the session files of a chat that this machine owns now.
    pub async fn fetch_session(
        &self,
        node: &MachineId,
        question: &Fetch<HeldSession>,
    ) -> Answer<Option<SessionBatch>> {
        let place = self.place()?;
        let answer: Option<Answer<Option<SessionBatch>>> =
            ask(&place.mesh, node, FETCH_SESSION, question).await;
        answer.unwrap_or_else(|| Err(no_answer()))
    }

    /// Adds the newest copy of a folder that `node` has to `copies`.
    pub async fn fetch_folder(
        &self,
        node: &MachineId,
        question: &Fetch<Option<String>>,
        copies: Copies,
        meter: &Meter,
    ) -> Answer<()> {
        let place = self.place()?;
        let fetched = async {
            let opened = place.mesh.open(node, FETCH_FOLDER, Priority::Normal);
            let Stream { mut send, mut recv } = opened.await?;
            write_message(&mut send, &serde_json::to_vec(question)?).await?;
            let answer = read_message(&mut recv).await?;
            let newest: Answer<Option<String>> = serde_json::from_slice(&answer)?;
            if let Ok(Some(copy)) = &newest {
                let copy = copy.clone();
                let mut from = meter.count(SyncIoBridge::new(recv));
                blocking(move || copies.receive(&copy, &mut from)).await?;
            }

            anyhow::Ok(newest.map(drop))
        };
        fetched.await.unwrap_or_else(|error: anyhow::Error| {
            Err(refusal(
                ErrorReason::Unavailable,
                format!("The copy of the folder did not arrive: {error:#}"),
            ))
        })
    }

    /// How many bytes [`Network::fetch_folder`] brings. `None` if the other machine cannot say.
    pub async fn folder_size(
        &self,
        node: &MachineId,
        question: &Fetch<Option<String>>,
    ) -> Option<u64> {
        let place = self.place().ok()?;
        let size: Option<Answer<u64>> = ask(&place.mesh, node, FOLDER_SIZE, question).await;
        size?.ok()
    }

    /// Whether `asker` owns the chat in the term it claims, so that it may have
    /// everything there is of it. A worker has no ledger, so it asks the control plane, which
    /// only says who the owner is. `seen` is the state of the ledger that `asker` has seen.
    pub async fn may_fetch(
        &self,
        chat: ChatId,
        asker: &MachineId,
        claimed: Term,
        seen: u64,
    ) -> Answer<()> {
        self.catch_up_with(seen).await;
        let owns = if self.is_control_plane() {
            let known = self.known_chat(chat)?;
            known.owner == *asker && known.term == claimed
        } else {
            self.place()?.find_owner(chat, seen).await? == *asker
        };
        if owns {
            return Ok(());
        }

        Err(refusal(
            ErrorReason::NotAllowed,
            "Another machine owns the chat",
        ))
    }

    /// Whether `asker` may know which entries of a chat are here.
    pub fn may_ask_for_holding(&self, chat: ChatId, asker: &MachineId) -> Answer<()> {
        let is_control_plane = self.place()?.control_plane().contains(asker);
        if is_control_plane || self.known_chat(chat)?.owner == *asker {
            return Ok(());
        }

        Err(refusal(
            ErrorReason::NotAllowed,
            "Another machine owns the chat",
        ))
    }

    fn known_chat(&self, chat: ChatId) -> Answer<runtime_ledger::Chat> {
        let place = self.place()?;
        let ledger = place.ledger.as_ref().ok_or_else(out_of_contact)?;
        let facts = ledger.facts().map_err(|error| failed(&error.into()))?;
        facts.chats.get(&chat).cloned().ok_or_else(|| {
            refusal(
                ErrorReason::Unavailable,
                "The chat is not in this machine's ledger",
            )
        })
    }

    pub fn is_control_plane(&self) -> bool {
        self.place().is_ok_and(|place| place.takes_part())
    }

    /// Those that can be reached now.
    pub fn other_control_plane_nodes(&self) -> Vec<MachineId> {
        let Ok(place) = self.place() else {
            return Vec::new();
        };
        let links = place.mesh.links().borrow().clone();
        let mut nodes = place.control_plane();
        nodes.retain(|node| links.contains_key(node));
        nodes
    }

    /// Refuses a machine that a chat of this group cannot move to now.
    pub fn may_move(&self, group: Option<GroupId>, to: &MachineId) -> Answer<()> {
        let place = self.place()?;
        place.rules().may_host(group, to).map_err(not_allowed)?;
        if place.mesh.links().borrow().contains_key(to) {
            return Ok(());
        }

        Err(refusal(
            ErrorReason::Unavailable,
            "That machine is offline. Try again when it is online, or choose another one",
        ))
    }

    /// Keeps a chat open here that this machine gives up, until the ledger names another owner
    /// or this machine has it back.
    pub fn set_handing_over(&self, chat: ChatId, is_handing_over: bool) {
        let mut chats = self.handing_over();
        if is_handing_over {
            chats.insert(chat);
        } else if chats.remove(&chat) {
            self.0.rights.send_replace(());
        }
    }

    fn is_handing_over(&self, chat: ChatId) -> bool {
        self.handing_over().contains(&chat)
    }

    fn handing_over(&self) -> std::sync::MutexGuard<'_, BTreeSet<ChatId>> {
        let chats = self.0.handing_over.lock();
        chats.unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns once this machine will never run the chat in `term` again.
    pub async fn give_up(&self, chat: ChatId, term: Term) -> Answer<()> {
        let given_up = self.place()?.rights.give_up(chat, term).await;
        given_up.map_err(|error| failed(&error))
    }

    /// Waits until the ledger here has what another machine saw in its own, if that comes
    /// soon. Until then this machine cannot tell a new chat from one that does not exist.
    pub async fn catch_up_with(&self, seen: u64) {
        if let Ok(place) = self.place() {
            place.catch_up_with(seen, CATCHES_UP_WITHIN).await;
        }
    }

    /// The state of the ledger that [`Network::owned`] is from.
    pub fn seen(&self) -> u64 {
        self.place().map_or(0, |place| place.rights.seen())
    }

    /// Every chat that the control plane gave to this machine.
    pub fn owned(&self) -> Vec<(ChatId, Term)> {
        self.place()
            .map_or_else(|_| Vec::new(), |place| place.rights.owned())
    }

    /// Chats of machines that must have stopped, each with its term and the
    /// machines that could take it now, the one with the fewest chats first.
    pub async fn stranded_chats(&self) -> Vec<(ChatId, Term, Vec<MachineId>)> {
        let Ok(place) = self.place() else {
            return Vec::new();
        };
        let Some(ledger) = &place.ledger else {
            return Vec::new();
        };
        let (Ok(stranded), Ok(facts)) = (ledger.stranded_chats().await, ledger.facts()) else {
            return Vec::new();
        };
        let rules = place.rules();
        let links = place.mesh.links().borrow().clone();
        let is_here =
            |machine: &MachineId| machine == place.mesh.machine() || links.contains_key(machine);
        let chats_of = |machine: &MachineId| {
            let owned = facts.chats.values().filter(|chat| chat.owner == *machine);
            owned.count()
        };
        let stranded = stranded.into_iter().filter_map(|chat| {
            let known = facts.chats.get(&chat)?;
            let reason = Move::MachineLost {
                keep_working_offline: known.keeps_working_offline,
            };
            let only = known.place.machine.as_ref();
            let mut hosts = rules.hosts(known.group, only, reason).ok()?;
            hosts.retain(|host| is_here(host) && *host != known.owner);
            hosts.sort_by_cached_key(chats_of);
            Some((chat, known.term, hosts))
        });
        stranded.collect()
    }

    /// Gives a stranded chat to another machine, and tells it.
    pub async fn take_over(&self, chat: ChatId, term: Term, to: &MachineId) -> Answer<()> {
        let place = self.place()?;
        let ledger = place.ledger.as_ref().ok_or_else(out_of_contact)?;
        let host = to.clone();
        let allowed = move |facts: &Facts| match facts.chats.get(&chat) {
            Some(known) => may_go_to(facts, known, &host),
            None => Ok(NewOwner::default()),
        };
        let taken_over = ledger.take_over(chat, term, to, allowed).await;
        taken_over.map_err(not_changed)?;
        place.tell_new_owner(to).await;
        Ok(())
    }

    /// The chat's term in the ledger, if `sender` owns the chat in the term it
    /// claims and may have it.
    pub fn may_receive(&self, chat: ChatId, sender: &MachineId, claimed: Term) -> Answer<Term> {
        let place = self.place()?;
        let known = self.known_chat(chat)?;
        let rules = place.rules();
        let owned = OwnedChat {
            chat,
            group: known.group,
            owner: known.owner.clone(),
            term: known.term,
        };
        let sender = rules.identify(sender, &owned, claimed);
        sender.map_err(not_allowed)?;
        let may_host = rules.may_host(known.group, place.mesh.machine());
        may_host.map_err(not_allowed)?;
        Ok(known.term)
    }

    /// Deleted chats that this machine may still have a copy of.
    pub async fn deleted_chats(&self) -> Vec<ChatId> {
        let Ok(place) = self.place() else {
            return Vec::new();
        };
        if place.takes_part() {
            return place.deleted_chats(place.mesh.machine());
        }

        let asked = place.control_plane().into_iter().map(|node| {
            let place = &place;
            async move { ask::<_, Vec<ChatId>>(&place.mesh, &node, DELETED_CHATS, &()).await }
        });
        let asked: FuturesUnordered<_> = asked.collect();
        let mut answers = asked.filter_map(ready);
        answers.next().await.unwrap_or_default()
    }

    /// Keeps this machine from leaving while it gets a chat.
    pub async fn gain_chat(&self) -> RwLockReadGuard<'_, ()> {
        self.0.gaining_chat.read().await
    }

    /// Takes back a chat of a network that this machine left, because the one it
    /// is in now has it.
    pub async fn take_back(&self, chat: ChatId) -> Result<()> {
        if !self.0.left.contains(chat) {
            return Ok(());
        }

        let network = self.clone();
        blocking(move || network.0.left.remove(chat)).await
    }

    /// Takes the right to run every chat from this machine, until what this
    /// returns is dropped.
    pub async fn begin_to_leave(&self) -> Answer<Leaving<'_>> {
        let changing = self.0.changing.lock().await;
        let place = self.place()?;
        if place.control_plane().iter().eq([place.mesh.machine()]) {
            return Err(refusal(
                ErrorReason::Conflict,
                "This is the only control plane node of its network. Add another one before it leaves",
            ));
        }

        let gaining = self.0.gaining_chat.write().await;
        self.0.is_leaving.store(true, Ordering::Relaxed);
        self.0.rights.send_replace(());
        Ok(Leaving {
            network: self,
            _changing: changing,
            _gaining: gaining,
        })
    }

    async fn delete_place(&self) -> Result<()> {
        self.0.routing.forget().await;
        let network = self.clone();
        blocking(move || {
            match fs::remove_dir_all(&network.0.folder) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }

            network.0.left.finish()
        })
        .await
    }

    /// This machine, if it is in a network.
    pub fn machine(&self) -> Option<MachineId> {
        let place = self.place().ok()?;
        Some(place.mesh.machine().clone())
    }

    pub fn right(&self, chat: ChatId) -> Right {
        if self.0.is_leaving.load(Ordering::Relaxed) {
            return Right::Left;
        }

        let right = match self.place() {
            Ok(place) => place.rights.right(chat),
            Err(_) => Right::Free,
        };
        match right {
            Right::Owned { .. } => right,
            _ if self.0.left.contains(chat) => Right::Left,
            _ => right,
        }
    }

    /// See [`Rights::may_start_until`].
    pub fn may_start_until(&self, chat: ChatId) -> Option<Instant> {
        self.place().ok()?.rights.may_start_until(chat)
    }

    /// Wakes each time [`Network::right`] may have changed, and at least each
    /// time the control plane answered.
    pub fn follow_rights(&self) -> watch::Receiver<()> {
        self.0.rights.subscribe()
    }

    /// Refuses a chat that this machine may not run, or only with limits, which
    /// this version cannot set.
    pub fn may_run(
        &self,
        group: Option<GroupId>,
        route: Option<RouteId>,
        agent: Option<&AgentChoice>,
    ) -> Answer<()> {
        self.may_host_here(group)?;
        self.may_take_route(group, route, agent)
    }

    /// Refuses a route that a chat of this group may not have.
    pub fn may_take_route(
        &self,
        group: Option<GroupId>,
        route: Option<RouteId>,
        agent: Option<&AgentChoice>,
    ) -> Answer<()> {
        let Ok(place) = self.place() else {
            return match route {
                Some(_) => Err(no_groups_yet()),
                None => Ok(()),
            };
        };
        let steps = place.rules().route_steps(group, route, agent);
        steps.map_err(not_allowed)?;
        Ok(())
    }

    /// Refuses a group whose chats this machine may not have.
    pub fn may_host_here(&self, group: Option<GroupId>) -> Answer<()> {
        match self.place() {
            Ok(place) => {
                let may_host = place.rules().may_host(group, place.mesh.machine());
                may_host.map_err(not_allowed)
            }
            Err(_) if group.is_none() => Ok(()),
            Err(_) => Err(no_groups_yet()),
        }
    }

    /// Refuses a group that no machine may run chats of, so that none of them can go on.
    pub fn may_go_on(&self, group: Option<GroupId>) -> Answer<()> {
        let Ok(place) = self.place() else {
            return Ok(());
        };
        let hosts = place.rules().hosts(group, None, Move::ByPerson);
        if !hosts.map_err(not_allowed)?.is_empty() {
            return Ok(());
        }

        let told = place.told.borrow();
        let id = SettingId::Group(group);
        let settings = told.settings.iter().find(|(setting, _)| *setting == id);
        let name = settings.and_then(|(_, value)| Some(value.read::<Group>().ok()?.name));
        let name = name.unwrap_or_else(|| "this group".to_owned());
        Err(refusal(
            ErrorReason::NotAllowed,
            format!(
                "No machine may run the chats of {name}. Tick one under \"Can run on\" in the settings of {name}"
            ),
        ))
    }

    /// A machine without a network treats its chats as the No Group of a new one.
    fn policies(&self) -> Answer<Rules> {
        if let Ok(place) = self.place() {
            return Ok(place.rules());
        }

        let group = json(&no_group(BTreeSet::new()))?;
        Ok(rules([(&SettingId::Group(None), &group)]))
    }

    /// The policy that the chat's agents run with on this machine. `None` is no sandbox. A
    /// policy that was chosen together with another machine holds only there.
    pub fn policy(&self, chat: ChatId, state: &ChatState) -> Answer<Option<ChatPolicy>> {
        let recorded = self.recorded(chat, state)?;
        let place = recorded.as_ref().map_or(&state.place, |it| &it.place);
        let is_for_here = place.machine.is_none() || place.machine == self.machine();
        let chosen = place.policy.filter(|_| is_for_here);
        let chosen = self.policy_in_place(recorded.as_ref(), state, chosen)?;
        let rules = self.policies()?;
        let policy = rules.policy(state.group, &state.folder, chosen, &state.limits);
        policy.map_err(not_allowed)
    }

    /// The policy that comes with Runtime, with the chat's own limits.
    pub fn isolated_policy(&self, state: &ChatState) -> Answer<Option<ChatPolicy>> {
        let rules = self.policies()?;
        let isolated = Some(GroupPolicy::Isolated);
        let policy = rules.policy(state.group, &state.folder, isolated, &state.limits);
        policy.map_err(not_allowed)
    }

    /// Whether a person may give a chat these limits.
    pub fn may_choose(
        &self,
        group: Option<GroupId>,
        folder: &ChatFolder,
        policy: Option<GroupPolicy>,
        limits: &LimitChoices,
    ) -> Answer<()> {
        if *limits == LimitChoices::default() {
            return Ok(());
        }

        let chosen = self.policies()?.may_choose(group, folder, policy, limits);
        chosen.map_err(not_allowed)
    }

    /// Whether a person here may choose where and under which policy a new chat runs.
    pub fn may_place(&self, group: Option<GroupId>, chosen: &PlaceChoice) -> Answer<()> {
        if *chosen == PlaceChoice::default() {
            return Ok(());
        }

        if let Ok(place) = self.place() {
            let before = PlaceChoice::default();
            let me = place.mesh.machine();
            let allowed = place.rules().may_place(me, group, &before, false, chosen);
            return allowed.map(drop).map_err(not_allowed);
        }

        match &chosen.machine {
            Some(_) => Err(no_machines_yet()),
            None => Ok(()),
        }
    }

    fn place(&self) -> Answer<Arc<Place>> {
        let running = self.0.running.borrow();
        let place = running.as_ref().map(|running| running.place.clone());
        place.ok_or_else(|| {
            refusal(
                ErrorReason::Unavailable,
                "This machine is in no network. Create one or join one first",
            )
        })
    }

    fn refuse_second_network(&self) -> Answer<()> {
        if self.place().is_ok() {
            return Err(refusal(
                ErrorReason::Conflict,
                "This machine is already in a network",
            ));
        }

        Ok(())
    }

    fn file(&self) -> PathBuf {
        self.0.folder.join("place.json")
    }

    fn public_relays(&self) -> Vec<RelayAddress> {
        if self.0.uses_public_relays {
            public_relays()
        } else {
            Vec::new()
        }
    }

    async fn reach(&self, secret: SecretKey) -> Result<Mesh> {
        let settings = runtime_mesh::Settings {
            secret,
            local_discovery: true,
        };
        Ok(Mesh::start(settings).await?)
    }

    /// Takes this machine's place in the network, and saves it. `first` holds
    /// the settings of a new network. `rights` are those it had in its earlier role.
    async fn run(
        &self,
        mesh: Arc<Mesh>,
        rights: Option<Arc<Rights>>,
        saved: Saved,
        first: Option<BTreeMap<SettingId, RawJson>>,
    ) -> Result<()> {
        let mut tasks = JoinSet::new();
        let ledger = match saved.ledger_key {
            Some(key) => {
                let folder = self.0.folder.clone();
                blocking(move || fs::create_dir_all(folder)).await?;
                let (me, key) = (mesh.machine().clone(), LedgerKey::from_bytes(key));
                let path = self.0.folder.join(format!("ledger-{me}.db"));
                Some(match first {
                    Some(settings) => Ledger::create(me, settings, key, &path).await?,
                    None => Ledger::open(me, key, &path).await?,
                })
            }
            None => None,
        };
        let (ledger, delivery) = ledger.unzip();
        if let (Some(ledger), Some(contact)) = (&ledger, &saved.contact) {
            ledger.joined_through(contact.clone());
        }

        let rights = match rights {
            Some(rights) => rights,
            None => {
                let file = format!("rights-{}.json", mesh.machine());
                let rights = Rights::open(
                    self.0.folder.join(file),
                    self.0.rights.clone(),
                    self.0.out_of_reach.clone(),
                );
                Arc::new(rights.await?)
            }
        };
        let place = Arc::new(Place {
            mesh,
            file: self.file(),
            public_relays: self.public_relays(),
            storing_mentions: Mutex::default(),
            told: watch::Sender::new(saved.told.clone()),
            followed: StdMutex::default(),
            settings: self.0.settings.clone(),
            gone: self.0.gone.clone(),
            taking_in: Semaphore::new(1),
            waiting_to_refuse: StdMutex::default(),
            rights,
            copies: self.0.copies.clone(),
            routing: self.0.routing.clone(),
            updates: self.0.updates.clone(),
            orders: Orders::default(),
            servers: self.0.servers.clone(),
            news: self.0.news.clone(),
            saved,
            ledger,
            tools: Tools::new(self.0.mcp.clone()),
            git_activity: OnceCell::new(),
            git_logins: StdMutex::default(),
            git_choices: StdMutex::default(),
            unused_tokens: StdMutex::default(),
            bao_tokens: StdMutex::default(),
        });
        place.save().await?;
        self.0.routing.keep().await;
        self.0.routing.set_joined(place.saved.joined_at);
        place.take_in(place.known()?).await?;
        if let Some(delivery) = delivery {
            tasks.spawn(deliver(place.clone(), delivery));
        }

        if place.ledger.is_some() {
            tasks.spawn(place.clone().keep_connected());
            tasks.spawn(place.clone().keep_tools());
            tasks.spawn(place.clone().keep_arbiters_told());
            tasks.spawn(place.clone().keep_updates_in_order());
        }

        tasks.spawn(place.clone().serve());
        tasks.spawn(place.clone().keep_told());
        tasks.spawn(place.clone().keep_watching_links());
        tasks.spawn(place.clone().keep_renewing());
        tasks.spawn(place.clone().keep_reporting());
        self.0.running.send_replace(Some(Running {
            place,
            _tasks: tasks,
        }));
        self.0.settings.send_replace(());
        self.0.rights.send_replace(());
        Ok(())
    }
}

/// A machine that is about to leave its network. It stays in it if this is
/// dropped.
pub struct Leaving<'a> {
    network: &'a Network,
    _changing: MutexGuard<'a, ()>,
    _gaining: RwLockWriteGuard<'a, ()>,
}

impl Leaving<'_> {
    /// Leaves once every agent has stopped. `chats` are all that this machine
    /// has.
    pub async fn leave(self, chats: Vec<ChatId>) -> Result<()> {
        let network = self.network.clone();
        blocking(move || network.0.left.begin(chats)).await?;
        let place = self.network.place();
        if let Ok(place) = &place {
            let _last = place.taking_in.acquire().await?;
            place.taking_in.close();
        }

        self.network.0.running.send_replace(None);
        self.network.0.gone.send_replace(Gone::new());
        self.network.0.settings.send_replace(());
        self.network.delete_place().await
    }
}

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.network.0.is_leaving.store(false, Ordering::Relaxed);
        self.network.0.rights.send_replace(());
    }
}

impl Place {
    fn rules(&self) -> Rules {
        let told = self.told.borrow();
        rules(told.settings.iter().map(|(id, value)| (id, value)))
    }

    /// Those whose chats this machine may have.
    fn open_groups(&self) -> BTreeSet<Option<GroupId>> {
        let (rules, me) = (self.rules(), self.mesh.machine());
        let mut groups = self.groups();
        groups.retain(|group| rules.may_host(*group, me).is_ok());
        groups
    }

    fn groups(&self) -> BTreeSet<Option<GroupId>> {
        let told = self.told.borrow();
        let groups = told.settings.iter().filter_map(|(id, _)| match id {
            SettingId::Group(group) => Some(*group),
            _ => None,
        });
        groups.collect()
    }

    fn control_plane(&self) -> Vec<MachineId> {
        self.machines_with(Role::ControlPlane)
    }

    fn machines_with(&self, role: Role) -> Vec<MachineId> {
        let machines = self.machines().into_iter();
        let with_role = machines.filter(|(_, it)| *it == role);
        with_role.map(|(machine, _)| machine).collect()
    }

    fn machines(&self) -> Vec<(MachineId, Role)> {
        let told = self.told.borrow();
        let machines = told.settings.iter().filter_map(|(id, value)| match id {
            SettingId::Machine(id) => {
                let machine: Machine = value.read().ok()?;
                Some((id.clone(), machine.role))
            }
            _ => None,
        });
        machines.collect()
    }

    /// The newest settings this machine has.
    fn known(&self) -> Result<Told, LedgerError> {
        match &self.ledger {
            Some(ledger) => {
                let facts = ledger.facts()?;
                Ok(Told::of(&facts))
            }
            None => Ok(self.told.borrow().clone()),
        }
    }

    /// Follows these settings from now on, unless it already has newer ones.
    async fn take_in(&self, newer: Told) -> Result<()> {
        let _taking_in = self.taking_in.acquire().await?;
        let is_new = self.told.send_if_modified(|told| {
            let tells_more = self.ledger.is_none() || newer.settings != told.settings;
            let is_new = newer.at >= told.at && !newer.settings.is_empty() && tells_more;
            if is_new {
                *told = newer;
            }

            is_new
        });
        if is_new {
            self.settings.send_replace(());
        }

        self.connect();
        if is_new && self.ledger.is_none() {
            self.save().await?;
        }

        Ok(())
    }

    async fn save(&self) -> Result<()> {
        let saved = Saved {
            told: self.told.borrow().clone(),
            ..self.saved.clone()
        };
        let file = self.file.clone();
        blocking(move || write_private(&file, &serde_json::to_vec(&saved)?)).await
    }

    /// Adds a machine that a person confirmed on both sides. Starts again if another
    /// change to No Group comes first.
    async fn let_in(&self, machine: MachineId, name: String, role: Role) -> Answer<()> {
        let settings = Machine {
            name,
            role,
            can_change_settings: role == Role::ControlPlane,
            vnc: false,
        };
        let added = (SettingId::Machine(machine.clone()), Some(json(&settings)?));
        let me = self.mesh.machine();
        let id = SettingId::Group(None);
        let mut news = self.ledger()?.changes();
        let settings_arrived = async {
            while !self.facts()?.settings.contains_key(&id) {
                if !news.next().await {
                    return Err(out_of_contact());
                }
            }

            Ok(())
        };
        let arrived = timeout(NEW_NODE_HAS_SETTINGS_WITHIN, settings_arrived).await;
        arrived.map_err(|_| out_of_contact())??;
        loop {
            let mut changes = vec![added.clone()];
            let mut based_on = Vec::new();
            if matches!(role, Role::ControlPlane | Role::Worker) {
                let unreadable = || internal("No Group could not be read");
                let facts = self.facts()?;
                let before = facts.settings.get(&id).ok_or_else(unreadable)?;
                let mut group: Group = before.read().map_err(|_| unreadable())?;
                group.machines.insert(machine.clone());
                changes.push((id.clone(), Some(json(&group)?)));
                based_on.push((id.clone(), Some(before.clone())));
            }

            let changed = self
                .change_settings(me, changes, &based_on, Some(&machine))
                .await;
            match changed {
                Err(error) if error.reason == ErrorReason::Changed => {}
                changed => return changed.map(drop),
            }
        }
    }

    /// Changes settings for `caller`, the machine that asks. Only `confirmed`
    /// may be new, and only control plane nodes and workers can change places.
    async fn change_settings(
        &self,
        caller: &MachineId,
        mut changes: SettingChanges,
        based_on: &[(SettingId, Option<RawJson>)],
        confirmed: Option<&MachineId>,
    ) -> Answer<Told> {
        let ledger = self.ledger()?;
        let with_names = [git::setting_id(), git::names_id(), bao::setting_id()];
        let names_tools = changes.iter().any(|(id, _)| with_names.contains(id));
        let allowed = |before: &Facts, after: &Facts| -> Result<(), Box<dyn Error + Send + Sync>> {
            let [rules_before, rules_after] = [before, after].map(|facts| rules(&facts.settings));
            rules_before.may_save(caller, &rules_after)?;
            let runs_chats = |role| matches!(role, Some(Role::ControlPlane | Role::Worker));
            let has_new_role = after.machines().any(|(machine, _)| {
                let (was, is) = (role_in(before, machine), role_in(after, machine));
                let may_change = runs_chats(was) && runs_chats(is);
                Some(machine) != confirmed && was != is && !may_change
            });
            if has_new_role {
                return Err(
                    "Only a control plane node or a worker can get the other of these two roles. For any other role, remove the machine and invite it again"
                        .into(),
                );
            }

            if !git::keep_their_servers(before, after) || !bao::keep_their_servers(before, after) {
                return Err(
                    "A tool keeps the address that its token is for. Remove the tool and add another one"
                        .into(),
                );
            }

            match bao::name_taken_twice(after).filter(|_| names_tools) {
                Some(taken) => Err(taken.into()),
                None => Ok(()),
            }
        };
        let mut named = changes.iter().chain(based_on).map(|(id, _)| id);
        if named
            .clone()
            .any(|id| matches!(id, SettingId::Instructions(_)))
        {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "The instructions for agents are changed on the server they come from",
            ));
        }

        if named.clone().any(|id| accounts::router_of(id).is_some()) {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "Mycelium Runtime keeps the list of a router's accounts itself",
            ));
        }

        if named.any(|id| matches!(id, SettingId::Models(_))) {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "Mycelium Runtime reads the list of models itself. Ask it to read the list again",
            ));
        }

        for (id, value) in &changes {
            match (id, value) {
                (SettingId::Named(name), Some(value)) if name == RELAYS => check_relays(value)?,
                (id, Some(value)) if *id == git::setting_id() => git::check(value)?,
                (id, Some(value)) if *id == git::names_id() => git::check_names(value)?,
                (id, Some(value)) if *id == bao::setting_id() => bao::check(value)?,
                (id, Some(value)) if *id == Notifications::setting_id() => {
                    check_readable::<Notifications>("The notification settings", value)?;
                }
                (id, Some(value)) if *id == Updates::setting_id() => {
                    check_readable::<Updates>("The settings for updates", value)?;
                }
                (SettingId::Harness(harness), Some(value)) => {
                    check_harness_settings(harness.as_ref(), value)?;
                }
                (SettingId::Account(account), Some(value)) => {
                    self.check_spending_limit(*account, value)?;
                }
                _ => {}
            }
        }

        self.check_new_roles(&changes).await?;
        let gone_too = changes.iter().filter_map(|change| match change {
            (SettingId::Account(account), None) => Some((SettingId::Models(*account), None)),
            (SettingId::McpServer(server), None) => Some((SettingId::Instructions(*server), None)),
            _ => None,
        });
        let gone_too: Vec<_> = gone_too.collect();
        changes.extend(gone_too);
        let mut attempts = 0;
        let (changes, git_tools, bao_tools) = loop {
            let mut next = changes.clone();
            let mut seen = based_on.to_vec();
            let facts = self.facts()?;
            let mut has_added = accounts::remove_with_routers(&facts, &mut next, &mut seen);
            has_added |= git::remove_with_groups(&facts, &mut next, &mut seen);
            has_added |= bao::remove_with_groups(&facts, &mut next, &mut seen);
            let changed = ledger.change_settings(&next, &seen, &allowed).await;
            let came_second = matches!(changed, Err(LedgerError::Refused(Refusal::SettingChanged)));
            if came_second && has_added && attempts < CHANGE_AGAIN {
                attempts += 1;
                continue;
            }

            changed.map_err(not_changed)?;
            break (next, git::tools_in(&facts).0, bao::tools_in(&facts).0);
        };
        for change in &changes {
            let secrets = match change {
                (SettingId::Account(account), None) => vec![key_name(*account)],
                (SettingId::McpServer(server), None) => tools::secret_names(*server).to_vec(),
                (id, value) if *id == git::setting_id() => {
                    let left = value.as_ref().and_then(|it| it.read::<GitTools>().ok());
                    let left = left.unwrap_or_default().0;
                    let gone = git_tools.keys().filter(|tool| !left.contains_key(tool));
                    gone.map(|tool| git::token_name(*tool)).collect()
                }
                (id, value) if *id == bao::setting_id() => {
                    let left = value.as_ref().and_then(|it| it.read::<BaoTools>().ok());
                    let left = left.unwrap_or_default().0;
                    let gone = bao_tools.keys().filter(|tool| !left.contains_key(tool));
                    gone.map(|tool| bao::token_name(*tool)).collect()
                }
                _ => Vec::new(),
            };
            for name in secrets {
                let forgotten = ledger.set_secret(&name, None, None);
                forgotten.await.map_err(not_changed)?;
            }
        }

        self.catch_up().await
    }

    /// Without known prices nothing would ever reach a limit.
    fn check_spending_limit(&self, account: AccountId, value: &RawJson) -> Answer<()> {
        let refused = |why: &str| Err(refusal(ErrorReason::InvalidRequest, why));
        let limit_of = |value: &RawJson| value.read::<Account>().ok()?.monthly_limit;
        let Some(limit) = limit_of(value) else {
            return Ok(());
        };
        if limit == 0 {
            return refused("Enter a spending limit of more than 0 dollars");
        }

        let facts = self.facts()?;
        let before = facts.settings.get(&SettingId::Account(account));
        if before.and_then(limit_of).is_some() || self.routing.has_prices(account) {
            return Ok(());
        }

        refused(
            "This account cannot have a spending limit, because Mycelium Runtime knows no prices for it",
        )
    }

    /// Follows what the ledger says now, and returns it.
    async fn catch_up(&self) -> Answer<Told> {
        let known = self.known().map_err(|error| failed(&error.into()))?;
        let taken_in = self.take_in(known.clone()).await;
        taken_in.map_err(|error| failed(&error))?;
        Ok(known)
    }

    async fn keep_models(&self, account: AccountId, list: &ModelList) -> Answer<()> {
        let ledger = self.ledger()?;
        let id = SettingId::Models(account);
        let facts = self.facts()?;
        let kept = facts.settings.get(&id);
        let kept = kept.and_then(|kept| kept.read::<ModelList>().ok());
        if kept.is_some_and(|kept| kept.models == list.models) {
            return Ok(());
        }

        let change = [(id, Some(json(list)?))];
        let allowed = |before: &Facts, _: &Facts| {
            let is_saved = before.settings.contains_key(&SettingId::Account(account));
            match is_saved || account == AccountId::OPENCODE_FREE {
                true => Ok(()),
                false => Err("This account does not exist any more".into()),
            }
        };
        let changed = ledger.change_settings(&change, &[], allowed).await;
        changed.map_err(not_changed)?;
        self.catch_up().await.map(drop)
    }

    /// Changes a secret for `caller`, the machine that asks.
    async fn set_secret(&self, caller: &MachineId, change: SecretChange) -> Answer<()> {
        let ledger = self.ledger()?;
        let facts = self.facts()?;
        rules(&facts.settings)
            .may_change_settings(caller)
            .map_err(not_allowed)?;
        let (account, key) = match change {
            SecretChange::Account { account, key } => (account, key),
            SecretChange::McpServer { server, secrets } => {
                return self.set_mcp_secrets(server, secrets).await;
            }
            SecretChange::McpClient { server, secret } => {
                let change = |entered: &mut McpSecrets| entered.client_secret = secret;
                return self.change_mcp_secrets(server, false, change).await;
            }
            SecretChange::McpToken { server, token } => {
                let change = |entered: &mut McpSecrets| entered.token = token;
                return self.change_mcp_secrets(server, true, change).await;
            }
            SecretChange::GitTool { tool, token } => {
                return self.set_git_token(tool, token).await;
            }
            SecretChange::BaoTool { tool, token } => {
                return self.set_bao_token(tool, token).await;
            }
        };
        let provider = match key {
            Some(key) => Some(json(&Provider {
                address: api_account(&facts, account)?.address,
                key: key.expose().to_owned(),
            })?),
            None => None,
        };
        let name = key_name(account);
        let set = ledger.set_secret(&name, None, provider.as_ref().map(RawJson::as_str));
        set.await.map_err(not_changed)
    }

    fn ledger(&self) -> Answer<&Ledger> {
        self.ledger.as_ref().ok_or_else(|| {
            refusal(
                ErrorReason::Unavailable,
                "This machine is not a control plane node",
            )
        })
    }

    /// Whether this node leads the ledger, as far as it knows.
    fn leads(&self) -> bool {
        let leader = self.ledger.as_ref().and_then(Ledger::leader);
        leader.as_ref() == Some(self.mesh.machine())
    }

    fn facts(&self) -> Answer<Arc<Facts>> {
        self.ledger()?.facts().map_err(not_changed)
    }

    /// Asks one control plane node after another, until one can answer.
    async fn ask_control_plane<A: DeserializeOwned>(
        &self,
        name: &str,
        question: &impl Serialize,
    ) -> Answer<A> {
        let mut result = Err(out_of_contact());
        let began = Instant::now();
        for node in self.control_plane() {
            let answer = ask(&self.mesh, &node, name, question).await;
            let may_ask_another = began.elapsed() < ASK_NO_OTHER_AFTER;
            match answer {
                Some(Err(error)) if may_ask_another && is_worth_asking_another(&error) => {
                    result = Err(error);
                }
                Some(answer) => return answer,
                None => {}
            }
        }

        result
    }

    /// Changes a chat for `caller`, the machine that asks.
    async fn change_chat(
        &self,
        caller: &MachineId,
        chat: ChatId,
        change: ChatChange,
    ) -> Answer<ChatChanged> {
        let Some(ledger) = &self.ledger else {
            return Err(refusal(
                ErrorReason::Unavailable,
                "This machine is not a control plane node",
            ));
        };
        let owned = |facts: &Facts| facts.chats.get(&chat).cloned();
        let changed = match change {
            ChatChange::Create {
                group,
                has_folder,
                place,
            } => {
                let allowed = |facts: &Facts| {
                    may_host(facts, group, caller)?;
                    let rules = rules(&facts.settings);
                    let before = PlaceChoice::default();
                    Ok(rules.may_place(caller, group, &before, false, &place)?)
                };
                let new = NewChat {
                    group,
                    has_folder,
                    place: place.clone(),
                };
                ledger.create_chat(chat, &new, caller, allowed).await
            }
            ChatChange::SetPlace { place } => {
                let allowed = |facts: &Facts| match owned(facts) {
                    Some(known) => {
                        let rules = rules(&facts.settings);
                        rules.may_open_chat(known.group, &known.owner, caller)?;
                        let is_protected = known.is_place_protected;
                        let before = &known.place;
                        Ok(rules.may_place(caller, known.group, before, is_protected, &place)?)
                    }
                    None => Ok(false),
                };
                let set = ledger.set_place(chat, &place, allowed).await;
                let owner = self
                    .facts()?
                    .chats
                    .get(&chat)
                    .map(|chat| chat.owner.clone());
                if let Some(owner) = owner.filter(|owner| set.is_ok() && owner != caller) {
                    self.tell_new_owner(&owner).await;
                }

                set
            }
            ChatChange::Move { term, to } => {
                let allowed = |facts: &Facts| match owned(facts) {
                    Some(known) if known.owner == *caller && to == *caller => Ok(NewOwner {
                        keeps_answers: keeps_answers(facts, &known),
                        clears_machine: false,
                    }),
                    Some(known) if known.owner == *caller => may_go_to(facts, &known, &to),
                    _ => Err("Only the machine that runs a chat can move it".into()),
                };
                let moved = ledger.move_chat(chat, term, &to, allowed).await;
                if moved.is_ok() && to != *caller {
                    self.tell_new_owner(&to).await;
                }

                moved
            }
            ChatChange::Share { with } => {
                let allowed = |facts: &Facts| match owned(facts) {
                    Some(known) if known.owner == *caller => may_host(facts, known.group, &with),
                    _ => Err("Only the machine that runs a chat can copy it".into()),
                };
                ledger.add_holder(chat, &with, allowed).await
            }
            ChatChange::Delete => {
                let allowed = |facts: &Facts| match owned(facts) {
                    Some(known) => {
                        let rules = rules(&facts.settings);
                        Ok(rules.may_open_chat(known.group, &known.owner, caller)?)
                    }
                    None => Ok(()),
                };
                ledger.delete_chat(chat, allowed).await
            }
            ChatChange::ConfirmDeleted => ledger.confirm_deleted(chat, caller).await,
        };
        match changed {
            Ok(()) => Ok(ChatChanged::Done),
            Err(LedgerError::Refused(Refusal::ChatDeleted)) => Ok(ChatChanged::IsDeleted),
            Err(LedgerError::Refused(Refusal::ChatOwnedBy(_))) => Ok(ChatChanged::IsElsewhere),
            Err(LedgerError::Refused(Refusal::UnknownChat)) => Err(refusal(
                ErrorReason::ChatNotFound,
                "The network has no such chat",
            )),
            Err(error) => Err(not_changed(error)),
        }
    }

    /// Has a machine look at once for chats that it was given. It would find
    /// them by itself a few seconds later.
    async fn tell_new_owner(&self, machine: &MachineId) {
        if machine == self.mesh.machine() {
            let _ = self.renew_right().await;
        } else {
            let told = ask::<_, ()>(&self.mesh, machine, LOOK_FOR_CHATS, &());
            let _ = timeout(ASK_AGAIN, told).await;
        }
    }

    /// Leaves out what a machine may not have.
    async fn tell_news(&self, news: &NewsOfChats) {
        let online = self.mesh.links().borrow().clone();
        let told = online.into_keys().map(|machine| async move {
            let rules = self.rules();
            let mut news = news.clone();
            news.retain(|chat, _| {
                let group = self.rights.owned_chat(*chat).and_then(|it| it.kind);
                group.is_some_and(|it| rules.may_open(it.group, &machine).is_ok())
            });
            let asked = ask::<_, ()>(&self.mesh, &machine, NEWS, &news);
            timeout(HEAR_NEWS_WITHIN, asked).await
        });
        join_all(told).await;
    }

    fn name_of(&self, machine: &MachineId) -> String {
        let settings = self.settings_of(machine);
        settings.map_or_else(|| machine.to_string(), |machine| machine.name)
    }

    fn settings_of(&self, machine: &MachineId) -> Option<Machine> {
        let told = self.told.borrow();
        let id = SettingId::Machine(machine.clone());
        let settings = told.settings.iter().find(|(setting, _)| *setting == id);
        settings.and_then(|(_, value)| value.read::<Machine>().ok())
    }

    /// The owner of a chat that `asker` may open.
    fn owner(&self, asker: &MachineId, chat: ChatId) -> Answer<MachineId> {
        let ledger = self.ledger.as_ref().ok_or_else(out_of_contact)?;
        let facts = ledger.facts().map_err(|error| failed(&error.into()))?;
        let known = facts.chats.get(&chat).ok_or_else(|| {
            refusal(
                ErrorReason::ChatNotFound,
                "This chat does not exist, or was deleted",
            )
        })?;
        let rules = rules(&facts.settings);
        let allowed = rules.may_open_chat(known.group, &known.owner, asker);
        allowed.map_err(not_allowed)?;
        Ok(known.owner.clone())
    }

    async fn pass_on_to(&self, owner: &MachineId, chat: ChatId, change: &Change) -> Answer<()> {
        if owner == self.mesh.machine() {
            return Err(on_its_way());
        }

        let question = (chat, change);
        let asked = ask::<_, Answer<()>>(&self.mesh, owner, PASS_ON, &question);
        let answer = timeout(PASSED_ON_WITHIN, asked).await;
        answer.ok().flatten().unwrap_or_else(|| {
            let name = self.name_of(owner);
            Err(refusal(
                ErrorReason::Unavailable,
                format!("{name} runs this chat and cannot be reached. Try again when it is online"),
            ))
        })
    }

    /// Whether the ledger here got there in time.
    async fn catch_up_with(&self, seen: u64, within: Duration) -> bool {
        match &self.ledger {
            Some(ledger) => timeout(within, ledger.has_reached(seen)).await.is_ok(),
            None => false,
        }
    }

    /// Asks the second question if the machine does not know the first one.
    async fn ask_since<A: DeserializeOwned>(
        &self,
        [question, older]: [&str; 2],
        node: &MachineId,
        chat: ChatId,
        seen: u64,
    ) -> Option<A> {
        let answer = ask(&self.mesh, node, question, &(chat, seen)).await;
        if answer.is_some() {
            return answer;
        }

        ask(&self.mesh, node, older, &chat).await
    }

    /// `seen` is a state of the ledger that this machine knows of. The chat can be newer than
    /// that, so a control plane node that does not know it counts only if no other one does. A
    /// node whose own ledger is behind goes by it only if no other one answers soon.
    async fn find_owner(&self, chat: ChatId, seen: u64) -> Answer<MachineId> {
        let mut otherwise = None;
        if self.takes_part() {
            let is_up_to_date = self.catch_up_with(seen, OWN_LEDGER_WITHIN).await;
            let known = self.owner(self.mesh.machine(), chat);
            let is_settled = !is_unknown(&known) || self.facts()?.deleted_chats.contains_key(&chat);
            if is_up_to_date && is_settled {
                return known;
            }

            otherwise = Some(known);
        }

        let asked = self.other_nodes().into_iter().map(|node| async move {
            let names = [OWNER_SINCE, OWNER];
            self.ask_since(names, &node, chat, seen).await
        });
        let asked: FuturesUnordered<_> = asked.collect();
        let mut answers = asked.filter_map(ready);
        loop {
            let next = answers.next();
            let answer = match otherwise {
                Some(_) => timeout(OTHERS_KNOW_WITHIN, next).await.ok().flatten(),
                None => next.await,
            };
            match answer {
                Some(answer)
                    if is_unknown(&answer) && otherwise.as_ref().is_none_or(is_unknown) =>
                {
                    otherwise = Some(answer);
                }
                Some(answer) => return answer,
                None => return otherwise.unwrap_or_else(|| Err(out_of_contact())),
            }
        }
    }

    /// The deleted chats that `holder` may still have a copy of.
    fn deleted_chats(&self, holder: &MachineId) -> Vec<ChatId> {
        let facts = self.ledger.as_ref().and_then(|ledger| ledger.facts().ok());
        let Some(facts) = facts else {
            return Vec::new();
        };
        let deleted = facts.deleted_chats.iter();
        deleted
            .filter(|(_, holders)| holders.contains(holder))
            .map(|(chat, _)| *chat)
            .collect()
    }

    async fn serve(self: Arc<Self>) {
        let mut answers = JoinSet::new();
        loop {
            tokio::select! {
                incoming = self.mesh.accept() => {
                    answers.spawn(self.clone().answer(incoming));
                }
                Some(_) = answers.join_next() => {}
            }
        }
    }

    async fn answer(self: Arc<Self>, incoming: Incoming) {
        let Incoming {
            from,
            name,
            mut stream,
        } = incoming;
        let Ok(question) = stream.question().await else {
            return;
        };
        let answer = match name.as_str() {
            voter::STREAM => match &self.ledger {
                Some(ledger) => ledger.answer(&from, &question).await.ok(),
                None => None,
            },
            WELCOME => encode(&self.welcome(&from)),
            LET_GO => encode(&self.let_go(&from)),
            SETTINGS => match serde_json::from_slice(&question) {
                Ok(seen) => encode(&self.newer_settings(&from, seen).await),
                Err(_) => None,
            },
            CHANGE_SETTINGS | CHANGE_SETTINGS_BASED_ON => {
                let asked = if name == CHANGE_SETTINGS {
                    let changes = serde_json::from_slice(&question);
                    changes.map(|changes| (changes, SettingChanges::new()))
                } else {
                    serde_json::from_slice(&question)
                };
                match asked {
                    Ok((changes, based_on)) => {
                        let changed = self.change_settings(&from, changes, &based_on, None).await;
                        encode(&changed.map(|told| told.for_machine(&from)))
                    }
                    Err(_) => None,
                }
            }
            SET_SECRET => match serde_json::from_slice(&question) {
                Ok(change) => encode(&self.set_secret(&from, change).await),
                Err(_) => None,
            },
            TOOLS => {
                if let Ok(open) = serde_json::from_slice(&question) {
                    let Stream { send, recv } = stream;
                    let _ = self.serve_tools(&from, open, recv, send).await;
                }

                return;
            }
            LOCK_LOGIN => {
                if let Ok(server) = serde_json::from_slice(&question) {
                    self.lend_login(&from, server, stream).await;
                }

                return;
            }
            DESKTOP => {
                if let Ok(OpenDesktop(chat, is_server, phone)) = serde_json::from_slice(&question) {
                    let by = asks_from(from.clone(), is_server, phone);
                    let copy = Arriving::Desktop(chat, by, stream);
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            CHANNEL => {
                if let Ok(question) = serde_json::from_slice(&question) {
                    let _ = self.accept_channel(from, question, stream).await;
                }

                return;
            }
            PERSON_CHANNEL => {
                if let Ok(server) = serde_json::from_slice(&question) {
                    let _ = self.accept_person_channel(from, server, stream).await;
                }

                return;
            }
            LIST_MCP_SERVERS => encode(&self.mcp_servers()),
            FIND_ADDRESSES => match serde_json::from_slice::<Vec<Secret>>(&question) {
                Ok(addresses) => encode(&self.find_addresses(&addresses)),
                Err(_) => None,
            },
            git::GIT => {
                if let Ok(request) = serde_json::from_slice(&question) {
                    let copy = Arriving::Git(request, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            GIT_REFUSED => match serde_json::from_slice(&question) {
                Ok(refused) => encode(&self.keep_refused_git(&from, &refused).await),
                Err(_) => None,
            },
            CHOOSE_GIT_TOOL => {
                if let Ok(choice) = serde_json::from_slice(&question) {
                    let copy = Arriving::GitChoice(choice, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            GIT_REQUEST | CHOSEN_GIT_REQUEST => {
                if let Ok(request) = serde_json::from_slice(&question) {
                    let copy = Arriving::GitRequest(request, ModelStream(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            bao::BAO => {
                if let Ok(request) = serde_json::from_slice(&question) {
                    let copy = Arriving::Bao(request, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            BAO_REFUSED => match serde_json::from_slice(&question) {
                Ok(refused) => encode(&self.keep_refused_bao(&from, &refused).await),
                Err(_) => None,
            },
            CHOOSE_BAO_TOOL => {
                if let Ok(choice) = serde_json::from_slice(&question) {
                    let copy = Arriving::BaoChoice(choice, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            BAO_REQUEST => {
                if let Ok(request) = serde_json::from_slice(&question) {
                    let copy = Arriving::BaoRequest(request, ModelStream(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            MCP => match serde_json::from_slice(&question) {
                Ok(request) => encode(&self.mcp(&from, request).await),
                Err(_) => None,
            },
            MODEL_REQUEST => {
                if let Ok(request) = serde_json::from_slice(&question) {
                    let copy = Arriving::ModelRequest(request, ModelStream(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            SIGN_IN => {
                if let Ok(login) = serde_json::from_slice(&question) {
                    let copy = Arriving::SignIn(login, stream);
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            KEEP_MODELS => match serde_json::from_slice::<(_, ModelList)>(&question) {
                Ok((account, list)) => encode(&self.keep_models(account, &list).await),
                Err(_) => None,
            },
            STORE => match serde_json::from_slice::<(AppId, _)>(&question) {
                Ok((app, command)) => {
                    let attempt = Attempt::of(&question);
                    encode(&self.answer_store(&from, &app, command, attempt).await)
                }
                Err(_) => None,
            },
            STORE_NEWS => match serde_json::from_slice(&question) {
                Ok(question) => encode(&self.store_news(&from, question).await),
                Err(_) => None,
            },
            START_FOR_MENTION => {
                if !self.control_plane().contains(&from) {
                    return;
                }

                if let Ok(start) = serde_json::from_slice(&question) {
                    let copy = Arriving::Mention(start, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            READ_IDENTITY => encode(&self.identity()),
            READ_INPUTS => match serde_json::from_slice(&question) {
                Ok(question) => encode(&self.read_inputs(&from, &question)),
                Err(_) => None,
            },
            READ_MODELS => {
                if let Ok(account) = serde_json::from_slice(&question) {
                    let copy = Arriving::ReadModels(account, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            BACKUP => {
                if let Ok(asked) = serde_json::from_slice(&question) {
                    let copy = Arriving::Backup(asked, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            NOTICE => {
                if let Ok(asked) = serde_json::from_slice(&question) {
                    let copy = Arriving::Notice(asked, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            VIEWER => {
                let copy = Arriving::Phone(stream);
                let _ = self.copies.send(CopyArriving { from, copy }).await;
                return;
            }
            SIGN_OUT => {
                if let Ok(login) = serde_json::from_slice(&question) {
                    let copy = Arriving::SignOut(login, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            CHECK_LOGIN => {
                if let Ok(login) = serde_json::from_slice(&question) {
                    let copy = Arriving::CheckLogin(login, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            RENEW => match (&self.ledger, serde_json::from_slice(&question)) {
                (Some(ledger), Ok(request)) => encode(&ledger.renew(&from, request).await.ok()),
                _ => None,
            },
            COPY_LOG => {
                if let Ok(copy) = serde_json::from_slice(&question) {
                    let copy = Arriving::Log(copy, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            REPORT => {
                let report = serde_json::from_slice(&question).unwrap_or_default();
                self.routing.hear(from.clone(), report, Duration::ZERO);
                encode(&if self.ledger.is_some() {
                    let rules = self.rules();
                    let may_open = |group| rules.may_open(group, &from).is_ok();
                    let own = self.report();
                    self.routing.tell(&from, self.mesh.machine(), own, may_open)
                } else {
                    Vec::new()
                })
            }
            LOOK_FOR_CHATS => {
                if !self.control_plane().contains(&from) {
                    return;
                }

                let _ = self.renew_right().await;
                encode(&())
            }
            PASS_ON => {
                if let Ok((chat, change)) = serde_json::from_slice(&question) {
                    let copy = Arriving::Change(chat, change, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            OWNER | OWNER_SINCE => match chat_since(name == OWNER, &question) {
                Ok((chat, seen)) => {
                    self.catch_up_with(seen, CATCHES_UP_WITHIN).await;
                    encode(&self.owner(&from, chat))
                }
                Err(_) => None,
            },
            HOLDING | HOLDING_SINCE => {
                if let Ok((chat, seen)) = chat_since(name == HOLDING, &question) {
                    let copy = Arriving::Holding(chat, seen, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            FETCH_LOG => {
                if let Ok(fetch) = serde_json::from_slice(&question) {
                    let copy = Arriving::FetchLog(fetch, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            COPY_SESSION => {
                if let Ok(copy) = serde_json::from_slice(&question) {
                    let copy = Arriving::Session(copy, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            FETCH_SESSION => {
                if let Ok(fetch) = serde_json::from_slice(&question) {
                    let copy = Arriving::FetchSession(fetch, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            FETCH_FOLDER => {
                if let Ok(fetch) = serde_json::from_slice(&question) {
                    let stream = FolderStream {
                        stream: Some(stream),
                    };
                    let copy = Arriving::FetchFolder(fetch, stream);
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            FOLDER_SIZE => {
                if let Ok(fetch) = serde_json::from_slice(&question) {
                    let copy = Arriving::FolderSize(fetch, CopyReply(stream));
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            NEWS => match serde_json::from_slice(&question) {
                Ok(news) if !self.viewers().contains(&from) => {
                    self.news.hear(from, news);
                    encode(&())
                }
                _ => None,
            },
            COPY_FOLDER => {
                if let Ok(copy) = serde_json::from_slice(&question) {
                    let stream = FolderStream {
                        stream: Some(stream),
                    };
                    let copy = Arriving::Folder(copy, stream);
                    let _ = self.copies.send(CopyArriving { from, copy }).await;
                }

                return;
            }
            DELETED_CHATS => encode(&self.deleted_chats(&from)),
            UPDATES if self.control_plane().contains(&from) => {
                match serde_json::from_slice(&question) {
                    Ok(order) => encode(&self.updates.follow(order)),
                    Err(_) => None,
                }
            }
            UPDATE_MACHINE => match serde_json::from_slice(&question) {
                Ok(machine) => encode(&self.update_machine(&from, &machine).await),
                Err(_) => None,
            },
            CHANGE_CHAT => match serde_json::from_slice(&question) {
                Ok((chat, change)) => encode(&self.change_chat(&from, chat, change).await),
                Err(_) => None,
            },
            _ => None,
        };
        if let Some(answer) = answer {
            let _ = stream.answer(&answer).await;
        }
    }

    /// What a machine that was let in has to know. Nothing for any other.
    fn welcome(&self, machine: &MachineId) -> Option<Welcome> {
        let facts = self.ledger.as_ref()?.facts().ok()?;
        let settings = facts.settings.get(&SettingId::Machine(machine.clone()))?;
        let role = settings.read::<Machine>().ok()?.role;
        Some(Welcome {
            ledger_key: self.saved.ledger_key.filter(|_| role == Role::ControlPlane),
            told: Told::of(&facts).for_machine(machine),
        })
    }

    /// Waits a while for something newer than `seen`. Nothing for a machine that
    /// is not in the network any more.
    async fn newer_settings(&self, asker: &MachineId, seen: u64) -> Option<Told> {
        self.ledger.as_ref()?;
        let mut told = self.told.subscribe();
        let newer = timeout(ANSWER_SETTINGS_WITHIN, told.wait_for(|told| told.at > seen));
        let newer = newer.await.ok()?.ok()?;
        let is_member = newer
            .settings
            .iter()
            .any(|(id, _)| matches!(id, SettingId::Machine(member) if member == asker));
        is_member.then(|| newer.clone().for_machine(asker))
    }

    /// Gives the mesh the machines that the settings name.
    fn connect(&self) {
        let told = self.told.borrow().clone();
        let named = told.settings.into_iter().filter_map(|(id, _)| match id {
            SettingId::Machine(id) => Some(id),
            _ => None,
        });
        let mut machines: BTreeSet<MachineId> = named.collect();
        if let Some(ledger) = &self.ledger {
            machines.extend(ledger.members());
        }

        machines.remove(self.mesh.machine());
        let uses_public = relays_in(&self.told.borrow().settings).use_public;
        let public_relays = self.public_relays.iter().filter(|_| uses_public);
        let facts = self.ledger.as_ref().and_then(|it| it.facts().ok());
        if let Some(facts) = facts {
            self.mesh.set_removed(runtime_mesh::Removed {
                machines: facts.removed_machines.clone(),
                at: facts.at,
            });
        }

        self.mesh.set_network(runtime_mesh::Network {
            machines,
            called: self.viewers(),
            relays: self.own_relays(),
            public_relays: public_relays.cloned().collect(),
        });
    }

    /// The machines that only show chats, such as phones.
    fn viewers(&self) -> BTreeSet<MachineId> {
        let told = self.told.borrow();
        let machines = told.settings.iter().filter_map(|(id, value)| match id {
            SettingId::Machine(id) => Some((id, value.read::<Machine>().ok()?)),
            _ => None,
        });
        let viewers = machines.filter(|(_, machine)| machine.role == Role::Viewer);
        viewers.map(|(id, _)| id.clone()).collect()
    }

    fn own_relays(&self) -> Vec<RelayAddress> {
        let addresses = relays_in(&self.told.borrow().settings).addresses;
        let relays = addresses.iter().filter_map(|address| address.parse().ok());
        relays.collect()
    }

    /// Follows which machines the ledger exchanges questions with.
    async fn keep_connected(self: Arc<Self>) {
        let mut due = interval(LOOK_FOR_MEMBERS_EVERY);
        let mut connected = BTreeSet::new();
        loop {
            due.tick().await;
            let members = self.ledger.as_ref().map(Ledger::members);
            let members = members.unwrap_or_default();
            if members != connected {
                self.connect();
                connected = members;
            }
        }
    }

    /// Only the leader, so that a node that is behind sends no old relays.
    async fn keep_arbiters_told(self: Arc<Self>) {
        let Some(ledger) = &self.ledger else {
            return;
        };
        let mut due = interval(LOOK_FOR_MEMBERS_EVERY);
        let mut told = None;
        let mut told_at = Instant::now();
        let mut unanswered: u32 = 0;
        loop {
            due.tick().await;
            if ledger.leader().as_ref() != Some(self.mesh.machine()) {
                told = None;
                continue;
            }

            let relays = readable_relays(&self.told.borrow().settings);
            let Some(relays) = relays else {
                continue;
            };
            let next = Some((relays, ledger.voters()));
            let wait = if (1..=QUICK_TELLINGS_AGAIN).contains(&unanswered) {
                TELL_ARBITERS_AGAIN_AFTER
            } else {
                TELL_ARBITERS_EVERY
            };
            if next != told {
                unanswered = 0;
            } else if told_at.elapsed() < wait {
                continue;
            }

            told = next;
            told_at = Instant::now();
            let question = told.as_ref().and_then(|(relays, _)| encode(relays));
            let Some(question) = question else {
                continue;
            };
            let arbiters = self.machines_with(Role::Arbiter).into_iter();
            let asked = arbiters.map(|arbiter| {
                let (mesh, question) = (&self.mesh, &question);
                async move {
                    let name = settings::RELAYS_FOR_ARBITER;
                    let asked = mesh.ask(&arbiter, name, Priority::Normal, question);
                    let answer = timeout(TELL_ARBITER_WITHIN, asked).await;
                    matches!(answer, Ok(Ok(_)))
                }
            });
            let answers = join_all(asked).await;
            unanswered = if answers.into_iter().all(|answered| answered) {
                0
            } else {
                unanswered.saturating_add(1)
            };
        }
    }

    /// Follows the settings, in the ledger or as a control plane node tells them.
    async fn keep_told(self: Arc<Self>) {
        let mut changes = self.ledger.as_ref().map(Ledger::changes);
        loop {
            let newer = match &mut changes {
                Some(changes) => {
                    if !changes.next().await {
                        return;
                    }

                    self.known().map_err(anyhow::Error::from)
                }
                None => Ok(self.ask_for_settings().await),
            };
            let taken_in = async { self.take_in(newer?).await };
            if let Err(error) = taken_in.await {
                eprintln!("The network's settings could not be read or saved: {error:#}");
            }
        }
    }

    /// Renews this machine's right to run its chats. A question that takes long
    /// does not hold up the next one.
    async fn keep_renewing(self: Arc<Self>) {
        let mut due = interval(RENEW_EVERY);
        let mut asking: FuturesUnordered<BoxFuture<Option<(Asked, Renewal)>>> =
            FuturesUnordered::new();
        loop {
            tokio::select! {
                _ = due.tick() => {}
                Some(answer) = asking.next() => {
                    let Some((asked, renewal)) = answer else {
                        due.reset_after(ASK_AGAIN);
                        continue;
                    };
                    if let Err(error) = self.rights.renewed(asked, renewal).await {
                        eprintln!("The right to run chats could not be saved: {error:#}");
                    }

                    continue;
                }
            }

            let (asked, request) = self.rights.ask();
            let place = &self;
            asking.push(Box::pin(async move {
                Some((asked, place.renew(request).await?))
            }));
        }
    }

    /// Remembers since when each machine is gone.
    async fn keep_watching_links(self: Arc<Self>) {
        let mut links = self.mesh.links();
        let mut before = links.borrow_and_update().clone();
        while links.changed().await.is_ok() {
            let connected = links.borrow_and_update().clone();
            self.gone.send_modify(|gone| {
                let lost = before.keys().filter(|it| !connected.contains_key(*it));
                gone.extend(lost.map(|machine| (machine.clone(), now())));
                gone.retain(|machine, _| !connected.contains_key(machine));
            });
            before = connected;
        }
    }

    /// Tells the control plane about this machine's agents and usage, and hears
    /// about those of the others.
    async fn keep_reporting(self: Arc<Self>) {
        let mut own = self.routing.follow_own();
        let mut settings = self.settings.subscribe();
        let mut due = interval(REPORT_EVERY);
        loop {
            tokio::select! {
                _ = due.tick() => {}
                _ = own.changed() => due.reset(),
                _ = settings.changed() => due.reset(),
            }
            own.borrow_and_update();
            settings.borrow_and_update();
            let report = self.report();
            let me = self.mesh.machine();
            let nodes = self.control_plane().into_iter().filter(|node| node != me);
            let asked = nodes.map(|node| {
                let (place, report) = (&self, &report);
                async move { place.report_to(&node, report).await }
            });
            let mut answers: FuturesUnordered<_> = asked.collect();
            while answers.next().await.is_some() {}

            sleep(REPORTS_APART).await;
        }
    }

    fn report(&self) -> Report {
        let settings = self.told.borrow().settings.clone();
        self.routing.report(&settings, self.mesh.machine_links())
    }

    /// Hears in return what a control plane node knows about the others. A worker
    /// could make that up.
    async fn report_to(&self, machine: &MachineId, report: &Report) {
        let asked = ask(&self.mesh, machine, REPORT, report);
        let answer = timeout(ANSWER_REPORT_WITHIN, asked).await;
        let told: Vec<Value> = answer.ok().flatten().unwrap_or_default();
        if self.control_plane().contains(machine) {
            self.routing.hear_all(told, self.mesh.machine());
        }
    }

    /// Renews it now, so that it counts every change made before this call.
    async fn renew_right(&self) -> Answer<()> {
        let (asked, request) = self.rights.ask();
        let renewal = self.renew(request).await.ok_or_else(out_of_contact)?;
        let renewed = self.rights.renewed(asked, renewal).await;
        renewed.map_err(|error| failed(&error))
    }

    /// `None` if nobody could renew it.
    async fn renew(&self, request: RenewalRequest) -> Option<Renewal> {
        if let Some(ledger) = &self.ledger
            && let Ok(renewal) = ledger.renew(self.mesh.machine(), request).await
        {
            return Some(renewal);
        }

        let asked = self.control_plane().into_iter().map(|node| async move {
            let answer = ask::<_, Option<Renewal>>(&self.mesh, &node, RENEW, &request).await;
            answer.flatten()
        });
        let asked: FuturesUnordered<_> = asked.collect();
        let mut renewed = asked.filter_map(ready);
        renewed.next().await
    }

    /// Waits until a control plane node has newer settings than this machine.
    async fn ask_for_settings(&self) -> Told {
        let seen = self.told.borrow().at;
        let asked = self.control_plane().into_iter().map(|node| async move {
            loop {
                let answer: Option<Option<Told>> = ask(&self.mesh, &node, SETTINGS, &seen).await;
                match answer.flatten() {
                    Some(newer) if newer.at > seen => return newer,
                    _ => sleep(ASK_AGAIN).await,
                }
            }
        });
        let mut asked: FuturesUnordered<_> = asked.collect();
        match asked.next().await {
            Some(newer) => newer,
            None => pending().await,
        }
    }
}

impl Told {
    fn of(facts: &Facts) -> Self {
        let settings = facts.settings.iter();
        Self {
            at: facts.at,
            settings: settings
                .map(|(id, value)| (id.clone(), value.clone()))
                .collect(),
        }
    }
}

async fn deliver(place: Arc<Place>, mut delivery: mpsc::UnboundedReceiver<Outgoing>) {
    let mut deliveries = JoinSet::new();
    while let Some(outgoing) = delivery.recv().await {
        while deliveries.try_join_next().is_some() {}

        let place = place.clone();
        deliveries.spawn(async move {
            let Outgoing {
                to,
                question,
                mut reply,
            } = outgoing;
            let answer = tokio::select! {
                answer = place.mesh.ask(&to, voter::STREAM, Priority::High, &question) => answer,
                () = reply.closed() => return,
            };
            if let Ok(answer) = answer {
                let _ = reply.send(answer);
            }
        });
    }
}

fn is_unknown(owner: &Answer<MachineId>) -> bool {
    matches!(owner, Err(error) if error.reason == ErrorReason::ChatNotFound)
}

/// The chat of a question, and the state of the ledger that the asking machine has seen. A
/// machine with an older version does not say that.
fn chat_since(is_older: bool, question: &[u8]) -> serde_json::Result<(ChatId, u64)> {
    if is_older {
        return Ok((serde_json::from_slice(question)?, 0));
    }

    serde_json::from_slice(question)
}

/// `None` if the machine did not answer.
async fn ask<Q: Serialize, A: DeserializeOwned>(
    mesh: &Mesh,
    machine: &MachineId,
    name: &str,
    question: &Q,
) -> Option<A> {
    let question = serde_json::to_vec(question).ok()?;
    let answer = mesh.ask(machine, name, Priority::Normal, &question).await;
    serde_json::from_slice(&answer.ok()?).ok()
}

/// In the form of [`Stream::question`], so that more can follow it.
pub async fn write_message(send: &mut (impl AsyncWrite + Unpin), message: &[u8]) -> Result<()> {
    send.write_u32(message.len().try_into()?).await?;
    send.write_all(message).await?;
    Ok(())
}

pub async fn read_message(recv: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let length = recv.read_u32().await?;
    ensure!(
        usize::try_from(length)? <= MAX_MESSAGE,
        "a message of {length} bytes is too long"
    );
    let mut message = Vec::new();
    recv.take(length.into()).read_to_end(&mut message).await?;
    Ok(message)
}

fn encode(answer: &impl Serialize) -> Option<Vec<u8>> {
    serde_json::to_vec(answer).ok()
}

fn json(value: &impl Serialize) -> Answer<RawJson> {
    RawJson::of(value).map_err(|error| internal(error.to_string()))
}

struct ApiAccount {
    address: String,
    formats: BTreeSet<ApiFormat>,
}

fn api_account(facts: &Facts, account: AccountId) -> Answer<ApiAccount> {
    let settings = facts.settings.get(&SettingId::Account(account));
    let account = settings.and_then(|settings| settings.read::<Account>().ok());
    match account.map(|account| account.kind) {
        Some(AccountKind::ApiKey { address, formats }) => Ok(ApiAccount { address, formats }),
        _ => Err(refusal(
            ErrorReason::InvalidRequest,
            "This account does not use an API key",
        )),
    }
}

fn saved_provider(facts: &Facts, account: AccountId) -> Answer<Provider> {
    let ApiAccount { address, .. } = api_account(facts, account)?;
    let provider = facts.secrets.get(&key_name(account));
    let provider = provider.ok_or_else(|| {
        refusal(
            ErrorReason::Unavailable,
            "This account has no API key. Enter one in its settings",
        )
    })?;
    let provider: Provider = serde_json::from_str(provider)
        .map_err(|_| internal("The API key of this account cannot be read. Enter it again"))?;
    if provider.address != address {
        return Err(refusal(
            ErrorReason::Unavailable,
            "The address of this account has changed since its API key was entered. Enter the key again in its settings",
        ));
    }

    Ok(provider)
}

/// The secret under this name is a [`Provider`], so that a key only goes to the
/// address it was entered for.
fn key_name(account: AccountId) -> String {
    format!("account/{account}")
}

/// Refuses for now if the chat has moved on without this node hearing of it.
fn owned_chat(facts: &Facts, chat: ChatId, term: Term) -> Answer<OwnedChat> {
    let recorded = facts.chats.get(&chat).filter(|known| known.term >= term);
    let recorded = recorded.ok_or_else(|| {
        refusal(
            ErrorReason::Unavailable,
            "The control plane does not know yet that this machine runs the chat",
        )
    })?;
    Ok(OwnedChat {
        chat,
        group: recorded.group,
        owner: recorded.owner.clone(),
        term: recorded.term,
    })
}

/// Without the setting, and with one that cannot be read, machines meet at
/// public relays only.
fn relays_in(settings: &[(SettingId, RawJson)]) -> Relays {
    readable_relays(settings).unwrap_or_else(only_public_relays)
}

/// `None` if the setting exists and cannot be read.
fn readable_relays(settings: &[(SettingId, RawJson)]) -> Option<Relays> {
    let setting = settings.iter().find_map(|(id, value)| match id {
        SettingId::Named(name) if name == RELAYS => Some(value),
        _ => None,
    });
    match setting {
        Some(value) => value.read().ok(),
        None => Some(only_public_relays()),
    }
}

fn only_public_relays() -> Relays {
    Relays {
        addresses: Vec::new(),
        use_public: true,
    }
}

fn check_relays(value: &RawJson) -> Answer<()> {
    let relays: Relays = value.read().map_err(|error| {
        let reason = format!("The relays cannot be read: {error}");
        refusal(ErrorReason::InvalidRequest, reason)
    })?;
    for address in relays.addresses {
        if address.parse::<RelayAddress>().is_err() {
            let reason = format!(
                "{address} is not the address of a relay. Enter one such as https://relay.example.com"
            );
            return Err(refusal(ErrorReason::InvalidRequest, reason));
        }
    }

    Ok(())
}

fn check_readable<T: DeserializeOwned>(what: &str, value: &RawJson) -> Answer<()> {
    let read = value.read::<T>();

    read.map(drop).map_err(|error| {
        let reason = format!("{what} cannot be read: {error}");
        refusal(ErrorReason::InvalidRequest, reason)
    })
}

fn rules<'a>(settings: impl IntoIterator<Item = (&'a SettingId, &'a RawJson)>) -> Rules {
    let mut stored = StoredSettings::default();
    for (id, value) in settings {
        let value = value.clone();
        match id.clone() {
            SettingId::Machine(id) => drop(stored.machines.insert(id, value)),
            SettingId::Group(id) => drop(stored.groups.insert(id, value)),
            SettingId::Route(id) => drop(stored.routes.insert(id, value)),
            SettingId::Policy(id) => drop(stored.policies.insert(id, value)),
            SettingId::CommandSet(id) => drop(stored.command_sets.insert(id, value)),
            SettingId::Account(_)
            | SettingId::McpServer(_)
            | SettingId::Harness(_)
            | SettingId::Instructions(_)
            | SettingId::Models(_)
            | SettingId::Named(_) => {}
        }
    }

    Rules::read(&stored)
}

/// Chats without a group. Every machine that can run chats is added as it joins.
fn no_group(machines: BTreeSet<MachineId>) -> Group {
    Group {
        name: "No Group".to_owned(),
        icon: String::new(),
        colour: String::new(),
        machines,
        move_when_offline: true,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: BTreeSet::new(),
        default_route: None,
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    }
}

fn may_host(
    facts: &Facts,
    group: Option<GroupId>,
    machine: &MachineId,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    Ok(rules(&facts.settings).may_host(group, machine)?)
}

/// Whether the chat may get this owner, and what changes with it. A chat without a sandbox
/// could otherwise be handed to a machine that nobody chose for it. The choice no longer
/// counts once the group stopped allowing that machine.
fn may_go_to(
    facts: &Facts,
    chat: &runtime_ledger::Chat,
    machine: &MachineId,
) -> Result<NewOwner, Box<dyn Error + Send + Sync>> {
    may_host(facts, chat.group, machine)?;
    let other = chat.place.machine.as_ref().filter(|only| *only != machine);
    let rules = rules(&facts.settings);
    let clears_machine = other.is_some_and(|only| is_unticked(&rules, chat.group, only));
    if other.is_some() && !clears_machine {
        return Err("This chat runs only on the machine that was chosen for it".into());
    }

    Ok(NewOwner {
        keeps_answers: keeps_answers(facts, chat),
        clears_machine,
    })
}

fn is_unticked(rules: &Rules, group: Option<GroupId>, machine: &MachineId) -> bool {
    let may_host = rules.may_host(group, machine);
    matches!(may_host, Err(runtime_access::Refusal::MachineNotAllowed(_)))
}

/// Whether what a person allowed for the whole chat goes along when it leaves its machine.
/// One that cannot change settings could have written that itself.
fn keeps_answers(facts: &Facts, chat: &runtime_ledger::Chat) -> bool {
    let rules = rules(&facts.settings);
    rules.may_change_settings(&chat.owner).is_ok()
}

fn has_folder(folder: &ChatFolder) -> bool {
    matches!(folder, ChatFolder::Chosen(_))
}

fn no_groups_yet() -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        "This machine has no groups or routes yet. Start the chat without them",
    )
}

pub fn no_machines_yet() -> CommandError {
    refusal(
        ErrorReason::InvalidRequest,
        "This machine is in no network, so there is no machine to choose",
    )
}

pub fn not_allowed(reason: runtime_access::Refusal) -> CommandError {
    refusal(ErrorReason::NotAllowed, reason.to_string())
}

fn not_changed(error: LedgerError) -> CommandError {
    match error {
        LedgerError::NotAllowed(reason) => refusal(ErrorReason::NotAllowed, reason.to_string()),
        LedgerError::Refused(reason) => {
            let kind = match reason {
                runtime_ledger::Refusal::RecordChanged
                | runtime_ledger::Refusal::SettingChanged => ErrorReason::Changed,
                runtime_ledger::Refusal::TooLarge(_) => ErrorReason::TooLarge,
                _ => ErrorReason::InvalidRequest,
            };
            let message = match reason {
                runtime_ledger::Refusal::LastControlPlane => {
                    "No other control plane node has the network's settings and keys yet. Add one, or wait until it is online".to_owned()
                }
                reason => reason.to_string(),
            };
            refusal(kind, message)
        }
        LedgerError::Unavailable => out_of_contact(),
        LedgerError::Behind => refusal(
            ErrorReason::Unavailable,
            "This control plane node is still catching up with the others. Try again in a moment",
        ),
        LedgerError::SlowDisk => refusal(
            ErrorReason::Unavailable,
            "The disk of a control plane node is slow, so this change may not be saved yet. Check it before you try again.",
        ),
        error => failed(&error.into()),
    }
}

fn not_joined(error: JoinError) -> CommandError {
    let (reason, message) = match error {
        JoinError::InvalidCode => (
            ErrorReason::InvalidRequest,
            "Enter the whole code as the other machine shows it",
        ),
        JoinError::NotFound => (
            ErrorReason::Unavailable,
            "The other machine was not found. Check that both are online and that the code is still shown",
        ),
        JoinError::Ended => (
            ErrorReason::Unavailable,
            "The code is no longer valid, or the connection was lost. Ask for a new code",
        ),
        JoinError::NotConfirmed => (
            ErrorReason::NotAllowed,
            "The other machine did not confirm. Ask for a new code and compare the pictures again",
        ),
    };
    refusal(reason, message)
}

/// Whether the fault may lie with the control plane node that answered.
pub fn is_worth_asking_another(error: &CommandError) -> bool {
    matches!(
        error.reason,
        ErrorReason::Unavailable | ErrorReason::Internal
    )
}

fn no_answer() -> CommandError {
    refusal(ErrorReason::Unavailable, "The other machine did not answer")
}

fn no_answer_from(machine: &str) -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        format!("{machine} did not answer. Check that it is on and connected, then try again"),
    )
}

pub fn out_of_contact() -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        "Not enough control plane nodes can be reached. Try again when they are online",
    )
}

pub fn internal(message: impl Into<String>) -> CommandError {
    refusal(ErrorReason::Internal, message)
}

fn failed(error: &anyhow::Error) -> CommandError {
    eprintln!("The network failed: {error:#}");
    internal(format!("The network could not be used: {error:#}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::{changes::Changes, follow::wait_for_log, reader::Reader};

    #[test]
    fn a_slow_disk_is_not_told_as_missing_machines() {
        let slow = not_changed(LedgerError::SlowDisk);
        assert_eq!(slow.reason, ErrorReason::Unavailable);
        assert_eq!(
            slow.message,
            "The disk of a control plane node is slow, so this change may not be saved yet. Check it before you try again."
        );
        assert_ne!(slow, out_of_contact());
    }

    fn new_chat(folder: ChatFolder) -> runtime_protocol::log::ChatCreated {
        runtime_protocol::log::ChatCreated {
            group: None,
            folder,
            tags: BTreeSet::new(),
            route: None,
            agent: None,
            limits: LimitChoices::default(),
        }
    }

    fn state_of_new_chat(folder: &Path, chat: ChatId, of_chat: ChatFolder) -> ChatState {
        let name = format!("{}.db", ChatId::generate());
        let log = runtime_log::Log::open(folder.join(name)).unwrap();
        let created = new_chat(of_chat);
        let at = runtime_protocol::id::Timestamp(0);
        log.create_chat(chat, Term::FIRST, at, &created).unwrap();
        log.state(chat).unwrap()
    }

    #[tokio::test]
    async fn a_machine_cannot_interrupt_a_chat_that_another_one_runs() {
        let folder = tempfile::tempdir().unwrap();
        let (network, _arriving) = Network::open(folder.path(), PathBuf::new(), false, "1.0.0")
            .await
            .unwrap();
        network.create("atlas".to_owned()).await.unwrap();
        let place = network.place().unwrap();
        let atlas = place.mesh.machine();
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        network.change_chat(chat, create).await.unwrap();
        let another = SecretKey::generate().machine();

        let to_its_owner = ChatChange::Move {
            term: Term::FIRST,
            to: atlas.clone(),
        };
        let refused = place.change_chat(&another, chat, to_its_owner).await;

        assert_eq!(refused.unwrap_err().reason, ErrorReason::NotAllowed);
        assert_eq!(network.owned(), [(chat, Term::FIRST)]);
    }

    #[tokio::test]
    async fn a_node_waits_for_its_ledger_to_say_which_machine_runs_a_chat() {
        let nodes = super::tools::tests::atlas_and_orion(Role::ControlPlane).await;
        let [atlas, orion] = nodes.each_ref().map(|node| &node.0);
        let [atlas_id, orion_id] = [atlas, orion].map(|node| node.machine().unwrap());
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        let long_enough = super::tools::tests::LONG_ENOUGH;

        let (is_owner, created) = tokio::join!(
            biased;
            orion.is_owner_within(&atlas_id, chat, long_enough),
            atlas.change_chat(chat, create),
        );

        created.unwrap();
        assert!(is_owner);
        assert!(!orion.is_owner_within(&orion_id, chat, Duration::ZERO).await);
    }

    async fn becomes_control_plane(network: &Network) {
        let place = network.place().unwrap();
        let mut news = place.ledger.as_ref().unwrap().changes();
        while !network.is_control_plane() {
            assert!(news.next().await);
        }
    }

    #[tokio::test]
    async fn a_node_that_is_behind_waits_for_what_the_asking_machine_saw() {
        let nodes = super::tools::tests::atlas_and_orion(Role::ControlPlane).await;
        let [atlas, orion] = nodes.each_ref().map(|node| &node.0);
        let [atlas_id, orion_id] = [atlas, orion].map(|node| node.machine().unwrap());
        let [at_atlas, at_orion] = [atlas, orion].map(|node| node.place().unwrap());
        becomes_control_plane(orion).await;

        for _ in 0..20 {
            let chat = ChatId::generate();
            let place = PlaceChoice::default();
            let create = ChatChange::create(None, &ChatFolder::Throwaway, place);
            atlas.change_chat(chat, create).await.unwrap();
            let seen = at_atlas.facts().unwrap().at;

            let (may_fetch, told) = tokio::join!(
                orion.may_fetch(chat, &atlas_id, Term::FIRST, seen),
                at_atlas.ask_since([OWNER_SINCE, OWNER], &orion_id, chat, seen),
            );

            may_fetch.unwrap();
            assert_eq!(told, Some(Answer::Ok(atlas_id.clone())));
            let older = at_atlas.ask_since(["unknown", OWNER], &orion_id, chat, seen);
            assert_eq!(older.await, Some(Answer::Ok(atlas_id.clone())));

            atlas.change_chat(chat, ChatChange::Delete).await.unwrap();
            let seen = at_atlas.facts().unwrap().at;
            let owner = timeout(OTHERS_KNOW_WITHIN, at_orion.find_owner(chat, seen)).await;
            let owner = owner.unwrap().unwrap_err();
            assert_eq!(owner.reason, ErrorReason::ChatNotFound);
            let may_fetch = orion.may_fetch(chat, &atlas_id, Term::FIRST, seen).await;
            assert_eq!(may_fetch.unwrap_err().reason, ErrorReason::Unavailable);
        }
    }

    #[tokio::test]
    async fn a_node_whose_ledger_stays_behind_still_says_soon_who_runs_a_chat() {
        let nodes = super::tools::tests::atlas_and_orion(Role::ControlPlane).await;
        let [atlas, orion] = nodes.each_ref().map(|node| &node.0);
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        atlas.change_chat(chat, create).await.unwrap();
        becomes_control_plane(orion).await;
        let place = orion.place().unwrap();
        assert_eq!(orion.find_owner(chat).await, Ok(atlas.machine().unwrap()));

        let owner = timeout(CATCHES_UP_WITHIN / 2, place.find_owner(chat, u64::MAX)).await;

        assert_eq!(owner.unwrap(), Ok(atlas.machine().unwrap()));
    }

    #[tokio::test]
    async fn a_chat_is_opened_on_a_machine_that_was_not_told_that_it_has_it() {
        let (network, folder) = super::tools::tests::open().await;
        network.create("atlas".to_owned()).await.unwrap();
        let place = network.place().unwrap();
        let ledger = place.ledger.as_ref().unwrap();
        let chat = ChatId::generate();
        let (new, atlas) = (runtime_ledger::NewChat::default(), place.mesh.machine());
        let created = ledger.create_chat(chat, &new, atlas, |_| Ok(true)).await;
        created.unwrap();
        let log = Arc::new(runtime_log::Log::open(folder.path().join("log")).unwrap());
        let (reader, changes) = (Reader::here(network.clone()), Changes::new());
        let mut rights = network.follow_rights();

        let opening = wait_for_log(&log, &reader, chat, &changes);
        let arriving = async {
            while !network.owned().contains(&(chat, Term::FIRST)) {
                rights.changed().await.unwrap();
            }

            let at = runtime_protocol::id::Timestamp(0);
            log.create_chat(chat, Term::FIRST, at, &new_chat(ChatFolder::Throwaway))
                .unwrap();
            changes.publish(chat);
        };
        let (opened, ()) = tokio::join!(opening, arriving);

        opened.unwrap();
    }

    #[tokio::test]
    async fn a_node_asks_the_others_about_a_chat_that_is_not_in_its_ledger_yet() {
        let nodes = super::tools::tests::atlas_and_orion(Role::ControlPlane).await;
        let [atlas, orion] = nodes.each_ref().map(|node| &node.0);
        let atlas_id = atlas.machine().unwrap();
        for _ in 0..20 {
            let chat = ChatId::generate();
            let place = PlaceChoice::default();
            let create = ChatChange::create(None, &ChatFolder::Throwaway, place);
            atlas.change_chat(chat, create).await.unwrap();

            let owner = orion.place().unwrap().find_owner(chat, 0).await;

            assert_eq!(owner.unwrap(), atlas_id);
        }

        let never_there = orion.find_owner(ChatId::generate()).await;
        assert_eq!(never_there.unwrap_err().reason, ErrorReason::ChatNotFound);
    }

    #[tokio::test]
    async fn a_move_that_two_nodes_were_asked_for_succeeds_twice_and_happens_once() {
        let folder = tempfile::tempdir().unwrap();
        let (network, _arriving) = Network::open(folder.path(), PathBuf::new(), false, "1.0.0")
            .await
            .unwrap();
        network.create("atlas".to_owned()).await.unwrap();
        let place = network.place().unwrap();
        let orion = SecretKey::generate().machine();
        let let_in = place.let_in(orion.clone(), "orion".to_owned(), Role::Worker);
        let_in.await.unwrap();
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        network.change_chat(chat, create).await.unwrap();

        for _ in 0..2 {
            let to = orion.clone();
            let term = Term::FIRST;
            let moved = place
                .change_chat(place.mesh.machine(), chat, ChatChange::Move { term, to })
                .await;
            assert_eq!(moved, Ok(ChatChanged::Done));
        }

        let facts = place.ledger.as_ref().unwrap().facts().unwrap();
        assert_eq!(facts.chats[&chat].owner, orion);
        assert_eq!(facts.chats[&chat].term, Term::FIRST.next());
    }

    #[tokio::test]
    async fn a_chat_of_an_older_version_keeps_the_folder_kind_that_its_log_had_first() {
        let (network, folder) = super::tools::tests::open().await;
        network.create("atlas".to_owned()).await.unwrap();
        let chat = ChatId::generate();
        let create = ChatChange::Create {
            group: None,
            has_folder: None,
            place: PlaceChoice::default(),
        };
        network.change_chat(chat, create).await.unwrap();
        let honest = state_of_new_chat(folder.path(), chat, ChatFolder::Throwaway);
        let chosen = ChatFolder::Chosen("/srv/harbour".to_owned());
        let forged = state_of_new_chat(folder.path(), chat, chosen);

        for unknown in [&honest, &forged] {
            let policy = network.chosen_policy(chat, unknown).unwrap();
            assert_eq!(policy, Some(GroupPolicy::Isolated));
        }

        network
            .record_folder_kinds(&[(chat, honest.clone())])
            .await
            .unwrap();
        network
            .record_folder_kinds(&[(chat, forged.clone())])
            .await
            .unwrap();

        assert_eq!(network.chosen_policy(chat, &honest).unwrap(), None);
        let refused = network.policy(chat, &forged).unwrap_err();
        assert_eq!(refused.reason, ErrorReason::Conflict);
    }

    #[tokio::test]
    async fn a_sandbox_turned_off_for_another_machine_stays_on_here() {
        let (network, folder) = super::tools::tests::open().await;
        network.create("atlas".to_owned()).await.unwrap();
        let place = network.place().unwrap();
        let atlas = place.mesh.machine().clone();
        let orion = SecretKey::generate().machine();
        let let_in = place.let_in(orion.clone(), "orion".to_owned(), Role::Worker);
        let_in.await.unwrap();
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        network.change_chat(chat, create).await.unwrap();
        let state = state_of_new_chat(folder.path(), chat, ChatFolder::Throwaway);

        let mut has_sandbox = Vec::new();
        for machine in [atlas, orion] {
            let place = PlaceChoice {
                machine: Some(machine),
                policy: Some(GroupPolicy::None),
            };
            let chosen = network.change_chat(chat, ChatChange::SetPlace { place });
            chosen.await.unwrap();
            has_sandbox.push(network.policy(chat, &state).unwrap().is_some());
        }

        assert_eq!(has_sandbox, [false, true]);
    }

    fn machines_of_no_group(place: &Place) -> BTreeSet<MachineId> {
        let facts = place.facts().unwrap();
        let group = facts.settings.get(&SettingId::Group(None));
        group.map_or_else(BTreeSet::new, |group| {
            group.read::<Group>().unwrap().machines
        })
    }

    #[tokio::test]
    async fn a_machine_that_is_let_in_leaves_what_somebody_else_changed() {
        let (network, _folder) = super::tools::tests::open().await;
        network.create("atlas".to_owned()).await.unwrap();
        let place = network.place().unwrap();
        let old = place.told.borrow().clone();
        let id = SettingId::Group(None);
        let facts = place.facts().unwrap();
        let mut group: Group = facts.settings[&id].read().unwrap();
        group.name = "Harbour".to_owned();
        let renamed = vec![(id.clone(), Some(json(&group).unwrap()))];
        network.change_settings(renamed, Vec::new()).await.unwrap();
        place.told.send_replace(old);

        let orion = SecretKey::generate().machine();
        let let_in = place.let_in(orion.clone(), "orion".to_owned(), Role::Worker);
        let_in.await.unwrap();

        let facts = place.facts().unwrap();
        let kept: Group = facts.settings[&id].read().unwrap();
        assert_eq!(kept.name, "Harbour");
        assert!(machines_of_no_group(&place).contains(&orion));
    }

    #[tokio::test]
    async fn a_node_can_let_a_machine_in_right_after_it_joined() {
        let nodes = super::tools::tests::atlas_and_orion(Role::ControlPlane).await;
        let orion = nodes[1].0.place().unwrap();
        let willow = SecretKey::generate().machine();

        let let_in = orion.let_in(willow.clone(), "willow".to_owned(), Role::Worker);
        let_in.await.unwrap();

        assert!(machines_of_no_group(&orion).contains(&willow));
    }

    #[tokio::test]
    async fn machines_that_two_nodes_let_in_at_once_are_all_in_no_group() {
        let nodes = super::tools::tests::atlas_and_orion(Role::ControlPlane).await;
        let [atlas, orion] = nodes.each_ref().map(|node| node.0.place().unwrap());
        let knows_the_network = async {
            while machines_of_no_group(&orion).is_empty() {
                tokio::task::yield_now().await;
            }
        };
        let long_enough = super::tools::tests::LONG_ENOUGH;
        timeout(long_enough, knows_the_network).await.unwrap();

        let mut added = BTreeSet::new();
        for _ in 0..5 {
            let new = [(); 2].map(|()| SecretKey::generate().machine());
            let name = "willow".to_owned();
            let (first, second) = tokio::join!(
                atlas.let_in(new[0].clone(), name.clone(), Role::Worker),
                orion.let_in(new[1].clone(), name, Role::Worker),
            );
            first.unwrap();
            second.unwrap();
            added.extend(new);
        }

        let everyone_is_in = async {
            while !machines_of_no_group(&atlas).is_superset(&added) {
                tokio::task::yield_now().await;
            }
        };
        timeout(long_enough, everyone_is_in).await.unwrap();
    }

    #[tokio::test]
    async fn a_node_that_cannot_check_a_change_leaves_it_to_the_next_one() {
        let nodes = super::tools::tests::atlas_and_orion(Role::Worker).await;
        let [atlas, orion] = nodes.each_ref().map(|node| &node.0);
        let worker = atlas
            .settings()
            .unwrap()
            .into_iter()
            .find_map(|(id, value)| {
                let is_orion = id == SettingId::Machine(orion.machine().unwrap());
                is_orion.then(|| (id, value.read::<Machine>().unwrap()))
            });
        let (id, mut worker) = worker.unwrap();
        worker.can_change_settings = true;
        let allowed = vec![(id, Some(json(&worker).unwrap()))];
        atlas.change_settings(allowed, Vec::new()).await.unwrap();
        let long_enough = super::tools::tests::LONG_ENOUGH;
        let mut settings = orion.follow_settings();
        let follows = async {
            while orion.settings() != atlas.settings() {
                settings.changed().await.unwrap();
            }
        };
        timeout(long_enough, follows).await.unwrap();

        let secret = SecretKey::generate();
        let old_node = secret.machine();
        let mesh = atlas.reach(secret).await.unwrap();
        mesh.set_network(runtime_mesh::Network {
            machines: orion.machine().into_iter().collect(),
            called: BTreeSet::new(),
            relays: Vec::new(),
            public_relays: Vec::new(),
        });
        let place = orion.place().unwrap();
        place.told.send_modify(|told| {
            let settings = Machine {
                name: "cedar".to_owned(),
                role: Role::ControlPlane,
                can_change_settings: true,
                vnc: false,
            };
            let id = SettingId::Machine(old_node.clone());
            told.settings.insert(0, (id, json(&settings).unwrap()));
        });
        place.connect();
        let mut links = place.mesh.links();
        let is_connected = links.wait_for(|links| links.contains_key(&old_node));
        timeout(long_enough, is_connected).await.unwrap().unwrap();
        assert_eq!(place.control_plane()[0], old_node);
        let is_asked = async {
            loop {
                let mut asked = mesh.accept().await;
                let _ = asked.stream.question().await;
                if asked.name == CHANGE_SETTINGS_BASED_ON {
                    return;
                }
            }
        };

        let id = SettingId::Named("handover".to_owned());
        let value = json(&settings::Handover::default()).unwrap();
        let changes = vec![(id.clone(), Some(value.clone()))];
        let change = orion.change_settings(changes, vec![(id.clone(), None)]);
        let both = async { tokio::join!(change, is_asked) };
        let (changed, ()) = timeout(long_enough, both).await.unwrap();

        changed.unwrap();
        let facts = atlas.place().unwrap().facts().unwrap();
        assert_eq!(facts.settings.get(&id), Some(&value));
    }

    #[test]
    fn relays_that_cannot_be_read_are_not_taken_for_the_default() {
        let set_to = |value: Value| {
            let id = SettingId::Named(RELAYS.to_owned());
            readable_relays(&[(id, json(&value).unwrap())])
        };
        let own = Relays {
            addresses: vec!["https://relay.example.com/".to_owned()],
            use_public: false,
        };
        let readable = serde_json::to_value(&own).unwrap();
        let mut newer = readable.clone();
        newer["unknown"] = Value::Bool(true);

        let default = Relays {
            addresses: Vec::new(),
            use_public: true,
        };
        assert_eq!(readable_relays(&[]), Some(default));
        assert_eq!(set_to(newer), None);
        assert_eq!(set_to(readable), Some(own));
    }

    #[tokio::test]
    async fn an_arbiter_that_did_not_answer_is_told_again_soon() {
        let (network, _folder) = super::tools::tests::open().await;
        network.create("atlas".to_owned()).await.unwrap();
        let place = network.place().unwrap();
        let secret = SecretKey::generate();
        let cedar = secret.machine();
        let mesh = network.reach(secret).await.unwrap();
        mesh.set_network(runtime_mesh::Network {
            machines: BTreeSet::from([place.mesh.machine().clone()]),
            called: BTreeSet::new(),
            relays: Vec::new(),
            public_relays: Vec::new(),
        });
        let let_in = place.let_in(cedar.clone(), "cedar".to_owned(), Role::Arbiter);
        let_in.await.unwrap();
        let long_enough = super::tools::tests::LONG_ENOUGH;
        let mut links = place.mesh.links();
        let is_connected = links.wait_for(|links| links.contains_key(&cedar));
        timeout(long_enough, is_connected).await.unwrap().unwrap();
        let next_telling = async || loop {
            let asked = mesh.accept().await;
            if asked.name == settings::RELAYS_FOR_ARBITER {
                return asked.stream;
            }
        };

        let own = Relays {
            addresses: vec!["http://127.0.0.1:1".to_owned()],
            use_public: true,
        };
        let id = SettingId::Named(RELAYS.to_owned());
        let changes = vec![(id, Some(json(&own).unwrap()))];
        network.change_settings(changes, Vec::new()).await.unwrap();
        let mut unanswered = timeout(long_enough, next_telling()).await.unwrap();
        unanswered.question().await.unwrap();
        drop(unanswered);

        let again = timeout(Duration::from_secs(30), next_telling()).await;
        again.unwrap().answer(&[]).await.unwrap();
    }
}
