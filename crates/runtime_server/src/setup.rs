use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use anyhow::Result;
use runtime_access::ChatPolicy;
use runtime_harness::{agent::Agents, harness::Harness};
use runtime_protocol::{
    id::{AccountId, ChatId, HarnessId, Tag},
    log::ChatFolder,
    settings::Files,
};
use serde::{Deserialize, Serialize};

use crate::{
    blocking::blocking,
    chat_tools::Attach,
    copies::{Copies, open_at_once},
    git_requests::ClonePasses,
    logins::Renewals,
    proxy::Proxy,
    sandbox::Sandbox,
};

/// Ends the names of login folders that only agents in a sandbox use.
const SANDBOXED: &str = "-sandboxed";
/// No chat can see what is in such a login folder.
const HIDDEN: &str = "-hidden";
/// The tag of the chats of Chats, which is no installed app.
/// The tag of the chats that belong to Chats.
pub const CHAT_TAG: &str = "chat";
/// Chats can see only the logins in such a login folder.
const SHARED: &str = "-shared";
/// Of the file that a worktree has in place of a Git folder.
const LONGEST_GIT_FILE: u64 = 8192;

/// What this machine gave the newest agent that it started for a chat. Unlike the chat's
/// log, no other machine can have written it.
#[derive(Serialize, Deserialize)]
pub struct Given {
    /// Everything it was told to follow.
    pub instructions: Option<String>,
    /// Says which inputs it got from the app that started the chat.
    pub app_inputs: Option<String>,
    pub web_search: bool,
    pub sandboxed: bool,
    pub folder: Option<String>,
    /// Whether the chat's folder settings are no news to the person: an OpenCode has
    /// started since it leaves them out, or no agent of an earlier version ran here.
    #[serde(default)]
    pub knows_folder_settings: bool,
}

impl Default for Given {
    /// What is known of agents of earlier versions.
    fn default() -> Self {
        Self {
            instructions: None,
            app_inputs: None,
            web_search: true,
            sandboxed: false,
            folder: None,
            knows_folder_settings: true,
        }
    }
}

/// The apps of this machine that have a window.
#[derive(Clone, Default)]
pub struct DesktopApps(BTreeMap<String, DesktopApp>);

#[derive(Clone)]
pub(crate) struct DesktopApp {
    pub(crate) name: String,
    pub(crate) program: PathBuf,
    pub(crate) desktop_entry: String,
}

impl DesktopApps {
    /// `folder` holds the programs that open the windows. `installed` are the
    /// ID, name and server program of each installed app.
    pub fn new<'a>(
        folder: &Path,
        installed: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    ) -> Self {
        let mut apps: BTreeMap<String, DesktopApp> = installed
            .into_iter()
            .map(|(app, name, server)| {
                let server = Path::new(server).file_name();
                let server = server.and_then(|server| server.to_str()).unwrap_or(app);
                let stem = server.strip_suffix("_server").unwrap_or(server);
                let desktop = DesktopApp {
                    name: name.to_owned(),
                    program: folder.join(format!("{stem}_app")),
                    desktop_entry: format!("mycelium-{app}"),
                };
                (app.to_owned(), desktop)
            })
            .collect();
        let chats = DesktopApp {
            name: "Chats".to_owned(),
            program: folder.join("chats_app"),
            desktop_entry: "mycelium-chats".to_owned(),
        };
        apps.insert(CHAT_TAG.to_owned(), chats);

        Self(apps)
    }

    /// The app that a chat with these tags belongs to.
    pub(crate) fn tag_of(&self, tags: &BTreeSet<Tag>) -> Option<String> {
        let mut known = tags
            .iter()
            .map(Tag::as_str)
            .filter(|tag| self.0.contains_key(*tag));
        let first = known.next()?;
        let is_chat = first == CHAT_TAG || known.any(|tag| tag == CHAT_TAG);
        let tag = if is_chat { CHAT_TAG } else { first };

        Some(tag.to_owned())
    }

    pub(crate) fn window(&self, tag: &str) -> Option<&DesktopApp> {
        self.0.get(tag).filter(|app| app.program.is_file())
    }
}

