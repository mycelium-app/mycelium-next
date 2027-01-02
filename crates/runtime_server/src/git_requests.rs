//! Carries the Git requests of chats, and prepares what their Git and their `bao` need for it: from the proxy of a chat's machine to a control plane
//! node, which has the login. A person is asked on the chat's machine.
//!
//! A chat's Git shows a pass that works only here and counts only while this machine owns
//! the chat. The clone that a person started has a pass of its own, because the person's
//! choice is the answer to what would be asked.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    net::IpAddr,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context, Result, anyhow, bail};
use runtime_protocol::{
    command::{CommandError, ErrorReason},
    git::{self, Repository},
    id::{ChatId, GitToolId, GroupId, MachineId, Term},
    mcp::Outcome,
};
use runtime_proxy::messages::{
    self, Caller, Command, Reply,
    git::{Answer, Ended, Question, Serve, Servers, Session},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::UnixStream,
    select,
    sync::oneshot,
};
use uuid::Uuid;

use crate::{
    approvals::{self, Asked, FromAgent, new_request},
    blocking::blocking,
    chat::Request,
    chats::Chats,
    files::write_private,
    folders::make_private,
    git_questions::{GitUse, Verdict, judge},
    network::{
        ModelStream, Network,
        git::{
            GitAnswer, GitCall, GitRefused, GitRequest, GitTarget, TOKEN_WAITS_FOR_TOOL,
            choice::{GitChoice, GitTries, GitTry},
        },
        is_worth_asking_another,
    },
    providers::carry,
    refusal::{refusal, refused},
    rights::Right,
    setup::Setup,
};

/// Of the name and password that a proxy wants, only the password counts.
const ANYONE: &str = "chat";
/// Git LFS reads the file, and Git also the folder, which counts beside the file that a sandbox
/// names. OpenSSL looks for a certificate in a folder by a number that it makes from the owner's name, which
/// `runtime_proxy` never changes.
pub const CERTIFICATE: &str = "c91a3518.0";
const SETTINGS: &str = "settings";
/// `bao` reads only the file.
const BAO_CERTIFICATE: &str = "bao.pem";
/// How the proxy tells the `bao` of a chat from its Git.
const BAO: &str = "bao";
/// `bao` knows each of its variables also by the name that Vault gave it.
const BAO_PREFIXES: [&str; 2] = ["BAO", "VAULT"];
/// A person may have to answer first.
const BAO_WAITS: &str = "24h";
/// Without one, `bao` reads the person's own login, which a sandbox refuses. The proxy never
/// sends it.
const NO_BAO_TOKEN: &str = "not-a-token-runtime-adds-it";
/// The folders with what the agent's Git reads, and the Git of a clone.
const OF_AGENT: &str = "agent";
const OF_CLONE: &str = "clone";
const PAST_PROXIES: [&str; 2] = ["no_proxy", "NO_PROXY"];
const SEPARATORS: [char; 2] = [',', ' '];

/// Requests of other machines that the proxy of this control plane node has.
#[derive(Default)]
pub struct ServedGit(Mutex<BTreeMap<String, GitRequest>>);

