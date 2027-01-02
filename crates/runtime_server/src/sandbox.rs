//! Runs a chat's agent under its policy, with `runtime_sandbox`.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs::{self, File, Permissions},
    io,
    net::{Ipv4Addr, TcpListener},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use runtime_access::ChatPolicy;
use runtime_harness::{needs::Needs, spec::Spec};
use runtime_protocol::{
    id::ChatId,
    settings::{Internet, Login},
};
use runtime_worker_vnc::Programs;
use rustix::io::{FdFlags, fcntl_setfd};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UnixStream,
    process::Command,
    sync::Mutex,
    time::{Instant, timeout},
};
use uuid::Uuid;

use crate::{
    blocking::blocking,
    chat_tools::Attach,
    copies::{Copies, SETTINGS_FOLDER, git_program, make_home_for_git},
    files::{find_on_path, write_private},
    folders::make_private,
    git_requests::CERTIFICATE,
    logins::token_command,
};

const SETTINGS: &str = "settings.json";
const ENVIRONMENT: &str = "environment.json";
const APPROVALS: &str = "ask.sock";
/// What `nono --version` says for the only version that `runtime_sandbox` uses.
const NONO_VERSION: &str = "nono 0.84.0";

const CHECK_TIME: Duration = Duration::from_secs(3 * 60);
const NAMES_VERSION_WITHIN: Duration = Duration::from_secs(20);

/// The argument that has the server's own program take a copy inside a sandbox. It
/// reads a [`WantedCopy`] and writes what came of it.
pub const TAKE_COPY: &str = "take-copy";

#[derive(Serialize, Deserialize)]
struct WantedCopy {
    git: PathBuf,
    store: PathBuf,
    data_folder: PathBuf,
    folder: PathBuf,
    note: String,
}

/// The argument that has the server's own program send a copy inside a sandbox. It
/// reads a [`CopyToSend`] and writes what [`Copies::send`] does.
pub const SEND_COPY: &str = "send-copy";

#[derive(Serialize, Deserialize)]
struct CopyToSend {
    git: PathBuf,
    store: PathBuf,
    data_folder: PathBuf,
    copy: String,
    held: Option<String>,
}

/// The argument that has the server's own program become another one, which its app
/// starts in a chat's sandbox. The next argument is a file that stays locked meanwhile.
pub const RUN_FOR_APP: &str = "run-for-app";

/// Begins the name of a sandbox that is not for the chat's agent. The whole name is no
/// longer than a chat's ID, because the path of a socket in the folder has a limit.
const FOR_APP: &str = "app-";
const IN_USE: &str = "in-use";
/// An app starts a program right after it was prepared.
const STARTS_WITHIN: Duration = Duration::from_secs(10 * 60);

#[cfg(target_os = "linux")]
type DesktopGuard = runtime_sandbox::DesktopGuard;
#[cfg(not(target_os = "linux"))]
type DesktopGuard = ();

/// The copy's ID, or why there is none.
type Taken = std::result::Result<String, String>;

/// What [`TAKE_COPY`] does.
pub fn take_wanted_copy() -> Result<()> {
    let wanted: WantedCopy = serde_json::from_reader(io::stdin())?;
    git_program(Some(wanted.git));
    let copies = Copies::new(wanted.store, wanted.data_folder);
    let taken = copies.take(&wanted.folder, &wanted.note);
    let taken: Taken = taken.map_err(|error| error.to_string());
    Ok(serde_json::to_writer(io::stdout(), &taken)?)
}

/// What [`SEND_COPY`] does.
pub fn send_wanted_copy() -> Result<()> {
    let wanted: CopyToSend = serde_json::from_reader(io::stdin())?;
    git_program(Some(wanted.git));
    let copies = Copies::new(wanted.store, wanted.data_folder);
    copies.send(&wanted.copy, wanted.held.as_deref(), &mut io::stdout())?;
    Ok(())
}

/// What [`RUN_FOR_APP`] does. It returns only if the program cannot start.
pub fn run_for_app(mut arguments: impl Iterator<Item = OsString>) -> Result<()> {
    let in_use = arguments.next().context("no file is named")?;
    let program = arguments.next().context("no program is named")?;
    let in_use = File::open(in_use).context("Mycelium Runtime has to prepare this again")?;
    in_use.lock_shared()?;
    fcntl_setfd(&in_use, FdFlags::empty())?;
    let error = std::process::Command::new(&program).args(arguments).exec();
    Err(error).with_context(|| format!("{} could not be started", program.display()))
}

