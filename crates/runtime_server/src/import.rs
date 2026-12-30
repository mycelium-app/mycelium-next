//! Imports chats in the background, from Mycelium or from the agents on this machine.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    env, fs, io, mem,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use runtime_harness::{
    harness::Harness,
    stored_sessions::{StoredSession, StoredSessions, has_sessions, remove_folder},
};
use runtime_import::{ImportedChat, Session, images, read, read_session};
use runtime_log::Log;
use runtime_protocol::{
    command::{CommandError, ErrorReason, FollowFrom, Reply},
    id::{ChatId, GroupId, HarnessId, MachineId, SessionId, Timestamp},
    import::{
        Collection, FILES, Found, PICTURES, Place, Problem, ProblemKind, QUEUED_MESSAGES, Request,
        Run, RunState, SignIn, Source, Start, Status, TOOL_OUTPUTS, UNKNOWN_QUEUE,
    },
    log::Event,
    mycelium::Answer as ToApp,
    raw::RawJson,
    settings::{Group, GroupPolicy, SettingId},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::Mutex as AsyncMutex,
    time::{Instant, sleep_until, timeout},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    blocking::blocking,
    chat::read_entries,
    chats::Chats,
    files::write_private,
    folders::make_private,
    mycelium::{self, ListedGroup, Login, SignInAttempt},
    refusal::{refusal, refused},
};

mod rules;

/// What a person is told about. Everything else that is left out, such as how many tokens
/// an answer took, is not part of what was said.
const REPORTED: [&str; 5] = [
    PICTURES,
    FILES,
    QUEUED_MESSAGES,
    UNKNOWN_QUEUE,
    TOOL_OUTPUTS,
];
/// How a group looks until a person chooses.
const NEW_GROUP_LOOK: (&str, &str) = ("house", "pink");

/// Another machine made or changed the group, and this one is about to hear of it.
const LOOK_FOR_GROUP_EVERY: Duration = Duration::from_secs(1);
/// How long Runtime keeps a login after it was last used.
const KEEP_UNUSED: Duration = Duration::from_secs(30 * 60);
/// How long a stop of the server waits for the chat that is being saved.
const SAVE_WITHIN: Duration = Duration::from_secs(10);

type Answer<T> = Result<T, CommandError>;

/// The import of this machine. One runs at a time.
pub struct Imports {
    state: Mutex<State>,
    /// Holds the newest run, without anything that was said in a chat.
    file: PathBuf,
    /// Held while the file changes, so that an older run never replaces a newer one.
    saving: AsyncMutex<()>,
    /// Copies of the agents' sessions. Empty while no import reads them.
    copies: PathBuf,
    /// The logins that Mycelium is being told to forget.
    ending: TaskTracker,
}

#[derive(Default)]
struct State {
    sign_in: SignIn,
    login: Option<Login>,
    login_used_at: Option<Instant>,
    /// Cancelled when the sign-in that waits is given up.
    waiting: CancellationToken,
    /// Cancelled when nobody waits for the list of chats any more.
    finding: CancellationToken,
    run: Option<Run>,
    running: Option<Running>,
    /// Where each chat was when a person was shown the list.
    listed: HashMap<ChatId, Option<GroupId>>,
    /// The server stops, so the saved run stays one that was cut off.
    is_closing: bool,
}

#[derive(Clone)]
struct Running {
    uses_login: bool,
    stop: CancellationToken,
    has_ended: CancellationToken,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    uses_login: bool,
    run: Run,
}

enum Work {
    Mycelium {
        login: Login,
        chats: BTreeSet<ChatId>,
        listed: HashMap<ChatId, Option<GroupId>>,
    },
    Agent {
        harness: HarnessId,
        sessions: BTreeSet<String>,
        group: Option<GroupId>,
    },
}

/// Why an import ended before every chat was tried.
enum Ended {
    Stopped,
    /// Mycelium does not take the login any more.
    SignedOut,
    Failed(String),
}

