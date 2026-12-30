use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use runtime_protocol::id::SessionId;
use rustix::{
    fs::{AtFlags, Dir, FileType, Mode, OFlags, mkdirat, open, openat, renameat, statat, unlinkat},
    io::Errno,
    path::Arg,
};
use serde::Deserialize;
use thiserror::Error;
use tokio::{process::Command, task, time::timeout};

use crate::{
    harness::{Harness, ProgramMissing},
    needs::{own_folder, variable},
    opencode_folder::WITHOUT_PROJECT,
    private_folder::private_folder,
    process_group::ProcessGroup,
    redact::without_secrets,
    setup::{self, OPENCODE_CONFIG, make_places, opencode_apart_from_others, use_places},
};

const PROGRAM_TIME: Duration = Duration::from_secs(60);
const LARGEST_SESSION: u64 = 256 * 1024 * 1024;
const MOST_FILES: usize = 10_000;
/// Counted in parts of a file's path.
const DEEPEST_FILE: usize = 16;
const LONGEST_REASON: usize = 2_000;

/// What an agent keeps on disk about its sessions, so that one can go on in
/// another folder, on another account or on another machine. Call it only while no
/// agent has the session open.
///
/// For OpenCode this starts the program. Version 2 can load what an agent wrote into
/// its data, so a chat that has a policy needs its sandbox as the `wrapper` here too.
#[derive(Clone, Debug)]
pub struct SessionFiles {
    pub harness: Harness,
    /// Where the agent program is. `None` looks for it in `PATH`.
    pub program: Option<PathBuf>,
    /// This and `port` are as in [`Spec`](crate::spec::Spec), and only for OpenCode.
    pub wrapper: Vec<OsString>,
    pub port: Option<u16>,
    /// As in [`Spec::login`](crate::spec::Spec::login).
    pub login: Option<PathBuf>,
    /// What the agent is started with, such as `HOME`.
    pub environment: BTreeMap<OsString, OsString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionFile {
    /// Only [`SessionFiles::place`] knows what it means.
    pub name: String,
    pub content: Vec<u8>,
}

#[derive(Debug, Error)]
pub enum SessionFilesError {
    #[error(transparent)]
    ProgramMissing(#[from] ProgramMissing),
    #[error("a session file could not be read or written: {0}")]
    Io(#[from] io::Error),
    #[error("{0:?} does not belong to the session")]
    WrongFile(String),
    #[error("{0} cannot take a session from elsewhere")]
    Unsupported(&'static str),
    #[error("the session is too large to copy")]
    TooLarge,
    #[error("{name} could not copy the session: {reason}")]
    Refused { name: &'static str, reason: String },
}

impl SessionFiles {
    /// Everything needed to resume the session elsewhere, or `None` if this agent
    /// has to start again with a summary. `folder` is the chat's folder.
    pub async fn read(
        &self,
        session: &SessionId,
        folder: &Path,
    ) -> Result<Option<Vec<SessionFile>>, SessionFilesError> {
        if !is_plain(session) {
            return Ok(None);
        }

        let files = match self.harness {
            Harness::ClaudeCode | Harness::Codex => {
                let kept = self.kept(session)?;
                run_blocking(move || kept.read()).await?
            }
            Harness::OpenCode => self.export(session, folder).await?,
            Harness::Vibe | Harness::Mock => Vec::new(),
        };
        Ok(Some(files).filter(|files| !files.is_empty()))
    }

    /// Puts what [`read`](Self::read) returned where the agent finds it, instead of
    /// what is there about the session. `folder` is the chat's new folder. After an
    /// error the session may be gone, so the agent needs a summary.
    pub async fn place(
        &self,
        session: &SessionId,
        folder: &Path,
        files: Vec<SessionFile>,
    ) -> Result<(), SessionFilesError> {
        if !is_plain(session) {
            return Err(SessionFilesError::WrongFile(session.as_str().to_owned()));
        }

        match self.harness {
            Harness::ClaudeCode | Harness::Codex => {
                let kept = self.kept(session)?;
                run_blocking(move || kept.replace(&files)).await
            }
            Harness::OpenCode => self.import(session, folder, &files).await,
            Harness::Vibe | Harness::Mock => {
                Err(SessionFilesError::Unsupported(self.harness.name()))
            }
        }
    }

    fn kept(&self, session: &SessionId) -> Result<Kept, SessionFilesError> {
        Ok(Kept {
            harness: self.harness,
            session: session.clone(),
            root: self.own_folder()?,
        })
    }

    fn own_folder(&self) -> io::Result<PathBuf> {
        let folder = self.login.clone();
        folder
            .or_else(|| own_folder(self.harness, &self.environment))
            .ok_or_else(|| io::Error::other("HOME is not set"))
    }

    async fn export(
        &self,
        session: &SessionId,
        folder: &Path,
    ) -> Result<Vec<SessionFile>, SessionFilesError> {
        let program = self.opencode(folder).await?;
        let exported = tempfile::NamedTempFile::new()?;
        let output = Stdio::from(exported.reopen()?);
        let command = match program.has_session_commands {
            true => &["session", "--standalone", "export"][..],
            false => &["export"],
        };
        program.run(command, session.as_str(), output).await?;

        if exported.as_file().metadata()?.len() > LARGEST_SESSION {
            return Err(SessionFilesError::TooLarge);
        }

        let content = tokio::fs::read(exported.path()).await?;
        let name = export_name(session);
        check_export(session, &name, &content)?;
        Ok(vec![SessionFile { name, content }])
    }

    async fn import(
        &self,
        session: &SessionId,
        folder: &Path,
        files: &[SessionFile],
    ) -> Result<(), SessionFilesError> {
        let [file] = files else {
            return Err(SessionFilesError::WrongFile(export_name(session)));
        };
        check_export(session, &file.name, &file.content)?;
        let program = self.opencode(folder).await?;
        let place = self.own_folder()?.join("opencode");
        fs::create_dir_all(&place)?;
        let mut exported = tempfile::Builder::new()
            .suffix(".json")
            .tempfile_in(place)?;
        exported.write_all(&file.content)?;

        let (delete, import) = match program.has_session_commands {
            true => (
                &["session", "--standalone", "delete"][..],
                &["session", "--standalone", "import"][..],
            ),
            false => (&["session", "delete"][..], &["import"][..]),
        };
        match program.run(delete, session.as_str(), Stdio::null()).await {
            Err(SessionFilesError::Refused { reason, .. }) if reason.contains("not found") => {}
            deleted => drop(deleted?),
        }

        let path = exported.path().to_string_lossy();
        let failure = match program.run(import, &path, Stdio::piped()).await {
            Ok(it) if String::from_utf8_lossy(&it.stdout).contains("Imported session") => {
                return Ok(());
            }
            Ok(_) => refused("it did not import the file"),
            Err(error) => error,
        };
        let _ = program.run(delete, session.as_str(), Stdio::null()).await;
        Err(failure)
    }

    /// OpenCode as the chat has it if it is in a sandbox. Without one it gets an empty
    /// home and its own data, and loads no settings and plugins from the person's home
    /// and the chat's folder.
    async fn opencode(&self, folder: &Path) -> Result<OpenCode, SessionFilesError> {
        let home = private_folder().tempdir()?;
        let mut environment = if self.wrapper.is_empty() {
            self.bare_environment(home.path())?
        } else {
            let mut environment = self.environment.clone();
            use_places(
                self.harness,
                self.login.as_deref(),
                None,
                self.port,
                &mut environment,
            );
            make_places(self.harness, self.port, &environment)?;
            environment
        };
        let config = opencode_apart_from_others().to_string();
        environment.insert(OPENCODE_CONFIG.into(), config.into());
        environment.extend(WITHOUT_PROJECT.map(|name| (name.into(), "1".into())));

        let mut program = OpenCode {
            wrapper: self.wrapper.clone(),
            program: self.harness.find_program(self.program.as_deref())?,
            environment,
            folder: folder.to_owned(),
            has_session_commands: false,
            _home: home,
        };
        let version = program.run(&[], "--version", Stdio::piped()).await?;
        let version = String::from_utf8_lossy(&version.stdout);
        let number = version.trim_start_matches(|it: char| !it.is_ascii_digit());
        program.has_session_commands = !number.starts_with("1.") && !number.starts_with("0.");
        Ok(program)
    }

    fn bare_environment(&self, home: &Path) -> io::Result<BTreeMap<OsString, OsString>> {
        let mut environment: BTreeMap<OsString, OsString> = BTreeMap::from([
            ("HOME".into(), home.into()),
            ("XDG_DATA_HOME".into(), self.own_folder()?.into()),
            ("OPENCODE_DISABLE_AUTOUPDATE".into(), "1".into()),
            ("OPENCODE_DISABLE_MODELS_FETCH".into(), "1".into()),
            ("OPENCODE_PURE".into(), "1".into()),
        ]);
        for name in ["PATH", "TMPDIR"] {
            if let Some(value) = variable(&self.environment, name) {
                environment.insert(name.into(), value.clone());
            }
        }

        Ok(environment)
    }
}

struct OpenCode {
    wrapper: Vec<OsString>,
    program: PathBuf,
    environment: BTreeMap<OsString, OsString>,
    folder: PathBuf,
    /// Version 2 moved `export` and `import`, and opens its interface for the old names.
    has_session_commands: bool,
    _home: tempfile::TempDir,
}

impl OpenCode {
    async fn run(
        &self,
        command: &[&str],
        argument: &str,
        output: Stdio,
    ) -> Result<Output, SessionFilesError> {
        let arguments = command.iter().copied().chain([argument]);
        let (program, arguments) = setup::command(&self.wrapper, &self.program, arguments);
        let running = Command::new(program)
            .args(arguments)
            .current_dir(&self.folder)
            .env_clear()
            .envs(&self.environment)
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?;
        let group = ProcessGroup::of(&running);
        let finished = timeout(PROGRAM_TIME, running.wait_with_output()).await;
        let Ok(finished) = finished else {
            return Err(refused("it took too long"));
        };
        drop(group);
        let finished = finished?;
        if !finished.status.success() {
            let said = String::from_utf8_lossy(&finished.stderr);
            let said: String = said.trim().chars().take(LONGEST_REASON).collect();
            return Err(refused(&without_secrets(&said)));
        }

        Ok(finished)
    }
}

fn refused(reason: &str) -> SessionFilesError {
    SessionFilesError::Refused {
        name: Harness::OpenCode.name(),
        reason: reason.to_owned(),
    }
}

/// The files of one session, below the folder where the agent keeps its data. An
/// agent can change that folder at any time, so no link in it is ever followed.
struct Kept {
    harness: Harness,
    session: SessionId,
    root: PathBuf,
}

impl Kept {
    fn read(&self) -> Result<Vec<SessionFile>, SessionFilesError> {
        let Some(root) = found(self.open_root())? else {
            return Ok(Vec::new());
        };
        let mut left = LARGEST_SESSION;
        let mut files = Vec::new();
        for name in self.names(&root)? {
            let (folder, file) = open_parent(&root, &name, false)?;
            let file = openat(&folder, file, READ_FILE, Mode::empty()).map_err(io::Error::from)?;
            let file = File::from(file);
            if !file.metadata()?.is_file() {
                return Err(SessionFilesError::WrongFile(name));
            }

            let mut content = Vec::new();
            file.take(left + 1).read_to_end(&mut content)?;
            let size = content.len() as u64;
            left = left.checked_sub(size).ok_or(SessionFilesError::TooLarge)?;
            files.push(SessionFile { name, content });
        }

        Ok(files)
    }

    fn replace(&self, files: &[SessionFile]) -> Result<(), SessionFilesError> {
        let mut names = BTreeSet::new();
        for SessionFile { name, .. } in files {
            if !self.has(name) || !names.insert(name) {
                return Err(SessionFilesError::WrongFile(name.clone()));
            }
        }

        if !files.iter().any(|file| self.is_main(&file.name)) {
            return Err(SessionFilesError::WrongFile(String::new()));
        }

        fs::create_dir_all(&self.root)?;
        let root = self.open_root()?;
        let drafts = Drafts::write(&root, &self.session, files)?;
        self.remove_old(&root)?;
        let is_main = |index: &usize| self.is_main(&files[*index].name);
        let (main, others): (Vec<_>, Vec<_>) = (0..files.len()).partition(is_main);
        for index in others.into_iter().chain(main) {
            let (folder, file) = open_parent(&root, &files[index].name, true)?;
            renameat(&drafts.folder, index.to_string(), &folder, file).map_err(io::Error::from)?;
        }

        Ok(())
    }

    fn open_root(&self) -> io::Result<OwnedFd> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        Ok(open(&self.root, flags, Mode::empty())?)
    }

    fn names(&self, root: &OwnedFd) -> Result<Vec<String>, SessionFilesError> {
        if self.harness == Harness::Codex {
            return Ok(self.rollouts(root));
        }

        let session = self.session.as_str();
        let mut names = Vec::new();
        for project in list(root, "projects") {
            let main = format!("{project}/{session}.jsonl");
            if is_file(root, &main) {
                let (folder, _) = open_parent(root, &main, false)?;
                collect(
                    &folder,
                    session,
                    &format!("{project}/{session}"),
                    &mut names,
                )?;
                names.push(main);
            }
        }

        Ok(names)
    }

    /// Codex keeps them by year, month and day.
    fn rollouts(&self, root: &OwnedFd) -> Vec<String> {
        let mut names = vec!["sessions".to_owned()];
        for _ in 0..4 {
            names = names.iter().flat_map(|name| list(root, name)).collect();
        }

        names.retain(|name| self.has(name) && is_file(root, name));
        names
    }

    /// Also removes what is left of a session that has lost its main file.
    fn remove_old(&self, root: &OwnedFd) -> io::Result<()> {
        if self.harness == Harness::Codex {
            for name in self.rollouts(root) {
                let (folder, file) = open_parent(root, &name, false)?;
                unlinkat(&folder, file, AtFlags::empty())?;
            }

            return Ok(());
        }

        let session = self.session.as_str();
        for project in list(root, "projects") {
            let main = format!("{project}/{session}.jsonl");
            let Ok((folder, main)) = open_parent(root, &main, false) else {
                continue;
            };
            if kind(&folder, main).is_ok() {
                remove(&folder, main)?;
                remove(&folder, session)?;
            }
        }

        Ok(())
    }

    /// The file without which the agent does not know the session.
    fn is_main(&self, name: &str) -> bool {
        self.harness == Harness::Codex || name.split('/').count() == 3
    }

    fn has(&self, name: &str) -> bool {
        let session = self.session.as_str();
        let parts: Vec<_> = name.split('/').collect();
        let is_odd = |part: &&str| ["", ".", ".."].contains(part);
        if parts.len() > DEEPEST_FILE || parts.iter().any(is_odd) {
            return false;
        }

        match (self.harness, parts.as_slice()) {
            (Harness::ClaudeCode, ["projects", _, file]) => *file == format!("{session}.jsonl"),
            (Harness::ClaudeCode, ["projects", _, folder, _, ..]) => *folder == session,
            (Harness::Codex, ["sessions", _, _, _, file]) => {
                let file = file.strip_suffix(".zst").unwrap_or(file);
                let start = file.strip_suffix(&format!("-{session}.jsonl"));
                let time = start.and_then(|start| start.strip_prefix("rollout-"));
                time.is_some_and(is_time)
            }
            _ => false,
        }
    }
}

/// New files in a folder of their own, named by their numbers. Dropping it removes
/// those that were not moved away.
struct Drafts<'a> {
    root: &'a OwnedFd,
    name: String,
    folder: OwnedFd,
}

impl<'a> Drafts<'a> {
    fn write(root: &'a OwnedFd, session: &SessionId, files: &[SessionFile]) -> io::Result<Self> {
        let name = format!(".runtime-{}", session.as_str());
        remove(root, &*name)?;
        mkdirat(root, &*name, Mode::RWXU)?;
        let folder = open_folder(root, &name)?;
        let drafts = Self { root, name, folder };
        for (index, file) in files.iter().enumerate() {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            let mode = Mode::RUSR | Mode::WUSR;
            let draft = openat(&drafts.folder, index.to_string(), flags, mode)?;
            let mut draft = File::from(draft);
            draft.write_all(&file.content)?;
            draft.sync_all()?;
        }

        Ok(drafts)
    }
}

impl Drop for Drafts<'_> {
    fn drop(&mut self) {
        let _ = remove(self.root, &*self.name);
    }
}

const READ_FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

fn open_folder(parent: &OwnedFd, name: impl Arg) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat(parent, name, flags, Mode::empty())?)
}