impl ServedGit {
    fn requests(&self) -> MutexGuard<'_, BTreeMap<String, GitRequest>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The passes of the clones that are being made.
#[derive(Clone, Default)]
pub struct ClonePasses(Arc<Mutex<BTreeMap<ChatId, String>>>);

impl ClonePasses {
    fn passes(&self) -> MutexGuard<'_, BTreeMap<ChatId, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Lets a clone read the repository until this is dropped.
pub struct ClonePass {
    passes: ClonePasses,
    chat: ChatId,
    pass: String,
}

impl Drop for ClonePass {
    fn drop(&mut self) {
        let mut passes = self.passes.passes();
        if passes.get(&self.chat) == Some(&self.pass) {
            passes.remove(&self.chat);
        }
    }
}

/// Who shows a pass.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum By {
    Agent,
    /// The clone that a person started.
    Clone,
}

/// The chat of this machine that a pass belongs to.
pub struct GitCaller {
    pub chat: ChatId,
    pub term: Term,
    group: Option<GroupId>,
    /// What the chat was started with.
    repository: Option<Repository>,
    pub by: By,
}

impl GitCaller {
    /// The tool that a person chose this repository from.
    fn tool_of(&self, repository: &str) -> Option<GitToolId> {
        let chosen = self.repository.as_ref()?;
        let address = &chosen.address;
        let address = address.strip_suffix(".git").unwrap_or(address);
        (address == repository).then_some(chosen.tool)
    }
}

/// How a chat's Git and its `bao` find the servers of the network.
pub struct ForGit {
    pub environment: BTreeMap<String, String>,
    /// The folder with their settings, which they have to be able to read.
    pub folder: PathBuf,
}

impl Setup {
    /// For everything that the chat's agent starts. `inherits` says whether that also gets
    /// the variables of this program. If the proxy does not answer, the agent goes without
    /// the servers until [`Chats::look_after_git`] succeeds.
    pub async fn git_for_agent(
        &self,
        network: &Network,
        chat: ChatId,
        group: Option<GroupId>,
        inherits: bool,
    ) -> Result<ForGit> {
        let file = self.git_pass_file(chat);
        let folder = self.git_folder(chat).join(OF_AGENT);
        let to = folder.clone();
        let kept = blocking(move || {
            make_private(&to)?;
            if file.exists() {
                return anyhow::Ok(());
            }

            write_private(&file, new_pass(chat).as_bytes())?;
            Ok(())
        });
        kept.await?;
        let written = async {
            let settings = self.git_settings(network).await?;
            self.write_git_settings(chat, settings).await
        };
        if let Err(error) = written.await {
            eprintln!("Chat {chat} cannot use the Git servers of the network: {error:#}");
        }

        let mut git = for_git(folder, inherits);
        let servers = network.git_servers();
        for name in PAST_PROXIES {
            if let Ok(direct) = env::var(name) {
                let direct = without_servers(&direct, &servers);
                git.environment.insert(name.to_owned(), direct);
            }
        }

        match self.environment_for_bao(network, chat, group).await {
            Ok(of_bao) => git.environment.extend(of_bao),
            Err(error) => eprintln!("Chat {chat} cannot use OpenBao: {error:#}"),
        }

        Ok(git)
    }

    /// Empty for a group without an OpenBao tool.
    async fn environment_for_bao(
        &self,
        network: &Network,
        chat: ChatId,
        group: Option<GroupId>,
    ) -> Result<BTreeMap<String, String>> {
        let Some(address) = network.default_bao(group) else {
            return Ok(BTreeMap::new());
        };
        let file = self.git_pass_file(chat);
        let pass = blocking(move || fs::read_to_string(file)).await?;
        let port = self.proxy.port().await?;
        let certificate = self.git_folder(chat).join(OF_AGENT).join(BAO_CERTIFICATE);
        let values = [
            ("ADDR", address),
            (
                "PROXY_ADDR",
                format!("http://{BAO}:{pass}@127.0.0.1:{port}"),
            ),
            ("CACERT", certificate.to_string_lossy().into_owned()),
            ("CLIENT_TIMEOUT", BAO_WAITS.to_owned()),
            ("MAX_RETRIES", "0".to_owned()),
            ("TOKEN", NO_BAO_TOKEN.to_owned()),
        ];
        let named = BAO_PREFIXES.iter().flat_map(|prefix| {
            let values = values.iter();
            values.map(move |(name, value)| (format!("{prefix}_{name}"), value.clone()))
        });
        Ok(named.collect())
    }

    /// Whether the chat's running agent was started with another way to OpenBao than it would
    /// get now.
    pub async fn misses_bao(
        &self,
        network: &Network,
        chat: ChatId,
        group: Option<GroupId>,
    ) -> bool {
        let Ok(wanted) = self.environment_for_bao(network, chat, group).await else {
            return false;
        };
        let Some(given) = self.sandbox.environment_in_use(chat).await else {
            return !wanted.is_empty();
        };
        let has_bao = given.contains_key("BAO_PROXY_ADDR");
        has_bao == wanted.is_empty()
            || wanted
                .iter()
                .any(|(name, value)| given.get(name) != Some(value))
    }