impl From<mycelium::Problem> for Ended {
    fn from(problem: mycelium::Problem) -> Self {
        match problem {
            mycelium::Problem::SignedOut => Self::SignedOut,
            _ => Self::Failed(problem.to_string()),
        }
    }
}

impl Imports {
    /// Ends what an import of an earlier server left behind.
    pub fn open(data_folder: &Path) -> Self {
        let file = data_folder.join("import.json");
        let copies = data_folder.join("import");
        if let Err(error) = remove_folder(&copies) {
            eprintln!("The copies of an earlier import could not be removed: {error}");
        }

        let imports = Self {
            state: Mutex::default(),
            file,
            saving: AsyncMutex::default(),
            copies,
            ending: TaskTracker::new(),
        };
        let saved = fs::read(&imports.file).ok();
        let saved = saved.and_then(|saved| serde_json::from_slice::<Saved>(&saved).ok());
        if let Some(mut saved) = saved {
            if saved.run.state == RunState::Running {
                let reason = if saved.uses_login {
                    "Mycelium Runtime was restarted and no longer has the sign-in to Mycelium. The chats that were imported are kept. Sign in again to import the others"
                } else {
                    "Mycelium Runtime was restarted. The chats that were imported are kept. Start the import again for the others"
                };
                saved.run.state = RunState::Failed(reason.to_owned());
                save(&imports.file, &saved);
            }

            imports.state().run = Some(saved.run);
        }

        imports
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn save_run(&self) {
        let _saving = self.saving.lock().await;
        let saved = {
            let state = self.state();
            if state.is_closing {
                return;
            }

            let running = state.running.as_ref();
            let uses_login = running.is_some_and(|running| running.uses_login);
            state.run.clone().map(|run| Saved { uses_login, run })
        };
        let file = self.file.clone();
        if let Some(saved) = saved {
            blocking(move || save(&file, &saved)).await;
        }
    }

    /// Gives up a sign-in that waits, and a login that no import uses.
    fn forget_login(&self) {
        let login = {
            let mut state = self.state();
            state.waiting.cancel();
            state.finding.cancel();
            if state.login_is_used() {
                return;
            }

            state.sign_in = SignIn::SignedOut;
            state.login.take()
        };
        self.end(login);
    }

    fn end(&self, login: Option<Login>) {
        if let Some(login) = login {
            self.ending.spawn(login.end());
        }
    }

    /// Ends the login and the import when the server stops. The next server then says
    /// that the import was cut off.
    async fn close(&self) {
        let running = {
            let mut state = self.state();
            state.is_closing = true;
            state.waiting.cancel();
            state.finding.cancel();
            state.running.clone()
        };
        if let Some(running) = running {
            running.stop.cancel();
            let _ = timeout(SAVE_WITHIN, running.has_ended.cancelled()).await;
        }

        let login = self.state().login.take();
        self.end(login);
        self.ending.close();
        self.ending.wait().await;
    }

    fn login(&self) -> Answer<Login> {
        self.login_if_signed_in().ok_or_else(signed_out)
    }

    pub fn login_if_signed_in(&self) -> Option<Login> {
        let mut state = self.state();
        state.login_used_at = Some(Instant::now());
        state.login.clone()
    }

    /// What an app hears of a problem. An error is for a person to read.
    pub fn answer_problem(&self, problem: &mycelium::Problem) -> Answer<ToApp> {
        let refused = self.refuse(problem);
        match problem {
            mycelium::Problem::SignedOut => Ok(ToApp::SignedOut),
            mycelium::Problem::TooOld => Ok(ToApp::MyceliumIsTooOld),
            _ => Err(refused),
        }
    }

    /// Refuses with the problem, and forgets a login that Mycelium does not take any more.
    fn refuse(&self, problem: &mycelium::Problem) -> CommandError {
        if matches!(problem, mycelium::Problem::SignedOut) {
            let mut state = self.state();
            if !state.login_is_used() && state.login.is_some() {
                state.sign_in = SignIn::Failed(problem.to_string());
                self.end(state.login.take());
            }
        }

        let reason = match problem {
            mycelium::Problem::NoAddress | mycelium::Problem::NotSafe => {
                ErrorReason::InvalidRequest
            }
            mycelium::Problem::SignedOut => ErrorReason::NotAllowed,
            _ => ErrorReason::Unavailable,
        };
        refusal(reason, problem.to_string())
    }
}

impl State {
    fn login_is_used(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.uses_login)
    }

