use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    env, fs,
    future::pending,
    io, mem,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use futures_util::{
    StreamExt,
    future::{BoxFuture, FutureExt, Shared as SharedFuture, join, join_all},
    stream::FuturesUnordered,
};
use runtime_access::ChatPolicy;
use runtime_harness::{
    harness::Harness,
    inspect::inspect_with_usage,
    settings::installed_version,
    spec::{Spec, Start},
};
use runtime_import::ImportedChat;
use runtime_index::Among;
use runtime_log::{Batch, ChatState, Held, HeldSession, Log, Run};
use runtime_notify::Chosen;
use runtime_protocol::{
    account::Login,
    app::{self, AgentInputs, Terminal},
    command::{
        ChatSummary, CommandError, Earlier, ErrorReason, FollowFrom, FromServer, HarnessState,
        HarnessSummary, Reply, StartChat,
    },
    git::Repository,
    harness::{HarnessSettings, MainSettings},
    id::{AccountId, AppId, ChatId, GroupId, HarnessId, MachineId, Mark, Position, Tag, Term},
    log::{ChatCreated, ChatFolder, Entry, Event, InputsGiven, PlaceChanged, RepositoryChosen},
    settings::{self, PlaceChoice},
    usage::UsageReading,
};
use runtime_proxy::messages::Provider;
use tokio::{
    io::AsyncWriteExt,
    select,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, interval, sleep, timeout, timeout_at},
};

use crate::{
    backup::{Attempts, Backups},
    bao_requests::ServedBao,
    blocking::blocking,
    changes::Changes,
    chat::{self, Change, Request, read_entries},
    clock::now,
    connection,
    copying::{LogCopy, SessionFilesCopy},
    copying_folders::{CopySender, FolderCopy, may_be_filled},
    desktop::{Tickets, Viewer},
    folders::{make_private, make_private_again},
    follow::{Following, wait_for_log},
    git_requests::ServedGit,
    held::change_on_arrival,
    import::Imports,
    list::{FollowingList, list},
    live::{Followed, LiveFollowing},
    logins::{HeldLogin, IfNotMoved, LoginUse, PreparedLogin, place_login, turn},
    mentions::{FORGET_MENTIONS_EVERY, LOOK_FOR_MENTIONS_EVERY, MentionAttempts},
    moves::{Fetch, LOOK_FOR_STRANDED_CHATS_EVERY, path_text},
    network::{
        Arriving, ChatChange, ChatChanged, CopyArriving, FolderStream, Network, write_message,
    },
    notifications::Notifications,
    providers::Served,
    reader::Reader,
    refusal::{refusal, refused},
    rights::Right,
    search::Search,
    setup::Setup,
    spending::UsedKeys,
};

const REQUESTS_WAITING_FOR_CHAT: usize = 16;
/// Each costs this machine a compressed copy of every frame.
const DESKTOPS_PER_MACHINE: usize = 16;
const INSPECT_EVERY: Duration = Duration::from_secs(10 * 60);
/// After a check that did not say how a login is.
const INSPECT_AGAIN_AFTER: Duration = Duration::from_secs(60);
const LOOK_AT_KEYS_EVERY: Duration = Duration::from_secs(5);
const LOOK_AFTER_GIT_EVERY: Duration = Duration::from_secs(60);

type Answer<T> = Result<T, CommandError>;
type CopyLock = Arc<tokio::sync::Mutex<()>>;

/// Every chat on this machine. Each has one task, which alone changes it.
#[derive(Clone)]
pub struct Chats(Arc<Shared>);

struct Shared {
    log: Arc<Log>,
    setup: Arc<Setup>,
    network: Network,
    changes: Changes,
    search: Search,
    tickets: Tickets,
    desktops_elsewhere: Mutex<HashMap<MachineId, Arc<Semaphore>>>,
    tasks: Mutex<HashMap<ChatId, mpsc::Sender<Request>>>,
    /// Held while a chat's copy grows or goes.
    copies: Mutex<HashMap<(ChatId, CopyOf), CopyLock>>,
    /// Held while an agent of this name is asked about its logins.
    inspecting: Mutex<HashMap<&'static str, Arc<tokio::sync::Mutex<()>>>>,
    served: Served,
    served_git: ServedGit,
    served_bao: ServedBao,
    backups: Backups,
    imports: Imports,
    used_keys: UsedKeys,
    notifications: Notifications,
}

/// The two grow independently, because a folder can take minutes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum CopyOf {
    Log,
    Folder,
}

/// A change that a chat's task was given and may not have made yet.
pub struct RequestedChange {
    chat: ChatId,
    is_deletion: bool,
    answered: oneshot::Receiver<Result<(), CommandError>>,
}

impl Chats {
    /// Opens the chats, and carries on with those that have work left.
    pub async fn open(
        setup: Setup,
        network: Network,
        arriving: mpsc::Receiver<CopyArriving>,
    ) -> runtime_log::Result<Self> {
        let path = setup.log_file();
        let (log, unfinished) = blocking(move || {
            let log = Log::open(path)?;
            let chats = log.chats(&BTreeSet::new())?;
            let unfinished: Vec<(ChatId, bool)> = chats
                .into_iter()
                .filter(|(_, state)| {
                    state.has_agent()
                        || state.interrupted.is_some()
                        || !state.queue.is_empty()
                        || !state.open_requests.is_empty()
                        || may_be_filled(state)
                })
                .map(|(chat, state)| (chat, state.has_agent()))
                .collect();
            runtime_log::Result::Ok((log, unfinished))
        })
        .await?;
        let data_folder = setup.data_folder.clone();
        let imports = blocking(move || Imports::open(&data_folder)).await;
        let (log, changes) = (Arc::new(log), Changes::new());
        let setup = Arc::new(setup);
        let (notifications, clicks) =
            Notifications::begin(log.clone(), setup.clone(), network.clone(), &changes);
        let index = setup.index_file();
        let search = Search::begin(index, log.clone(), network.clone(), &changes).await;
        let chats = Self(Arc::new(Shared {
            log,
            setup,
            network,
            changes,
            search,
            tickets: Tickets::default(),
            desktops_elsewhere: Mutex::default(),
            tasks: Mutex::default(),
            copies: Mutex::default(),
            inspecting: Mutex::default(),
            served: Served::default(),
            served_git: ServedGit::default(),
            served_bao: ServedBao::default(),
            backups: Backups::default(),
            imports,
            used_keys: UsedKeys::default(),
            notifications,
        }));
        let out_of_reach = unfinished.iter().filter(|(_, has_agent)| *has_agent);
        let out_of_reach = out_of_reach.map(|(chat, _)| *chat).collect();
        chats.0.network.out_of_reach().begin(out_of_reach);
        for (chat, _) in unfinished {
            chats.task(chat);
        }

        tokio::spawn(follow_network(
            Arc::downgrade(&chats.0),
            chats.0.network.clone(),
        ));
        let network = chats.network().clone();
        tokio::spawn(async move { network.spread_news().await });
        let network = chats.network().clone();
        tokio::spawn(async move { network.keep_role().await });
        tokio::spawn(follow_owned_chats(
            Arc::downgrade(&chats.0),
            chats.0.network.clone(),
        ));
        for harness in Harness::ALL.into_iter().chain([Harness::Mock]) {
            tokio::spawn(keep_inspecting(
                Arc::downgrade(&chats.0),
                chats.0.network.clone(),
                harness,
            ));
        }

        tokio::spawn(keep_asking_versions(
            Arc::downgrade(&chats.0),
            chats.0.network.clone(),
        ));
        tokio::spawn(keep_reading_keys(
            Arc::downgrade(&chats.0),
            chats.0.network.clone(),
        ));
        tokio::spawn(keep_looking_after_git(Arc::downgrade(&chats.0)));
        tokio::spawn(move_stranded_chats(Arc::downgrade(&chats.0)));
        tokio::spawn(keep_backing_up(Arc::downgrade(&chats.0)));
        tokio::spawn(keep_working_off_mentions(Arc::downgrade(&chats.0)));
        tokio::spawn(receive_copies(Arc::downgrade(&chats.0), arriving));
        tokio::spawn(follow_clicks(Arc::downgrade(&chats.0), clicks));
        Ok(chats)
    }

