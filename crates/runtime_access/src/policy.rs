use std::collections::BTreeMap;

use runtime_protocol::settings::{
    CommandRule, Environment, Files, FolderUse, Internet, Limit, LimitChoices, OtherSites, Policy,
    SiteRule,
};

/// A chat's policy with the chat's own choices applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatPolicy {
    pub web_search: bool,
    pub internet: Internet,
    /// The sites with a rule of their own, for [`Internet::Listed`].
    pub sites: BTreeMap<String, SiteRule>,
    pub other_sites: OtherSites,
    pub local_network: bool,
    pub files: Files,
    pub change_files: bool,
    pub extra_folders: BTreeMap<String, FolderUse>,
    pub open_ports: bool,
    pub containers: bool,
    pub graphics_card: bool,
    pub environment: Environment,
    /// `None` is no maximum.
    pub memory_megabytes: Option<u64>,
    pub processes: Option<u32>,
    /// A command that is not here runs within the limits and without a login.
    pub commands: BTreeMap<String, CommandRule>,
}

impl ChatPolicy {
    /// The policy that comes with Runtime, for a chat that chose nothing.
    pub fn isolated() -> Self {
        apply_choices(
            &Policy::isolated(),
            &LimitChoices::default(),
            BTreeMap::new(),
        )
        .0
    }
}

/// The chat's policy, and the names of the limits where it chose something it
/// may not choose. Those keep the policy's value.
pub(crate) fn apply_choices(
    policy: &Policy,
    choices: &LimitChoices,
    commands: BTreeMap<String, CommandRule>,
) -> (ChatPolicy, Vec<&'static str>) {
    let limits = &policy.limits;
    let mut refused = Vec::new();
    let chat_policy = ChatPolicy {
        web_search: settle(
            "web search",
            &limits.web_search,
            &choices.web_search,
            &mut refused,
        ),
        internet: settle(
            "internet",
            &limits.internet,
            &choices.internet,
            &mut refused,
        ),
        sites: policy.sites.clone(),
        other_sites: policy.other_sites,
        local_network: settle(
            "local network",
            &limits.local_network,
            &choices.local_network,
            &mut refused,
        ),
        files: settle("files", &limits.files, &choices.files, &mut refused),
        change_files: settle(
            "changing files",
            &limits.change_files,
            &choices.change_files,
            &mut refused,
        ),
        extra_folders: settle(
            "extra folders",
            &limits.extra_folders,
            &choices.extra_folders,
            &mut refused,
        ),
        open_ports: settle(
            "open ports",
            &limits.open_ports,
            &choices.open_ports,
            &mut refused,
        ),
        containers: settle(
            "Docker and Podman",
            &limits.containers,
            &choices.containers,
            &mut refused,
        ),
        graphics_card: settle(
            "graphics card",
            &limits.graphics_card,
            &choices.graphics_card,
            &mut refused,
        ),
        environment: settle(
            "environment variables",
            &limits.environment,
            &choices.environment,
            &mut refused,
        ),
        memory_megabytes: settle(
            "memory",
            &limits.memory_megabytes,
            &choices.memory_megabytes,
            &mut refused,
        ),
        processes: settle(
            "processes",
            &limits.processes,
            &choices.processes,
            &mut refused,
        ),
        commands,
    };

    (chat_policy, refused)
}

fn settle<T: Clone + PartialEq>(
    name: &'static str,
    limit: &Limit<T>,
    choice: &Option<T>,
    refused: &mut Vec<&'static str>,
) -> T {
    let Some(choice) = choice else {
        return limit.value.clone();
    };

    if *choice == limit.value || limit.choices.contains(choice) {
        return choice.clone();
    }

    refused.push(name);
    limit.value.clone()
}