/// What the server itself opens to an agent.
#[derive(Default)]
struct Opened {
    /// The port of `runtime_proxy`.
    proxy: Option<u16>,
    tools: Option<(Attach, u16)>,
    /// The folder with the settings of Git.
    git: Option<PathBuf>,
}

/// What a sandbox opens to the program in it, beside what the policy does.
struct Inside {
    folder: PathBuf,
    needs: Needs,
    /// Where the sandbox asks its questions.
    approvals: PathBuf,
    /// How requests get the logins in `needs`.
    logins: Vec<Value>,
    /// Those that Git trusts beside the ones of the sandbox.
    git_certificates: Vec<PathBuf>,
    environment: Vec<String>,
    /// The desktop that the sandbox connects the program to.
    display: Option<PathBuf>,
}

/// The full path of `chosen`, or of the first `nono` in `PATH`. An agent that may
/// change a folder of `PATH` could add another one later.
pub fn find_nono(chosen: Option<PathBuf>) -> Option<PathBuf> {
    let found = chosen.or_else(|| find_on_path("nono"));
    found?.canonicalize().ok()
}

/// The same for `bwrap`.
pub fn find_bubblewrap(chosen: Option<PathBuf>) -> Option<PathBuf> {
    let found = chosen.or_else(|| find_on_path("bwrap"));
    found?.canonicalize().ok()
}

/// The folder of the version that `server` belongs to, if it was installed without Nix. It
/// holds the agents, and is in the data folder.
pub fn find_own_version(server: &Path) -> Option<PathBuf> {
    let server = server.canonicalize().ok()?;
    let version = server.parent()?.parent()?;
    let is_portable = version.join("share/mycelium-runtime/portable").is_file();
    is_portable.then(|| version.to_owned())
}

/// Why this machine cannot give sandboxes everything, for a person to read. Chats run
/// without what is refused.
#[derive(Clone, Deserialize)]
pub struct Refusals {
    pub namespaces: Option<String>,
    pub limits: Option<String>,
    #[serde(default)]
    pub connections: Option<String>,
}

impl Refusals {
    /// Those that a chat with this policy would notice.
    pub fn of(&self, policy: &ChatPolicy) -> Self {
        let has_limits = policy.memory_megabytes.is_some() || policy.processes.is_some();
        Self {
            namespaces: self.namespaces.clone(),
            limits: self.limits.clone().filter(|_| has_limits),
            connections: self.connections.clone(),
        }
    }

    pub fn into_sentences(self) -> Vec<String> {
        let mut sentences: Vec<_> = [self.namespaces, self.limits, self.connections]
            .into_iter()
            .flatten()
            .collect();
        sentences.dedup();
        sentences
    }
}

/// What came of the newest check of this machine.
pub struct Checked {
    refusals: Refusals,
    is_known: bool,
    at: Instant,
}

/// What this machine needs to enforce a policy.
pub struct Sandbox {
    /// The `runtime_sandbox` program.
    pub program: PathBuf,
    /// What [`find_nono`] found.
    pub nono: Option<PathBuf>,
    /// What [`find_bubblewrap`] found.
    pub bubblewrap: Option<PathBuf>,
    /// What [`Sandbox::check_machine`] found.
    pub checked: Mutex<Option<Checked>>,
    /// The full paths of the programs that the server starts, and its own. No agent
    /// with a policy may change them.
    pub programs: Vec<PathBuf>,
    /// What [`find_own_version`] found. Every agent with a policy may read it.
    pub own_version: Option<PathBuf>,
    /// Hidden from every agent with a policy.
    pub data_folder: PathBuf,
    /// Hidden too. It holds what each sandbox needs while its agent runs.
    pub runtime_folder: PathBuf,
}

pub struct OpenedToGit {
    pub ports: BTreeSet<u16>,
    /// Whether programs that trust only the authorities of the sandbox trust `runtime_proxy`.
    pub has_certificate: bool,
}

/// A policy in the words of `runtime_sandbox`, and whether it comes with namespaces.
pub struct PolicyInUse {
    policy: Value,
    has_namespaces: bool,
}

impl PolicyInUse {
    pub fn allows_web_search(&self) -> bool {
        self.policy["web_search"] == true
    }
}

impl Sandbox {
    /// Why this machine cannot enforce any policy, for a person to read.
    pub async fn obstacle(&self) -> Option<&'static str> {
        if !cfg!(target_os = "linux") {
            return Some("Policies work only on Linux");
        }

        if !self.program.is_file() {
            return Some("The program runtime_sandbox is missing. Install Mycelium Runtime again");
        }