    /// Never while an import uses it.
    fn login_ends_at(&self) -> Instant {
        let used_at = self.login_used_at.filter(|_| !self.login_is_used());
        used_at.unwrap_or_else(Instant::now) + KEEP_UNUSED
    }
}

impl Chats {
    /// Does what a person on this machine asks. An import that was started goes on
    /// without them.
    pub async fn import(&self, request: Request) -> Answer<Reply> {
        match request {
            Request::Read => {}
            Request::SignIn { address } => self.sign_in_to_mycelium(&address).await?,
            Request::CancelSignIn => self.imports().forget_login(),
            Request::Find(source) => {
                let found = self.while_wanted(self.find_chats(source)).await;
                return found.map(Reply::ChatsToImport);
            }
            Request::FindRules => {
                let found = self.while_wanted(self.find_rules()).await;
                return found.map(Reply::RulesToImport);
            }
            Request::ImportRules { groups } => {
                return self.import_rules(groups).await.map(Reply::RulesImported);
            }
            Request::Start(start) => self.start_import(start)?,
            Request::Stop => {
                let running = self.imports().state().running.clone();
                if let Some(running) = running {
                    running.stop.cancel();
                    running.has_ended.cancelled().await;
                }
            }
            Request::Dismiss => self.dismiss_import().await?,
        }

        let agents = blocking(agents_with_sessions).await;
        let state = self.imports().state();
        Ok(Reply::ChatImport(Status {
            agents,
            sign_in: state.sign_in.clone(),
            run: state.run.clone(),
        }))
    }

    /// Ends the import and its login before the server stops.
    pub async fn close_import(&self) {
        self.imports().close().await;
    }

    /// From here on only this sign-in can give Runtime a login, until it is given up.
    async fn sign_in_to_mycelium(&self, address: &str) -> Answer<()> {
        let given_up = CancellationToken::new();
        let unused = {
            let mut state = self.imports().state();
            if state.login_is_used() {
                return Err(another_import());
            }

            mem::replace(&mut state.waiting, given_up.clone()).cancel();
            state.finding.cancel();
            state.sign_in = SignIn::SignedOut;
            state.login.take()
        };
        self.imports().end(unused);
        let attempt = SignInAttempt::begin(address).await;
        let attempt = attempt.map_err(|problem| self.imports().refuse(&problem))?;
        {
            let mut state = self.imports().state();
            if given_up.is_cancelled() {
                return Ok(());
            }

            state.sign_in = SignIn::Waiting(attempt.page());
        }

        let chats = self.clone();
        tokio::spawn(async move {
            let signed_in = tokio::select! {
                biased;
                signed_in = attempt.finish() => signed_in,
                () = given_up.cancelled() => return,
            };
            let unwanted = {
                let mut state = chats.imports().state();
                match signed_in {
                    Ok(login) if given_up.is_cancelled() => Some(login),
                    Ok(login) => {
                        let address = login.address().to_owned();
                        state.sign_in = SignIn::SignedIn { address };
                        state.login_used_at = Some(Instant::now());
                        state.login.replace(login)
                    }
                    Err(problem) => {
                        if !given_up.is_cancelled() {
                            state.sign_in = SignIn::Failed(problem.to_string());
                        }

                        None
                    }
                }
            };
            chats.imports().end(unwanted);
            let mut ends_at = Instant::now() + KEEP_UNUSED;
            while ends_at > Instant::now() {
                tokio::select! {
                    () = given_up.cancelled() => return,
                    () = sleep_until(ends_at) => {}
                }
                ends_at = chats.imports().state().login_ends_at();
            }

            chats.imports().forget_login();
        });
        Ok(())
    }

