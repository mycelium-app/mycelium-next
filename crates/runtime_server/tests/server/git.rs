//! Git servers of a network, as a test sets them up.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use runtime_protocol::{
    command::{Command, CommandError, Reply, SecretChange, StartChat},
    git::{
        Forge, GIT_TOOL_NAMES, GIT_TOOLS, GitRules, GitTool, GitToolNames, GitTools, Repository,
    },
    id::GitToolId,
    log::{ChatFolder, Event},
    mcp::Secret,
    settings::SettingId,
};

use crate::server::{
    Client,
    network::{change, start_in},
};

pub fn tool(address: &str) -> GitTool {
    GitTool {
        forge: Forge::GitLab,
        address: address.to_owned(),
        ssh_addresses: BTreeSet::from(["git@ssh.example.com:".to_owned()]),
        rules: BTreeMap::new(),
        no_group_rules: GitRules::DENY,
    }
}

pub fn save(
    client: &mut Client,
    tools: impl IntoIterator<Item = (GitToolId, GitTool)>,
) -> Result<Reply, CommandError> {
    let tools = GitTools(tools.into_iter().collect());
    change(client, SettingId::Named(GIT_TOOLS.to_owned()), &tools)
}

pub fn names_id() -> SettingId {
    SettingId::Named(GIT_TOOL_NAMES.to_owned())
}

pub fn name_tool(client: &mut Client, tool: GitToolId, name: &str) -> Result<Reply, CommandError> {
    let names = GitToolNames([(tool, name.to_owned())].into());
    change(client, names_id(), &names)
}

pub fn set_token(client: &mut Client, tool: GitToolId, token: &str) -> Result<Reply, CommandError> {
    let token = Some(Secret::new(token));
    client.ask(Command::SetSecret(SecretChange::GitTool { tool, token }))
}

pub fn start_with(address: &str, tool: GitToolId) -> StartChat {
    StartChat {
        folder: ChatFolder::Throwaway,
        repository: Some(Repository {
            tool,
            address: address.to_owned(),
        }),
        ..start_in(Path::new("/"))
    }
}

/// Why each clone of the chat's repository ended without one.
pub fn clone_failures(events: &[Event]) -> Vec<String> {
    let failures = events.iter().filter_map(|event| match event {
        Event::ChatPaused(paused) if paused.clone_failed => Some(paused.detail.clone()),
        _ => None,
    });
    failures.collect()
}
