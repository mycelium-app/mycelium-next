use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use runtime_protocol::{agents, id::HarnessId, raw::RawJson, settings::ApiFormat};
use thiserror::Error;

use crate::conversation::is_marked_cancel;

/// An agent program Runtime can run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    ClaudeCode,
    Codex,
    OpenCode,
    Vibe,
    /// The pretend agent, for tests.
    Mock,
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("{name} is not installed on this machine: {program} was not found{place}. {advice}")]
pub struct ProgramMissing {
    pub name: &'static str,
    pub program: &'static str,
    /// Where it was looked for.
    pub place: String,
    pub advice: &'static str,
}

impl Harness {
    /// The agents a person can choose.
    pub const ALL: [Self; 4] = [Self::ClaudeCode, Self::Codex, Self::OpenCode, Self::Vibe];

    pub fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => agents::CLAUDE_CODE.id,
            Self::Codex => agents::CODEX.id,
            Self::OpenCode => agents::OPENCODE.id,
            Self::Vibe => agents::VIBE.id,
            Self::Mock => "mock",
        }
    }

    pub fn from_id(id: &HarnessId) -> Option<Self> {
        let mut all = Self::ALL.into_iter().chain([Self::Mock]);
        all.find(|harness| harness.id() == id.as_str())
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => agents::CLAUDE_CODE.name,
            Self::Codex => agents::CODEX.name,
            Self::OpenCode => agents::OPENCODE.name,
            Self::Vibe => agents::VIBE.name,
            Self::Mock => "The pretend agent",
        }
    }

    /// What a provider may speak, so that this agent can use it.
    pub fn api_formats(self) -> &'static [ApiFormat] {
        match self {
            Self::ClaudeCode => &[ApiFormat::AnthropicMessages],
            Self::Codex => &[ApiFormat::OpenaiResponses],
            Self::OpenCode | Self::Vibe => &[
                ApiFormat::AnthropicMessages,
                ApiFormat::OpenaiResponses,
                ApiFormat::OpenaiChatCompletions,
            ],
            Self::Mock => &[],
        }
    }

    /// Whether [`SessionFiles`](crate::session_files::SessionFiles) can take a session
    /// to another machine or login. Without it a chat starts from a summary there.
    pub fn can_move_sessions(self) -> bool {
        match self {
            Self::ClaudeCode | Self::Codex | Self::OpenCode => true,
            Self::Vibe | Self::Mock => false,
        }
    }

    /// Whether a chat can go without seeing its login, see [`login`](crate::login).
    pub fn can_hide_login(self) -> bool {
        match self {
            Self::Codex | Self::OpenCode | Self::Vibe => true,
            Self::ClaudeCode | Self::Mock => false,
        }
    }

    /// Whether chats can use the same login and see nothing else of each other, with
    /// [`Spec::shared_login`](crate::spec::Spec::shared_login).
    pub fn can_share_login(self) -> bool {
        self == Self::ClaudeCode
    }

    /// How long before its end [`renew`](crate::login::renew) can renew a token. OpenCode
    /// leaves one alone that lasts 5 more minutes, and Vibe one that lasts 30 more seconds.
    pub fn renews_before_end(self) -> Duration {
        match self {
            Self::OpenCode => Duration::from_secs(4 * 60),
            Self::Vibe => Duration::from_secs(25),
            Self::ClaudeCode | Self::Codex | Self::Mock => Duration::from_secs(10 * 60),
        }
    }

    /// Whether an agent shortens a chat itself although it is told not to.
    pub fn always_compacts(self) -> bool {
        match self {
            Self::Codex | Self::Vibe => true,
            Self::ClaudeCode | Self::OpenCode | Self::Mock => false,
        }
    }

    /// How long a tool call may wait for a person. The agent would give up on the
    /// tool soon after, except for those that wait longer than a chat should.
    pub fn answer_within(self) -> Duration {
        match self {
            Self::Vibe => Duration::from_secs(50),
            Self::Codex => Duration::from_secs(280),
            Self::ClaudeCode | Self::OpenCode | Self::Mock => Duration::from_secs(60 * 60),
        }
    }

    /// The program that speaks ACP for this agent, at `location` or in `PATH`.
    pub fn find_program(self, location: Option<&Path>) -> Result<PathBuf, ProgramMissing> {
        let found = match location {
            Some(path) => is_program(path).then(|| path.to_owned()),
            None => env::var_os("PATH").and_then(|folders| {
                env::split_paths(&folders)
                    .map(|folder| folder.join(self.program()))
                    .find(|path| is_program(path))
            }),
        };
        found.ok_or_else(|| ProgramMissing {
            name: self.name(),
            program: self.program(),
            place: match location {
                Some(path) => format!(" at {}", path.display()),
                None => " in PATH".to_owned(),
            },
            advice: self.how_to_install(),
        })
    }

    fn program(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-agent-acp",
            Self::Codex => "codex-acp",
            Self::OpenCode => "opencode",
            Self::Vibe => "vibe-acp",
            Self::Mock => "acp_mock",
        }
    }

    fn how_to_install(self) -> &'static str {
        match self {
            Self::ClaudeCode => {
                "Install the npm package @agentclientprotocol/claude-agent-acp, or set where the program is"
            }
            Self::Codex => {
                "Install the npm package @agentclientprotocol/codex-acp, or set where the program is"
            }
            Self::OpenCode => "Install the npm package opencode-ai, or set where the program is",
            Self::Vibe => "Install the Python package mistral-vibe, or set where the program is",
            Self::Mock => "Build it with cargo build -p acp_mock",
        }
    }

    /// What makes the agent keep its login in a folder.
    pub(crate) fn login_variables(self, login: &Path) -> Vec<(&'static str, OsString)> {
        let folder = login.as_os_str().to_owned();
        match self {
            Self::ClaudeCode => vec![("CLAUDE_CONFIG_DIR", folder)],
            Self::Codex => vec![("CODEX_HOME", folder)],
            Self::OpenCode => vec![
                ("XDG_DATA_HOME", folder),
                ("XDG_STATE_HOME", login.join("state").into()),
            ],
            Self::Vibe => vec![
                ("VIBE_HOME", folder),
                (
                    "PYTHON_KEYRING_BACKEND",
                    "keyring.backends.fail.Keyring".into(),
                ),
            ],
            Self::Mock => Vec::new(),
        }
    }

    pub(crate) fn sign_in_arguments(self) -> &'static [&'static str] {
        match self {
            Self::ClaudeCode => &["--cli", "auth", "login"],
            Self::Codex => &["cli", "login", "--device-auth"],
            Self::OpenCode => &["auth", "login"],
            Self::Vibe => &["--setup"],
            Self::Mock => &[],
        }
    }

    /// What makes the program that speaks ACP print the version of its agent.
    pub(crate) fn version_arguments(self) -> &'static [&'static str] {
        match self {
            Self::ClaudeCode => &["--cli", "--version"],
            Self::Codex => &["cli", "-V"],
            Self::OpenCode | Self::Vibe => &["--version"],
            Self::Mock => &[],
        }
    }

    pub(crate) fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::OpenCode => &["acp"],
            Self::ClaudeCode | Self::Codex | Self::Vibe | Self::Mock => &[],
        }
    }

    /// Whether a cancelled turn makes the agent wait for the person, also when its session
    /// is resumed.
    pub(crate) fn waits_after_a_cancel(self) -> bool {
        matches!(self, Self::ClaudeCode)
    }

    /// Whether a session that was sent `message` tells its agent to wait for the person,
    /// although the turn goes on elsewhere. `false` if a person stopped the turn.
    pub fn waits_after(self, message: &RawJson) -> bool {
        self.waits_after_a_cancel() && is_marked_cancel(message)
    }

    /// Whether a running agent lists the tools of an MCP server again when the server says
    /// that they changed. Any other agent has to be started again to see the change.
    pub fn rereads_tools(self) -> bool {
        matches!(self, Self::ClaudeCode | Self::OpenCode | Self::Mock)
    }

    /// Whether the agent takes the tools of an MCP server from an earlier start, as long as
    /// the server has the same command, arguments and names of variables.
    pub(crate) fn keeps_tools_on_disk(self) -> bool {
        matches!(self, Self::Vibe)
    }

    /// The agent only speaks ACP version 1.
    pub(crate) fn speaks_version_1(self) -> bool {
        matches!(self, Self::OpenCode | Self::Vibe)
    }

    /// The model that a usage pool is about, if it does not limit the whole
    /// account. Agents name it in words, not by its ID.
    pub(crate) fn limited_model<'a>(
        self,
        pool: &'a str,
        label: Option<&'a str>,
    ) -> Option<&'a str> {
        match self {
            Self::ClaudeCode => pool.strip_prefix("seven_day_"),
            Self::Codex if pool != "codex" && !self.is_paid_extra(pool) => label.or(Some(pool)),
            _ => None,
        }
    }

    /// The pool is paid for on top of the plan.
    pub(crate) fn is_paid_extra(self, pool: &str) -> bool {
        match self {
            Self::ClaudeCode => pool == "extra_usage",
            Self::Codex => pool == "credits",
            Self::OpenCode | Self::Vibe | Self::Mock => false,
        }
    }

    /// The mode in which the agent does not ask for permission. It is only
    /// chosen if the agent offers it: Claude Code does not when run as root.
    pub(crate) fn unattended_mode(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => Some("bypassPermissions"),
            Self::Codex => Some("agent-full-access"),
            Self::OpenCode | Self::Vibe | Self::Mock => None,
        }
    }
}

#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    path.metadata()
        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program(path: &Path) -> bool {
    path.is_file()
}