    /// Ends the list that was asked for before, and is ended by the next one.
    async fn while_wanted<T>(&self, finding: impl Future<Output = Answer<T>>) -> Answer<T> {
        let wanted = CancellationToken::new();
        let earlier = mem::replace(&mut self.imports().state().finding, wanted.clone());
        earlier.cancel();
        let found = unless_stopped(&wanted, finding).await;
        found.unwrap_or_else(|_| {
            let ended = "Nobody waits for this list any more";
            Err(refusal(ErrorReason::Conflict, ended))
        })
    }

    async fn find_chats(&self, source: Source) -> Answer<Vec<Collection>> {
        match source {
            Source::Mycelium => {
                let login = self.imports().login()?;
                let found = tokio::try_join!(login.groups(), login.chats());
                let (groups, chats) = found.map_err(|problem| self.imports().refuse(&problem))?;
                let listed = chats.iter().map(|chat| (chat.id, chat.group_id)).collect();
                self.imports().state().listed = listed;
                Ok(self.by_group(groups, chats))
            }
            Source::Agent(harness) => {
                let opened = self.open_sessions(&harness).await?;
                let sessions = self.sessions_of_person(opened.sessions()).await?;
                Ok(by_folder(sessions))
            }
        }
    }

    fn by_group(
        &self,
        groups: Vec<ListedGroup>,
        chats: Vec<mycelium::ListedChat>,
    ) -> Vec<Collection> {
        let named: BTreeSet<GroupId> = groups.iter().map(|group| group.id).collect();
        let mut by_group: BTreeMap<Option<GroupId>, Vec<Found>> = BTreeMap::new();
        for chat in chats {
            let group = chat.group_id.filter(|group| named.contains(group));
            by_group.entry(group).or_default().push(Found {
                id: chat.id.to_string(),
                title: chat.title,
                last_used: Some(timestamp(chat.updated_at)),
            });
        }

        let places = self.places_of(groups).into_iter();
        let collections = places.filter_map(|(group, place)| {
            let chats = by_group.remove(&group)?;
            Some(Collection { place, chats })
        });
        collections.collect()
    }

    /// These groups of Mycelium, and No Group last.
    fn places_of(&self, groups: Vec<ListedGroup>) -> Vec<(Option<GroupId>, Place)> {
        let known = self.network().settings().unwrap_or_default();
        let known: BTreeSet<GroupId> = known
            .into_iter()
            .filter_map(|(id, _)| match id {
                SettingId::Group(group) => group,
                _ => None,
            })
            .collect();
        let places = groups.into_iter().map(|group| {
            let place = Place::Group {
                group: group.id,
                name: group.name,
                is_new: !known.contains(&group.id),
            };
            (Some(group.id), place)
        });
        places.chain([(None, Place::NoGroup)]).collect()
    }

    async fn open_sessions(&self, harness: &HarnessId) -> Answer<StoredSessions> {
        let harness = Harness::from_id(harness).ok_or_else(|| {
            let unknown = "Runtime cannot read the chats of this agent";
            refusal(ErrorReason::InvalidRequest, unknown)
        })?;
        let copies = self.imports().copies.clone();
        let made = blocking({
            let copies = copies.clone();
            move || make_private(&copies)
        });
        let failed = |error: String| refusal(ErrorReason::Unavailable, error);
        made.await.map_err(|error| failed(format!("{error:#}")))?;
        let environment = env::vars_os().collect();
        let opened = StoredSessions::open(harness, None, &environment, &copies).await;
        opened.map_err(|error| failed(error.to_string()))
    }

    /// Leaves out the sessions of Runtime's own chats, which are here already.
    async fn sessions_of_person(&self, sessions: &[StoredSession]) -> Answer<Vec<StoredSession>> {
        let own = self.own_sessions().await.map_err(refused)?;
        let data_folder = self.setup().data_folder.clone();
        let sessions = sessions.iter().filter(|session| {
            !own.contains(&session.id) && !Path::new(&session.folder).starts_with(&data_folder)
        });
        Ok(sessions.cloned().collect())
    }