/// What every chat needs to know about this machine.
pub struct Setup {
    pub data_folder: PathBuf,
    pub agents: Agents,
    pub proxy: Proxy,
    pub clone_passes: ClonePasses,
    pub sandbox: Sandbox,
    pub renewals: Renewals,
    /// The `runtime_mcp` program.
    pub mcp: PathBuf,
    /// The `restic` program.
    pub restic: PathBuf,
    /// Runs a chat whose client did not choose an agent.
    pub default_harness: HarnessId,
    /// Empty unless this machine has apps that can show a notification.
    pub desktop_apps: DesktopApps,
}

impl Setup {
    pub fn new(
        data_folder: PathBuf,
        keeper: PathBuf,
        proxy: Proxy,
        sandbox: Sandbox,
        mcp: PathBuf,
        restic: PathBuf,
        default_harness: HarnessId,
    ) -> Self {
        Self {
            agents: Agents::new(keeper, agents_folder(&data_folder)),
            proxy,
            clone_passes: ClonePasses::default(),
            sandbox,
            renewals: Renewals::default(),
            mcp,
            restic,
            data_folder,
            default_harness,
            desktop_apps: DesktopApps::default(),
        }
    }

    /// What no agent with a policy may see, apart from what belongs to its chat.
    pub fn own_folders(&self) -> [PathBuf; 2] {
        [
            self.data_folder.clone(),
            self.sandbox.runtime_folder.clone(),
        ]
    }

    /// Why this machine cannot run a chat's programs under its policy, for a person to read.
    pub async fn unusable_policy(
        &self,
        chat: ChatId,
        folder: &ChatFolder,
        policy: &ChatPolicy,
    ) -> Option<String> {
        if let Some(problem) = self.unenforceable_policy(policy).await {
            return Some(problem);
        }

        let problem = self.unusable_folder(chat, folder, policy).await;
        problem.map(not_enforced)
    }

    /// Why this machine enforces the policy for no chat, whichever folders it opens. It
    /// names no path.
    pub async fn unenforceable_policy(&self, policy: &ChatPolicy) -> Option<String> {
        let mut problem = self.sandbox.obstacle().await.map(str::to_owned);
        if problem.is_none() {
            problem = self.sandbox.refused_limits(policy).await;
        }

        problem.map(not_enforced)
    }

    /// Why a sandbox must not open one of the folders that people gave the chat. An
    /// agent can put a link in place of any folder inside its own.
    pub async fn unusable_folder(
        &self,
        chat: ChatId,
        folder: &ChatFolder,
        policy: &ChatPolicy,
    ) -> Option<String> {
        let chosen = match folder {
            ChatFolder::Chosen(folder) => Some(folder),
            ChatFolder::Throwaway => None,
        };
        let of_commands = policy
            .commands
            .values()
            .flat_map(|rule| rule.folders.keys());
        let folders = chosen.into_iter().chain(policy.extra_folders.keys());
        let folders: Vec<_> = folders.chain(of_commands).map(PathBuf::from).collect();
        let runtimes = self.own_folders();
        let moved_here = self.moved_folders(chat);
        blocking(move || {
            folders.into_iter().find_map(|folder| {
                let name = folder.display();
                let leads_to = fs::canonicalize(&folder).unwrap_or_else(|_| folder.clone());
                if leads_to != folder {
                    let leads_to = leads_to.display();
                    return Some(format!("{name} is a link, or lies behind one, and leads to {leads_to}. Another chat may have changed it. If you want to use that folder, choose it by its own path"));
                }

                let mut runtimes = runtimes.iter();
                let is_shared = runtimes
                    .any(|own| own.starts_with(&folder) || folder.starts_with(own));
                (is_shared && !folder.starts_with(&moved_here)).then(|| {
                    format!("{name} holds the files of Mycelium Runtime itself, or lies among them. Choose another folder")
                })
            })
        })
        .await
    }

    /// The Git folder of the repository that the chat's folder is a worktree of, if the
    /// policy keeps the agent from reading it.
    pub async fn closed_git_folder(
        &self,
        folder: &ChatFolder,
        policy: &ChatPolicy,
    ) -> Option<PathBuf> {
        let ChatFolder::Chosen(folder) = folder else {
            return None;
        };
        if policy.files != Files::FolderOnly {
            return None;
        }

        let folder = PathBuf::from(folder);
        let extra = policy.extra_folders.keys().map(PathBuf::from);
        let open: Vec<_> = extra.chain([folder.clone()]).collect();
        blocking(move || {
            let git = git_folder_of_worktree(&folder)?;
            let is_open = open.iter().any(|open| git.starts_with(open));
            (!is_open).then_some(git)
        })
        .await
    }