    /// Whether the chat's running agent reaches a Git server without the proxy, or cannot
    /// reach the proxy, because the server was added after the agent had started. An agent
    /// that a new start would not help stays.
    pub async fn misses_git_proxy(&self, network: &Network, chat: ChatId) -> bool {
        let servers = network.git_servers();
        if servers.is_empty() {
            return false;
        }

        let environment = self.sandbox.environment_in_use(chat).await;
        let environment = environment.unwrap_or_default();
        let mut direct = PAST_PROXIES.iter().filter_map(|it| environment.get(*it));
        if direct.any(|direct| without_servers(direct, &servers) != *direct) {
            return true;
        }

        let Some(opened) = self.sandbox.opened_to_git(chat).await else {
            return false;
        };
        let last_port = self.proxy.last_port().await;
        if opened.has_certificate && last_port.is_some_and(|port| opened.ports.contains(&port)) {
            return false;
        }

        let Ok(settings) = self.git_settings(network).await else {
            return false;
        };
        let lacks_port = !opened.ports.contains(&settings.port);
        let lacks_certificate = !opened.has_certificate;
        let is_written = self.write_git_settings(chat, settings).await.is_ok();
        lacks_port || (lacks_certificate && is_written)
    }

    /// For the clone that a person started. It takes nothing from this program.
    pub async fn git_for_clone(
        &self,
        network: &Network,
        chat: ChatId,
    ) -> Result<(ForGit, ClonePass)> {
        let pass = new_pass(chat);
        let passes = self.clone_passes.clone();
        passes.passes().insert(chat, pass.clone());
        let held = ClonePass {
            passes,
            chat,
            pass: pass.clone(),
        };
        let folder = self.git_folder(chat).join(OF_CLONE);
        let settings = self.git_settings(network).await?;
        let to = folder.clone();
        blocking(move || settings.write(&to, &pass)).await?;
        Ok((for_git(folder, false), held))
    }

    async fn write_git_settings(&self, chat: ChatId, settings: GitSettings) -> Result<()> {
        let (file, folder) = (self.git_pass_file(chat), self.git_folder(chat));
        blocking(move || settings.write(&folder.join(OF_AGENT), &fs::read_to_string(file)?)).await
    }

    async fn git_settings(&self, network: &Network) -> Result<GitSettings> {
        let servers = network.git_servers();
        let bao_servers = network.bao_servers();
        if servers.is_empty() && bao_servers.is_empty() {
            return Ok(GitSettings::default());
        }

        let certificate = async |command: fn(Servers) -> Command, servers: BTreeSet<String>| {
            if servers.is_empty() {
                return Ok(String::new());
            }

            match self.proxy.ask(&command(Servers(servers))).await? {
                Reply::Certificate { pem } => Ok(pem),
                Reply::Failed { reason } => bail!("{reason}"),
                reply => bail!("the proxy answered {reply:?}"),
            }
        };
        let of_bao = certificate(Command::UseBaoServers, bao_servers).await;
        let bao_certificate = of_bao.unwrap_or_else(|error| {
            eprintln!("No chat of this machine can use OpenBao: {error:#}");
            String::new()
        });
        Ok(GitSettings {
            port: self.proxy.port().await?,
            certificate: certificate(Command::UseGitServers, servers.clone()).await?,
            bao_certificate,
            servers,
            ssh_addresses: network.git_ssh_addresses(),
        })
    }

    async fn shows_git_pass(&self, chat: ChatId, shown: &str) -> Option<By> {
        let of_clone = self.clone_passes.passes().get(&chat).cloned();
        if of_clone.is_some_and(|pass| pass == shown) {
            return Some(By::Clone);
        }

        let file = self.git_pass_file(chat);
        let pass = blocking(move || fs::read_to_string(file)).await.ok()?;
        (pass == shown).then_some(By::Agent)
    }

    /// Those whose agent has been told of the settings.
    async fn chats_with_git(&self) -> Vec<ChatId> {
        let folder = self.git_folders();
        blocking(move || {
            let entries = fs::read_dir(folder).into_iter().flatten().flatten();
            let entries = entries.filter(|entry| entry.path().join("pass").exists());
            let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
            names.filter_map(|name| name.parse().ok()).collect()
        })
        .await
    }