/// The folder a file is in, and the file's own name.
fn open_parent<'a>(
    root: &OwnedFd,
    name: &'a str,
    is_created: bool,
) -> io::Result<(OwnedFd, &'a str)> {
    let (folders, file) = name.rsplit_once('/').unwrap_or((".", name));
    let mut folder = root.try_clone()?;
    for part in folders.split('/') {
        if is_created {
            match mkdirat(&folder, part, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
        }

        folder = open_folder(&folder, part)?;
    }

    Ok((folder, file))
}

/// The paths in a folder, or nothing if it cannot be looked through.
fn list(root: &OwnedFd, path: &str) -> Vec<String> {
    let inside = format!("{path}/");
    let Ok((folder, _)) = open_parent(root, &inside, false) else {
        return Vec::new();
    };
    let names = entries(&folder).unwrap_or_default().into_iter();
    names
        .filter_map(|name| Some(format!("{inside}{}", name.to_str().ok()?)))
        .collect()
}

fn is_file(root: &OwnedFd, path: &str) -> bool {
    let kind = open_parent(root, path, false).and_then(|(folder, file)| kind(&folder, file));
    matches!(kind, Ok(Some(FileType::RegularFile)))
}

/// Adds every file below a folder. One that cannot be read is an error, because
/// the session would not be complete.
fn collect(
    parent: &OwnedFd,
    name: &str,
    path: &str,
    names: &mut Vec<String>,
) -> Result<(), SessionFilesError> {
    if kind(parent, name)? != Some(FileType::Directory) {
        return Ok(());
    }

    let folder = open_folder(parent, name)?;
    for entry in entries(&folder)? {
        let Ok(entry) = entry.to_str() else {
            let entry = entry.to_string_lossy();
            return Err(SessionFilesError::WrongFile(format!("{path}/{entry}")));
        };
        let path = format!("{path}/{entry}");
        if names.len() >= MOST_FILES || path.split('/').count() > DEEPEST_FILE {
            return Err(SessionFilesError::TooLarge);
        }

        match kind(&folder, entry)? {
            Some(FileType::RegularFile) => names.push(path),
            Some(FileType::Directory) => collect(&folder, entry, &path, names)?,
            _ => {}
        }
    }

    Ok(())
}

/// Removes a file or link, or a folder with everything in it.
fn remove<N: Arg + Copy>(parent: &OwnedFd, name: N) -> io::Result<()> {
    match kind(parent, name)? {
        None => Ok(()),
        Some(FileType::Directory) => {
            let folder = open_folder(parent, name)?;
            for entry in entries(&folder)? {
                remove(&folder, &*entry)?;
            }

            Ok(unlinkat(parent, name, AtFlags::REMOVEDIR)?)
        }
        Some(_) => Ok(unlinkat(parent, name, AtFlags::empty())?),
    }
}

fn entries(folder: &OwnedFd) -> io::Result<Vec<CString>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(folder)? {
        let entry = entry?;
        if ![c".", c".."].contains(&entry.file_name()) {
            names.push(entry.file_name().to_owned());
        }
    }

    Ok(names)
}