        let Some(nono) = self.nono.as_ref().filter(|nono| nono.is_file()) else {
            return Some(
                "The program nono, which enforces policies, is missing. Install nono 0.84.0 in a folder of Mycelium Runtime's PATH, then start Mycelium Runtime again",
            );
        };
        let mut asked = Command::new(nono);
        asked.arg("--version").kill_on_drop(true);
        let Ok(told) = timeout(NAMES_VERSION_WITHIN, asked.output()).await else {
            return Some(
                "The program nono, which enforces policies, does not answer. Mycelium Runtime asks it again within 10 minutes",
            );
        };
        let is_right = told.is_ok_and(|told| told.stdout.trim_ascii() == NONO_VERSION.as_bytes());
        (!is_right).then_some(
            "The program nono, which enforces policies, has another version than Mycelium Runtime needs. Install nono 0.84.0 in a folder of Mycelium Runtime's PATH, then start Mycelium Runtime again",
        )
    }

    /// Tries what only some machines allow, unless an earlier try gave an answer.
    pub async fn check_machine(&self) -> Refusals {
        let asked_at = Instant::now();
        let mut checked = self.checked.lock().await;
        if let Some(found) = checked.as_ref()
            && (found.is_known || found.at >= asked_at)
        {
            return found.refusals.clone();
        }

        let tried = self.try_machine().await;
        let is_known = tried.is_ok();
        let refusals = tried.unwrap_or_else(|error| {
            let problem = format!(
                "The check of what this machine can enforce failed: {error:#}. Until it works, a chat can use all of the machine's memory and see which other programs run. Mycelium Runtime checks again when it next starts an agent."
            );
            Refusals {
                namespaces: Some(problem.clone()),
                limits: Some(problem),
                connections: None,
            }
        });
        *checked = Some(Checked {
            refusals: refusals.clone(),
            is_known,
            at: Instant::now(),
        });
        refusals
    }

    /// What the newest check found.
    async fn refusals(&self) -> Refusals {
        let checked = self.checked.lock().await;
        let found = checked.as_ref().map(|it| it.refusals.clone());
        drop(checked);
        match found {
            Some(found) => found,
            None => self.check_machine().await,
        }
    }

    /// What sandboxes cannot do here, each as a sentence for a person.
    pub async fn gaps(&self) -> Vec<String> {
        if let Some(obstacle) = self.obstacle().await {
            return vec![format!(
                "Chats with a policy cannot run on this machine. {obstacle}"
            )];
        }

        self.refusals().await.into_sentences()
    }

    async fn try_machine(&self) -> Result<Refusals> {
        let nono = self.nono.as_ref().context("nono is not installed")?;
        let mut check = Command::new(&self.program);
        check.arg("check-machine").arg("--nono").arg(nono);
        if let Some(bubblewrap) = &self.bubblewrap {
            check.arg("--bubblewrap").arg(bubblewrap);
        }

        check
            .current_dir("/")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let checked = timeout(CHECK_TIME, check.output()).await;
        let checked = checked.context("runtime_sandbox took too long")??;
        serde_json::from_slice(&checked.stdout).context("runtime_sandbox gave no answer")
    }

    /// Why this machine cannot set a limit of the policy that differs from the built-in one.
    pub async fn refused_limits(&self, policy: &ChatPolicy) -> Option<String> {
        let built_in = ChatPolicy::isolated();
        let has_own_memory = policy.memory_megabytes.is_some()
            && policy.memory_megabytes != built_in.memory_megabytes;
        let has_own_processes =
            policy.processes.is_some() && policy.processes != built_in.processes;
        if !has_own_memory && !has_own_processes {
            return None;
        }

        self.check_machine().await.limits
    }

    /// The policy as this machine can enforce it. It leaves out only limits that come with
    /// Runtime: a chat whose person chose one does not run without it.
    async fn in_words(&self, policy: &ChatPolicy) -> PolicyInUse {
        let mut told = described(policy);
        let refusals = self.refusals().await;
        if refusals.limits.is_some() {
            let built_in = ChatPolicy::isolated();
            if policy.memory_megabytes == built_in.memory_megabytes {
                told["memory_megabytes"] = Value::Null;
            }

            if policy.processes == built_in.processes {
                told["processes"] = Value::Null;
            }
        }

        PolicyInUse {
            policy: told,
            has_namespaces: self.bubblewrap.is_some() && refusals.namespaces.is_none(),
        }
    }

    /// What a person can do if a command in a sandbox would not find this login.
    pub async fn help_with_login(&self, login: &Login) -> Result<Option<String>> {
        let mut check = Command::new(&self.program);
        check
            .arg("check-login")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut checking = check
            .spawn()
            .context("The program runtime_sandbox is missing")?;
        let mut told = checking.stdin.take().context("the check has no input")?;
        told.write_all(&serde_json::to_vec(login)?).await?;
        drop(told);
        let answer = checking.wait_with_output().await?;
        if answer.status.success() {
            return Ok(None);
        }

        let help = String::from_utf8_lossy(&answer.stdout).trim().to_owned();
        ensure!(!help.is_empty(), "The login could not be checked");
        Ok(Some(help))
    }

    /// Where the sandbox of a chat asks its questions.
    pub fn approvals(&self, chat: ChatId) -> PathBuf {
        self.folder(chat).join(APPROVALS)
    }

    /// The same for the commands that apps run in a chat, all of them together.
    pub fn approvals_of_commands(&self, chat: ChatId) -> PathBuf {
        let name = format!("{chat}.sock");
        self.runtime_folder.join("sandbox").join(name)
    }

    /// Where programs of a chat find its desktop. `None` if none runs.
    pub async fn running_display(&self, chat: ChatId) -> Option<PathBuf> {
        let display = self.display(chat);
        let found = UnixStream::connect(&display).await;
        found.is_ok().then_some(display)
    }

    fn display(&self, chat: ChatId) -> PathBuf {
        let name = format!("{chat}.wl");
        self.runtime_folder.join("sandbox").join(name)
    }

    /// Prepares a sandbox and has the agent start in it. `proxy` is the port of
    /// `runtime_proxy`, and `tools` leads to the MCP servers at a port, if the agent uses them.
    pub async fn prepare(
        &self,
        chat: ChatId,
        spec: &mut Spec,
        policy: &ChatPolicy,
        proxy: Option<u16>,
        tools: Option<(Attach, u16)>,
        git: PathBuf,
    ) -> Result<()> {
        let opened = Opened {
            proxy,
            tools,
            git: Some(git),
        };
        self.prepare_in(self.folder(chat), spec, policy, opened)
            .await
    }

    /// The same for an agent that only looks after its login, in an empty folder.
    /// What this prepared stays, so that a person can sign in with it. Only whoever has the
    /// login's [`turn`](crate::logins::turn) may call this and use the spec.
    pub async fn prepare_login(&self, login: &Path, spec: &mut Spec) -> Result<()> {
        let name = login.file_name().context("the login folder has no name")?;
        let sandbox = self.runtime_folder.join("sandbox").join(name);
        self.prepare_in_empty_folder(sandbox, spec).await
    }

    /// The same for one sign-in, which needs the sandbox until it is over.
    pub async fn prepare_sign_in(&self, spec: &mut Spec) -> Result<TempDir> {
        let sandboxes = self.runtime_folder.join("sandbox");
        let made = blocking(move || {
            make_private(&sandboxes)?;
            let mut sandbox = tempfile::Builder::new();
            sandbox.permissions(Permissions::from_mode(0o700));
            anyhow::Ok(sandbox.prefix("sign-in-").tempdir_in(sandboxes)?)
        });
        let sandbox = made.await?;
        self.prepare_in_empty_folder(sandbox.path().to_owned(), spec)
            .await?;
        Ok(sandbox)
    }

    async fn prepare_in_empty_folder(&self, sandbox: PathBuf, spec: &mut Spec) -> Result<()> {
        let empty = sandbox.join("work");
        let folder = empty.clone().into_os_string().into_string();
        spec.folder = folder.map_err(|_| anyhow!("the runtime folder's path is not valid text"))?;
        blocking(move || make_private(&empty)).await?;
        self.prepare_in(sandbox, spec, &ChatPolicy::isolated(), Opened::default())
            .await
    }

    /// The same for a program that reads or writes the chat's session, in the
    /// chat's folder, which it cannot change.
    pub async fn prepare_session_files(&self, chat: ChatId, spec: &mut Spec) -> Result<()> {
        let policy = ChatPolicy {
            change_files: false,
            ..ChatPolicy::isolated()
        };
        let sandbox = self.session_files_folder(chat);
        self.prepare_in(sandbox, spec, &policy, Opened::default())
            .await
    }

    /// Copies a folder as [`Copies::take`] does, in a sandbox that opens to it only
    /// the store and what an agent with this policy can read.
    pub async fn take_copy(
        &self,
        chat: ChatId,
        policy: &ChatPolicy,
        copies: &Copies,
        folder: PathBuf,
        note: String,
    ) -> Result<String> {
        let sandbox = self.folder_for_copying(chat);
        let wanted = WantedCopy {
            git: git_program(None).to_owned(),
            store: copies.store().to_owned(),
            data_folder: self.data_folder.clone(),
            folder: folder.clone(),
            note,
        };
        let store = Needs {
            change: vec![copies.store().to_owned()],
            ..Needs::default()
        };
        let mut answer = Vec::new();
        let done = async {
            let command = self.copying(&sandbox, policy, folder, store).await?;
            let unreadable = "it could not be read in the sandbox";
            run_copying(command, TAKE_COPY, &wanted, &mut answer, unreadable).await
        };
        let done = done.await;
        delete(sandbox, fs::remove_dir_all).await;
        done?;
        let taken: Taken = serde_json::from_slice(&answer)?;
        taken.map_err(|problem| anyhow!(problem))
    }

    /// Writes to `to` what [`Copies::send`] does, in a sandbox that opens to it only
    /// the store and what an agent with this policy can read.
    pub async fn send_copy(
        &self,
        chat: ChatId,
        policy: &ChatPolicy,
        copies: &Copies,
        folder: PathBuf,
        (copy, held): (String, Option<String>),
        to: &mut (impl AsyncWrite + Unpin),
    ) -> Result<()> {
        let sandbox = self.folder_for_copying(chat);
        let wanted = CopyToSend {
            git: git_program(None).to_owned(),
            store: copies.store().to_owned(),
            data_folder: self.data_folder.clone(),
            copy,
            held,
        };
        let store = Needs {
            read: vec![copies.store().to_owned()],
            ..Needs::default()
        };
        let sent = async {
            let command = self.copying(&sandbox, policy, folder, store).await?;
            let unreadable = "Git could not read everything that the folder's repository refers to";
            run_copying(command, SEND_COPY, &wanted, to, unreadable).await
        };
        let sent = sent.await;
        delete(sandbox, fs::remove_dir_all).await;
        sent
    }

    fn folder_for_copying(&self, chat: ChatId) -> PathBuf {
        let name = format!("{chat}-copy-{}", Uuid::new_v4().simple());
        self.runtime_folder.join("sandbox").join(name)
    }

    /// The server's own program in a sandbox where it can read the folder, if that is
    /// still there.
    async fn copying(
        &self,
        sandbox: &Path,
        policy: &ChatPolicy,
        folder: PathBuf,
        mut needs: Needs,
    ) -> Result<Command> {
        let policy = ChatPolicy {
            files: policy.files,
            extra_folders: policy.extra_folders.clone(),
            change_files: false,
            internet: Internet::Off,
            ..ChatPolicy::isolated()
        };
        let home = sandbox.join("home");
        let (new_home, stores) = (home.clone(), needs.change.clone());
        let folder = blocking(move || {
            make_private(&new_home)?;
            stores.iter().try_for_each(fs::create_dir_all)?;
            make_home_for_git(&new_home)?;
            anyhow::Ok(if folder.exists() { folder } else { new_home })
        })
        .await?;
        let program = env::current_exe()?;
        needs.read.extend([program.clone(), home.clone()]);
        let inside = Inside {
            folder,
            needs,
            approvals: sandbox.join(APPROVALS),
            logins: Vec::new(),
            git_certificates: Vec::new(),
            environment: vec!["XDG_CONFIG_HOME".to_owned()],
            display: None,
        };
        let wrapper = self.enclose(sandbox.to_owned(), inside, &policy).await?;
        let mut command = Command::new(&wrapper[0]);
        command
            .args(&wrapper[1..])
            .arg(program)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(SETTINGS_FOLDER));
        Ok(command)
    }

    /// What starts a program of an app in the chat's folder, under the policy. Each call
    /// prepares a sandbox of its own, for one start.
    pub async fn prepare_for_app(
        &self,
        chat: ChatId,
        folder: PathBuf,
        policy: &ChatPolicy,
        shell: PathBuf,
        display: Option<PathBuf>,
    ) -> Result<Vec<OsString>> {
        let sandboxes = self.runtime_folder.join("sandbox");
        let looked_in = sandboxes.clone();
        for ended in blocking(move || ended_for_apps(&looked_in)).await? {
            delete(ended.join(IN_USE), fs::remove_file).await;
            delete(ended, fs::remove_dir_all).await;
        }

        let name = format!("{FOR_APP}{}", Uuid::new_v4().simple());
        let sandbox = sandboxes.join(name);
        let in_use = sandbox.join(IN_USE);
        let inside = Inside {
            folder,
            needs: Needs {
                read: vec![shell],
                ..Needs::default()
            },
            approvals: self.approvals_of_commands(chat),
            logins: Vec::new(),
            git_certificates: Vec::new(),
            environment: Vec::new(),
            display,
        };
        let wrapper = self.enclose(sandbox, inside, policy).await?;
        let mut command = vec![
            env::current_exe()?.into(),
            RUN_FOR_APP.into(),
            in_use.clone().into(),
        ];
        command.extend(wrapper);
        blocking(move || write_private(&in_use, b"")).await?;
        Ok(command)
    }

    /// Starts the chat's desktop, which ends when the guard is dropped. The agent of a chat
    /// without a policy could reach it past a person who took it over.
    pub async fn launch_desktop(
        &self,
        chat: ChatId,
        has_policy: bool,
    ) -> Result<(UnixStream, DesktopGuard)> {
        let programs = Programs::discover();
        let programs =
            programs.map_err(|missing| anyhow!("{} is not installed", missing.join(" and ")))?;
        let refused = self.refusals().await.namespaces;
        let bubblewrap = self.bubblewrap.clone().filter(|_| refused.is_none());
        ensure!(
            bubblewrap.is_some() || !has_policy,
            "the chat has a policy, and this machine cannot keep its agent away from the screen"
        );
        let display = self.display(chat);
        let folder = display.parent().map(Path::to_owned);
        let folder = folder.context("the desktop's socket has no folder")?;
        let made = blocking(move || make_private(&folder)).await;
        made.map_err(|_| anyhow!("no private folder can be made for its socket"))?;
        let started = start_desktop(self.program.clone(), bubblewrap, display, programs).await?;
        Ok(started)
    }

    /// A short command that runs `command`, which signs in to `login`, once
    /// [`Sandbox::prepare_login`] was called.
    pub async fn sign_in_command(&self, login: &Path, command: String) -> Result<String> {
        let name = login.file_name().context("the login folder has no name")?;
        let script = self
            .runtime_folder
            .join("sandbox")
            .join(name)
            .join("sign-in");
        let shown = script.display().to_string().replace('\'', r"'\''");
        let content = format!("exec {command}\n");
        blocking(move || write_private(&script, content.as_bytes())).await?;
        Ok(format!("sh '{shown}'"))
    }

    async fn prepare_in(
        &self,
        sandbox: PathBuf,
        spec: &mut Spec,
        policy: &ChatPolicy,
        opened: Opened,
    ) -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        spec.port = Some(listener.local_addr()?.port());
        drop(listener);
        let mut needs = spec.needs();
        needs.ports.extend(opened.proxy);
        let certificate = opened.git.as_ref().map(|folder| folder.join(CERTIFICATE));
        let is_written = |file: &PathBuf| fs::metadata(file).is_ok_and(|it| it.len() > 0);
        let git_certificates = certificate.into_iter().filter(is_written).collect();
        needs.read.extend(opened.git);
        if let Some((tools, port)) = opened.tools {
            needs.read.push(tools.program);
            needs.read.extend(tools.file.parent().map(Path::to_owned));
            needs.ports.insert(port);
        }

        let mut logins = Vec::new();
        if let Some(login) = &spec.hidden_login {
            for request in &needs.logins {
                let command = token_command(spec.harness, login, &request.address)?;
                logins.push(json!({
                    "source": { "command": command },
                    "variable": request.variable,
                    "address": request.address,
                    "header": request.header,
                    "format": request.format,
                    "requests": [],
                    "other_requests": "allow",
                }));
            }
        }

        let inside = Inside {
            folder: PathBuf::from(&spec.folder),
            needs,
            approvals: sandbox.join(APPROVALS),
            logins,
            git_certificates,
            environment: spec.variables(),
            display: None,
        };
        spec.wrapper = self.enclose(sandbox, inside, policy).await?;
        Ok(())
    }

    /// Writes down what a sandbox opens, and returns what starts a command in it.
    async fn enclose(
        &self,
        sandbox: PathBuf,
        inside: Inside,
        policy: &ChatPolicy,
    ) -> Result<Vec<OsString>> {
        let nono = self.nono.clone().context("nono is not installed")?;
        let PolicyInUse {
            policy,
            has_namespaces,
        } = self.in_words(policy).await;
        let bubblewrap = self.bubblewrap.clone().filter(|_| has_namespaces);
        let own = [self.data_folder.clone(), self.runtime_folder.clone()];
        let programs = self.programs.clone();
        let mut read = inside.needs.read;
        read.extend(self.own_version.clone());
        let settings = sandbox.join(SETTINGS);
        let wrapper = vec![
            self.program.clone().into(),
            "run".into(),
            settings.clone().into(),
            "--".into(),
        ];
        blocking(move || {
            make_private(&sandbox)?;
            let mut told = json!({
                "nono": nono,
                "bubblewrap": bubblewrap,
                "folder": inside.folder,
                "private_folder": sandbox.join("box"),
                "hidden_folders": own,
                "programs": programs,
                "approvals": inside.approvals,
                "harness": {
                    "read": read,
                    "change": inside.needs.change,
                    "environment": inside.environment,
                    "sites": inside.needs.sites,
                    "ports": inside.needs.ports,
                    "logins": inside.logins,
                    "git_certificates": inside.git_certificates,
                },
                "policy": policy,
            });
            if let Some(display) = inside.display {
                told["display"] = json!(display);
            }

            write_private(&settings, told.to_string().as_bytes())
                .with_context(|| format!("{} could not be written", settings.display()))
        })
        .await?;
        Ok(wrapper)
    }

    /// Keeps what an app gave the agent, which its messages hide, until the agent ends.
    pub async fn keep_environment(
        &self,
        chat: ChatId,
        environment: &BTreeMap<String, String>,
    ) -> Result<()> {
        let folder = self.folder(chat);
        let content = serde_json::to_vec(environment)?;
        blocking(move || {
            make_private(&folder)?;
            write_private(&folder.join(ENVIRONMENT), &content)
        })
        .await?;
        Ok(())
    }

    /// What [`Sandbox::keep_environment`] kept for the chat's running agent.
    pub async fn environment_in_use(&self, chat: ChatId) -> Option<BTreeMap<String, String>> {
        let file = self.folder(chat).join(ENVIRONMENT);
        let kept = blocking(move || fs::read(file).ok()).await?;
        serde_json::from_slice(&kept).ok()
    }

    /// The policy that the chat's running agent was started with.
    pub async fn policy_in_use(&self, chat: ChatId) -> Option<PolicyInUse> {
        let told = self.told(chat).await?;
        Some(PolicyInUse {
            policy: told["policy"].clone(),
            has_namespaces: told["bubblewrap"].is_string(),
        })
    }

    /// What the sandbox of the chat's running agent opens to Git, if it has one. One that an
    /// earlier version made can lack either.
    pub async fn opened_to_git(&self, chat: ChatId) -> Option<OpenedToGit> {
        let told = self.told(chat).await?;
        let opened = &told["harness"];
        let certificates = opened["git_certificates"].as_array();
        Some(OpenedToGit {
            ports: serde_json::from_value(opened["ports"].clone()).unwrap_or_default(),
            has_certificate: certificates.is_some_and(|it| !it.is_empty()),
        })
    }

    /// What the sandbox of the chat's running agent was told, if it has one.
    async fn told(&self, chat: ChatId) -> Option<Value> {
        let settings = self.settings(chat);
        let told = blocking(move || fs::read(settings).ok()).await?;
        Some(serde_json::from_slice(&told).unwrap_or_default())
    }

    /// Whether the chat's running agent was started with another policy than this one, or
    /// lacks something that this machine can enforce now.
    pub async fn has_other_policy(&self, chat: ChatId, policy: Option<&ChatPolicy>) -> bool {
        let in_use = self.policy_in_use(chat).await;
        let (Some(in_use), Some(policy)) = (&in_use, policy) else {
            return in_use.is_some() || policy.is_some();
        };
        let wanted = self.in_words(policy).await;
        let is_policy = in_use.policy == wanted.policy || in_use.policy == described(policy);
        !is_policy || (wanted.has_namespaces && !in_use.has_namespaces)
    }

    /// Deletes what the sandbox of an agent that has ended left behind.
    ///
    /// The policy goes first, because an agent can leave files that nobody can delete.
    pub async fn clean(&self, chat: ChatId) {
        delete(self.settings(chat), fs::remove_file).await;
        delete(self.folder(chat), fs::remove_dir_all).await;
    }

    pub async fn clean_session_files(&self, chat: ChatId) {
        delete(self.session_files_folder(chat), fs::remove_dir_all).await;
    }

    pub async fn clean_commands(&self, chat: ChatId) {
        delete(self.approvals_of_commands(chat), fs::remove_file).await;
    }

    fn folder(&self, chat: ChatId) -> PathBuf {
        self.runtime_folder.join("sandbox").join(chat.to_string())
    }

    fn session_files_folder(&self, chat: ChatId) -> PathBuf {
        let name = format!("{chat}-session");
        self.runtime_folder.join("sandbox").join(name)
    }

    fn settings(&self, chat: ChatId) -> PathBuf {
        self.folder(chat).join(SETTINGS)
    }
}