    fn git_pass_file(&self, chat: ChatId) -> PathBuf {
        self.git_folder(chat).join("pass")
    }
}

/// What Git needs to reach the servers of the network through the proxy of this machine.
#[derive(Clone, Default)]
struct GitSettings {
    port: u16,
    certificate: String,
    bao_certificate: String,
    servers: BTreeSet<String>,
    /// Each with the address of its server.
    ssh_addresses: BTreeSet<(String, String)>,
}

impl GitSettings {
    fn write(&self, folder: &Path, pass: &str) -> Result<()> {
        let trusted = folder.to_str().context("the data folder is not text")?;
        let mut settings = String::new();
        for server in &self.servers {
            let proxy = format!("http://{ANYONE}:{pass}@127.0.0.1:{}", self.port);
            settings.push_str(&format!("[http {}]\n", quoted(&format!("{server}/"))));
            settings.push_str(&format!("\tproxy = {}\n", quoted(&proxy)));
            settings.push_str("\tproxyAuthMethod = basic\n");
            settings.push_str(&format!("\tsslCAPath = {}\n", quoted(trusted)));
            let file = quoted(&format!("{trusted}/{CERTIFICATE}"));
            settings.push_str(&format!("\tsslCAInfo = {file}\n"));
        }

        for (server, ssh) in &self.ssh_addresses {
            settings.push_str(&format!("[url {}]\n", quoted(&format!("{server}/"))));
            settings.push_str(&format!("\tinsteadOf = {}\n", quoted(ssh)));
        }

        let files = [
            (CERTIFICATE, &self.certificate),
            (BAO_CERTIFICATE, &self.bao_certificate),
            (SETTINGS, &settings),
        ];
        for (name, content) in files {
            let file = folder.join(name);
            if fs::read_to_string(&file).is_ok_and(|before| before == *content) {
                continue;
            }

            make_private(folder)?;
            write_private(&file, content.as_bytes())?;
        }

        Ok(())
    }
}

/// As Git reads a value in a file.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', r"\\").replace('"', "\\\""))
}

/// Has Git read the settings in this folder after its own, each time that it starts.
fn for_git(folder: PathBuf, inherits: bool) -> ForGit {
    let read = |name: &str| env::var(name).ok().filter(|_| inherits);
    let count = read("GIT_CONFIG_COUNT").and_then(|count| count.parse().ok());
    let number: usize = count.unwrap_or(0);
    let settings = folder.join(SETTINGS).to_string_lossy().into_owned();
    let environment = BTreeMap::from([
        ("GIT_CONFIG_COUNT".to_owned(), (number + 1).to_string()),
        (
            format!("GIT_CONFIG_KEY_{number}"),
            "include.path".to_owned(),
        ),
        (format!("GIT_CONFIG_VALUE_{number}"), settings),
    ]);

    ForGit {
        environment,
        folder,
    }
}

fn new_pass(chat: ChatId) -> String {
    format!("{chat}.{}", Uuid::new_v4().simple())
}

/// What is reached without a proxy, except these servers. Git would go past Runtime there.
/// If one of them has an IP address as its name, every range of addresses is left out.
fn without_servers(direct: &str, servers: &BTreeSet<String>) -> String {
    let hosts = servers.iter().map(|server| {
        let host = server.trim_start_matches("https://");
        let host = host.split_once(':').map_or(host, |(host, _)| host);
        host.to_ascii_lowercase()
    });
    let hosts: Vec<_> = hosts.collect();
    let stays = |entry: &&str| {
        let name = entry.trim_start_matches('*').trim_start_matches('.');
        let name = name.split_once(':').map_or(name, |(name, _)| name);
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        let is_network = entry.contains('/');
        let is_of = |host: &String| {
            let before = host.strip_suffix(&name);
            let is_in_network = is_network && host.parse::<IpAddr>().is_ok();
            is_in_network || before.is_some_and(|it| it.is_empty() || it.ends_with('.'))
        };
        !entry.is_empty() && !name.is_empty() && !hosts.iter().any(is_of)
    };
    let entries: Vec<_> = direct.split(SEPARATORS).filter(stays).collect();
    entries.join(",")
}

impl Chats {
    /// Answers about the Git servers of the network, and what chats did there.
    pub async fn git(&self, request: git::Request) -> Result<git::Reply, CommandError> {
        let network = self.network();
        if let Some(me) = network.machine().filter(|_| network.is_control_plane()) {
            let answer = self.answer_git(&me, request.clone()).await;
            if !matches!(&answer, Err(error) if is_worth_asking_another(error)) {
                return answer;
            }
        }

        network.ask_about_git(&request).await
    }

