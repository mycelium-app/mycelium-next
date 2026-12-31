use std::{collections::BTreeMap, ffi::OsString, fmt, path::PathBuf};

use agent_client_protocol::v2::schema::McpServer;
use runtime_protocol::{
    harness::{HarnessSettings, MainSettings},
    id::{ModelId, SessionId},
    raw::RawJson,
    settings::ApiFormat,
};
use thiserror::Error;

use crate::{harness::Harness, setup::set_environment};

/// Comes before the name of each variable in [`Spec::environment`] that goes to a wrapper.
pub const GIVEN_PREFIX: &str = "MYCELIUM_RUNTIME_GIVEN_";

/// An app's variable cannot be given to an agent. It never shows the value.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum VariableError {
    #[error("this agent does not accept the variable {0} from an app. Remove it there")]
    Reserved(String),
    #[error("{0:?} cannot be the name of a variable")]
    Name(String),
    #[error("the value of the variable {0} has a zero byte in it")]
    Value(String),
}

/// What an agent is started with. The same values are given again after a
/// restart of the server, so none of them are stored. `Debug` shows only a few of them and
/// the names of the agent's own settings, without their values.
#[derive(Clone)]
pub struct Spec {
    pub harness: Harness,
    /// Where the agent program is. `None` looks for it in `PATH`.
    pub program: Option<PathBuf>,
    /// A program and its arguments that start the agent's program, such as a sandbox.
    /// The program and arguments of the agent follow them. Empty for none.
    pub wrapper: Vec<OsString>,
    /// A free port on this machine. Needed in a sandbox: OpenCode listens on one,
    /// which [`needs`](Self::needs) names. Other agents ignore it.
    pub port: Option<u16>,
    /// The login folder of one account, an absolute path to a folder that exists.
    /// The agent keeps its settings and sessions there too. `None` uses the
    /// harness's own folder.
    pub login: Option<PathBuf>,
    /// The account's login folder, if the agent must not see it. `login` is then a folder
    /// of the chat's own with [placeholders](crate::login::write_placeholders), and
    /// [`needs`](Self::needs) names what has to be put into its requests. Only for an
    /// agent that [can do this](Harness::can_hide_login).
    pub hidden_login: Option<PathBuf>,
    /// The folder that holds the account's login, if `login` holds the rest. All agents of
    /// the account renew the login there, one after another, and each can change it. Logins
    /// of plugins and MCP servers are there too. Only for an agent
    /// that [can do this](Harness::can_share_login).
    pub shared_login: Option<PathBuf>,
    /// Only the models that OpenCode offers without signing in. `login` has to be a
    /// folder that nobody signed in to. No key that the server or the harness has is
    /// used.
    pub only_free_models: bool,
    /// Set for an API key. `None` uses the harness's own login.
    pub provider: Option<Provider>,
    /// Whether the agent may search the web itself.
    pub web_search: bool,
    /// `None` keeps the harness's own choice, which a provider does not have.
    pub model: Option<ModelId>,
    /// How hard the model thinks, as the harness names it. Skipped if the model
    /// does not offer it.
    pub effort: Option<String>,
    /// What a person changed, from [`changed_options`]. It wins over the choices
    /// above. What the agent refuses or does not offer any more is skipped, and
    /// so is a model if there is a provider.
    ///
    /// [`changed_options`]: crate::summary::changed_options
    pub options: Vec<ChangedOption>,
    /// For the agent to follow in the whole chat, beside what the settings say.
    /// To reconnect, give those the agent started with: they are what errors must not show.
    pub instructions: Option<String>,
    /// Secret variables of an app, for the agent and its commands. In a sandbox the
    /// `wrapper` gets them as [`GIVEN_PREFIX`] and the name, so that they change nothing
    /// outside it, and has to give them their names inside. To reconnect, give the same
    /// again: errors must not show them.
    pub environment: BTreeMap<String, String>,
    /// What Git needs to reach the Git servers of the network. It goes the same way as
    /// `environment`, except that `NO_PROXY` takes the place of the machine's own for the
    /// `wrapper` too, which decides whether the agent gets that. Runtime makes it, so nothing
    /// in it is refused.
    pub git: BTreeMap<String, String>,
    /// What a person set for all agents together.
    pub shared_settings: MainSettings,
    /// What a person set for this agent. It wins over the shared settings. Over both win
    /// `effort` above, up to their highest effort, and `web_search` if it is `false`.
    /// [`check`] says what is refused.
    ///
    /// [`check`]: crate::settings::check
    pub settings: HarnessSettings,
    /// An absolute path on this machine.
    pub folder: String,
    pub start: Start,
    /// Set if the chat's last session was in another folder or on another machine.
    /// The first prompt of every start with it begins with a note, so leave it out
    /// once the agent has accepted a prompt there.
    pub moved: Option<Moved>,
    pub mcp_servers: Vec<McpServer>,
}

impl fmt::Debug for Spec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let own_settings: Vec<_> = self.settings.own.keys().collect();
        formatter
            .debug_struct("Spec")
            .field("harness", &self.harness)
            .field("program", &self.program)
            .field("folder", &self.folder)
            .field("model", &self.model)
            .field("effort", &self.effort)
            .field("own_settings", &own_settings)
            .finish_non_exhaustive()
    }
}

impl Spec {
    pub(crate) fn is_wrapped(&self) -> bool {
        !self.wrapper.is_empty() || self.port.is_some()
    }

    /// The variables the agent needs to see for its login, provider, settings and
    /// tools. A sandbox has to let them through.
    pub fn variables(&self) -> Vec<String> {
        let mut environment = BTreeMap::new();
        set_environment(self, &mut environment);
        let names = environment.into_keys();
        names.filter_map(|name| name.into_string().ok()).collect()
    }
}

/// An option of the agent, and the value a person gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedOption {
    pub option: String,
    pub value: RawJson,
}

/// Where an agent sends its model requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    /// One that [`Harness::api_formats`] has.
    pub format: ApiFormat,
    /// Without a version, such as `http://127.0.0.1:4100`.
    pub address: String,
    pub key: Key,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Key(pub String);

impl fmt::Debug for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Key(hidden)")
    }
}

/// What the agent has to know about its new folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// Files that were in the old folder and could not be copied. The note names the
    /// first 50.
    pub missing_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    New,
    Resume(SessionId),
    /// A new session whose first prompt carries what is known of the chat so far.
    Summarised {
        text: String,
        /// ACP image blocks. They follow the text. If the agent refuses the first
        /// prompt, the next one goes without them.
        images: Vec<RawJson>,
    },
}