#[cfg(target_os = "linux")]
async fn start_desktop(
    sandbox: PathBuf,
    bubblewrap: Option<PathBuf>,
    display: PathBuf,
    Programs { sway, wayvnc }: Programs,
) -> io::Result<(UnixStream, DesktopGuard)> {
    let launch = runtime_sandbox::DesktopLaunch {
        sandbox,
        bubblewrap,
        display,
        sway,
        wayvnc,
    };
    launch.launch().await
}

#[cfg(not(target_os = "linux"))]
async fn start_desktop(
    _: PathBuf,
    _: Option<PathBuf>,
    _: PathBuf,
    _: Programs,
) -> io::Result<(UnixStream, DesktopGuard)> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Gives the program in a sandbox what is wanted, and passes on what it writes. If it
/// fails, the error is `unreadable`, and only the log says what the program complained about:
/// that can name folders of other chats.
async fn run_copying(
    mut command: Command,
    action: &str,
    wanted: &impl Serialize,
    to: &mut (impl AsyncWrite + Unpin),
    unreadable: &'static str,
) -> Result<()> {
    command
        .arg(action)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut copying = command.spawn()?;
    let mut told = copying.stdin.take().context("the sandbox has no input")?;
    told.write_all(&serde_json::to_vec(wanted)?).await?;
    drop(told);
    let mut written = copying.stdout.take().context("the sandbox has no output")?;
    let mut errors = copying.stderr.take().context("the sandbox has no errors")?;
    let mut problem = Vec::new();
    let (passed_on, _) = tokio::try_join!(
        tokio::io::copy(&mut written, to),
        errors.read_to_end(&mut problem)
    )?;
    let status = copying.wait().await?;
    if status.success() && passed_on > 0 {
        return Ok(());
    }

    let problem = String::from_utf8_lossy(&problem);
    eprintln!("A sandbox could not {action}: {}", problem.trim());
    bail!(unreadable)
}