fn kind(folder: &OwnedFd, name: impl Arg) -> io::Result<Option<FileType>> {
    let status = statat(folder, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from);
    Ok(found(status)?.map(|status| FileType::from_raw_mode(status.st_mode)))
}

fn found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Written like `2026-05-01T10-00-00`.
fn is_time(text: &str) -> bool {
    let is_part = |it: char| it.is_ascii_digit() || matches!(it, '-' | 'T');
    text.len() == 19 && text.contains('T') && text.chars().all(is_part)
}

async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, SessionFilesError> + Send + 'static,
) -> Result<T, SessionFilesError> {
    task::spawn_blocking(work).await.map_err(io::Error::from)?
}

/// Whether the ID can stand in a file name and among a program's arguments.
fn is_plain(session: &SessionId) -> bool {
    let is_plain = |it: char| it.is_ascii_alphanumeric() || matches!(it, '-' | '_');
    let session = session.as_str();
    session.starts_with(|it: char| it.is_ascii_alphanumeric()) && session.chars().all(is_plain)
}

fn export_name(session: &SessionId) -> String {
    format!("{}.json", session.as_str())
}

fn check_export(session: &SessionId, name: &str, content: &[u8]) -> Result<(), SessionFilesError> {
    #[derive(Deserialize)]
    struct Export {
        info: Info,
    }

    #[derive(Deserialize)]
    struct Info {
        id: String,
    }

    let export: Option<Export> = serde_json::from_slice(content).ok();
    let is_same = export.is_some_and(|export| export.info.id == session.as_str());
    if name != export_name(session) || !is_same {
        return Err(SessionFilesError::WrongFile(name.to_owned()));
    }

    Ok(())
}