    pub fn log(&self) -> Arc<Log> {
        self.0.log.clone()
    }

    pub fn setup(&self) -> &Arc<Setup> {
        &self.0.setup
    }

    pub fn network(&self) -> &Network {
        &self.0.network
    }

    pub fn served(&self) -> &Served {
        &self.0.served
    }

    pub fn served_bao(&self) -> &ServedBao {
        &self.0.served_bao
    }

    pub fn served_git(&self) -> &ServedGit {
        &self.0.served_git
    }

    pub fn backups(&self) -> &Backups {
        &self.0.backups
    }

    pub(crate) fn imports(&self) -> &Imports {
        &self.0.imports
    }

    pub fn changes(&self) -> &Changes {
        &self.0.changes
    }

    pub fn search(&self) -> &Search {
        &self.0.search
    }

    pub fn used_keys(&self) -> &UsedKeys {
        &self.0.used_keys
    }

    pub fn notifications(&self) -> &Notifications {
        &self.0.notifications
    }

    /// Has every chat that the network does not know yet recorded there.
    async fn join(&self) -> anyhow::Result<()> {
        let log = self.0.log.clone();
        let chats = blocking(move || log.chats(&BTreeSet::new())).await?;
        for (chat, _) in &chats {
            if matches!(self.0.network.right(*chat), Right::NotOwned { .. }) {
                self.task(*chat);
            }
        }

        self.0.network.record_folder_kinds(&chats).await
    }

    /// Stops every agent, and only then leaves the network.
    pub async fn leave_network(&self) -> Result<Reply, CommandError> {
        let chats = self.clone();
        let left = tokio::spawn(async move {
            let leaving = chats.network().begin_to_leave().await?;
            let log = chats.log();
            let known = blocking(move || log.chats(&BTreeSet::new())).await;
            let known = known.map_err(refused)?;
            let may_have_agent = known
                .iter()
                .filter(|(chat, state)| state.has_agent() || chats.lock().contains_key(chat));
            let ended = may_have_agent.map(|(chat, _)| async {
                let ended = chats.request(*chat, Change::EndAgent).await;
                chats.finish(ended).await
            });
            for ended in join_all(ended).await {
                ended?;
            }

            let known = known.into_iter().map(|(chat, _)| chat).collect();
            leaving.leave(known).await.map_err(|error| {
                refusal(
                    ErrorReason::Internal,
                    format!("This machine has not left its network completely: {error:#}"),
                )
            })
        });
        left.await
            .unwrap_or_else(|error| Err(refusal(ErrorReason::Internal, error.to_string())))?;
        Ok(Reply::Done)
    }

    /// Adds what the owner of a chat sent to this machine's copy.
    async fn receive(&self, from: &MachineId, copy: LogCopy) -> Result<Held, CommandError> {
        let LogCopy {
            chat,
            term,
            seen,
            batch,
        } = copy;
        self.network().catch_up_with(seen).await;
        let lock = self.copy_lock(chat, CopyOf::Log);
        let _growing = lock.lock().await;
        let _gaining = self.network().gain_chat().await;
        let term = self.0.network.may_receive(chat, from, term)?;
        self.take_back(chat).await?;
        let log = self.0.log.clone();
        let held = blocking(move || match batch {
            Some(batch) => log.receive(chat, term, &batch),
            None => log.held(chat),
        });
        let held = held.await.map_err(refused)?;
        self.0.changes.publish(chat);
        Ok(held)
    }

    /// Lets a chat of a network that this machine left be used again.
    pub async fn take_back(&self, chat: ChatId) -> Result<(), CommandError> {
        let taken_back = self.network().take_back(chat).await;
        taken_back.map_err(|error| refusal(ErrorReason::Internal, format!("{error:#}")))
    }

    async fn receive_session(
        &self,
        from: &MachineId,
        copy: SessionFilesCopy,
    ) -> Result<HeldSession, CommandError> {
        let SessionFilesCopy {
            chat,
            term,
            seen,
            batch,
        } = copy;
        self.network().catch_up_with(seen).await;
        let lock = self.copy_lock(chat, CopyOf::Log);
        let _growing = lock.lock().await;
        let term = self.0.network.may_receive(chat, from, term)?;
        let log = self.0.log.clone();
        let held = blocking(move || match batch {
            Some(batch) => log.receive_session(chat, term, &batch),
            None => log.held_session(chat),
        });
        held.await.map_err(refused)
    }

    /// Replaces this machine's copy of a chat's folder with a newer one, and
    /// returns which one it has then.
    async fn receive_folder(
        &self,
        from: &MachineId,
        folder: FolderCopy,
        stream: &mut FolderStream,
    ) -> Result<Option<String>, CommandError> {
        let FolderCopy {
            chat,
            term,
            seen,
            copy,
        } = folder;
        self.network().catch_up_with(seen).await;
        let lock = self.copy_lock(chat, CopyOf::Folder);
        let _growing = lock.lock().await;
        self.0.network.may_receive(chat, from, term)?;
        let copies = self.0.setup.copies(chat);
        if let Some(copy) = copy {
            stream.receive(copies.clone(), copy).await?;
        }

        let newest = blocking(move || copies.newest_whole()).await;
        newest.map_err(|error| refusal(ErrorReason::Internal, error.to_string()))
    }

    async fn send_folder(
        &self,
        chat: ChatId,
        held: Option<String>,
        to: FolderStream,
    ) -> Result<(), String> {
        let log = self.log();
        let state = blocking(move || log.state(chat)).await;
        let state = state.map_err(|error| error.to_string())?;
        let sender = CopySender::new(self.network(), self.setup(), chat, &state).await?;
        let sent = to.send(&sender, held).await;
        sent.map_err(|error| format!("{error:#}"))
    }

    async fn folder_size(&self, chat: ChatId, held: Option<String>) -> Result<u64, String> {
        let log = self.log();
        let state = blocking(move || log.state(chat)).await;
        let state = state.map_err(|error| error.to_string())?;
        let sender = CopySender::new(self.network(), self.setup(), chat, &state).await?;
        let copies = sender.copies();
        let newest = blocking(move || copies.newest()).await;
        let newest = newest.map_err(|error| error.to_string())?;
        let Some(newest) = newest else {
            return Ok(0);
        };
        let size = sender.size(newest, held).await;
        size.map_err(|error| format!("{error:#}"))
    }

    pub fn copy_lock(&self, chat: ChatId, of: CopyOf) -> CopyLock {
        let mut locks = self.0.copies.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks.entry((chat, of)).or_default().clone()
    }

    async fn forget(&self, chat: ChatId) {
        let locks = [CopyOf::Log, CopyOf::Folder].map(|of| self.copy_lock(chat, of));
        let _going = (locks[0].lock().await, locks[1].lock().await);
        let forgetting = async {
            let forgotten = self.request(chat, Change::Forget).await;
            self.finish(forgotten).await?;
            let copies = self.setup().copies(chat);
            let deleted = blocking(move || copies.delete()).await;
            deleted.map_err(|error| refusal(ErrorReason::Internal, error.to_string()))?;
            let confirmed = ChatChange::ConfirmDeleted;
            self.network().change_chat(chat, confirmed).await
        };
        if let Err(error) = forgetting.await {
            eprintln!(
                "The copy of chat {chat} is not deleted yet: {}",
                error.message
            );
        }
    }