    /// The same for `caller`, the machine that asks this control plane node.
    pub async fn answer_git(
        &self,
        caller: &MachineId,
        request: git::Request,
    ) -> Result<git::Reply, CommandError> {
        let command = match self.network().answer_git(caller, request).await? {
            GitAnswer::Known(reply) => return Ok(reply),
            GitAnswer::AskProxy(command) => command,
        };
        let unavailable = |reason: String| refusal(ErrorReason::Unavailable, reason);
        match self.setup().proxy.ask(&command).await {
            Ok(Reply::TokenChecked(checked)) => Ok(git::Reply::Checked(checked)),
            Ok(Reply::Repositories { found, next }) => Ok(git::Reply::Repositories { found, next }),
            Ok(Reply::LoginRefused) => Err(refusal(
                ErrorReason::SignInNeeded,
                "The Git server refuses the access token. Enter another one",
            )),
            Ok(Reply::Failed { reason }) => Err(unavailable(reason)),
            Ok(_) | Err(_) => Err(proxy_is_away()),
        }
    }

    /// Has the Git of running agents know the servers of the network, and finds out whether
    /// the logins of this control plane node work.
    pub async fn look_after_git(&self) {
        let network = self.network();
        let setup = self.setup();
        let told = async {
            let settings = setup.git_settings(network).await?;
            for chat in setup.chats_with_git().await {
                setup.write_git_settings(chat, settings.clone()).await?;
            }

            anyhow::Ok(())
        };
        if let Err(error) = told.await {
            eprintln!("Chats cannot use the Git servers of the network: {error:#}");
        }

        for (tool, login) in network.unchecked_git_logins() {
            let token = login.token.clone();
            let answer = self.setup().proxy.ask(&Command::CheckToken(login)).await;
            network.keep_git_login(tool, token, answer);
        }

        let forgotten = network.forget_unused_tokens(TOKEN_WAITS_FOR_TOOL);
        if let Err(error) = forgotten.await {
            eprintln!(
                "Unused access tokens are not removed yet: {}",
                error.message
            );
        }
    }

    /// Answers the proxy of this machine about one request of Git.
    pub async fn answer_git_question(
        &self,
        mut stream: BufReader<UnixStream>,
        question: Question,
    ) -> Result<()> {
        let way = match &question.caller {
            Caller::Chat { machine, .. } => {
                let request = self
                    .served_git()
                    .requests()
                    .get(&question.session.0)
                    .cloned();
                match request {
                    Some(request) => self.call_git(machine, request, &question).await,
                    None => Err(no_pass()),
                }
            }
            Caller::Pass(shown) => {
                let Some(way) = self.pass_git_on(shown, &question, &mut stream).await else {
                    return Ok(());
                };
                way
            }
        };
        match way {
            Ok(Way::Here(call)) => {
                let answer = Answer::Call {
                    login: call.login.clone(),
                    without_login: call.without_login.clone(),
                };
                messages::write(&mut stream, &answer).await?;
                let ended: Ended = messages::read(&mut stream).await?;
                let kept = self.network().end_git_call(call, &ended).await;
                kept.map_err(|error| anyhow!(error.message))
            }
            Ok(Way::Through(node)) => {
                messages::write(&mut stream, &Answer::PassOn).await?;
                carry(stream, node).await
            }
            Err(CommandError { message, .. }) => {
                messages::write(&mut stream, &Answer::Refuse { reason: message }).await?;
                Ok(())
            }
        }
    }