/// The sandboxes of programs of apps that have ended, or were never started.
fn ended_for_apps(sandboxes: &Path) -> io::Result<Vec<PathBuf>> {
    let found = match fs::read_dir(sandboxes) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        found => found?,
    };
    let mut ended = Vec::new();
    for sandbox in found {
        let sandbox = sandbox?;
        if !sandbox.file_name().to_string_lossy().starts_with(FOR_APP) {
            continue;
        }

        let in_use = match File::open(sandbox.path().join(IN_USE)) {
            Ok(in_use) => Some(in_use),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => continue,
        };
        let found = match &in_use {
            Some(in_use) => in_use.metadata(),
            None => sandbox.metadata(),
        };
        let Ok(changed) = found else {
            continue;
        };
        let age = changed.modified()?.elapsed();
        let is_free = in_use.is_none_or(|in_use| in_use.try_lock().is_ok());
        if age.is_ok_and(|age| age > STARTS_WITHIN) && is_free {
            ended.push(sandbox.path());
        }
    }

    Ok(ended)
}

async fn delete(path: PathBuf, delete: fn(PathBuf) -> io::Result<()>) {
    let name = path.display().to_string();
    let deleted = blocking(move || delete(path)).await;
    if let Err(error) = deleted
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("{name} of a sandbox could not be deleted: {error}");
    }
}

/// The policy in the words of `runtime_sandbox`. Naming every field here makes a
/// new one a build failure instead of a rule that is left out.
fn described(policy: &ChatPolicy) -> Value {
    let ChatPolicy {
        web_search,
        internet,
        sites,
        other_sites,
        local_network,
        files,
        change_files,
        extra_folders,
        open_ports,
        containers,
        graphics_card,
        environment,
        memory_megabytes,
        processes,
        commands,
    } = policy;
    json!({
        "web_search": web_search,
        "internet": internet,
        "sites": sites,
        "other_sites": other_sites,
        "local_network": local_network,
        "files": files,
        "change_files": change_files,
        "extra_folders": extra_folders,
        "open_ports": open_ports,
        "containers": containers,
        "graphics_card": graphics_card,
        "environment": environment,
        "memory_megabytes": memory_megabytes,
        "processes": processes,
        "commands": commands,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_isolated_policy_is_the_one_that_the_sandbox_is_tested_with() {
        let tested = include_str!("../../runtime_sandbox/tests/isolated.json");
        let tested: Value = serde_json::from_str(tested).unwrap();

        assert_eq!(described(&ChatPolicy::isolated()), tested);
    }
}