    pub async fn follow(
        &self,
        reader: Reader,
        chat: ChatId,
        from: FollowFrom,
        to_client: mpsc::Sender<FromServer>,
    ) -> Result<(Reply, Followed), CommandError> {
        if self.may_open_elsewhere(&reader, chat).await.is_some() {
            let following = LiveFollowing::begin(reader, chat, from, to_client);
            let (reply, following) = following.await?;
            return Ok((reply, Followed::Elsewhere(Box::new(following))));
        }

        let log = self.0.log.clone();
        wait_for_log(&log, &reader, chat, &self.0.changes).await?;
        let following = Following::begin(log, reader, chat, from, to_client).await;
        let (reply, following) = following.map_err(refused)?;
        Ok((reply, Followed::Here(Box::new(following))))
    }

    pub async fn read_earlier(
        &self,
        reader: Reader,
        chat: ChatId,
        before: Mark,
        count: u32,
        back_to: Option<Mark>,
    ) -> Result<Earlier, CommandError> {
        let log = self.0.log.clone();
        wait_for_log(&log, &reader, chat, &self.0.changes).await?;
        let reading = blocking(move || log.earlier_part(chat, before, count, back_to));
        reading.await.map_err(refused)
    }

    pub async fn follow_list(
        &self,
        reader: Reader,
        tags: BTreeSet<Tag>,
        to_client: mpsc::Sender<FromServer>,
    ) -> Result<(Reply, FollowingList), CommandError> {
        FollowingList::begin(self.0.log.clone(), reader, tags, &self.0.changes, to_client)
            .await
            .map_err(refused)
    }

    pub async fn harnesses(&self) -> Reply {
        Reply::Harnesses(self.inspect(&Harness::ALL).await)
    }

    /// Starts each agent program for a moment, so it can take a while. Only one
    /// call at a time does so for the same agent. What it finds counts for chats as soon as it is known.
    pub async fn inspect(&self, harnesses: &[Harness]) -> Vec<HarnessSummary> {
        let obstacle = async {
            let obstacle = self.0.setup.sandbox.obstacle().await;
            self.network().routing().found_sandbox(obstacle).await;
            obstacle
        };
        let obstacle = obstacle.boxed().shared();
        let inspections = harnesses
            .iter()
            .map(|harness| self.inspect_logins(*harness, obstacle.clone()));
        let (found, _) = join(join_all(inspections), obstacle.clone()).await;
        found.concat()
    }

    /// Asks one agent about its own login and about the login folders of each
    /// account, which are made if they are missing so that a person can sign in
    /// there. An installed one also gets an entry for chats with a policy but no
    /// account, which says what is missing if there can be no such chat. A login
    /// that gives no answer in time does not hold up the others.
    async fn inspect_logins(
        &self,
        harness: Harness,
        obstacle: SharedFuture<BoxFuture<'_, Option<&'static str>>>,
    ) -> Vec<HarnessSummary> {
        let turn = {
            let inspecting = self.0.inspecting.lock();
            let mut inspecting = inspecting.unwrap_or_else(PoisonError::into_inner);
            inspecting.entry(harness.id()).or_default().clone()
        };
        let _turn = turn.lock().await;
        let by = Instant::now() + checked_within(harness);
        let routing = self.network().routing();
        let id = HarnessId::new(harness.id());
        let accounts = self.network().subscriptions().remove(&id);
        let accounts = &accounts.unwrap_or_default();
        let looking = blocking(move || harness.find_program(None));
        let program = match timeout_at(by, looking).await {
            Ok(Ok(program)) => Some(program),
            Ok(Err(missing)) => {
                routing.found_harness(&id, false, accounts).await;
                let help = missing.to_string();
                return vec![not_usable(harness, help)];
            }
            Err(_) => None,
        };
        routing.found_harness(&id, true, accounts).await;

        let check = async |account, sandboxed| {
            let login = Login {
                machine: None,
                harness: id.clone(),
                account,
                sandboxed,
            };
            let checking = async {
                if sandboxed && let Some(obstacle) = obstacle.clone().await {
                    return Ok(Err(obstacle.to_owned()));
                }

                let found = self.inspect_login(harness, &login, program.clone());
                found.await.map(Ok)
            };
            let checked = timeout_at(by, checking).await;
            let took = checked_within(harness).as_secs();
            let checked = checked.unwrap_or_else(|_| {
                let late = format!("{} gave no answer in {took} seconds", harness.name());
                Err(io::Error::new(io::ErrorKind::TimedOut, late).into())
            });
            let (found, not_checked, is_late) = match checked {
                Ok(Ok(found)) => (found, None, false),
                Ok(Err(obstacle)) => (not_usable(harness, obstacle), None, false),
                Err(error) => {
                    let failure = error.downcast_ref::<io::Error>();
                    let is_late = failure.is_some_and(|it| it.kind() == io::ErrorKind::TimedOut);
                    let help = format!("The login folder could not be used: {error:#}");
                    let help = if is_late { error.to_string() } else { help };
                    (not_usable(harness, help.clone()), Some(help), is_late)
                }
            };
            let found = HarnessSummary {
                account,
                sandboxed,
                ..found
            };
            (login, found, not_checked, is_late)
        };
        let record = async |checked: &(Login, HarnessSummary, Option<String>, bool)| {
            let (login, found, not_checked, is_late) = checked;
            if *is_late && routing.knows_login(login) {
                return;
            }

            let is_new = routing.found_login(found, not_checked.clone()).await;
            if is_new && *is_late {
                eprintln!(
                    "A login of {} could not be checked, because it gave no answer in time",
                    harness.name()
                );
            }
        };
        let own_login = async {
            let checked = check(None, false).await;
            record(&checked).await;
            checked.1
        };
        let own_login = own_login.boxed().shared();
        let without_policy = accounts.iter().map(|account| (Some(*account), false));
        let owners = [None].into_iter().chain(accounts.iter().copied().map(Some));
        let with_policy = owners.map(|account| (account, true));
        let may_use_own_login = accounts.len() == 1;
        let logins = without_policy
            .chain(with_policy)
            .map(async |(account, sandboxed)| {
                let checked = check(account, sandboxed).await;
                if may_use_own_login && !sandboxed {
                    own_login.clone().await;
                }

                record(&checked).await;
                checked.1
            });
        let (own_login, mut found) = join(own_login.clone(), join_all(logins)).await;
        found.insert(0, own_login);
        found
    }

    async fn inspect_login(
        &self,
        harness: Harness,
        login: &Login,
        program: Option<PathBuf>,
    ) -> anyhow::Result<HarnessSummary> {
        let prepared = self.prepare_login(harness, login, LoginUse::Look);
        let PreparedLogin {
            mut spec,
            held: _held,
        } = prepared.await?;
        spec.program = program;
        let (mut found, windows) = inspect_with_usage(&spec).await;
        if let Some((account, windows)) = login.account.zip(windows) {
            let reading = UsageReading {
                account,
                at: now(),
                windows,
            };
            self.network().routing().record_reading(reading).await;
        }

        if let HarnessState::SignedOut { command } = &mut found.state
            && login.sandboxed
            && let Some(folder) = &spec.login
        {
            let long = mem::take(command);
            *command = self.setup().sandbox.sign_in_command(folder, long).await?;
        }

        Ok(found)
    }