    /// For a request of this machine's own chat. `None` if Git left while a person was asked.
    async fn pass_git_on(
        &self,
        shown: &str,
        question: &Question,
        stream: &mut BufReader<UnixStream>,
    ) -> Option<Result<Way, CommandError>> {
        let asked = async {
            let caller = self.git_caller(shown).await?;
            let GitCaller { chat, term, by, .. } = caller;
            let mut request = GitRequest {
                chat,
                term,
                session: question.session.clone(),
                allowed: question.allowed || by == By::Clone,
                asked: false,
                tool: None,
            };
            let wanted = GitUse::of(&question.request);
            if by == By::Clone && wanted != GitUse::Fetch {
                return Err(no_pass());
            }

            let target = self.git_target(&caller, &mut request, question).await?;
            let verdict = judge(&target, &wanted);
            let Verdict::Ask {
                question: asks,
                title,
                description,
            } = verdict
            else {
                request.allowed = true;
                return Ok(Some(request));
            };
            if request.allowed {
                request.asked = by == By::Clone;
                return Ok(Some(request));
            }

            let asks = approvals::Question::Git(asks);
            let asked = self.ask_person(chat, asks, title, description, stream);
            let Some(is_allowed) = asked.await else {
                self.note_refused_git(request, question, Outcome::NotAnswered)
                    .await;
                return Ok(None);
            };
            request.asked = true;
            request.allowed = is_allowed;
            if !is_allowed {
                self.note_refused_git(request, question, Outcome::Rejected)
                    .await;
                return Err(refusal(
                    ErrorReason::NotAllowed,
                    "A person did not allow this",
                ));
            }

            Ok(Some(request))
        };
        let request = match asked.await {
            Ok(Some(request)) => request,
            Ok(None) => return None,
            Err(error) => return Some(Err(error)),
        };
        let network = self.network();
        if let Some(me) = network.machine().filter(|_| network.is_control_plane()) {
            return Some(self.call_git(&me, request, question).await);
        }

        Some(network.open_git_request(&request).await.map(Way::Through))
    }

    /// The tool whose login and rules count for a request of this machine's own chat. Names it
    /// in the request if several have the address.
    async fn git_target(
        &self,
        caller: &GitCaller,
        request: &mut GitRequest,
        question: &Question,
    ) -> Result<GitTarget, CommandError> {
        let network = self.network();
        let mut targets = network.git_targets(caller.group, &question.repository)?;
        let wanted = GitUse::of(&question.request);
        let usable = targets.iter().filter(|it| it.may(&wanted));
        let usable: Vec<_> = usable.map(|it| it.tool).collect();
        let chosen = match usable.as_slice() {
            _ if targets.len() == 1 => None,
            [] => None,
            [only] => Some(*only),
            _ => {
                let choice = GitChoice {
                    request: request.clone(),
                    repository: question.repository.clone(),
                    wanted: question.request.clone(),
                    first: caller.tool_of(&question.repository),
                };
                let chosen = match network.machine().filter(|_| network.is_control_plane()) {
                    Some(me) => self.choose_git_tool(&me, &choice).await,
                    None => network.ask_for_git_tool(&choice).await,
                };
                match chosen {
                    Ok(chosen) => Some(chosen?),
                    Err(error) if is_worth_asking_another(&error) => None,
                    Err(error) => return Err(error),
                }
            }
        };
        request.tool = chosen;
        let Some(chosen) = chosen else {
            return Ok(targets.swap_remove(0));
        };
        targets
            .into_iter()
            .find(|it| it.tool == chosen)
            .ok_or_else(|| {
                refusal(
                    ErrorReason::Unavailable,
                    "The Git servers of this network are being changed. Try again",
                )
            })
    }

    /// Finds out on this control plane node which tool a request of `machine` is to use. The
    /// inner answer is that none can be used, or that the Git server does not say.
    pub async fn choose_git_tool(
        &self,
        machine: &MachineId,
        choice: &GitChoice,
    ) -> Result<Result<GitToolId, CommandError>, CommandError> {
        let network = self.network();
        let (wanted, tries) = match network.git_tries(machine, choice)? {
            GitTries::Known(tool) => return Ok(Ok(tool)),
            GitTries::InOrder(wanted, tries) => (wanted, tries),
        };
        let mut refused = Vec::new();
        let mut repository = String::new();
        for GitTry { tool, name, asked } in tries {
            repository.clone_from(&asked.repository);
            match self.setup().proxy.ask(&Command::TryLogin(asked)).await {
                Ok(Reply::LoginAccepted) => {
                    network.keep_git_choice(wanted, tool)?;
                    return Ok(Ok(tool));
                }
                Ok(Reply::LoginRefused) => refused.push(name),
                Ok(Reply::Failed { reason }) => {
                    let problem = format!("{name} did not say who may use {repository}. {reason}");
                    return Ok(Err(refusal(ErrorReason::Unavailable, problem)));
                }
                Ok(_) | Err(_) => return Err(proxy_is_away()),
            }
        }

        let problem = format!(
            "None of the access tokens that this chat may use reaches {repository}. Runtime tried {}",
            refused.join(", ")
        );
        Ok(Err(refusal(ErrorReason::NotAllowed, problem)))
    }

