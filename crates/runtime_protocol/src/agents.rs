//! What is fixed about the agent programs.

use crate::id::HarnessId;

#[derive(Debug, PartialEq, Eq)]
pub struct Agent {
    /// The text of its [`HarnessId`].
    pub id: &'static str,
    pub name: &'static str,
    pub signs_in_to_subscription: bool,
    /// What a person is told they lose if the agent sends no usage data. `None` if they
    /// lose nothing.
    pub lost_without_usage_data: Option<&'static str>,
}

pub const CLAUDE_CODE: Agent = Agent {
    id: "claude",
    name: "Claude Code",
    signs_in_to_subscription: true,
    lost_without_usage_data: Some(
        "Off also turns off some features, such as ultrareview, the advisor and skills from MCP servers",
    ),
};

pub const CODEX: Agent = Agent {
    id: "codex",
    name: "Codex",
    signs_in_to_subscription: true,
    lost_without_usage_data: None,
};

pub const OPENCODE: Agent = Agent {
    id: "opencode",
    name: "OpenCode",
    signs_in_to_subscription: false,
    lost_without_usage_data: None,
};

pub const VIBE: Agent = Agent {
    id: "vibe",
    name: "Mistral Vibe",
    signs_in_to_subscription: true,
    lost_without_usage_data: None,
};

pub const ALL: [&Agent; 4] = [&CLAUDE_CODE, &CODEX, &OPENCODE, &VIBE];

pub fn with_id(id: &HarnessId) -> Option<&'static Agent> {
    ALL.into_iter().find(|agent| agent.id == id.as_str())
}