    pub fn log_file(&self) -> PathBuf {
        self.data_folder.join("chats.db")
    }

    pub fn index_file(&self) -> PathBuf {
        self.data_folder.join("search.db")
    }

    pub fn throwaway_folder(&self, chat: ChatId) -> PathBuf {
        self.data_folder.join("folders").join(chat.to_string())
    }

    /// Where the chat's repository is put together.
    pub fn clone_folder(&self, chat: ChatId) -> PathBuf {
        self.data_folder.join("clones").join(chat.to_string())
    }

    pub fn folder(&self, chat: ChatId, folder: &ChatFolder) -> PathBuf {
        match folder {
            ChatFolder::Chosen(folder) => PathBuf::from(folder),
            ChatFolder::Throwaway => self.throwaway_folder(chat),
        }
    }

    /// The copies of the chat's folder that are kept on this machine.
    pub fn copies(&self, chat: ChatId) -> Copies {
        let store = self.data_folder.join("copies").join(chat.to_string());
        Copies::new(store, &self.data_folder)
    }

    /// Where a copy arrives that takes the place of a damaged one.
    pub fn fetched_copies(&self, chat: ChatId) -> Copies {
        Copies::new(self.moved_folders(chat).join("copy"), &self.data_folder)
    }

    /// Folders the chat got when it moved here, and those it left behind.
    pub fn moved_folders(&self, chat: ChatId) -> PathBuf {
        self.data_folder.join("moved").join(chat.to_string())
    }

    /// Where an agent keeps the login of one account, and its sessions with it.
    pub fn login_folder(&self, account: AccountId) -> PathBuf {
        self.data_folder.join("logins").join(account.to_string())
    }

    /// The same for chats with a policy, without their sessions. Agents that cannot go
    /// without seeing the login can change it, so it is never used outside a sandbox.
    /// Without an account, all chats of the harness share one.
    pub fn sandboxed_login_folder(
        &self,
        harness: &HarnessId,
        account: Option<AccountId>,
    ) -> PathBuf {
        let kind = match Harness::from_id(harness) {
            Some(harness) if harness.can_hide_login() => HIDDEN,
            Some(harness) if harness.can_share_login() => SHARED,
            _ => return self.earlier_login_folder(harness, account),
        };
        let owner = login_owner(harness, account);
        self.data_folder
            .join("logins")
            .join(format!("{owner}{kind}{SANDBOXED}"))
    }

    /// The part of a login folder that chats see. Whoever signs in there keeps settings
    /// beside it, where no chat can change them. `None` if chats see all of the folder or
    /// nothing.
    pub fn shared_login(harness: Harness, login: &Path) -> Option<PathBuf> {
        let name = login.file_name().unwrap_or_default().to_string_lossy();
        let is_shared = name.ends_with(&format!("{SHARED}{SANDBOXED}"));
        (harness.can_share_login() && is_shared).then(|| login.join("login"))
    }

    /// Where agents with a policy had their logins, with the sessions of all chats, before
    /// each chat got a folder of its own.
    pub fn earlier_login_folder(&self, harness: &HarnessId, account: Option<AccountId>) -> PathBuf {
        let owner = login_owner(harness, account);
        self.data_folder
            .join("logins")
            .join(format!("{owner}{SANDBOXED}"))
    }

    /// Where the chat's agent keeps its settings and sessions if it needs no login there.
    /// No other chat uses it. An agent with only free models has one that never held
    /// placeholders.
    pub fn own_harness_folder(
        &self,
        chat: ChatId,
        harness: &HarnessId,
        only_free_models: bool,
    ) -> PathBuf {
        let free = if only_free_models { "-free" } else { "" };
        self.harness_folders(chat)
            .join(format!("{harness}{free}{SANDBOXED}"))
    }

    pub fn harness_folders(&self, chat: ChatId) -> PathBuf {
        self.data_folder.join("harnesses").join(chat.to_string())
    }