    /// Every session that a chat ever had. Those of imported chats are not among them.
    /// Reads chat by chat, because a stop of the server waits for a read that has begun.
    async fn own_sessions(&self) -> runtime_log::Result<BTreeSet<SessionId>> {
        let log = self.log();
        let chats = blocking(move || log.chats(&BTreeSet::new())).await?;
        let mut sessions = BTreeSet::new();
        for (chat, _) in chats {
            let log = self.log();
            sessions.extend(blocking(move || sessions_of(&log, chat)).await?);
        }

        Ok(sessions)
    }

    fn start_import(&self, start: Start) -> Answer<()> {
        let mut state = self.imports().state();
        if state.running.is_some() || state.is_closing {
            return Err(another_import());
        }

        let (work, total) = match start {
            Start::Mycelium { chats } => {
                let total = chats.len();
                let login = state.login.clone().ok_or_else(signed_out)?;
                let work = Work::Mycelium {
                    login: login.for_import(),
                    chats,
                    listed: mem::take(&mut state.listed),
                };
                (work, total)
            }
            Start::Agent {
                harness,
                sessions,
                group,
            } => {
                self.network().may_host_here(group)?;
                let total = sessions.len();
                let work = Work::Agent {
                    harness,
                    sessions,
                    group,
                };
                (work, total)
            }
        };
        let running = Running {
            uses_login: matches!(work, Work::Mycelium { .. }),
            stop: CancellationToken::new(),
            has_ended: CancellationToken::new(),
        };
        state.run = Some(Run {
            total,
            done: 0,
            imported: 0,
            state: RunState::Running,
            problems: Vec::new(),
        });
        state.running = Some(running.clone());
        state.finding.cancel();
        drop(state);
        let chats = self.clone();
        tokio::spawn(async move {
            let (importing, stop) = (chats.clone(), running.stop.clone());
            let ended = tokio::spawn(async move { importing.run_import(work, &stop).await });
            let ended = ended.await;
            let is_signed_out = matches!(ended, Ok(Err(Ended::SignedOut)));
            let ended = match ended {
                Ok(Ok(())) => RunState::Finished,
                Ok(Err(Ended::Stopped)) => RunState::Stopped,
                Ok(Err(Ended::SignedOut)) => {
                    RunState::Failed(mycelium::Problem::SignedOut.to_string())
                }
                Ok(Err(Ended::Failed(reason))) => RunState::Failed(reason),
                Err(_) => {
                    let reason = "The import ended because of an error in Mycelium Runtime. The chats that were imported are kept";
                    RunState::Failed(reason.to_owned())
                }
            };
            chats.end_import(&running, ended, is_signed_out).await;
        });
        Ok(())
    }

    async fn end_import(&self, running: &Running, ended: RunState, is_signed_out: bool) {
        let login = {
            let mut state = self.imports().state();
            if let Some(run) = &mut state.run {
                run.state = ended;
            }

            state.running = None;
            if running.uses_login {
                state.login_used_at = Some(Instant::now());
            }

            if is_signed_out {
                state.sign_in = SignIn::Failed(mycelium::Problem::SignedOut.to_string());
                state.login.take()
            } else {
                None
            }
        };
        self.imports().end(login);
        self.imports().save_run().await;
        running.has_ended.cancel();
    }

