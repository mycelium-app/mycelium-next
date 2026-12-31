//! What `runtime_sandbox` is told. A field or value it does not know is an
//! error, so a rule is never skipped because this version is older.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The pinned `nono` program.
    pub nono: PathBuf,
    /// The `bubblewrap` program. Without one, the agent sees which other programs run,
    /// and can change the times and permissions of files that it only reads.
    #[serde(default)]
    pub bubblewrap: Option<PathBuf>,
    /// The chat's folder.
    pub folder: PathBuf,
    /// A folder for this chat's sandbox alone. The agent sees only `tmp` in it.
    pub private_folder: PathBuf,
    /// Never shown to the agent, even with access to the whole machine.
    pub hidden_folders: Vec<PathBuf>,
    /// The socket that answers questions. See `question.rs`.
    pub approvals: PathBuf,
    /// More programs that Runtime runs outside the sandbox. No agent can change them.
    #[serde(default)]
    pub programs: Vec<PathBuf>,
    /// The socket of the chat's desktop. The program gets one connection to it.
    #[serde(default)]
    pub display: Option<PathBuf>,
    pub harness: HarnessNeeds,
    pub policy: Policy,
}

/// What the agent program itself needs, whatever the policy says.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HarnessNeeds {
    pub read: Vec<PathBuf>,
    pub change: Vec<PathBuf>,
    pub environment: BTreeSet<String>,
    /// Its provider, when it signs in itself.
    pub sites: BTreeSet<String>,
    /// Ports on this machine, such as `runtime_proxy`.
    pub ports: BTreeSet<u16>,
    /// Its accounts, which stay outside the sandbox.
    pub logins: Vec<TokenLogin>,
    /// Authorities that Git trusts as well as those that it is told of.
    pub git_certificates: Vec<PathBuf>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Applied by the harness. No sandbox can see it.
    #[serde(rename = "web_search")]
    pub _web_search: bool,
    pub internet: Internet,
    /// Used only with [`Internet::Listed`].
    pub sites: BTreeMap<String, SiteRule>,
    pub other_sites: OtherSites,
    pub local_network: bool,
    pub files: Files,
    pub change_files: bool,
    pub extra_folders: BTreeMap<PathBuf, FolderUse>,
    pub open_ports: bool,
    pub containers: bool,
    pub graphics_card: bool,
    pub environment: Environment,
    #[serde(deserialize_with = "required")]
    pub memory_megabytes: Option<u64>,
    #[serde(deserialize_with = "required")]
    pub processes: Option<u32>,
    pub commands: BTreeMap<String, CommandRule>,
}

/// Serde reads a missing `Option` as `None`, which here would lift a limit.
fn required<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    T::deserialize(deserializer)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Internet {
    Any,
    Listed,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteRule {
    Allow,
    ReadOnly,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OtherSites {
    Ask,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Files {
    WholeMachine,
    ReadOnlyOutsideFolder,
    FolderOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderUse {
    Read,
    Change,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Basic,
    /// The basic ones, and these.
    Chosen(BTreeSet<String>),
    All,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandRule {
    /// The exact program. `None` is the first one on the path.
    #[serde(deserialize_with = "required")]
    pub program: Option<PathBuf>,
    /// Nobody, if this is empty.
    pub run_by: BTreeSet<Runner>,
    #[serde(deserialize_with = "required")]
    pub chat_folder: Option<FolderUse>,
    pub folders: BTreeMap<PathBuf, FolderUse>,
    pub sites: BTreeSet<String>,
    pub environment: BTreeSet<String>,
    #[serde(deserialize_with = "required")]
    pub login: Option<Login>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runner {
    Agent,
    Command(String),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Login {
    Token(TokenLogin),
    /// Opens the machine's SSH key agent to this command only.
    KeyAgent,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenLogin {
    pub source: LoginSource,
    /// The environment variable that holds the placeholder.
    pub variable: String,
    pub address: String,
    pub header: String,
    pub format: String,
    pub requests: Vec<RequestRule>,
    pub other_requests: Rule,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginSource {
    File(PathBuf),
    Variable(String),
    /// The output of a program, with its arguments.
    Command(Vec<String>),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestRule {
    pub method: String,
    pub path: String,
    pub rule: Rule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Allow,
    Ask,
    Deny,
}
