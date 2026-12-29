use std::collections::BTreeMap;

use runtime_protocol::{
    id::PolicyId,
    settings::{
        Environment, Files, Group, GroupPolicy, Internet, Limit, Limits, OtherSites, Policy,
        SettingId,
    },
};

use crate::server::{
    Client,
    network::{change, no_group},
};

fn fixed<T>(value: T) -> Limit<T> {
    Limit {
        value,
        choices: Vec::new(),
    }
}

/// Only the chat's folder, and no internet unless the chat asks for listed sites.
pub fn isolated() -> Policy {
    Policy {
        name: "Isolated".to_owned(),
        limits: Limits {
            web_search: fixed(true),
            internet: Limit {
                value: Internet::Off,
                choices: vec![Internet::Listed],
            },
            local_network: fixed(false),
            files: fixed(Files::FolderOnly),
            change_files: fixed(true),
            extra_folders: fixed(BTreeMap::new()),
            open_ports: fixed(false),
            containers: fixed(false),
            graphics_card: fixed(false),
            environment: fixed(Environment::Basic),
            memory_megabytes: fixed(None),
            processes: fixed(None),
        },
        sites: BTreeMap::new(),
        other_sites: OtherSites::Ask,
        command_sets: Default::default(),
    }
}

/// Runs the chats of No Group that have no folder of their own without a sandbox.
pub fn free_throwaway_chats(client: &mut Client) {
    let mut group = no_group(client);
    group.throwaway_policy = GroupPolicy::None;
    change(client, SettingId::Group(None), &group).unwrap();
}

/// Gives the chats of No Group that have no folder of their own this policy.
pub fn limit_throwaway_chats(client: &mut Client, policy: &Policy) {
    limit(client, policy, |group, id| {
        group.throwaway_policy = GroupPolicy::Policy(id);
    });
}

/// Gives every chat of No Group this policy.
pub fn limit_all_chats(client: &mut Client, policy: &Policy) {
    limit(client, policy, |group, id| {
        group.throwaway_policy = GroupPolicy::Policy(id);
        group.folder_policy = GroupPolicy::Policy(id);
    });
}

fn limit(client: &mut Client, policy: &Policy, give: impl Fn(&mut Group, PolicyId)) {
    let id = PolicyId::generate();
    change(client, SettingId::Policy(id), policy).unwrap();
    let mut group = no_group(client);
    give(&mut group, id);
    change(client, SettingId::Group(None), &group).unwrap();
}