    async fn dismiss_import(&self) -> Answer<()> {
        let _saving = self.imports().saving.lock().await;
        {
            let mut state = self.imports().state();
            if state.running.is_some() {
                return Err(another_import());
            }

            state.run = None;
        }

        let file = self.imports().file.clone();
        match blocking(move || fs::remove_file(file)).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(refusal(ErrorReason::Internal, error.to_string()))
            }
            _ => Ok(()),
        }
    }

    async fn run_import(&self, work: Work, stop: &CancellationToken) -> Result<(), Ended> {
        self.imports().save_run().await;
        match work {
            Work::Mycelium {
                login,
                chats,
                listed,
            } => {
                self.import_from_mycelium(&login, chats, &listed, stop)
                    .await
            }
            Work::Agent {
                harness,
                sessions,
                group,
            } => {
                self.import_from_agent(&harness, sessions, group, stop)
                    .await
            }
        }
    }

    async fn import_from_mycelium(
        &self,
        login: &Login,
        chats: BTreeSet<ChatId>,
        listed: &HashMap<ChatId, Option<GroupId>>,
        stop: &CancellationToken,
    ) -> Result<(), Ended> {
        let found = async { tokio::try_join!(login.groups(), login.chats()) };
        let found = unless_stopped(stop, found).await?;
        let (groups, found) = found?;
        let groups: HashMap<GroupId, String> =
            groups.into_iter().map(|it| (it.id, it.name)).collect();
        let mut titles: HashMap<ChatId, String> =
            found.into_iter().map(|it| (it.id, it.title)).collect();
        for chat in chats {
            let read = unless_stopped(stop, read_chat(login, chat)).await?;
            let problem = match read {
                Ok(imported) if listed.get(&chat).is_some_and(|it| *it != imported.group) => {
                    let moved = "This chat was moved to another group in Mycelium. Open the list again to choose it there";
                    Some(ProblemKind::Failed(moved.to_owned()))
                }
                Ok(imported) => self.keep(imported, &groups).await,
                Err(Unread::All(problem)) => return Err(problem.into()),
                Err(Unread::One(reason)) => Some(ProblemKind::Failed(reason)),
            };
            let title = titles.remove(&chat).unwrap_or_default();
            self.count(chat.to_string(), title, problem).await;
        }

        Ok(())
    }

    async fn import_from_agent(
        &self,
        harness: &HarnessId,
        mut wanted: BTreeSet<String>,
        group: Option<GroupId>,
        stop: &CancellationToken,
    ) -> Result<(), Ended> {
        let opened = unless_stopped(stop, self.open_sessions(harness)).await?;
        let mut opened = opened.map_err(|error| Ended::Failed(error.message))?;
        let mut listed = opened.sessions().to_vec();
        listed.retain(|session| wanted.remove(session.id.as_str()));
        for StoredSession {
            id,
            folder,
            title,
            updated_at,
        } in listed
        {
            let updates = unless_stopped(stop, opened.read(&id)).await?;
            let session = Session {
                harness: harness.clone(),
                id: id.clone(),
                group,
                folder,
                title: title.clone(),
                updated_at: updated_at.unwrap_or(Timestamp(0)),
            };
            let problem = match updates {
                Ok(updates) => {
                    let read = blocking(move || read_session(&session, updates, BTreeSet::new()));
                    match read.await {
                        Ok(imported) => self.keep(imported, &HashMap::new()).await,
                        Err(error) => Some(ProblemKind::Failed(error.to_string())),
                    }
                }
                Err(error) => Some(ProblemKind::Failed(error.to_string())),
            };
            self.count(id.to_string(), title, problem).await;
        }

        for gone in wanted {
            let reason = "The agent does not have this chat any more".to_owned();
            self.count(gone, String::new(), Some(ProblemKind::Failed(reason)))
                .await;
        }

        Ok(())
    }

    /// Returns what a person has to know about it, if anything.
    async fn keep(
        &self,
        imported: ImportedChat,
        groups: &HashMap<GroupId, String>,
    ) -> Option<ProblemKind> {
        let mut left_out = imported.left_out.clone();
        left_out.retain(|kind, _| REPORTED.contains(&kind.as_str()));
        let is_here = async {
            let known = self.has_same(imported.chat, &imported.entries).await?;
            if let Some(is_same) = known {
                return Ok(is_same);
            }

            let made = match imported.group {
                Some(group) if self.make_group(group, groups.get(&group)).await? => Some(group),
                _ => None,
            };
            let saved = self.save_imported(imported).await;
            if let Some(group) = made
                && !matches!(saved, Ok(true))
            {
                let unused = vec![(SettingId::Group(Some(group)), None)];
                let _ = self.network().change_settings(unused, Vec::new()).await;
            }

            saved
        };
        match is_here.await {
            Ok(true) if left_out.is_empty() => None,
            Ok(true) => Some(ProblemKind::LeftOut(left_out)),
            Ok(false) => Some(ProblemKind::AlreadyHereAndDifferent),
            Err(CommandError { message, .. }) => Some(ProblemKind::Failed(message)),
        }
    }

    /// Returns what was in the way, or nothing once the group is here. Refuses a group
    /// that Mycelium does not have.
    pub async fn make_group_of_mycelium(&self, group: GroupId) -> Answer<Option<ToApp>> {
        let Some(login) = self.imports().login_if_signed_in() else {
            return Ok(Some(ToApp::SignedOut));
        };
        let groups = match login.groups().await {
            Ok(groups) => groups,
            Err(problem) => return self.imports().answer_problem(&problem).map(Some),
        };
        let found = groups.into_iter().find(|it| it.id == group);
        let found = found.ok_or_else(|| {
            let unknown = "Mycelium does not have this group any more";
            refusal(ErrorReason::InvalidRequest, unknown)
        })?;
        self.make_group(group, Some(&found.name)).await?;
        Ok(None)
    }

    /// Makes the group if it does not exist here. Returns whether it was made.
    async fn make_group(&self, group: GroupId, name: Option<&String>) -> Answer<bool> {
        let network = self.network();
        let machine = network.machine().ok_or_else(no_groups)?;
        let id = SettingId::Group(Some(group));
        let is_known = || -> Result<bool, CommandError> {
            let known = network.settings()?;
            Ok(known.iter().any(|(known, _)| *known == id))
        };
        if is_known()? {
            return Ok(false);
        }

        let name = name.cloned().ok_or_else(|| {
            let nameless = "Mycelium does not name the group of this chat";
            refusal(ErrorReason::InvalidRequest, nameless)
        })?;
        let settings = RawJson::of(&new_group(group, name, machine));
        let settings =
            settings.map_err(|error| refusal(ErrorReason::Internal, error.to_string()))?;
        let mut news = network.follow_settings();
        while !is_known()? {
            let changes = vec![(id.clone(), Some(settings.clone()))];
            let made = network.change_settings(changes, vec![(id.clone(), None)]);
            match made.await {
                Err(error) if error.reason == ErrorReason::Changed => {
                    let _ = timeout(LOOK_FOR_GROUP_EVERY, news.changed()).await;
                }
                made => return made.map(|()| true),
            }
        }

        Ok(false)
    }

    async fn count(&self, id: String, title: String, problem: Option<ProblemKind>) {
        {
            let mut state = self.imports().state();
            let Some(run) = &mut state.run else {
                return;
            };
            let is_failure = |kind: &ProblemKind| !matches!(kind, ProblemKind::LeftOut(_));
            let has_failed = problem.as_ref().is_some_and(is_failure);
            run.done += 1;
            run.imported += usize::from(!has_failed);
            if let Some(kind) = problem {
                let failures = run.problems.partition_point(|it| is_failure(&it.kind));
                let place = if has_failed {
                    failures
                } else {
                    run.problems.len()
                };
                run.problems.insert(place, Problem { id, title, kind });
            }
        }

        self.imports().save_run().await;
    }
}

