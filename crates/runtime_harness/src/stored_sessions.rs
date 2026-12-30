//! Reads the sessions that a person's agent keeps on this machine, for an import.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Weak},
    time::{Duration, SystemTime},
};

use agent_client_protocol::v2::schema;
use runtime_protocol::{
    id::{SessionId, Timestamp},
    raw::RawJson,
};
use rusqlite::{Connection as Database, OptionalExtension, params};
use rustix::fs::statvfs;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    task,
    time::timeout,
};

use crate::{
    conversation::initialize_params,
    harness::{Harness, ProgramMissing},
    login::{LoginError, opencode_databases, remove_login},
    needs::{own_folder, variable},
    opencode_folder::WITHOUT_PROJECT,
    private_folder::private_folder,
    process_group::ProcessGroup,
    setup::{OPENCODE_CONFIG, opencode_apart_from_others},
    stored::StoredUpdates,
    version_1,
    wire::{self, Envelope},
};

/// Vibe can take half a minute to say its first word on a busy machine.
const PATIENCE: Duration = Duration::from_secs(90);
const GRACE: Duration = Duration::from_secs(5);
/// How often a database is copied again because its agent wrote to it meanwhile.
const COPIES: usize = 5;
/// Nothing listens here, so an agent that reads its sessions can ask no model.
const NOWHERE: &str = "http://127.0.0.1:1/v1";
const NOBODY: &str = "nobody";
/// Stays free beside a copy, so that nothing else on the machine runs out of space.
const KEEP_FREE: u64 = 1_000_000_000;