    /// What looks after this login, whose folder is made if it is missing. Nobody else looks
    /// after it meanwhile. A sign-in can take minutes, so that one leaves the turn to others
    /// and gets a sandbox of its own, which they do not change.
    pub async fn prepare_login(
        &self,
        harness: Harness,
        login: &Login,
        login_use: LoginUse,
    ) -> anyhow::Result<PreparedLogin> {
        let setup = &self.0.setup;
        let if_not_moved = match login_use {
            LoginUse::Look => IfNotMoved::TryAgain,
            LoginUse::SignIn | LoginUse::SignOut => IfNotMoved::LeaveBehind,
        };
        let place = if login.sandboxed {
            let (log, me) = (self.log(), self.network().machine());
            let placed = place_login(setup, log, me, harness, login.account, if_not_moved);
            Some(placed.await?)
        } else {
            None
        };
        let login_folder = match &place {
            Some(place) => Some(place.folder.clone()),
            None => login.account.map(|account| setup.login_folder(account)),
        };
        let folder = setup.data_folder.to_string_lossy().into_owned();
        let mut spec = login_spec(harness, login_folder.clone(), folder);
        let (own, shared) = (spec.login.clone(), spec.shared_login.clone());
        blocking(move || {
            own.iter().try_for_each(|it| make_private(it))?;
            shared.iter().try_for_each(|it| make_private_again(it))
        })
        .await?;
        spec.only_free_models = login.account.is_some_and(|it| self.network().is_free(it));
        let held = match (login_folder, login_use) {
            (None, _) => HeldLogin::default(),
            (Some(_), LoginUse::SignIn) => HeldLogin {
                _sandbox: match login.sandboxed {
                    true => Some(setup.sandbox.prepare_sign_in(&mut spec).await?),
                    false => None,
                },
                _place: place,
                _turn: None,
            },
            (Some(folder), LoginUse::Look | LoginUse::SignOut) => {
                let turn = turn(&folder).await?;
                if login.sandboxed {
                    setup.sandbox.prepare_login(&folder, &mut spec).await?;
                }

                HeldLogin {
                    _place: place,
                    _turn: Some(turn),
                    _sandbox: None,
                }
            }
        };

        Ok(PreparedLogin { spec, held })
    }

