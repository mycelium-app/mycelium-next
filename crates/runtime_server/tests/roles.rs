#![allow(clippy::unwrap_used)]

mod server;

use std::fs;

use runtime_mesh::SecretKey;
use runtime_protocol::{
    command::{CommandError, ErrorReason, Reply},
    id::MachineId,
    log::Event,
    settings::{Role, SettingId},
};
use serde_json::Value;
use tokio::runtime::Runtime;

use crate::server::{
    Client, Folders, Server,
    agent::agent,
    network::{
        are_online, change, create_network, finished_turns, join, join_as, machine_settings,
        no_group, prompt, reason, wait_until,
    },
};

/// It works until its machine is told to go on, and then says something.
const SPEAKS_WHEN_TOLD: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      say "late words"
      state '"idle","stopReason":"end_turn"'"#;

fn give_role(client: &mut Client, machine: &MachineId, role: Role) -> Result<Reply, CommandError> {
    let mut settings = machine_settings(client, machine);
    settings.role = role;
    change(client, SettingId::Machine(machine.clone()), &settings)
}

/// Whether the machine has a copy of the ledger, and whether it has the key.
fn has_ledger(folders: &Folders) -> (bool, bool) {
    let network = folders.data().join("network");
    let names = fs::read_dir(&network).unwrap();
    let mut names = names.map(|file| file.unwrap().file_name().into_string().unwrap());
    let has_copy = names.any(|name| name.starts_with("ledger-"));
    let place = fs::read(network.join("place.json")).unwrap();
    let place: Value = serde_json::from_slice(&place).unwrap();
    (has_copy, !place["ledger_key"].is_null())
}

fn rename_no_group(client: &mut Client, colour: &str) {
    let mut group = no_group(client);
    group.colour = colour.to_owned();
    wait_until(
        || change(client, SettingId::Group(None), &group),
        Result::is_ok,
    )
    .unwrap();
}

#[test]
fn two_machines_change_roles_while_an_agent_works_and_the_network_goes_on() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_orion.install("acp_mock", &agent(SPEAKS_WHEN_TOLD));
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines().remove(0).machine;
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    on_orion.follow_until(chat, |it| !it.pick(started).is_empty());
    assert_eq!(has_ledger(&at_orion), (false, false));

    give_role(&mut on_atlas, &orion_id, Role::ControlPlane).unwrap();
    wait_until(|| has_ledger(&at_orion), |has| *has == (true, true));
    wait_until(
        || give_role(&mut on_atlas, &atlas_id, Role::Worker),
        Result::is_ok,
    )
    .unwrap();
    wait_until(|| has_ledger(&at_atlas), |has| *has == (false, false));
    rename_no_group(&mut on_atlas, "teal");
    let mut settings = machine_settings(&mut on_atlas, &orion_id);
    settings.can_change_settings = true;
    change(&mut on_atlas, SettingId::Machine(orion_id), &settings).unwrap();
    atlas.kill();
    rename_no_group(&mut on_orion, "amber");
    fs::write(at_orion.home().join("go"), "").unwrap();

    let transcript = finished_turns(&mut on_orion, chat, 1);
    assert_eq!(transcript.spoken(), "late words");
    assert_eq!(transcript.pick(started).len(), 1);
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = atlas.connect();
    wait_until(|| no_group(&mut on_atlas).colour, |it| it == "amber");
    assert_eq!(
        machine_settings(&mut on_atlas, &atlas_id).role,
        Role::Worker
    );
    assert_eq!(has_ledger(&at_atlas), (false, false));
}

fn started(event: Event) -> Option<()> {
    matches!(event, Event::AgentStarting(_)).then_some(())
}

#[test]
fn a_control_plane_node_that_was_off_gives_up_the_keys_when_it_is_back() {
    let folders = [Folders::new(), Folders::new(), Folders::new()];
    let [atlas, orion, willow] = [0, 1, 2].map(|it| Server::start(&folders[it]));
    let [mut on_atlas, mut on_orion, mut on_willow] =
        [&atlas, &orion, &willow].map(Server::connect);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let willow_id = join(&mut on_atlas, &mut on_willow, "willow", Role::ControlPlane);
    let all = ["atlas", "orion", "willow"];
    wait_until(|| on_willow.machines(), are_online(&all));
    rename_no_group(&mut on_willow, "teal");
    willow.kill();

    wait_until(
        || give_role(&mut on_atlas, &willow_id, Role::Worker),
        Result::is_ok,
    )
    .unwrap();
    assert_eq!(has_ledger(&folders[2]), (true, true));
    let willow = Server::start(&folders[2]);
    let mut on_willow = willow.connect();

    wait_until(|| has_ledger(&folders[2]), |has| *has == (false, false));
    rename_no_group(&mut on_atlas, "amber");
    wait_until(|| no_group(&mut on_willow).colour, |it| it == "amber");
}

#[test]
fn a_role_that_a_machine_cannot_take_is_refused() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines().remove(0).machine;
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);

    let only_node = give_role(&mut on_atlas, &atlas_id, Role::Worker).unwrap_err();
    assert!(only_node.message.contains("Add one"), "{only_node:?}");
    for role in [Role::Viewer, Role::Arbiter] {
        let refused = give_role(&mut on_atlas, &orion_id, role);
        assert!(refused.is_err(), "{role:?}");
    }

    let running = Runtime::new().unwrap();
    let secret = SecretKey::generate();
    let (_older, _) = join_as(&mut on_atlas, &running, secret, "willow", Role::Worker);
    let all = ["atlas", "orion", "willow"];
    let machines = wait_until(|| on_atlas.machines(), are_online(&all));
    let willow = machines.iter().find(|it| it.name == "willow").unwrap();
    let older = give_role(&mut on_atlas, &willow.machine, Role::ControlPlane);
    assert!(older.as_ref().unwrap_err().message.contains("Update it"));
    assert_eq!(reason(older), ErrorReason::Unavailable);

    for machine in [&atlas_id, &orion_id] {
        let role = machine_settings(&mut on_atlas, machine).role;
        assert_eq!(role == Role::ControlPlane, *machine == atlas_id);
    }
}

#[test]
fn two_installations_can_have_the_same_name() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let mut settings = machine_settings(&mut on_atlas, &orion_id);
    settings.name = "atlas".to_owned();

    change(&mut on_atlas, SettingId::Machine(orion_id), &settings).unwrap();

    let both = ["atlas", "atlas"];
    wait_until(|| on_orion.machines(), are_online(&both));
    let machines = on_atlas.machines();
    assert!(are_online(&both)(&machines));
    assert_ne!(machines[0].machine, machines[1].machine);
}