#[derive(Debug, Error)]
pub enum StoredSessionsError {
    #[error(transparent)]
    ProgramMissing(#[from] ProgramMissing),
    #[error(transparent)]
    Login(#[from] LoginError),
    #[error("the sessions could not be read: {0}")]
    Io(#[from] io::Error),
    #[error("the copy of the sessions could not be read: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("{0} writes to its sessions all the time. Close it, then try again")]
    Busy(&'static str),
    #[error("these sessions are from a version of {0} that cannot be read")]
    OtherVersion(&'static str),
    #[error("{0} stopped before it answered")]
    Stopped(&'static str),
    #[error("{0} took too long to answer. Try again")]
    TooSlow(&'static str),
    #[error(
        "the sessions of {name} have to be copied to read them. That needs {needed} of free space, and there is {free}. Free some space, then try again"
    )]
    NoSpace {
        name: &'static str,
        needed: String,
        free: String,
    },
    #[error("{name} could not read its sessions: {reason}")]
    Refused { name: &'static str, reason: String },
}

type Result<T> = std::result::Result<T, StoredSessionsError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSession {
    pub id: SessionId,
    /// The folder it worked in, which may be gone.
    pub folder: String,
    pub title: String,
    pub updated_at: Option<Timestamp>,
}

/// The sessions in the agent's own folder. No login is used, no model is asked, and the
/// agent's files stay as they are: Claude Code can read them without a change, and every
/// other agent gets a copy without its login, which is removed with this value.
pub struct StoredSessions {
    harness: Harness,
    program: PathBuf,
    environment: BTreeMap<OsString, OsString>,
    sessions: Vec<StoredSession>,
    connection: Option<Connection>,
    places: Places,
}

struct Places {
    root: TempDir,
}

impl Places {
    fn make(copies: &Path) -> io::Result<Self> {
        let places = Self {
            root: private_folder().prefix("sessions-").tempdir_in(copies)?,
        };
        for folder in [places.home(), places.work(), places.copy()] {
            fs::create_dir(folder)?;
        }

        Ok(places)
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// An empty folder for the agent to work in.
    fn work(&self) -> PathBuf {
        self.root.path().join("work")
    }

    fn copy(&self) -> PathBuf {
        self.root.path().join("copy")
    }
}

impl Drop for Places {
    fn drop(&mut self) {
        if let Err(error) = remove_folder(self.root.path()) {
            eprintln!("The copy of an agent's sessions could not be removed: {error}");
        }
    }
}

/// Removes a folder that an agent wrote in, such as the copies that
/// [`StoredSessions::open`] made, also if it holds folders that nobody may change. Links are
/// removed and not followed. Does nothing if there is no such folder.
pub fn remove_folder(folder: &Path) -> io::Result<()> {
    let removed = match fs::remove_dir_all(folder) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            allow_changes(folder).and_then(|()| fs::remove_dir_all(folder))
        }
        removed => removed,
    };
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn allow_changes(folder: &Path) -> io::Result<()> {
    if !folder.symlink_metadata()?.is_dir() {
        return Ok(());
    }

    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    for file in fs::read_dir(folder)? {
        let file = file?;
        if file.file_type()?.is_dir() {
            allow_changes(&file.path())?;
        }
    }

    Ok(())
}

/// Whether the agent may have sessions here. `environment` is what the person's own
/// agents are started with, such as `HOME`.
pub fn has_sessions(harness: Harness, environment: &BTreeMap<OsString, OsString>) -> bool {
    let Some(own) = own_folder(harness, environment) else {
        return false;
    };
    match harness {
        Harness::ClaudeCode => own.join("projects").is_dir(),
        Harness::Codex => own.join("sessions").is_dir(),
        Harness::OpenCode => opencode_databases(&own).is_ok_and(|found| !found.is_empty()),
        Harness::Vibe => own.join("logs/session").is_dir(),
        Harness::Mock => false,
    }
}

impl StoredSessions {
    /// Finds the agent's sessions. `program` and `environment` are as in
    /// [`SessionFiles`](crate::session_files::SessionFiles). A copy goes into a new
    /// folder in `copies` that only this user can open. It goes away with this value, but
    /// not when the process is killed: call [`remove_folder`] when it starts again.
    /// Copying ends soon after the future is dropped.
    pub async fn open(
        harness: Harness,
        program: Option<&Path>,
        environment: &BTreeMap<OsString, OsString>,
        copies: &Path,
    ) -> Result<Self> {
        let program = harness.find_program(program)?;
        let own =
            own_folder(harness, environment).ok_or_else(|| io::Error::other("HOME is not set"))?;
        let places = Places::make(copies)?;
        let source = own.clone();
        let asking = Arc::new(());
        let asked = Arc::downgrade(&asking);
        let places = run_blocking(move || {
            let copy = places.copy();
            copy_sessions(harness, &source, &copy, &asked)?;
            remove_login(harness, &copy)?;
            Ok(places)
        })
        .await?;
        drop(asking);

        let mut sessions = Self {
            harness,
            program,
            environment: agent_environment(harness, environment, &own, &places),
            sessions: Vec::new(),
            connection: None,
            places,
        };
        sessions.sessions = sessions.list().await?;
        match harness {
            Harness::OpenCode => {
                sessions.close().await;
                sessions.settle_opencode().await?;
            }
            Harness::Codex => sessions.list_found_by_codex(own).await?,
            Harness::ClaudeCode | Harness::Vibe | Harness::Mock => {}
        }

        Ok(sessions)
    }

    /// Last used first, as the agent lists them.
    pub fn sessions(&self) -> &[StoredSession] {
        &self.sessions
    }

    /// The whole session as updates of ACP version 2, in order. What a person said is in
    /// updates whose kind begins with `user_message`.
    pub async fn read(&mut self, session: &SessionId) -> Result<Vec<Value>> {
        let is_version_1 = self.harness.speaks_version_1();
        let (method, params) = if is_version_1 {
            let work = self.places.work();
            let params = json!({ "sessionId": session, "cwd": work, "mcpServers": [] });
            ("session/load", params)
        } else {
            let start = json!({ "type": "start" });
            let params = json!({ "sessionId": session, "replayFrom": start });
            ("_session/read", params)
        };
        let (_, updates) = self.ask(method, &params).await?;
        let updates = updates.into_iter().filter_map(|update| {
            let is_own = update.session_id == *session;
            is_own.then_some(update.update)
        });
        let updates: Vec<Value> = updates.collect();
        if !is_version_1 {
            return Ok(updates);
        }

        let params = json!({ "sessionId": session });
        if self.ask("session/close", &params).await.is_err() {
            self.connection = None;
        }

        Ok(in_version_2(updates))
    }

    async fn list(&mut self) -> Result<Vec<StoredSession>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Page {
            sessions: Vec<Listed>,
            next_cursor: Option<String>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Listed {
            session_id: SessionId,
            #[serde(default)]
            cwd: Value,
            #[serde(default)]
            title: Value,
            #[serde(default)]
            updated_at: Value,
        }

        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let time = |value: &Value| value.as_str()?.parse().ok().map(timestamp);

        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let (page, _) = self.ask("session/list", &params).await?;
            let page: Page = serde_json::from_value(page).map_err(io::Error::from)?;
            let is_last = page.sessions.is_empty() || page.next_cursor == cursor;
            found.extend(page.sessions.into_iter().map(|listed| StoredSession {
                id: listed.session_id,
                folder: text(&listed.cwd),
                title: text(&listed.title),
                updated_at: time(&listed.updated_at),
            }));
            cursor = page.next_cursor;
            if is_last || cursor.is_none() {
                return Ok(found);
            }
        }
    }

    /// Codex searches for the sessions that its database misses when it starts, and adds
    /// them with the provider that they were made with. It lists those only after they are
    /// settled too. A list counts only after a search that came to its end.
    async fn list_found_by_codex(&mut self, own: PathBuf) -> Result<()> {
        let mut is_settled = false;
        for _ in 0..COPIES {
            self.close().await;
            let (own, copy) = (own.clone(), self.places.copy());
            is_settled = run_blocking(move || {
                let is_changed = settle_codex(&own, &copy)?;
                let has_searched = has_codex_searched(&copy)?;
                if !has_searched {
                    let_codex_search(&copy)?;
                }

                Ok(has_searched && !is_changed)
            })
            .await?;
            if is_settled {
                break;
            }

            self.sessions = self.list().await?;
        }

        if !is_settled {
            return Err(StoredSessionsError::TooSlow(self.harness.name()));
        }

        let copy = self.places.copy().join("sessions");
        let has_files = run_blocking(move || Ok(size_of(&copy)? > 0)).await?;
        if self.sessions.is_empty() && has_files {
            return Err(StoredSessionsError::OtherVersion(self.harness.name()));
        }

        Ok(())
    }

    /// OpenCode opens a session only in the folder that it names, which may be gone and
    /// may hold settings that run programs. So the copy names the empty folder.
    async fn settle_opencode(&self) -> Result<()> {
        let copy = opencode_database(&self.places.copy());
        let work = self.places.work();
        let found = self.sessions.len();
        run_blocking(move || {
            let database = Database::open(copy)?;
            if found == 0 && has_rows(&database, "session")? {
                return Err(StoredSessionsError::OtherVersion(Harness::OpenCode.name()));
            }

            let work = work.to_string_lossy();
            database.execute("update session_v2 set directory = ?1", params![work])?;
            Ok(())
        })
        .await
    }

    async fn ask(&mut self, method: &str, params: &Value) -> Result<(Value, Vec<Update>)> {
        let name = self.harness.name();
        let answered = timeout(PATIENCE, self.ask_once(method, params)).await;
        let answered = answered.unwrap_or(Err(StoredSessionsError::TooSlow(name)));
        if !matches!(answered, Ok(_) | Err(StoredSessionsError::Refused { .. })) {
            self.connection = None;
        }

        answered
    }

    async fn ask_once(&mut self, method: &str, params: &Value) -> Result<(Value, Vec<Update>)> {
        if self.connection.is_none() {
            let mut connection = self.connect()?;
            let mut greeting = wire::request("initialize", "initialize", &initialize_params())
                .map_err(io::Error::from)?;
            if self.harness.speaks_version_1() {
                greeting = version_1::to_agent(&greeting).map_err(io::Error::from)?;
            }

            connection.ask(&greeting, "initialize").await?;
            self.connection = Some(connection);
        }

        let Some(connection) = &mut self.connection else {
            return Err(StoredSessionsError::Stopped(self.harness.name()));
        };
        let request = wire::request(method, method, params).map_err(io::Error::from)?;
        connection.ask(&request, method).await
    }

    fn connect(&self) -> Result<Connection> {
        let name = self.harness.name();
        let mut process = Command::new(&self.program)
            .args(self.harness.arguments())
            .current_dir(self.places.work())
            .env_clear()
            .envs(&self.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?;
        let group = ProcessGroup::of(&process);
        let pipes = process.stdin.take().zip(process.stdout.take());
        let (input, output) = pipes.ok_or(StoredSessionsError::Stopped(name))?;
        Ok(Connection {
            name,
            input,
            output: BufReader::new(output).lines(),
            process,
            _group: group,
        })
    }

    /// Lets the agent finish what it writes to its copy.
    async fn close(&mut self) {
        let Some(connection) = self.connection.take() else {
            return;
        };
        let Connection {
            input,
            mut process,
            _group,
            ..
        } = connection;
        drop(input);
        let _ = timeout(GRACE, process.wait()).await;
    }
}

struct Connection {
    name: &'static str,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    process: Child,
    _group: ProcessGroup,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    session_id: SessionId,
    update: Value,
}

impl Connection {
    /// The answer, and the updates that came before it.
    async fn ask(&mut self, request: &RawJson, id: &str) -> Result<(Value, Vec<Update>)> {
        self.send(request).await?;
        let mut updates = Vec::new();
        while let Some(line) = self.output.next_line().await? {
            let Ok(envelope) = serde_json::from_str::<Envelope>(&line) else {
                continue;
            };
            match (&envelope.id, envelope.method.as_deref()) {
                (Some(asked), Some(_)) => {
                    let refusal = wire::refusal(asked, &schema::Error::method_not_found());
                    self.send(&refusal.map_err(io::Error::from)?).await?;
                }
                (None, Some("session/update")) => updates.extend(envelope.params::<Update>()),
                (Some(answered), None) if answered.read::<String>().is_ok_and(|it| it == id) => {
                    if let Some(error) = envelope.error {
                        return Err(StoredSessionsError::Refused {
                            name: self.name,
                            reason: error.message,
                        });
                    }

                    return Ok((envelope.result().unwrap_or_default(), updates));
                }
                _ => {}
            }
        }

        Err(StoredSessionsError::Stopped(self.name))
    }

    async fn send(&mut self, message: &RawJson) -> io::Result<()> {
        let line = format!("{}\n", message.as_str());
        self.input.write_all(line.as_bytes()).await
    }
}

fn timestamp(at: jiff::Timestamp) -> Timestamp {
    Timestamp(u64::try_from(at.as_millisecond()).unwrap_or_default())
}

fn in_version_2(updates: Vec<Value>) -> Vec<Value> {
    let mut translator = StoredUpdates::default();
    let updates = (1..).zip(updates).filter_map(|(place, update)| {
        if update["sessionUpdate"] == "user_message_chunk" {
            translator = StoredUpdates::default();
            return Some(update);
        }

        translator.translate(place, update)
    });
    updates.collect()
}

/// The agent gets no key and no setting of the person.
fn agent_environment(
    harness: Harness,
    environment: &BTreeMap<OsString, OsString>,
    own: &Path,
    places: &Places,
) -> BTreeMap<OsString, OsString> {
    let mut given = BTreeMap::from([(OsString::from("HOME"), OsString::from(places.home()))]);
    for name in ["PATH", "TMPDIR", "LANG"] {
        if let Some(value) = variable(environment, name) {
            given.insert(name.into(), value.clone());
        }
    }

    let copy = places.copy();
    let folder = if harness == Harness::ClaudeCode {
        own
    } else {
        copy.as_path()
    };
    let variables = harness.login_variables(folder).into_iter();
    given.extend(variables.map(|(name, value)| (name.into(), value)));
    let mut set = |name: &str, value: &str| given.insert(name.into(), value.into());
    match harness {
        Harness::ClaudeCode => {
            set("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        }
        Harness::Codex => {
            let config = json!({
                "model": NOBODY,
                "model_provider": NOBODY,
                "model_providers": { NOBODY: {
                    "name": NOBODY,
                    "base_url": NOWHERE,
                    "env_key": "NO_KEY",
                    "wire_api": "responses",
                }},
                "analytics": { "enabled": false },
                "feedback": { "enabled": false },
            });
            set("MODEL_PROVIDER", NOBODY);
            set("NO_KEY", NOBODY);
            set("CODEX_CONFIG", &config.to_string());
        }
        Harness::OpenCode => {
            for name in [
                "OPENCODE_DISABLE_AUTOUPDATE",
                "OPENCODE_DISABLE_CHANNEL_DB",
                "OPENCODE_DISABLE_MODELS_FETCH",
                "OPENCODE_PURE",
            ]
            .into_iter()
            .chain(WITHOUT_PROJECT)
            {
                set(name, "1");
            }

            set(OPENCODE_CONFIG, &opencode_apart_from_others().to_string());
        }
        Harness::Vibe | Harness::Mock => {}
    }

    given
}

/// Ends early when nobody holds `asked` any more.
fn copy_sessions(harness: Harness, own: &Path, copy: &Path, asked: &Weak<()>) -> Result<()> {
    check_space(harness, own, copy)?;
    match harness {
        Harness::ClaudeCode | Harness::Mock => Ok(()),
        Harness::Codex => copy_codex(own, copy, asked),
        Harness::OpenCode => copy_opencode(own, copy),
        Harness::Vibe => copy_vibe(own, copy, asked),
    }
}

fn check_space(harness: Harness, own: &Path, copy: &Path) -> Result<()> {
    let copied = match harness {
        Harness::ClaudeCode | Harness::Mock => return Ok(()),
        Harness::Codex => {
            let mut copied = codex_databases(own, "state_")?;
            copied.extend(codex_databases(own, "thread_history_")?);
            let logs: Vec<PathBuf> = copied.iter().map(|it| write_ahead_log(it)).collect();
            copied.extend(logs);
            copied.push(own.join("sessions"));
            copied
        }
        Harness::OpenCode => {
            let database = opencode_databases(own)?.pop();
            let log = database.as_deref().map(write_ahead_log);
            database.into_iter().chain(log).collect()
        }
        Harness::Vibe => vec![own.join("logs/session")],
    };
    let mut needed = KEEP_FREE;
    for path in copied {
        needed += size_of(&path)?;
    }

    let disk = statvfs(copy).map_err(io::Error::from)?;
    let free = disk.f_bavail.saturating_mul(disk.f_frsize);
    if needed <= free {
        return Ok(());
    }

    let shown = |bytes: u64| format!("{:.1} GB", bytes as f64 / 1e9);
    Err(StoredSessionsError::NoSpace {
        name: harness.name(),
        needed: shown(needed),
        free: shown(free),
    })
}

/// Of the files in it, without following links. 0 for what is not there.
fn size_of(path: &Path) -> io::Result<u64> {
    let size = || -> io::Result<u64> {
        let found = path.symlink_metadata()?;
        if !found.is_dir() {
            return Ok(if found.is_file() { found.len() } else { 0 });
        }

        let mut size = 0;
        for file in fs::read_dir(path)? {
            size += size_of(&file?.path())?;
        }

        Ok(size)
    };
    match size() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        size => size,
    }
}

fn copy_codex(own: &Path, copy: &Path, asked: &Weak<()>) -> Result<()> {
    copy_folder(&own.join("sessions"), &copy.join("sessions"), asked)?;
    for kind in ["state_", "thread_history_"] {
        for database in codex_databases(own, kind)? {
            let name = database.file_name().unwrap_or_default();
            copy_database(Harness::Codex, &database, &copy.join(name))?;
        }
    }

    settle_codex(own, copy)?;
    let_codex_search(copy)
}

fn codex_databases(folder: &Path, kind: &str) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for file in fs::read_dir(folder)? {
        let file = file?;
        let name = file.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(kind) && name.ends_with(".sqlite") {
            found.push(file.path());
        }
    }

    Ok(found)
}

/// Returns whether anything had to be changed.
fn settle_codex(own: &Path, copy: &Path) -> Result<bool> {
    let mut is_changed = false;
    for database in codex_databases(copy, "state_")? {
        is_changed |= settle_threads(&database, own, copy)?;
    }

    Ok(is_changed)
}

/// Codex exits when its database says that another Codex is searching. Nobody else uses
/// the copy, so there it may always search. It goes on from where the last search was.
fn let_codex_search(copy: &Path) -> Result<()> {
    for database in codex_databases(copy, "state_")? {
        let database = Database::open(database)?;
        if has_table(&database, "backfill_state")? {
            database.execute("update backfill_state set status = 'pending'", [])?;
        }
    }

    Ok(())
}

/// Whether the search ended that [`let_codex_search`] asked for. A Codex that keeps no
/// note of its search has nothing to wait for.
fn has_codex_searched(copy: &Path) -> Result<bool> {
    let mut keeps_note = false;
    for database in codex_databases(copy, "state_")? {
        let database = Database::open(database)?;
        if !has_table(&database, "backfill_state")? {
            continue;
        }

        keeps_note = true;
        let query = "select 1 from backfill_state where status = 'complete'";
        let complete = database.query_row(query, [], |_| Ok(()));
        if complete.optional()?.is_some() {
            return Ok(true);
        }
    }

    Ok(!keeps_note)
}

/// Codex lists only the threads of the provider it is started with, and finds each by
/// the path of its file.
fn settle_threads(database: &Path, own: &Path, copy: &Path) -> Result<bool> {
    let mut database = Database::open(database)?;
    if !has_table(&database, "threads")? {
        return Ok(false);
    }

    let folders = [own.to_owned(), own.canonicalize()?];
    let change = database.transaction()?;
    let threads: Vec<(String, String)> = {
        let wrong = "select id, rollout_path from threads where model_provider is not ?1";
        let mut query = change.prepare(wrong)?;
        let rows = query.query_map(params![NOBODY], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let is_changed = !threads.is_empty();
    for (thread, path) in threads {
        let path = Path::new(&path);
        let folders = folders.iter().map(PathBuf::as_path).chain([copy]);
        let mut inside = folders.filter_map(|folder| path.strip_prefix(folder).ok());
        match inside.next() {
            Some(inside) => {
                let path = copy.join(inside);
                change.execute(
                    "update threads set rollout_path = ?1, model_provider = ?2 where id = ?3",
                    params![path.to_string_lossy(), NOBODY, thread],
                )?;
            }
            None => {
                change.execute("delete from threads where id = ?1", params![thread])?;
            }
        }
    }

    change.commit()?;
    Ok(is_changed)
}

fn copy_opencode(own: &Path, copy: &Path) -> Result<()> {
    let copied = opencode_database(copy);
    fs::create_dir(copy.join("opencode"))?;
    match opencode_databases(own)?.pop() {
        Some(database) => copy_database(Harness::OpenCode, &database, &copied),
        None => Ok(()),
    }
}

fn opencode_database(folder: &Path) -> PathBuf {
    folder.join("opencode/opencode.db")
}

fn copy_vibe(own: &Path, copy: &Path, asked: &Weak<()>) -> Result<()> {
    copy_folder(&own.join("logs/session"), &copy.join("logs/session"), asked)?;
    let settings = format!(
        "active_model = \"{NOBODY}\"\n\
         enable_telemetry = false\n\
         [[providers]]\n\
         name = \"{NOBODY}\"\n\
         api_base = \"{NOWHERE}\"\n\
         [[models]]\n\
         name = \"{NOBODY}\"\n\
         provider = \"{NOBODY}\"\n\
         alias = \"{NOBODY}\"\n"
    );
    fs::write(copy.join("config.toml"), settings)?;
    Ok(())
}

/// Leaves out links, and what the agent removes meanwhile.
fn copy_folder(from: &Path, to: &Path, asked: &Weak<()>) -> io::Result<()> {
    fs::create_dir_all(to)?;
    let files = match fs::read_dir(from) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        files => files?,
    };
    for file in files {
        if asked.strong_count() == 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }

        let file = file?;
        let (from, to) = (file.path(), to.join(file.file_name()));
        let kind = file.file_type()?;
        if kind.is_dir() {
            copy_folder(&from, &to, asked)?;
        } else if kind.is_file() {
            match copy_file(&from, &to) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                copied => copied?,
            }
        }
    }

    Ok(())
}

/// Keeps the time of the last change, which an agent can take for that of the session.
fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    let changed_at = from.metadata()?.modified()?;
    fs::copy(from, to)?;
    fs::File::open(to)?.set_modified(changed_at)
}

/// Copies the bytes, because opening a database can change the files beside it.
fn copy_database(harness: Harness, from: &Path, to: &Path) -> Result<()> {
    let logs = (write_ahead_log(from), write_ahead_log(to));
    let files = [(from.to_owned(), to.to_owned()), logs];
    let state = || files.each_ref().map(|(from, _)| state_of(from));
    for _ in 0..COPIES {
        let before = state();
        for (from, to) in &files {
            match fs::copy(from, to) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let _ = fs::remove_file(to);
                }
                copied => drop(copied?),
            }
        }

        if before == state() {
            return Ok(());
        }
    }

    Err(StoredSessionsError::Busy(harness.name()))
}

fn write_ahead_log(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push("-wal");
    name.into()
}

fn state_of(file: &Path) -> Option<(u64, SystemTime)> {
    let status = file.metadata().ok()?;
    Some((status.len(), status.modified().ok()?))
}

fn has_table(database: &Database, table: &str) -> rusqlite::Result<bool> {
    let query = "select 1 from sqlite_master where type = 'table' and name = ?1";
    let found = database.query_row(query, params![table], |_| Ok(()));
    Ok(found.optional()?.is_some())
}

fn has_rows(database: &Database, table: &str) -> rusqlite::Result<bool> {
    if !has_table(database, table)? {
        return Ok(false);
    }

    let query = format!("select 1 from {table} limit 1");
    let found = database.query_row(&query, [], |_| Ok(()));
    Ok(found.optional()?.is_some())
}

async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    task::spawn_blocking(work).await.map_err(io::Error::from)?
}