    /// `app` is set if an app's server starts the chat.
    /// The chat of a mention may lack a route: its prompt then pauses it and says why.
    pub async fn start(
        &self,
        start: StartChat,
        app: Option<AppId>,
        is_of_mention: bool,
    ) -> Result<Reply, CommandError> {
        if let Some(agent) = &start.agent
            && Harness::from_id(&agent.harness).is_none()
        {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                format!("Mycelium Runtime has no agent called {}", agent.harness),
            ));
        }

        let is_from_window = app.is_none() && !is_of_mention;
        let inputs = match (app, start.inputs.clone()) {
            (_, inputs) if inputs == AgentInputs::default() => None,
            (Some(app), inputs) => Some(InputsGiven { app, inputs }),
            (None, _) => {
                return Err(refusal(
                    ErrorReason::NotAllowed,
                    "Only the server of an app can give a chat instructions and an environment",
                ));
            }
        };
        if let Some(repository) = &start.repository {
            self.may_start_with(repository, &start, is_from_window)?;
        }

        let _gaining = self.network().gain_chat().await;
        let is_known = self.may_start(&start, is_of_mention).await?;
        let folder = match start.folder {
            ChatFolder::Chosen(folder) => {
                let named = folder.clone();
                match blocking(move || fs::canonicalize(named)).await {
                    Ok(found) => ChatFolder::Chosen(path_text(&found)?),
                    Err(_) if is_known => ChatFolder::Chosen(folder),
                    Err(error) => {
                        let detail = format!("The chat's folder could not be opened: {error}");
                        return Err(refusal(ErrorReason::Unavailable, detail));
                    }
                }
            }
            ChatFolder::Throwaway => ChatFolder::Throwaway,
        };
        if !is_known {
            let what_to_do = ". Start the chat with a new one";
            let place = start.place.clone();
            self.record_new(start.chat, start.group, &folder, place, what_to_do)
                .await?;
        }

        let created = ChatCreated {
            group: start.group,
            folder,
            tags: start.tags,
            route: start.route,
            agent: start.agent,
            limits: start.limits,
        };
        let chosen = start.repository;
        let chosen = chosen.map(|repository| RepositoryChosen { repository }.into());
        let mut chosen: Vec<Event> = chosen.into_iter().collect();
        if start.place != PlaceChoice::default() {
            let place = start.place;
            chosen.push(PlaceChanged { place }.into());
        }

        chosen.extend(inputs.map(Event::from));
        let (log, chat) = (self.0.log.clone(), start.chat);
        let made = blocking(move || {
            log.create_chat(chat, Term::FIRST, now(), &created)?;
            if log.state(chat)?.newest.position == Position::FIRST && !chosen.is_empty() {
                log.append(chat, Term::FIRST, now(), &chosen, None)?;
            }

            Ok(())
        });
        made.await.map_err(refused)?;
        self.0.changes.publish(chat);
        self.task(chat);
        Ok(Reply::Done)
    }

    /// Whether a chat that is here already begins with these entries. `None` if it is not
    /// here.
    pub(crate) async fn has_same(&self, chat: ChatId, entries: &[Entry]) -> Answer<Option<bool>> {
        let log = self.log();
        let existing = blocking(move || match log.state(chat) {
            Err(runtime_log::Error::ChatNotFound(_)) => Ok(None),
            Err(error) => Err(error),
            Ok(_) => read_entries(&log, chat, FollowFrom::Start).map(Some),
        });
        let existing = existing.await.map_err(refused)?;
        Ok(existing.map(|existing| existing.starts_with(entries)))
    }

    /// Saves a chat from elsewhere under its ID and in its group. Returns whether it is
    /// here now: another chat with this ID stays as it is.
    pub(crate) async fn save_imported(&self, imported: ImportedChat) -> Answer<bool> {
        let ImportedChat {
            chat,
            group,
            entries,
            ..
        } = imported;
        let lock = self.copy_lock(chat, CopyOf::Log);
        let _growing = lock.lock().await;
        let _gaining = self.network().gain_chat().await;
        if let Some(is_same) = self.has_same(chat, &entries).await? {
            return Ok(is_same);
        }

        self.network().may_host_here(group)?;
        self.search().forget(chat).await;
        let first = entries.first().map(Entry::read);
        let folder = match first {
            Some(Ok(Some(Event::ChatCreated(created)))) => created.folder,
            _ => ChatFolder::Throwaway,
        };
        self.record_new(chat, group, &folder, PlaceChoice::default(), "")
            .await?;
        let run = Run {
            term: Term::FIRST,
            after: None,
            entries,
        };
        let batch = Batch {
            term: Term::FIRST,
            runs: vec![run],
        };
        let log = self.log();
        let saved = blocking(move || log.receive(chat, Term::FIRST, &batch));
        saved.await.map_err(refused)?;
        self.0.changes.publish(chat);
        self.task(chat);
        Ok(true)
    }

    /// Has the control plane name this machine as the owner of a chat that its log does
    /// not have yet.
    async fn record_new(
        &self,
        chat: ChatId,
        group: Option<GroupId>,
        folder: &ChatFolder,
        place: PlaceChoice,
        what_to_do: &str,
    ) -> Result<(), CommandError> {
        let network = self.network();
        if network.machine().is_none() {
            return Ok(());
        }

        let change = ChatChange::create(group, folder, place);
        if network.change_chat(chat, change).await? == ChatChanged::IsDeleted {
            return Err(refusal(
                ErrorReason::ChatDeleted,
                format!("A deleted chat had this ID{what_to_do}"),
            ));
        }

        match network.right(chat) {
            Right::Owned {
                term: Term::FIRST, ..
            } => Ok(()),
            _ => Err(refusal(
                ErrorReason::Conflict,
                format!("Another machine has a chat with this ID{what_to_do}"),
            )),
        }
    }

    /// Whether the chat exists already. A new one is refused if it could not run
    /// here.
    async fn may_start(
        &self,
        start: &StartChat,
        is_of_mention: bool,
    ) -> Result<bool, CommandError> {
        let (log, chat) = (self.0.log.clone(), start.chat);
        let folder = start.folder.clone();
        let (is_known, has_folder) = blocking(move || {
            let has_folder = match &folder {
                ChatFolder::Chosen(folder) => {
                    let folder = Path::new(folder);
                    folder.is_absolute() && folder.is_dir()
                }
                ChatFolder::Throwaway => true,
            };
            (log.state(chat).is_ok(), has_folder)
        })
        .await;
        if is_known {
            return Ok(true);
        }

        if let ChatFolder::Chosen(folder) = &start.folder
            && !has_folder
        {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                format!("{folder} is not a folder on this machine. Choose one that exists"),
            ));
        }

        if is_of_mention {
            self.0.network.may_host_here(start.group)?;
        } else {
            self.0
                .network
                .may_run(start.group, start.route, start.agent.as_ref())?;
        }

        self.0.network.may_place(start.group, &start.place)?;
        let policy = start.place.policy;
        self.0
            .network
            .may_choose(start.group, &start.folder, policy, &start.limits)?;
        Ok(false)
    }

    fn may_start_with(
        &self,
        repository: &Repository,
        start: &StartChat,
        is_from_window: bool,
    ) -> Result<(), CommandError> {
        if !is_from_window {
            return Err(refusal(
                ErrorReason::NotAllowed,
                "Only a person can start a chat with a repository",
            ));
        }

        if start.folder != ChatFolder::Throwaway {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "A chat with a repository gets a folder of its own. Start it without one",
            ));
        }

        self.network().may_clone(start.group, repository)?;
        let chosen = start.place.machine.as_ref();
        chosen.map_or(Ok(()), |machine| self.network().knows_repositories(machine))
    }

    /// Like [`Reader::may_open_elsewhere`], also for a chat whose log this machine may have but
    /// did not get yet.
    pub async fn may_open_elsewhere(
        &self,
        reader: &Reader,
        chat: ChatId,
    ) -> Option<Result<(), CommandError>> {
        let may_open = reader.may_open_elsewhere(chat);
        if may_open.is_some() || !reader.can_ask_elsewhere(chat) {
            return may_open;
        }

        let log = self.log();
        let read = blocking(move || log.state(chat)).await;
        if !matches!(read, Err(runtime_log::Error::ChatNotFound(_))) {
            return None;
        }

        let group = self.network().recorded_group(chat)?;
        Some(reader.may_open(chat, group))
    }

    /// Refuses a chat that `reader` may not open. This machine need not have its log yet.
    pub async fn may_open(&self, reader: &Reader, chat: ChatId) -> Result<(), CommandError> {
        if let Some(may_open) = reader.may_open_elsewhere(chat) {
            return may_open;
        }

        let log = self.log();
        let group = match blocking(move || log.state(chat)).await {
            Ok(state) => state.group,
            Err(error) => match self.network().recorded_group(chat) {
                Some(group) => group,
                None => return Err(refused(error)),
            },
        };

        reader.may_open(chat, group)
    }

    /// The chats of this machine.
    pub async fn list(
        &self,
        reader: &Reader,
        tags: BTreeSet<Tag>,
    ) -> Result<Vec<ChatSummary>, CommandError> {
        let chats = list(self.0.log.clone(), reader, tags).await;
        chats.map_err(refused)
    }

    /// Looks only at the chats of this machine with all of these tags that `reader` may open.
    pub async fn search_here(
        &self,
        reader: Reader,
        text: String,
        tags: BTreeSet<Tag>,
        limit: u32,
    ) -> Result<Reply, CommandError> {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let is_wanted = move |chat, state: &ChatState| {
            state.tags.is_superset(&tags) && reader.may_open(chat, state.group).is_ok()
        };
        let found = self
            .search()
            .find(text, Among::EveryGroup, limit, is_wanted)
            .await?;
        Ok(Reply::Found(found.into_iter().map(|it| it.found).collect()))
    }

    /// In a network the control plane decides, for the person at this machine or at `phone`.
    /// The chat's machine hears of it from there.
    pub async fn set_place(
        &self,
        chat: ChatId,
        place: PlaceChoice,
        phone: Option<&MachineId>,
    ) -> Result<Reply, CommandError> {
        let network = self.network();
        if network.machine().is_none() || network.right(chat) == Right::Left {
            let requested = self.request(chat, Change::SetPlace(place)).await;
            return self.finish(requested).await;
        }

        let changed = match phone {
            Some(phone) => network.set_place_for(phone, chat, place).await?,
            None => {
                let change = ChatChange::SetPlace { place };
                network.change_chat(chat, change).await?
            }
        };
        if changed == ChatChanged::IsDeleted {
            return Err(refused(runtime_log::Error::ChatNotFound(chat)));
        }

        self.0.changes.publish(chat);
        Ok(Reply::Done)
    }

    /// What an app runs for a program in the chat's folder, under the chat's policy as it
    /// is now. Without a command it is the person's shell.
    pub async fn prepare_terminal(
        &self,
        chat: ChatId,
        command: Option<Vec<String>>,
    ) -> Result<Reply, CommandError> {
        if command.as_ref().is_some_and(Vec::is_empty) {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "The command needs a program",
            ));
        }

        let (mut state, mut policy) = self.may_run_for_app(chat).await?;
        if policy.is_some() {
            let hearing = self.request(chat, Change::HearCommands).await;
            self.finish(hearing).await?;
            (state, policy) = self.may_run_for_app(chat).await?;
        }

        let setup = self.setup();
        if let Some(policy) = &policy
            && let Some(problem) = setup.unusable_policy(chat, &state.folder, policy).await
        {
            return Err(refusal(ErrorReason::Unavailable, problem));
        }

        let folder = setup.folder(chat, &state.folder);
        let (looked_at, is_own) = (folder.clone(), state.folder == ChatFolder::Throwaway);
        let is_there = blocking(move || {
            if is_own {
                fs::create_dir_all(&looked_at)?;
            }

            Ok::<_, io::Error>(looked_at.is_dir())
        });
        let is_there = is_there.await.map_err(|error| {
            let problem = format!("The chat's folder could not be made: {error}");
            refusal(ErrorReason::Internal, problem)
        })?;
        if !is_there {
            return Err(refusal(
                ErrorReason::Unavailable,
                format!("The folder {} no longer exists", folder.display()),
            ));
        }

        let variables = env::vars_os().filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?))
        });
        let mut environment: BTreeMap<_, _> = variables.collect();
        environment.insert("TERM".to_owned(), "xterm-256color".to_owned());
        let shell = environment.get("SHELL").filter(|it| it.starts_with('/'));
        let shell = shell.map_or("/bin/sh", String::as_str).to_owned();
        let sandbox = &setup.sandbox;
        let display = sandbox.running_display(chat).await;
        environment.remove("WAYLAND_SOCKET");
        if policy.is_some() {
            environment.remove("WAYLAND_DISPLAY");
        } else if let Some(display) = &display {
            environment.insert("WAYLAND_DISPLAY".to_owned(), path_text(display)?);
        }

        let mut whole = Vec::new();
        if let Some(policy) = &policy {
            let program = PathBuf::from(&shell);
            let wrapper = sandbox.prepare_for_app(chat, folder.clone(), policy, program, display);
            let wrapper = wrapper.await.map_err(|error| {
                let problem = format!("The sandbox could not be prepared: {error:#}");
                refusal(ErrorReason::Internal, problem)
            })?;
            for part in wrapper {
                let part = PathBuf::from(part);
                whole.push(path_text(&part)?);
            }
        }

        whole.extend(command.unwrap_or_else(|| vec![shell]));
        Ok(Reply::App(app::Reply::Terminal(Terminal {
            program: whole.remove(0),
            arguments: whole,
            environment,
            folder: path_text(&folder)?,
        })))
    }

    /// The chat and its policy, if this machine may run something for it now.
    async fn may_run_for_app(
        &self,
        chat: ChatId,
    ) -> Result<(ChatState, Option<ChatPolicy>), CommandError> {
        let log = self.log();
        let state = blocking(move || log.state(chat)).await.map_err(refused)?;
        self.network().may_open_here(chat, state.group)?;
        if self.network().right(chat) != Right::Free {
            self.network().may_host_here(state.group)?;
        }

        match self.network().right(chat) {
            Right::Free
            | Right::Owned {
                may_start: true, ..
            } => {}
            Right::Owned { .. } => {
                return Err(refusal(
                    ErrorReason::Unavailable,
                    "This machine has to reach the control plane before it starts anything for this chat",
                ));
            }
            Right::Left | Right::NotOwned { .. } => {
                return Err(refusal(
                    ErrorReason::ChatNotFound,
                    "This chat is not on this machine",
                ));
            }
        }

        if state.repository.is_some() && !state.is_cloned {
            return Err(refusal(
                ErrorReason::Unavailable,
                "The chat's repository is not cloned yet",
            ));
        }

        let only = self.network().only_machine(chat, &state)?;
        if only.is_some() && only != self.network().machine() {
            return Err(refusal(
                ErrorReason::Unavailable,
                "Another machine was chosen for this chat",
            ));
        }

        let policy = self.network().policy(chat, &state)?;
        Ok((state, policy))
    }

    /// Whether a sandboxed command on `machine` would find this login.
    pub async fn check_login(
        &self,
        machine: MachineId,
        login: settings::Login,
    ) -> Result<(), CommandError> {
        let network = self.network();
        if network.machine().is_some_and(|me| me != machine) {
            return network.check_login_there(&machine, &login).await;
        }

        self.check_login_here(&login).await
    }

    async fn check_login_here(&self, login: &settings::Login) -> Result<(), CommandError> {
        match self.setup().sandbox.help_with_login(login).await {
            Ok(None) => Ok(()),
            Ok(Some(help)) => Err(refusal(ErrorReason::Unavailable, help)),
            Err(error) => Err(refusal(ErrorReason::Internal, error.to_string())),
        }
    }

    /// Gives the chat's task a change to make, after those it was given before.
    pub async fn request(&self, chat: ChatId, change: Change) -> RequestedChange {
        self.request_for(chat, change, None).await
    }

    async fn request_for(
        &self,
        chat: ChatId,
        change: Change,
        from: Option<MachineId>,
    ) -> RequestedChange {
        let is_deletion = change.is_deletion();
        let (answer, answered) = oneshot::channel();
        let request = Request::Change {
            change,
            from,
            answer,
        };
        let _ = self.task(chat).send(request).await;
        RequestedChange {
            chat,
            is_deletion,
            answered,
        }
    }

    /// Makes a change to a chat of this machine that `from` passed on.
    async fn change_for(
        &self,
        from: MachineId,
        chat: ChatId,
        change: Change,
    ) -> Result<(), CommandError> {
        let network = self.network();
        let is_owned = || network.owned().iter().any(|(owned, _)| *owned == chat);
        if network.machine().is_some() && !is_owned() {
            network.renew_right().await?;
        }

        let log = self.log();
        let group = match blocking(move || log.state(chat)).await {
            Ok(state) => state.group,
            Err(error) => network.recorded_group(chat).ok_or_else(|| refused(error))?,
        };
        network.may_open(group, &from)?;
        if !change.needs_right() {
            return Err(refusal(
                ErrorReason::NotAllowed,
                "Another machine cannot ask for this",
            ));
        }

        if let Some(changed) = change_on_arrival(network, &self.0.log, chat, &change).await {
            return changed;
        }

        let requested = self.request_for(chat, change, Some(from)).await;
        self.finish(requested).await.map(drop)
    }

    /// Waits until a change is on disk.
    pub async fn finish(&self, requested: RequestedChange) -> Result<Reply, CommandError> {
        let RequestedChange {
            chat,
            is_deletion,
            answered,
        } = requested;
        let result = self.result(chat, answered).await;
        if !is_deletion {
            return result;
        }

        if matches!(&result, Err(error) if error.reason == ErrorReason::ChatNotFound)
            && self.0.network.machine().is_some()
        {
            let deleted = self.0.network.change_chat(chat, ChatChange::Delete).await;
            if let Err(error) = deleted
                && error.reason != ErrorReason::ChatNotFound
            {
                return Err(error);
            }
        }

        match result {
            Err(error) if error.reason != ErrorReason::ChatNotFound => Err(error),
            _ => {
                let mut tasks = self.lock();
                if tasks.get(&chat).is_some_and(mpsc::Sender::is_closed) {
                    tasks.remove(&chat);
                }

                Ok(Reply::Done)
            }
        }
    }

    async fn result(
        &self,
        chat: ChatId,
        answered: oneshot::Receiver<Result<(), CommandError>>,
    ) -> Result<Reply, CommandError> {
        if let Ok(result) = answered.await {
            return result.map(|()| Reply::Done);
        }

        let log = self.0.log.clone();
        match blocking(move || log.state(chat)).await {
            Err(error) => Err(refused(error)),
            Ok(_) => Err(refusal(
                ErrorReason::Internal,
                "The chat stopped unexpectedly. Try again",
            )),
        }
    }

    pub fn desktop_tickets(&self) -> &Tickets {
        &self.0.tickets
    }

    /// Opens the desktop of a chat on whichever machine runs it, for a window here or of
    /// `phone`, or, if `is_server`, for the server of an app.
    pub async fn open_desktop(
        &self,
        chat: ChatId,
        is_server: bool,
        phone: Option<&MachineId>,
    ) -> Result<Viewer, CommandError> {
        let network = self.network();
        if let Some(stream) = network.desktop_stream(chat, is_server, phone).await? {
            return Ok(Viewer::Remote(stream));
        }

        let by = network.asks_here(is_server, phone)?;
        self.desktop_here(chat, by).await
    }

    async fn desktop_here(&self, chat: ChatId, by: app::OpenedBy) -> Result<Viewer, CommandError> {
        let log = self.log();
        let state = blocking(move || log.state(chat)).await.map_err(refused)?;
        self.network().may_open_by(state.group, &by)?;

        let (reply, received) = oneshot::channel();
        let request = Request::Desktop { by, reply };
        let _ = self.task(chat).send(request).await;

        let opened = received.await;
        opened.map_err(|_| refusal(ErrorReason::ChatNotFound, "The chat is no longer here"))?
    }

    /// Lets another machine show one more desktop until this is dropped.
    fn admit_desktop(&self, machine: &MachineId) -> Result<OwnedSemaphorePermit, CommandError> {
        let desktops = &self.0.desktops_elsewhere;
        let mut desktops = desktops.lock().unwrap_or_else(PoisonError::into_inner);
        let room = desktops
            .entry(machine.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(DESKTOPS_PER_MACHINE)));

        room.clone().try_acquire_owned().map_err(|_| {
            refusal(
                ErrorReason::Unavailable,
                "Too many desktops of that machine are open here. Close one first",
            )
        })
    }

    pub fn task(&self, chat: ChatId) -> mpsc::Sender<Request> {
        let mut tasks = self.lock();
        if let Some(task) = tasks.get(&chat)
            && !task.is_closed()
        {
            return task.clone();
        }

        let (requests, received) = mpsc::channel(REQUESTS_WAITING_FOR_CHAT);
        tokio::spawn(chat::run(
            chat,
            self.0.log.clone(),
            self.0.setup.clone(),
            self.0.network.clone(),
            self.0.changes.clone(),
            self.0.notifications.clone(),
            received,
        ));
        tasks.insert(chat, requests.clone());
        requests
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<ChatId, mpsc::Sender<Request>>> {
        self.0.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Brings the chats into the network once this machine is in one, and deletes
/// the copies of those that were deleted on another machine.
async fn follow_network(chats: Weak<Shared>, network: Network) {
    let mut rights = network.follow_rights();
    let mut has_joined = false;
    while let Some(chats) = chats.upgrade().map(Chats) {
        if !has_joined && network.machine().is_some() {
            match chats.join().await {
                Ok(()) => has_joined = true,
                Err(error) => eprintln!("The chats are not in the network yet: {error:#}"),
            }
        }

        has_joined &= network.machine().is_some();

        for chat in network.deleted_chats().await {
            chats.forget(chat).await;
        }

        drop(chats);
        if rights.changed().await.is_err() {
            return;
        }
    }
}

/// Takes over each chat that this machine was given in a later term than its
/// log knows. One that fails is tried again when the rights are renewed.
async fn follow_owned_chats(chats: Weak<Shared>, network: Network) {
    let mut rights = network.follow_rights();
    let arrived: Arc<Mutex<HashMap<ChatId, Term>>> = Arc::default();
    let mut arriving: HashMap<ChatId, JoinHandle<()>> = HashMap::new();
    loop {
        rights.borrow_and_update();
        arriving.retain(|_, arrival| !arrival.is_finished());
        for (chat, term) in network.owned() {
            let has_arrived = {
                let arrived = arrived.lock().unwrap_or_else(PoisonError::into_inner);
                arrived.get(&chat).is_some_and(|arrived| *arrived >= term)
            };
            if term == Term::FIRST || has_arrived || arriving.contains_key(&chat) {
                continue;
            }

            let Some(chats) = chats.upgrade().map(Chats) else {
                return;
            };
            let arrived = arrived.clone();
            let arrival = tokio::spawn(async move {
                let log = chats.log();
                let state = blocking(move || log.state(chat)).await;
                let is_here = state.is_ok_and(|state| state.newest.term >= term);
                if !is_here {
                    chats.network().held().begin(chat);
                    chats.tell_arriving(chat, term, Ok(None));
                    if let Err(error) = chats.arrive(chat, term).await {
                        eprintln!("Chat {chat} has not arrived yet: {}", error.message);
                        chats.tell_arriving(chat, term, Err(&error));
                        return;
                    }
                }

                let mut arrived = arrived.lock().unwrap_or_else(PoisonError::into_inner);
                arrived.insert(chat, term);
            });
            arriving.insert(chat, arrival);
        }

        if rights.changed().await.is_err() {
            return;
        }
    }
}

/// Looks again and again for an agent that a route or an account names, because a person may
/// install it, or sign in or out, at any time. Another agent that is slow does not hold it up.
async fn keep_inspecting(chats: Weak<Shared>, network: Network, harness: Harness) {
    let mut settings = network.follow_settings();
    loop {
        if network.harnesses_in_use().contains(&harness) {
            let Some(chats) = chats.upgrade().map(Chats) else {
                return;
            };
            chats.inspect(&[harness]).await;
        }

        let is_new = async {
            while !network.is_new(harness) {
                if settings.changed().await.is_err() {
                    return;
                }
            }
        };
        let again = match network.routing().has_unchecked_logins(harness) {
            true => INSPECT_AGAIN_AFTER,
            false => INSPECT_EVERY,
        };
        let _ = timeout(again, is_new).await;
    }
}

/// Asks every installed agent again and again for its version, because a person may update
/// one at any time.
async fn keep_asking_versions(chats: Weak<Shared>, network: Network) {
    while chats.strong_count() > 0 {
        let asked = Harness::ALL.map(async |harness| {
            let version = installed_version(harness, None).await;
            network.routing().tell_harness_version(harness, version);
        });
        join_all(asked).await;
        sleep(INSPECT_EVERY).await;
    }
}

async fn keep_looking_after_git(chats: Weak<Shared>) {
    let mut due = interval(LOOK_AFTER_GIT_EVERY);
    let Some(mut settings) = chats.upgrade().map(|it| it.network.follow_settings()) else {
        return;
    };
    loop {
        select! {
            _ = due.tick() => {}
            _ = settings.changed() => {}
        }

        let Some(chats) = chats.upgrade().map(Chats) else {
            return;
        };
        chats.look_after_git().await;
        chats.look_after_bao().await;
    }
}

async fn keep_reading_keys(chats: Weak<Shared>, network: Network) {
    let mut due = interval(LOOK_AT_KEYS_EVERY);
    let mut read: HashMap<AccountId, (Provider, Instant)> = HashMap::new();
    loop {
        due.tick().await;
        let Some(chats) = chats.upgrade().map(Chats) else {
            return;
        };
        for (account, provider) in network.saved_providers() {
            let last = read.get(&account).filter(|(key, _)| *key == provider);
            let is_refused = network.is_key_refused(account);
            let used = chats.used_keys();
            if last.is_some_and(|(_, at)| !used.is_reading_due(account, *at, is_refused)) {
                continue;
            }

            let asked_at = Instant::now();
            chats.read_key(account, provider.clone()).await;
            read.insert(account, (provider, asked_at));
        }
    }
}

async fn move_stranded_chats(chats: Weak<Shared>) {
    let mut due = interval(LOOK_FOR_STRANDED_CHATS_EVERY);
    let mut waiting = BTreeSet::new();
    loop {
        due.tick().await;
        let Some(chats) = chats.upgrade().map(Chats) else {
            return;
        };
        chats.move_stranded_chats(&mut waiting).await;
    }
}

/// Has the chats of waiting mentions started, and tells of those that were lost.
async fn keep_working_off_mentions(chats: Weak<Shared>) {
    let mut told = BTreeMap::new();
    let mut attempts = MentionAttempts::default();
    let mut passing_on = FuturesUnordered::new();
    let mut forget_at = Instant::now();
    loop {
        let Some(chats) = chats.upgrade().map(Chats) else {
            return;
        };
        let news = chats.network().follow_mentions();
        chats.network().tell_of_lost_mentions(&mut told);
        for (machine, mentions) in chats.mentions_to_pass_on(&mut attempts).await {
            passing_on.push(chats.clone().pass_on_mentions(machine, mentions));
        }

        if forget_at <= Instant::now() {
            forget_at = Instant::now() + FORGET_MENTIONS_EVERY;
            if let Err(error) = chats.network().forget_old_mentions(now()).await {
                eprintln!("Old mentions were not forgotten: {}", error.message);
            }
        }

        drop(chats);
        let passed_on = async {
            match passing_on.next().await {
                Some(machine) => machine,
                None => pending().await,
            }
        };
        tokio::select! {
            machine = passed_on => attempts.free(&machine),
            _ = timeout(LOOK_FOR_MENTIONS_EVERY, news) => {}
        }
    }
}

/// Backs up whenever it is time, or a person asks.
async fn keep_backing_up(chats: Weak<Shared>) {
    let mut attempts = Attempts::default();
    loop {
        let Some(chats) = chats.upgrade().map(Chats) else {
            return;
        };
        let wait = chats.back_up_if_due(&mut attempts).await;
        let woken = chats.backups().woken.clone();
        drop(chats);
        if timeout(wait, woken.notified()).await.is_ok() {
            attempts = Attempts::default();
        }
    }
}

async fn follow_clicks(chats: Weak<Shared>, mut clicks: mpsc::UnboundedReceiver<Chosen>) {
    while let Some(clicked) = clicks.recv().await {
        let Some(chats) = chats.upgrade().map(Chats) else {
            return;
        };
        tokio::spawn(async move {
            let Some(clicked) = chats.notifications().chosen(clicked).await else {
                return;
            };
            let change = Change::AnswerAgent {
                request: clicked.request,
                result: clicked.result.clone(),
            };
            let requested = chats.request(clicked.chat, change).await;
            let Err(error) = chats.finish(requested).await else {
                return;
            };
            let is_over = matches!(
                error.reason,
                ErrorReason::Conflict | ErrorReason::ChatNotFound
            );
            if !is_over {
                chats.notifications().not_answered(clicked, error).await;
            }
        });
    }
}

/// Copies of different chats do not wait for each other.
async fn receive_copies(chats: Weak<Shared>, mut arriving: mpsc::Receiver<CopyArriving>) {
    while let Some(arrived) = arriving.recv().await {
        let Some(chats) = chats.upgrade().map(Chats) else {
            return;
        };
        tokio::spawn(async move {
            let CopyArriving { from, copy } = arrived;
            match copy {
                Arriving::Log(copy, reply) => {
                    reply.answer(chats.receive(&from, copy).await).await;
                }
                Arriving::Session(copy, reply) => {
                    reply.answer(chats.receive_session(&from, copy).await).await;
                }
                Arriving::Folder(copy, mut stream) => {
                    let held = chats.receive_folder(&from, copy, &mut stream).await;
                    stream.answer(held).await;
                }
                Arriving::Mention(start, reply) => {
                    reply.answer(chats.start_for_mention(start).await).await;
                }
                Arriving::Change(chat, change, reply) => {
                    reply
                        .answer(chats.change_for(from, chat, change).await)
                        .await;
                }
                Arriving::Desktop(chat, by, mut stream) => {
                    let admitted = chats.admit_desktop(&from);
                    let viewer = match &admitted {
                        Ok(_) => chats.desktop_here(chat, by).await,
                        Err(error) => Err(error.clone()),
                    };
                    let Ok(reply) = serde_json::to_vec(&viewer.as_ref().map(drop)) else {
                        return;
                    };
                    let sent = write_message(&mut stream.send, &reply).await;
                    if sent.is_ok()
                        && let Ok(viewer) = viewer
                    {
                        viewer.serve_elsewhere(stream).await;
                    }
                }
                Arriving::Git(request, reply) => {
                    reply.answer(chats.answer_git(&from, request).await).await;
                }
                Arriving::GitChoice(choice, reply) => {
                    reply
                        .answer(chats.choose_git_tool(&from, &choice).await)
                        .await;
                }
                Arriving::GitRequest(request, stream) => {
                    let served = chats.serve_git_request(from, request, stream).await;
                    if let Err(error) = served {
                        eprintln!("A Git request was cut off: {error:#}");
                    }
                }
                Arriving::Bao(request, reply) => {
                    reply.answer(chats.answer_bao(&from, request).await).await;
                }
                Arriving::BaoChoice(choice, reply) => {
                    reply
                        .answer(chats.choose_bao_tool(&from, &choice).await)
                        .await;
                }
                Arriving::BaoRequest(request, stream) => {
                    let served = chats.serve_bao_request(from, request, stream).await;
                    if let Err(error) = served {
                        eprintln!("A request to OpenBao was cut off: {error:#}");
                    }
                }
                Arriving::ModelRequest(request, stream) => {
                    let served = chats.serve_model_request(from, request, stream).await;
                    if let Err(error) = served {
                        eprintln!("A model request was cut off: {error:#}");
                    }
                }
                Arriving::Phone(mut stream) => {
                    let admitted = chats.network().admit_phone(&from);
                    let Ok(reply) = serde_json::to_vec(&admitted) else {
                        return;
                    };
                    let told = write_message(&mut stream.send, &reply).await;
                    if told.is_ok() && admitted.is_ok() {
                        connection::serve_phone(stream, from, chats).await;
                    } else {
                        let _ = stream.send.shutdown().await;
                    }
                }
                Arriving::Notice(question, reply) => {
                    chats.notifications().answer(from, question, reply).await;
                }
                Arriving::Backup(question, reply) => {
                    chats.answer_about_backup(from, question, reply).await;
                }
                Arriving::SignIn(login, stream) => {
                    if let Err(error) = chats.serve_sign_in(&from, login, stream).await {
                        eprintln!("A sign-in for another machine was cut off: {error:#}");
                    }
                }
                Arriving::CheckLogin(login, reply) => {
                    let checked = match chats.network().may_sign_in_here(&from) {
                        Ok(()) => chats.check_login_here(&login).await,
                        Err(error) => Err(error),
                    };
                    reply.answer(checked).await;
                }
                Arriving::SignOut(login, reply) => {
                    reply.answer(chats.sign_out_for(&from, login).await).await;
                }
                Arriving::ReadModels(account, reply) => {
                    reply
                        .answer(chats.read_models_for(&from, account).await)
                        .await;
                }
                Arriving::Holding(chat, seen, reply) => {
                    chats.network().catch_up_with(seen).await;
                    let holding = match chats.network().may_ask_for_holding(chat, &from) {
                        Ok(()) => chats.offered(chat).await,
                        Err(error) => Err(error),
                    };
                    reply.answer(holding).await;
                }
                Arriving::FetchLog(
                    Fetch {
                        chat,
                        term,
                        seen,
                        held,
                    },
                    reply,
                ) => {
                    let missing = match chats.network().may_fetch(chat, &from, term, seen).await {
                        Ok(()) => {
                            let log = chats.log();
                            let missing = blocking(move || log.missing(chat, term, &held));
                            missing.await.map_err(refused)
                        }
                        Err(error) => Err(error),
                    };
                    reply.answer(missing).await;
                }
                Arriving::FetchSession(
                    Fetch {
                        chat,
                        term,
                        seen,
                        held,
                    },
                    reply,
                ) => {
                    let missing = match chats.network().may_fetch(chat, &from, term, seen).await {
                        Ok(()) => {
                            let log = chats.log();
                            let missing = blocking(move || log.missing_session(chat, term, &held));
                            missing.await.map_err(refused)
                        }
                        Err(error) => Err(error),
                    };
                    reply.answer(missing).await;
                }
                Arriving::FetchFolder(
                    Fetch {
                        chat,
                        term,
                        seen,
                        held,
                    },
                    stream,
                ) => {
                    if let Err(error) = chats.network().may_fetch(chat, &from, term, seen).await {
                        return stream.answer(Err(error)).await;
                    }

                    if let Err(problem) = chats.send_folder(chat, held, stream).await {
                        eprintln!("The folder of chat {chat} was not sent: {problem}");
                    }
                }
                Arriving::FolderSize(
                    Fetch {
                        chat,
                        term,
                        seen,
                        held,
                    },
                    reply,
                ) => {
                    let size = async {
                        chats.network().may_fetch(chat, &from, term, seen).await?;
                        let measured = chats.folder_size(chat, held).await;
                        measured.map_err(|problem| refusal(ErrorReason::Unavailable, problem))
                    };
                    reply.answer(size.await).await;
                }
            }
        });
    }
}

/// How long the check of all logins of an agent may take. Vibe can take half a minute to
/// say its first word on a busy machine.
fn checked_within(harness: Harness) -> Duration {
    match harness {
        Harness::Vibe => Duration::from_secs(90),
        _ => Duration::from_secs(30),
    }
}

fn not_usable(harness: Harness, help: String) -> HarnessSummary {
    HarnessSummary {
        harness: HarnessId::new(harness.id()),
        account: None,
        sandboxed: false,
        name: harness.name().to_owned(),
        state: HarnessState::NotInstalled { help },
        takes_images: true,
        models: Vec::new(),
    }
}

/// For a program that only looks after a login or its sessions.
pub(crate) fn login_spec(harness: Harness, login: Option<PathBuf>, folder: String) -> Spec {
    let shared_login = login.as_deref();
    let shared_login = shared_login.and_then(|login| Setup::shared_login(harness, login));
    Spec {
        harness,
        program: None,
        wrapper: Vec::new(),
        port: None,
        login,
        hidden_login: None,
        shared_login,
        only_free_models: false,
        provider: None,
        web_search: true,
        model: None,
        effort: None,
        options: Vec::new(),
        shared_settings: MainSettings::default(),
        settings: HarnessSettings::default(),
        instructions: None,
        environment: BTreeMap::new(),
        git: BTreeMap::new(),
        folder,
        start: Start::New,
        moved: None,
        mcp_servers: Vec::new(),
    }
}