    async fn call_git(
        &self,
        machine: &MachineId,
        request: GitRequest,
        question: &Question,
    ) -> Result<Way, CommandError> {
        let called = self.network().call_git(machine, &request, question).await;
        called.map(Way::Here)
    }

    async fn note_refused_git(&self, request: GitRequest, question: &Question, outcome: Outcome) {
        let refused = GitRefused {
            request,
            repository: question.repository.clone(),
            wanted: question.request.clone(),
            outcome,
        };
        if let Err(error) = self.network().note_refused_git(&refused).await {
            eprintln!(
                "What a person did not allow Git to do is not in the activity: {}",
                error.message
            );
        }
    }

    /// Has the chat ask a person. `None` if the program at the other end of `stream` left
    /// before there was an answer.
    pub async fn ask_person(
        &self,
        chat: ChatId,
        question: approvals::Question,
        title: String,
        description: String,
        stream: &mut BufReader<UnixStream>,
    ) -> Option<bool> {
        let (answer, answered) = oneshot::channel();
        let id = new_request();
        let asked = Asked {
            request: id.clone(),
            question,
            server_name: None,
            title,
            description,
            subject: None,
            answer,
        };
        self.tell_chat(chat, FromAgent::Asked(asked.into())).await;
        select! {
            answer = answered => Some(answer.unwrap_or(false)),
            _ = stream.fill_buf() => {
                self.tell_chat(chat, FromAgent::HungUp(id)).await;
                None
            }
        }
    }

    async fn tell_chat(&self, chat: ChatId, news: FromAgent) {
        let _ = self.task(chat).send(Request::OfGit(news)).await;
    }

    pub async fn git_caller(&self, shown: &str) -> Result<GitCaller, CommandError> {
        let chat = shown
            .split_once('.')
            .map(|(chat, _)| ChatId::from_str(chat));
        let Some(Ok(chat)) = chat else {
            return Err(no_pass());
        };
        let by = self.setup().shows_git_pass(chat, shown).await;
        let by = by.ok_or_else(no_pass)?;
        let Right::Owned { term, .. } = self.network().right(chat) else {
            return Err(no_pass());
        };
        let log = self.log();
        let state = blocking(move || log.state(chat)).await.map_err(refused)?;
        Ok(GitCaller {
            chat,
            term,
            group: state.group,
            repository: state.repository,
            by,
        })
    }

    /// Hands a request from another machine to the proxy of this control plane node.
    pub async fn serve_git_request(
        &self,
        machine: MachineId,
        request: GitRequest,
        mut stream: ModelStream,
    ) -> Result<()> {
        let allowed = self.network().may_request_git(&machine, &request);
        stream.accept(&allowed).await?;
        allowed.map_err(|error| anyhow!(error.message))?;
        let mut proxy = BufReader::new(self.setup().proxy.connect().await?);
        let number = Uuid::new_v4().simple().to_string();
        let serve = Serve {
            machine,
            chat: request.chat,
            session: Session(number.clone()),
            allowed: request.allowed,
        };
        self.served_git().requests().insert(number.clone(), request);
        let served = async {
            messages::write(&mut proxy, &Command::ServeGit(serve)).await?;
            carry(proxy, stream).await
        };
        let served = served.await;
        self.served_git().requests().remove(&number);
        served
    }
}

enum Way {
    Here(GitCall),
    Through(ModelStream),
}

pub fn proxy_is_away() -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        "The server could not be asked, because runtime_proxy does not answer",
    )
}

pub fn no_pass() -> CommandError {
    refusal(
        ErrorReason::NotAllowed,
        "This chat may not use the tools of the network from this machine any more",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_servers_are_taken_out_of_what_goes_past_a_proxy() {
        let servers = ["https://git.example.com:8443", "https://code.example.org"];
        let servers = servers.map(str::to_owned).into();
        let direct =
            "localhost,.example.com, code.example.org,ample.org,10.0.0.0/8,other.example.org,*";
        assert_eq!(
            without_servers(direct, &servers),
            "localhost,ample.org,10.0.0.0/8,other.example.org"
        );
        let servers = [
            "https://192.0.2.7".to_owned(),
            "https://git.example.com".to_owned(),
        ]
        .into();
        let direct = "GIT.Example.com.,192.0.2.0/24,localhost";
        assert_eq!(without_servers(direct, &servers), "localhost");
    }
}