/// How far the problem of one chat reaches.
enum Unread {
    One(String),
    All(mycelium::Problem),
}

impl From<mycelium::Problem> for Unread {
    fn from(problem: mycelium::Problem) -> Self {
        if problem.is_general() {
            Self::All(problem)
        } else {
            Self::One(problem.to_string())
        }
    }
}

async fn read_chat(login: &Login, chat: ChatId) -> Result<ImportedChat, Unread> {
    let conversation = login.chat(chat).await?;
    let events = login.events(chat).await?;
    let mut pictures = BTreeMap::new();
    for digest in images(&events) {
        if let Some(picture) = login.picture(&digest).await? {
            pictures.insert(digest, picture);
        }
    }

    let imported = blocking(move || read(&conversation, &events, &pictures, BTreeSet::new()));
    imported
        .await
        .map_err(|error| Unread::One(error.to_string()))
}

async fn unless_stopped<T>(
    stop: &CancellationToken,
    work: impl Future<Output = T>,
) -> Result<T, Ended> {
    tokio::select! {
        biased;
        () = stop.cancelled() => Err(Ended::Stopped),
        done = work => Ok(done),
    }
}

/// Allows its agents what a group that a person has just made does, on this machine.
fn new_group(group: GroupId, name: String, machine: MachineId) -> Group {
    let (icon, colour) = NEW_GROUP_LOOK;
    Group {
        name,
        icon: icon.to_owned(),
        colour: colour.to_owned(),
        machines: [machine].into(),
        move_when_offline: false,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: BTreeSet::new(),
        default_route: None,
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: [Some(group)].into(),
    }
}

