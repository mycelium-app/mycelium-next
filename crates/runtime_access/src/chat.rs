use runtime_protocol::{
    app::Kind,
    id::{AccountId, ChatId, GroupId, MachineId, McpServerId, ModelId, Term},
    settings::{Group, Rule},
};

use crate::{Refusal, Rules};

/// A chat as the ledger records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedChat {
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub owner: MachineId,
    pub term: Term,
}

/// What one chat may do. Having one means that the machine asking for the chat
/// is the one that runs it.
#[derive(Debug)]
pub struct ChatAccess<'a> {
    pub(crate) rules: &'a Rules,
    pub(crate) chat: ChatId,
    pub(crate) group_id: Option<GroupId>,
    pub(crate) group: &'a Group,
}

impl ChatAccess<'_> {
    /// The rule for an MCP tool. `allowed_for_chat` is whether a person has
    /// answered "allow for this chat" before, which only stands in for asking.
    /// `kind` is set for a tool of an internal server.
    pub fn tool(
        &self,
        server: McpServerId,
        tool: &str,
        kind: Option<Kind>,
        allowed_for_chat: bool,
    ) -> Rule {
        let rule = self.group.tool_rule(server, tool, kind);
        if rule == Rule::Ask && allowed_for_chat {
            return Rule::Allow;
        }

        rule
    }

    /// Whether a request to a provider may use this account's key for this
    /// model.
    pub fn may_use_model(&self, account: AccountId, model: &ModelId) -> Result<(), Refusal> {
        let used_by_a_route = self
            .group
            .routes
            .iter()
            .filter_map(|route| self.rules.route(*route).ok())
            .flat_map(|route| &route.steps)
            .flat_map(|step| &step.choices)
            .any(|choice| choice.account == account && choice.model == *model);
        if used_by_a_route {
            Ok(())
        } else {
            Err(Refusal::ModelNotAllowed)
        }
    }

    pub fn may_read(&self, target: ChatId, group: Option<GroupId>) -> Result<(), Refusal> {
        if target == self.chat {
            return Ok(());
        }

        self.may_read_group(group)
    }

    /// Whether the chat may read every chat of `group`. Its own group is no exception.
    pub fn may_read_group(&self, group: Option<GroupId>) -> Result<(), Refusal> {
        let open = self.rules.group(group)?.readers.contains(&self.group_id);
        if open {
            Ok(())
        } else {
            Err(Refusal::TranscriptsClosed)
        }
    }
}