    /// The login folder of an account that the chat's newest agent of this harness uses
    /// from a folder of its own. `None` if that agent keeps its login with its sessions.
    pub fn login_outside(
        &self,
        chat: ChatId,
        harness: &HarnessId,
        account: Option<AccountId>,
    ) -> Option<PathBuf> {
        let own = self.own_harness_folder(chat, harness, false);
        (self.used_login(chat, harness)? == own)
            .then(|| self.sandboxed_login_folder(harness, account))
    }

    /// The login folder that the chat's newest agent of this harness used here.
    /// `None` is the harness's own.
    pub fn used_login(&self, chat: ChatId, harness: &HarnessId) -> Option<PathBuf> {
        let used = fs::read_to_string(self.used_login_file(chat, harness)).ok()?;
        Some(PathBuf::from(used))
    }

    pub fn used_login_file(&self, chat: ChatId, harness: &HarnessId) -> PathBuf {
        self.agent_folder(chat).join(format!("login-{harness}"))
    }

    /// Says what the chat's newest agent was started with. Missing if an earlier version
    /// started it.
    pub fn given_file(&self, chat: ChatId) -> PathBuf {
        self.agent_folder(chat).join("given.json")
    }

    /// Which tools the chat's newest agent read last. Missing if it read none, or if an
    /// earlier version heard it.
    pub fn read_tools_file(&self, chat: ChatId) -> PathBuf {
        self.agent_folder(chat).join("read_tools")
    }

    pub async fn given(&self, chat: ChatId) -> Result<Given> {
        let file = self.given_file(chat);
        blocking(move || match fs::read(file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Given::default()),
            read => Ok(serde_json::from_slice(&read?)?),
        })
        .await
    }

    /// Whether agents outside a sandbox stay away from this login folder.
    pub fn is_sandboxed_login(login: &Path) -> bool {
        let name = login.file_name().unwrap_or_default();
        name.to_string_lossy().ends_with(SANDBOXED)
    }

    /// Exists on a machine that ran an agent of the chat or gave the chat away.
    pub fn agent_folder(&self, chat: ChatId) -> PathBuf {
        agents_folder(&self.data_folder).join(chat.to_string())
    }

    /// What the Git of each chat needs for the Git servers of the network.
    pub fn git_folders(&self) -> PathBuf {
        self.data_folder.join("git")
    }

    pub fn git_folder(&self, chat: ChatId) -> PathBuf {
        self.git_folders().join(chat.to_string())
    }

    /// Where a backup is put together, and where one is taken apart.
    pub fn backup_folder(&self) -> PathBuf {
        self.data_folder.join("backup")
    }

    /// How the chat's agent reaches its MCP servers.
    pub fn attach(&self, chat: ChatId) -> Attach {
        let tools = self.sandbox.runtime_folder.join("tools");
        Attach {
            program: self.mcp.clone(),
            file: tools.join(chat.to_string()).join("port"),
        }
    }

    /// What the chat's agent shows instead of an API key, if it uses one.
    pub fn pass_file(&self, chat: ChatId) -> PathBuf {
        self.agent_folder(chat).join("pass")
    }
}

fn not_enforced(problem: String) -> String {
    format!("This chat's policy cannot be enforced here. {problem}")
}

/// An agent can change the file that names it, so this only looks at what is there.
fn git_folder_of_worktree(folder: &Path) -> Option<PathBuf> {
    let mut named = String::new();
    let file = open_at_once(&folder.join(".git")).ok()?;
    file.take(LONGEST_GIT_FILE)
        .read_to_string(&mut named)
        .ok()?;
    let own = folder.join(named.strip_prefix("gitdir:")?.trim());
    let own = own.canonicalize().ok()?;
    let worktrees = own.parent().filter(|it| it.ends_with("worktrees"));
    let shared = worktrees.and_then(Path::parent);

    Some(shared.unwrap_or(&own).to_owned())
}

fn login_owner(harness: &HarnessId, account: Option<AccountId>) -> String {
    account.map_or_else(|| harness.to_string(), |account| account.to_string())
}

fn agents_folder(data_folder: &Path) -> PathBuf {
    data_folder.join("agents")
}