fn agents_with_sessions() -> Vec<HarnessId> {
    let environment = env::vars_os().collect();
    let agents = Harness::ALL.into_iter().filter(|harness| {
        has_sessions(*harness, &environment) && harness.find_program(None).is_ok()
    });
    agents.map(|it| HarnessId::new(it.id())).collect()
}

fn sessions_of(log: &Log, chat: ChatId) -> runtime_log::Result<Vec<SessionId>> {
    let entries = match read_entries(log, chat, FollowFrom::Start) {
        Err(runtime_log::Error::ChatNotFound(_)) => return Ok(Vec::new()),
        entries => entries?.into_iter(),
    };
    let entries = entries.filter(|entry| entry.kind == "session_ready");
    let sessions = entries.filter_map(|entry| match entry.read() {
        Ok(Some(Event::SessionReady(ready))) => Some(ready.session),
        _ => None,
    });
    Ok(sessions.collect())
}

/// The folder that was used last comes first.
fn by_folder(sessions: Vec<StoredSession>) -> Vec<Collection> {
    let mut folders: Vec<(String, Vec<Found>)> = Vec::new();
    for session in sessions {
        let found = Found {
            id: session.id.to_string(),
            title: session.title,
            last_used: session.updated_at,
        };
        match folders.iter_mut().find(|(it, _)| *it == session.folder) {
            Some((_, chats)) => chats.push(found),
            None => folders.push((session.folder, vec![found])),
        }
    }

    let collections = folders.into_iter().map(|(folder, chats)| Collection {
        place: Place::Folder(folder),
        chats,
    });
    collections.collect()
}

fn save(file: &Path, saved: &Saved) {
    let written = serde_json::to_vec(saved).map_err(anyhow::Error::from);
    let written = written.and_then(|saved| write_private(file, &saved));
    if let Err(error) = written {
        eprintln!("How far the import is could not be saved: {error:#}");
    }
}

fn timestamp(at: jiff::Timestamp) -> Timestamp {
    Timestamp(u64::try_from(at.as_millisecond()).unwrap_or_default())
}

fn signed_out() -> CommandError {
    refusal(ErrorReason::NotAllowed, "Sign in to Mycelium first")
}

fn no_groups() -> CommandError {
    let no_network =
        "This machine is in no network yet, so it has no groups. Create or join a network first";
    refusal(ErrorReason::Unavailable, no_network)
}

fn another_import() -> CommandError {
    refusal(
        ErrorReason::Conflict,
        "An import is running. Wait until it ends, or stop it",
    )
}

#[cfg(test)]
mod tests {
    use tokio::time::advance;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_login_ends_half_an_hour_after_its_last_use_and_never_during_an_import() {
        let mut state = State {
            login_used_at: Some(Instant::now()),
            ..State::default()
        };
        let first_end = Instant::now() + KEEP_UNUSED;
        advance(KEEP_UNUSED / 2).await;
        assert_eq!(state.login_ends_at(), first_end);

        state.login_used_at = Some(Instant::now());

        assert_eq!(state.login_ends_at(), first_end + KEEP_UNUSED / 2);
        state.running = Some(Running {
            uses_login: true,
            stop: CancellationToken::new(),
            has_ended: CancellationToken::new(),
        });
        advance(KEEP_UNUSED * 2).await;
        assert!(state.login_ends_at() > Instant::now());
        state.running = None;
        assert!(state.login_ends_at() < Instant::now());
    }
}
