#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant, SystemTime},
};

use runtime_arbiter::{Folder, Joined, serve};
use runtime_ledger::renewal::RightToRun;
use runtime_log::Log;
use runtime_mesh::JoinCode;
use runtime_protocol::{
    command::{
        Command, ErrorReason, FollowFrom, FromClient, FromServer, MachineSummary, RelayStatus,
        Reply, StartChat,
    },
    id::{AccountId, ChatId, HarnessId, MachineId, PromptId, Timestamp},
    log::{AgentExited, ChatFolder, ChatLeaving, Event, ExitCause, MoveReason, Status},
    raw::RawJson,
    release_version,
    settings::{Account, AccountKind, LimitChoices, Machine, PlaceChoice, Relays, Role, SettingId},
};
use runtime_update::Installation;

use runtime_server::copies::Copies;
use serde_json::json;

use crate::server::{
    Client, Folders, Server, Transcript,
    agent::{FINISHES, agent},
    kill, mock_agent,
    network::{
        WITHIN, a_deleted_worktree_comes_back, are_online, change, create_network, finished_turns,
        invite, join, join_as, machine_settings, moved, no_group, prompt, prompt_is_taken, reason,
        reasons, settings, start_relay, wait_until,
    },
};

fn now() -> Timestamp {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    Timestamp(since.unwrap().as_millis() as u64)
}

const CODEX_OF_A_VERSION: &str = "#!/bin/sh\n[ \"$1 $2\" = \"cli -V\" ] && echo codex-cli 0.0.1\n";

/// It works until its machine is gone, and then says something.
const SPEAKS_WHEN_TOLD: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      say "late words""#;

#[test]
fn a_network_and_its_only_machine_are_still_there_after_a_restart() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let without_gaps = |client: &mut Client| {
        let mut machines = client.machines();
        for machine in &mut machines {
            machine.sandbox_gaps.clear();
        }

        machines
    };
    let before = without_gaps(&mut client);
    server.kill();

    let server = Server::start(&folders);
    let mut client = server.connect();

    assert_eq!(without_gaps(&mut client), before);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].name, "atlas");
    assert!(before[0].is_this_machine && before[0].is_online);
    let name = "orion".to_owned();
    let second = client.ask(Command::CreateNetwork { name });
    assert_eq!(reason(second), ErrorReason::Conflict);
}

#[test]
fn only_the_persons_user_can_read_the_keys_of_a_machine() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    create_network(&mut server.connect(), "atlas");

    let place = fs::metadata(folders.data().join("network/place.json")).unwrap();

    assert_eq!(place.permissions().mode() & 0o777, 0o600);
}

#[test]
fn two_control_plane_nodes_agree_on_settings_and_find_each_other_after_a_restart() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");

    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);

    let both = ["atlas", "orion"];
    wait_until(|| on_atlas.machines(), are_online(&both));
    wait_until(|| on_orion.machines(), are_online(&both));
    let mut renamed = machine_settings(&mut on_orion, &orion_id);
    assert_eq!(renamed.role, Role::ControlPlane);
    assert!(renamed.can_change_settings);
    renamed.name = "willow".to_owned();
    let id = SettingId::Machine(orion_id.clone());
    let changed = wait_until(
        || change(&mut on_orion, id.clone(), &renamed),
        |answer| answer.is_ok(),
    );
    assert_eq!(changed, Ok(Reply::Done));
    assert_eq!(machine_settings(&mut on_orion, &orion_id), renamed);
    let renamed_both = ["atlas", "willow"];
    wait_until(|| on_atlas.machines(), are_online(&renamed_both));

    orion.kill();
    wait_until(|| on_atlas.machines(), are_online(&["atlas"]));
    let orion = Server::start(&at_orion);
    let mut on_orion = orion.connect();
    wait_until(|| on_orion.machines(), are_online(&renamed_both));
    wait_until(|| on_atlas.machines(), are_online(&renamed_both));
}

#[test]
fn a_machine_joins_through_a_node_that_does_not_lead() {
    let folders = [Folders::new(), Folders::new(), Folders::new()];
    let servers = [0, 1, 2].map(|it| Server::start(&folders[it]));
    let [mut on_atlas, mut on_orion, mut on_willow] = servers.each_ref().map(Server::connect);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);

    join(&mut on_orion, &mut on_willow, "willow", Role::ControlPlane);

    for client in [&mut on_atlas, &mut on_orion, &mut on_willow] {
        wait_until(
            || client.machines(),
            are_online(&["atlas", "orion", "willow"]),
        );
    }

    let chat = on_willow.start_chat();
    prompt(&mut on_willow, chat, "work");
    wait_until(
        || on_atlas.list(Default::default()),
        |chats| *chats == [chat],
    );
}

#[test]
fn a_worker_follows_the_settings_and_cannot_change_them() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");

    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);

    let mut worker = machine_settings(&mut on_orion, &orion_id);
    assert_eq!(worker.role, Role::Worker);
    assert!(!worker.can_change_settings);
    assert!(no_group(&mut on_orion).machines.contains(&orion_id));

    let id = SettingId::Machine(orion_id.clone());
    worker.can_change_settings = true;
    let refused = wait_until(
        || reason(change(&mut on_orion, id.clone(), &worker)),
        |reason| *reason != ErrorReason::Unavailable,
    );
    assert_eq!(refused, ErrorReason::NotAllowed);
    assert_eq!(
        reason(on_orion.ask(Command::Invite)),
        ErrorReason::NotAllowed
    );

    change(&mut on_atlas, id.clone(), &worker).unwrap();
    wait_until(
        || machine_settings(&mut on_orion, &orion_id),
        |now| *now == worker,
    );
    worker.name = "willow".to_owned();
    change(&mut on_orion, id, &worker).unwrap();
    assert_eq!(machine_settings(&mut on_orion, &orion_id), worker);
    assert_eq!(machine_settings(&mut on_atlas, &orion_id), worker);
}

#[test]
fn a_change_is_refused_if_what_it_is_based_on_was_changed_meanwhile() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let machine = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let mut worker = machine_settings(&mut on_atlas, &machine);
    worker.can_change_settings = true;
    change(&mut on_atlas, SettingId::Machine(machine), &worker).unwrap();
    let id = SettingId::Account(AccountId::generate());
    let named = |name: &str| {
        let kind = AccountKind::Subscription {
            harness: HarnessId::new("codex"),
        };
        let name = name.to_owned();
        Some(
            RawJson::of(&Account {
                name,
                kind,
                monthly_limit: None,
            })
            .unwrap(),
        )
    };
    let save = |client: &mut Client, name: &str, based_on: Option<RawJson>| {
        client.ask(Command::ChangeSettings {
            changes: vec![(id.clone(), named(name))],
            based_on: vec![(id.clone(), based_on)],
        })
    };
    let read = |client: &mut Client| {
        let mut all = settings(client).into_iter();
        all.find(|(it, _)| *it == id).map(|(_, value)| value)
    };
    save(&mut on_atlas, "First", None).unwrap();
    let first = wait_until(|| read(&mut on_orion), Option::is_some);

    save(&mut on_atlas, "Second", first.clone()).unwrap();

    for client in [&mut on_atlas, &mut on_orion] {
        let refused = save(client, "Third", first.clone()).unwrap_err();
        assert_eq!(refused.reason, ErrorReason::Changed);
        assert_eq!(
            refused.message,
            "Somebody else changed this in the meantime"
        );
    }

    assert_eq!(read(&mut on_atlas), named("Second"));
    save(&mut on_orion, "Third", named("Second")).unwrap();
    assert_eq!(read(&mut on_atlas), named("Third"));
}

#[test]
fn a_machine_gets_a_role_only_by_joining() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let stranger = SettingId::Machine(MachineId::new("orion"));
    let machine = Machine {
        name: "orion".to_owned(),
        role: Role::ControlPlane,
        can_change_settings: true,
        vnc: false,
    };

    let added = change(&mut client, stranger, &machine);

    assert_eq!(reason(added), ErrorReason::NotAllowed);
    let confirmed = client.ask(Command::ConfirmMachine {
        machine: MachineId::new("orion"),
        name: "orion".to_owned(),
        role: Role::ControlPlane,
    });
    assert_eq!(reason(confirmed), ErrorReason::Conflict);
    assert_eq!(client.machines().len(), 1);
}

#[test]
fn the_last_machine_that_can_change_settings_keeps_the_switch_on() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let atlas = client.machines().remove(0).machine;
    let mut machine = machine_settings(&mut client, &atlas);
    machine.can_change_settings = false;

    let changed = change(&mut client, SettingId::Machine(atlas), &machine);

    assert_eq!(reason(changed), ErrorReason::NotAllowed);
}

#[test]
fn a_machine_that_nobody_confirms_stays_out() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let code = invite(&mut on_atlas);
    on_orion
        .ask(Command::JoinNetwork { code, name: None })
        .unwrap();
    on_atlas.next_machine_joining();

    drop(on_atlas);

    let joined = on_orion.ask(Command::ConfirmNetwork);
    assert_eq!(reason(joined), ErrorReason::NotAllowed);
    assert!(on_orion.machines().is_empty());
    assert_eq!(atlas.connect().machines().len(), 1);
}

#[test]
fn a_machine_that_cancels_while_it_waits_is_not_let_in() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let sockets_before = orion.open_sockets();
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let code = invite(&mut on_atlas);
    on_orion
        .ask(Command::JoinNetwork { code, name: None })
        .unwrap();
    let (machine, _) = on_atlas.next_machine_joining();
    on_orion.send(&FromClient::Request {
        id: 0,
        command: Command::ConfirmNetwork,
    });
    assert!(on_orion.machines().is_empty());

    drop(on_orion);
    wait_until(|| orion.open_sockets(), |open| *open <= sockets_before);

    let let_in = on_atlas.ask(Command::ConfirmMachine {
        machine,
        name: "orion".to_owned(),
        role: Role::Worker,
    });
    assert_eq!(reason(let_in), ErrorReason::NotAllowed);
    assert_eq!(on_atlas.machines().len(), 1);
    assert!(orion.connect().machines().is_empty());
}

#[test]
fn a_machine_without_a_screen_joins_from_its_terminal() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let _orion = Server::start(&at_orion);
    let mut on_atlas = atlas.connect();
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let mut terminal = at_orion.join(&invite(&mut on_atlas));
    let (machine, pictures) = on_atlas.next_machine_joining();

    let mut shown = BufReader::new(terminal.stdout.take().unwrap()).lines();
    shown.next().unwrap().unwrap();
    for picture in pictures {
        assert_eq!(shown.next().unwrap().unwrap().trim(), picture.name);
    }

    terminal.stdin.take().unwrap().write_all(b"yes\n").unwrap();
    let confirm = Command::ConfirmMachine {
        machine,
        name: "orion".to_owned(),
        role: Role::Worker,
    };
    assert_eq!(on_atlas.ask(confirm), Ok(Reply::Done));

    assert!(terminal.wait().unwrap().success());
    wait_until(|| on_atlas.machines(), are_online(&["atlas", "orion"]));
}

#[test]
fn a_machine_that_asks_to_join_says_what_it_calls_itself() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let [mut on_atlas, mut on_orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut on_atlas, "atlas");
    let code = invite(&mut on_atlas);
    let find = Command::JoinNetwork {
        code,
        name: Some("orion".to_owned()),
    };
    on_orion.ask(find).unwrap();

    let named = loop {
        if let FromServer::MachineJoining { name, .. } = on_atlas.next_message() {
            break name;
        }
    };
    assert_eq!(named.as_deref(), Some("orion"));
}

#[test]
fn a_machine_does_not_join_from_its_terminal_without_a_yes() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let mut on_atlas = atlas.connect();
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let mut terminal = at_orion.join(&invite(&mut on_atlas));
    on_atlas.next_machine_joining();

    terminal.stdin.take().unwrap().write_all(b"no\n").unwrap();

    assert!(!terminal.wait().unwrap().success());
    assert!(orion.connect().machines().is_empty());
}

#[test]
fn every_machine_shows_what_the_sandboxes_of_another_cannot_do() {
    let [here, there] = [Folders::new(), Folders::new().without_sandbox()];
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut on_atlas, mut on_orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let gaps = |client: &mut Client| -> [Vec<String>; 2] {
        let machines = client.machines().into_iter();
        let (of_orion, of_atlas): (Vec<_>, Vec<_>) =
            machines.partition(|it| it.machine == orion_id);
        [of_atlas, of_orion].map(|it| it.into_iter().flat_map(|it| it.sandbox_gaps).collect())
    };

    for client in [&mut on_atlas, &mut on_orion] {
        let told = wait_until(|| gaps(client), |told| told.iter().all(|it| !it.is_empty()));
        let [of_atlas, of_orion] = told;
        let expected = ["Namespaces do not work here.", "Limits do not work here."];
        assert_eq!(of_atlas, expected);
        assert_eq!(of_orion.len(), 1);
        assert!(of_orion[0].starts_with("Chats with a policy cannot run on this machine."));
    }
}

#[test]
fn every_machine_shows_which_versions_of_the_agents_another_has() {
    let [here, there] = [Folders::new(), Folders::new()];
    there.install("codex-acp", CODEX_OF_A_VERSION);
    let [atlas, orion] = [&here, &there].map(Server::start);
    let [mut on_atlas, mut on_orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let versions = |client: &mut Client| {
        let machines = client.machines().into_iter();
        let (of_orion, of_atlas): (Vec<_>, Vec<_>) =
            machines.partition(|it| it.machine == orion_id);
        [of_atlas, of_orion].map(|it| {
            let versions = it.into_iter().flat_map(|it| it.harness_versions);
            versions.collect::<Vec<_>>()
        })
    };

    let [of_atlas, of_orion] = wait_until(|| versions(&mut on_atlas), |told| !told[1].is_empty());

    assert!(of_atlas.is_empty(), "{of_atlas:?}");
    assert_eq!(of_orion, [(HarnessId::new("codex"), "0.0.1".to_owned())]);
}

#[test]
fn an_agent_that_hangs_when_asked_does_not_keep_back_the_version_of_another() {
    let folders = Folders::new();
    let hangs = "#!/bin/sh\necho $$ > \"$0.pid\"\nexec /bin/sleep 600\n";
    folders.install("claude-agent-acp", hangs);
    folders.install("codex-acp", CODEX_OF_A_VERSION);
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let versions = |client: &mut Client| client.machines().remove(0).harness_versions;

    let told = wait_until(|| versions(&mut client), |told| !told.is_empty());

    let noted = folders.home().join("bin/claude-agent-acp.pid");
    let read = || fs::read_to_string(&noted).unwrap_or_default();
    let pid: u32 = wait_until(read, |pid| pid.ends_with('\n'))
        .trim()
        .parse()
        .unwrap();
    let command = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    assert!(
        !command.is_empty(),
        "the hanging agent is still being asked"
    );
    kill("-KILL", &[pid]);
    let codex = (HarnessId::new("codex"), "0.0.1".to_owned());
    assert_eq!(told, BTreeMap::from([codex]));
}

#[test]
fn a_machine_tells_its_version_when_it_joined_and_which_chats_it_runs() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let before = now();
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);

    let of_orion = |machines: Vec<MachineSummary>| {
        let mut machines = machines.into_iter();
        machines.find(|it| it.machine == orion_id).unwrap()
    };
    let runs_the_chat = |summary: &MachineSummary| {
        let chats = summary.chats.iter().flatten();
        let ready = chats.filter(|it| it.chat == chat && it.status == Status::Idle);
        ready.count() == 1
    };
    let told = wait_until(|| of_orion(on_atlas.machines()), runs_the_chat);
    assert_eq!(told.version.as_deref(), Some(release_version!()));
    let joined_at = told.joined_at.unwrap();
    assert!((before..=now()).contains(&joined_at));
    assert_eq!(told.offline_since, None);
    let itself = of_orion(on_orion.machines());
    assert_eq!(
        (itself.joined_at, itself.version),
        (Some(joined_at), told.version)
    );
    assert_eq!(itself.chats, told.chats);
    let atlas_id = on_atlas.machines()[0].machine.clone();
    for (from, to) in [(&orion_id, &atlas_id), (&atlas_id, &orion_id)] {
        let of_one = |machines: Vec<MachineSummary>| {
            let mut machines = machines.into_iter();
            machines.find(|it| it.machine == *from).unwrap().links
        };
        let links = wait_until(|| of_one(on_atlas.machines()), |links| !links.is_empty());
        assert_eq!((&links[0].to, &links[0].relay), (to, &None));
        assert!(links[0].took_ms.is_some());
    }

    let killed = now();
    orion.kill();

    let has_told_when = |it: &MachineSummary| !it.is_online && it.offline_since.is_some();
    let gone = wait_until(|| of_orion(on_atlas.machines()), has_told_when);
    assert_eq!(gone.chats, None);
    assert_eq!(gone.joined_at, Some(joined_at));
    assert!((killed..=now()).contains(&gone.offline_since.unwrap()));
}

fn relays(client: &mut Client) -> Vec<RelayStatus> {
    match client.ask(Command::ListRelays).unwrap() {
        Reply::Relays(relays) => relays,
        reply => panic!("expected relays, got {reply:?}"),
    }
}

#[test]
fn every_machine_uses_the_relays_of_its_network_without_a_restart() {
    let running = tokio::runtime::Runtime::new().unwrap();
    let (_relay, address) = running.block_on(start_relay((Ipv4Addr::LOCALHOST, 0).into()));
    let nothing_answers = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let silent = format!("http://{}", nothing_answers.local_addr().unwrap());
    drop(nothing_answers);
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let [mut on_atlas, mut on_orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    assert_eq!(relays(&mut on_orion), []);

    let setting = SettingId::Named("relays".to_owned());
    let own = Relays {
        addresses: vec![silent.clone(), address.clone()],
        use_public: false,
    };
    change(&mut on_atlas, setting, &own).unwrap();

    let expected = [(silent, false), (address.clone(), true)]
        .map(|(address, is_online)| RelayStatus { address, is_online });
    for client in [&mut on_atlas, &mut on_orion] {
        wait_until(|| relays(client), |relays| *relays == expected);
    }

    let code: JoinCode = invite(&mut on_atlas).parse().unwrap();
    assert_eq!(code.relays().len(), 2);
    assert_eq!(code.relays()[1].to_string(), format!("{address}/"));
}

#[test]
fn an_arbiter_is_told_the_relays_of_its_network() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let at_arbiter = tempfile::tempdir().unwrap();
    let path = at_arbiter.path().join("arbiter");
    let folder = Folder::open(&path).unwrap();
    let running = tokio::runtime::Runtime::new().unwrap();
    let secret = folder.secret().unwrap();
    let (mesh, atlas) = join_as(&mut client, &running, secret, "willow", Role::Arbiter);
    let joined = Joined {
        machine: atlas,
        relays: Vec::new(),
        told_relays: Some(Relays {
            addresses: Vec::new(),
            use_public: false,
        }),
    };
    folder.save_joined(&joined).unwrap();
    let kept = Folder::open(&path).unwrap();
    let installation = Installation::of(&path, "http://127.0.0.1:1", "1.0.0");
    running.spawn(async move { serve(mesh, joined, &folder, installation).await });

    let nothing_answers = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let relays = Relays {
        addresses: vec![format!("http://{}", nothing_answers.local_addr().unwrap())],
        use_public: false,
    };
    drop(nothing_answers);
    let setting = SettingId::Named("relays".to_owned());
    wait_until(
        || change(&mut client, setting.clone(), &relays),
        |answer| answer.is_ok(),
    )
    .unwrap();

    wait_until(
        || kept.joined().unwrap().unwrap().told_relays,
        |told| told.as_ref() == Some(&relays),
    );
}

#[test]
fn what_is_not_the_address_of_a_relay_is_refused() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let setting = SettingId::Named("relays".to_owned());
    let own = Relays {
        addresses: vec!["relay".to_owned()],
        use_public: true,
    };

    let refused = change(&mut client, setting, &own);

    assert_eq!(reason(refused), ErrorReason::InvalidRequest);
    assert_eq!(relays(&mut client), []);
}

#[test]
fn a_code_that_is_not_whole_is_refused() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let code = "1.orion".to_owned();

    let joined = server
        .connect()
        .ask(Command::JoinNetwork { code, name: None });

    assert_eq!(reason(joined), ErrorReason::InvalidRequest);
}

#[test]
fn a_chat_goes_on_when_its_machine_creates_a_network_and_restarts() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    prompt(&mut client, chat, "before");
    finished_turns(&mut client, chat, 1);

    create_network(&mut client, "atlas");

    prompt(&mut client, chat, "in the network");
    finished_turns(&mut client, chat, 2);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "after a restart");
    finished_turns(&mut client, chat, 3);
}

#[test]
fn a_chat_deleted_in_a_network_stays_deleted() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let chat = client.start_chat();

    client.ask(Command::DeleteChat { chat }).unwrap();

    server.kill();
    let server = Server::start(&folders);
    assert!(server.connect().list(Default::default()).is_empty());
}

#[test]
fn the_id_of_a_deleted_chat_is_refused_while_another_machine_still_has_it() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let machines = on_atlas.machines();
    let atlas_id = machines.iter().find(|it| it.is_this_machine).unwrap();
    let atlas_id = atlas_id.machine.clone();
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);
    let to = Some(atlas_id.clone());
    on_orion.ask(Command::MoveChat { chat, to }).unwrap();
    moved(&mut on_atlas, chat, &atlas_id, 1);
    orion.kill();
    on_atlas.ask(Command::DeleteChat { chat }).unwrap();

    let started = on_atlas.ask(Command::StartChat(StartChat {
        chat,
        group: None,
        folder: ChatFolder::Throwaway,
        tags: Default::default(),
        route: None,
        agent: Some(mock_agent()),
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    }));

    assert_eq!(reason(started), ErrorReason::ChatDeleted);
    assert!(on_atlas.list(Default::default()).is_empty());
}

#[test]
fn a_machine_that_is_cut_off_stops_its_agents_and_goes_on_when_it_is_back() {
    let (at_atlas, at_orion) = (
        Folders::new(),
        Folders::with_script(json!({ "turns": [[{ "hang": {} }]] })),
    );
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    on_orion.wait_for_status(chat, Status::Working);

    atlas.kill();
    let cut_off = Instant::now();

    wait_until(|| at_orion.agents(), Vec::is_empty);
    let stopped_after = cut_off.elapsed();
    assert!(stopped_after > Duration::from_secs(15), "{stopped_after:?}");
    assert!(stopped_after < Duration::from_secs(40), "{stopped_after:?}");
    let _atlas = Server::start(&at_atlas);
    let transcript = on_orion.follow_until(chat, |transcript| {
        let starts = transcript.pick(|event| match event {
            Event::AgentStarting(starting) => Some(starting.machine),
            _ => None,
        });
        starts == [Some(orion_id.clone()), Some(orion_id.clone())]
    });
    let exits = transcript.pick(|event| match event {
        Event::AgentExited(exited) => Some(exited.cause),
        _ => None,
    });
    assert_eq!(exits, [ExitCause::Interrupted]);
}

#[test]
fn a_message_to_a_machine_that_is_cut_off_says_so_and_starts_when_it_is_back() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);

    atlas.kill();
    wait_until(|| at_orion.agents(), Vec::is_empty);
    prompt(&mut on_orion, chat, "go on");
    let reason = on_orion.wait_for_reason(chat);

    assert!(reason.contains("control plane"), "{reason}");
    let _atlas = Server::start(&at_atlas);
    on_orion.wait_until_nothing_waits();
    finished_turns(&mut on_orion, chat, 2);
}

#[test]
fn an_agent_from_before_the_network_stops_too_when_its_machine_is_cut_off() {
    let (at_atlas, at_orion) = (
        Folders::new(),
        Folders::with_script(json!({ "turns": [[{ "hang": {} }]] })),
    );
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    on_orion.wait_for_status(chat, Status::Working);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    wait_until(
        || on_atlas.list(Default::default()),
        |chats| *chats == [chat],
    );
    assert!(!at_orion.agents().is_empty());

    atlas.kill();

    wait_until(|| at_orion.agents(), Vec::is_empty);
}

#[test]
fn a_chat_is_used_from_a_machine_that_does_not_run_it() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    wait_until(
        || on_atlas.list(Default::default()),
        |chats| *chats == [chat],
    );
    let from_atlas = Server::prompt(chat, PromptId::generate(), "from atlas");
    prompt_is_taken(&mut on_atlas, &from_atlas);

    on_atlas.ask(from_atlas).unwrap();

    finished_turns(&mut on_atlas, chat, 2);
    prompt(&mut on_orion, chat, "from orion");
    finished_turns(&mut on_atlas, chat, 3);

    orion.kill();
    let refused = wait_until(
        || on_atlas.ask(Server::prompt(chat, PromptId::generate(), "too late")),
        |answer| answer.is_err(),
    );
    let refused = refused.unwrap_err();
    assert_eq!(refused.reason, ErrorReason::Unavailable);
    assert!(refused.message.contains("orion"), "{}", refused.message);
}

#[test]
fn a_chat_that_another_machine_has_cannot_be_started_again() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_atlas.start_chat();

    let started = on_orion.ask(Command::StartChat(StartChat {
        chat,
        group: None,
        folder: ChatFolder::Throwaway,
        tags: Default::default(),
        route: None,
        agent: Some(mock_agent()),
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    }));

    assert_eq!(reason(started), ErrorReason::Conflict);
    assert!(on_orion.list(Default::default()).is_empty());
}

#[test]
fn a_chat_can_be_read_and_deleted_on_another_control_plane_node() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);

    wait_until(
        || on_atlas.list(Default::default()),
        |chats| *chats == [chat],
    );
    finished_turns(&mut on_atlas, chat, 1);
    on_atlas.ask(Command::DeleteChat { chat }).unwrap();

    wait_until(|| on_orion.list(Default::default()), Vec::is_empty);
    wait_until(|| at_orion.agents(), Vec::is_empty);
    assert!(on_atlas.list(Default::default()).is_empty());
}

#[test]
fn a_chat_is_archived_and_restored_from_any_machine() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);
    wait_until(
        || on_atlas.list(Default::default()),
        |chats| *chats == [chat],
    );
    let archived = |client: &mut Client| {
        let tags = Default::default();
        let Ok(Reply::Chats(chats)) = client.ask(Command::ListChats { tags }) else {
            panic!("no list");
        };
        chats.iter().map(|chat| chat.archived).collect::<Vec<_>>()
    };

    for is_archived in [true, false] {
        let command = Command::SetArchived {
            chat,
            archived: is_archived,
        };
        on_atlas.ask(command).unwrap();
        wait_until(|| archived(&mut on_orion), |found| *found == [is_archived]);
        wait_until(|| archived(&mut on_atlas), |found| *found == [is_archived]);
    }
}

#[test]
fn the_folder_of_a_chat_reaches_the_control_plane_and_is_deleted_with_it() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);
    let folder = at_orion.data().join("folders").join(chat.to_string());
    fs::write(folder.join("notes.txt"), "unfinished").unwrap();

    prompt(&mut on_orion, chat, "more work");

    let store = at_atlas.data().join("copies").join(chat.to_string());
    let copies = Copies::new(&store, at_atlas.data());
    let elsewhere = tempfile::tempdir().unwrap();
    let restored = elsewhere.path().join("folder");
    let notes = || {
        let _ = fs::remove_dir_all(&restored);
        copies.restore(&restored).ok()?;
        fs::read_to_string(restored.join("notes.txt")).ok()
    };
    wait_until(notes, |notes| notes.as_deref() == Some("unfinished"));

    on_orion.ask(Command::DeleteChat { chat }).unwrap();

    wait_until(|| store.exists(), |exists| !exists);
}

#[test]
fn a_folder_is_copied_by_the_git_that_was_there_when_the_server_started() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let real = at_orion.home().join("bin/git");
    let passes_on = format!("exec '{}' \"$@\"\n", real.display());
    let runs = [&at_atlas, &at_orion].map(|folders| folders.plant("git", &passes_on));
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();

    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);

    let store = at_atlas.data().join("copies").join(chat.to_string());
    let copies = Copies::new(store, at_atlas.data());
    wait_until(|| copies.newest(), |newest| matches!(newest, Ok(Some(_)))).unwrap();
    assert_eq!(runs.map(|runs| runs.exists()), [false, false]);
}

#[test]
fn a_person_moves_a_chat_to_another_machine_and_back_with_its_files() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let machines = on_atlas.machines();
    let atlas_id = machines.iter().find(|it| it.is_this_machine).unwrap();
    let atlas_id = atlas_id.machine.clone();
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);
    let folder = |folders: &Folders| folders.data().join("folders").join(chat.to_string());
    fs::write(folder(&at_orion).join("notes.txt"), "from orion").unwrap();

    let to = Some(atlas_id.clone());
    on_orion.ask(Command::MoveChat { chat, to }).unwrap();
    moved(&mut on_atlas, chat, &atlas_id, 1);
    prompt(&mut on_atlas, chat, "more work");
    let there = moved(&mut on_atlas, chat, &atlas_id, 2);

    assert_eq!(reasons(&there), [None, Some(MoveReason::Requested)]);
    let notes = folder(&at_atlas).join("notes.txt");
    assert_eq!(fs::read_to_string(&notes).unwrap(), "from orion");
    wait_until(|| at_orion.agents(), Vec::is_empty);

    fs::write(&notes, "from atlas").unwrap();
    let to = Some(orion_id.clone());
    on_atlas.ask(Command::MoveChat { chat, to }).unwrap();
    moved(&mut on_orion, chat, &orion_id, 2);

    let notes = folder(&at_orion).join("notes.txt");
    assert_eq!(fs::read_to_string(notes).unwrap(), "from atlas");
}

/// Deletes or garbles what a machine has of the files in a chat's folder. It still knows which
/// copy it had.
fn damage_copy(folders: &Folders, chat: ChatId, is_garbled: bool) {
    let copies = folders.data().join("copies").join(chat.to_string());
    let mut within = vec![copies.join("objects")];
    let mut damaged = 0;
    while let Some(folder) = within.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                within.push(path);
            } else if !is_garbled {
                fs::remove_file(path).unwrap();
                damaged += 1;
            } else if entry.metadata().unwrap().len() > 100_000 {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                let mut bytes = fs::read(&path).unwrap();
                let middle = bytes.len() / 2;
                bytes[middle..middle + 100].fill(0);
                fs::write(path, bytes).unwrap();
                damaged += 1;
            }
        }
    }

    assert!(damaged > 0);
}

#[test]
fn a_folder_arrives_whole_although_the_copy_that_was_there_is_damaged() {
    let roles = [Role::ControlPlane, Role::Worker];
    for (role, is_garbled) in roles.into_iter().flat_map(|it| [(it, false), (it, true)]) {
        let (at_atlas, at_orion) = (Folders::new(), Folders::new());
        let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
        let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
        on_atlas.wait_at_most(WITHIN);
        on_orion.wait_at_most(WITHIN);
        create_network(&mut on_atlas, "atlas");
        let atlas_id = on_atlas.machines().remove(0).machine;
        let orion_id = join(&mut on_atlas, &mut on_orion, "orion", role);
        let chat = on_atlas.start_chat();
        prompt(&mut on_atlas, chat, "work");
        finished_turns(&mut on_atlas, chat, 1);
        let folder = |folders: &Folders| folders.data().join("folders").join(chat.to_string());
        let mut noise = 1_u32;
        let large = std::iter::repeat_with(|| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        let large: Vec<u8> = large.take(1 << 20).collect();
        fs::write(folder(&at_atlas).join("large"), &large).unwrap();
        let mut move_to = |count: usize| {
            let (from, there, to) = match count % 2 {
                1 => (&mut on_atlas, &mut on_orion, &orion_id),
                _ => (&mut on_orion, &mut on_atlas, &atlas_id),
            };
            let to = Some(to.clone());
            from.ask(Command::MoveChat { chat, to }).unwrap();
            there.follow_until(chat, |it| {
                let moves = it.pick(|event| matches!(event, Event::ChatMoved(_)).then_some(()));
                moves.len() == count
            });
        };
        move_to(1);

        for (count, from, there) in [(2, &at_orion, &at_atlas), (3, &at_atlas, &at_orion)] {
            damage_copy(there, chat, is_garbled);
            let written = format!("before move {count}");
            fs::write(folder(from).join("notes"), &written).unwrap();
            move_to(count);

            assert_eq!(fs::read(folder(there).join("large")).unwrap(), large);
            let notes = fs::read_to_string(folder(there).join("notes")).unwrap();
            assert_eq!(notes, written);
        }
    }
}

#[test]
fn a_chat_moves_by_itself_when_its_machine_disappears_and_the_old_one_stops_first() {
    let (at_atlas, at_orion) = (
        Folders::new(),
        Folders::with_script(json!({ "turns": [[], [{ "hang": {} }]] })),
    );
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(2 * WITHIN);
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let machines = on_atlas.machines();
    let atlas_id = machines.iter().find(|it| it.is_this_machine).unwrap();
    let atlas_id = atlas_id.machine.clone();
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);
    let folder = |folders: &Folders| folders.data().join("folders").join(chat.to_string());
    fs::write(folder(&at_orion).join("notes.txt"), "from orion").unwrap();
    prompt(&mut on_orion, chat, "a long turn");
    let notes_there = at_atlas.data().join("copies").join(chat.to_string());
    let copies = Copies::new(notes_there, at_atlas.data());
    let elsewhere = tempfile::tempdir().unwrap();
    let restored = elsewhere.path().join("folder");
    let has_notes = || {
        let _ = fs::remove_dir_all(&restored);
        copies.restore(&restored).is_ok() && restored.join("notes.txt").exists()
    };
    wait_until(has_notes, |has_notes| *has_notes);

    assert!(!at_orion.agents_at_work().is_empty());

    orion.kill();

    moved(&mut on_atlas, chat, &atlas_id, 1);
    assert!(at_orion.agents_at_work().is_empty());
    let transcript = moved(&mut on_atlas, chat, &atlas_id, 2);
    assert_eq!(
        reasons(&transcript),
        [None, Some(MoveReason::MachineOffline)]
    );
    let notes = folder(&at_atlas).join("notes.txt");
    assert_eq!(fs::read_to_string(notes).unwrap(), "from orion");
}

#[test]
fn files_that_an_app_put_into_a_chat_before_its_first_agent_outlive_its_machine() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let mut orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(2 * WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines()[0].machine.clone();
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    let folder = |folders: &Folders| folders.data().join("folders").join(chat.to_string());
    let store = at_atlas.data().join("copies").join(chat.to_string());
    let copies = Copies::new(store, at_atlas.data());
    let elsewhere = tempfile::tempdir().unwrap();
    let restored = elsewhere.path().join("folder");
    for notes in ["first", "second, later", "third, after a restart"] {
        if notes.starts_with("third") {
            orion.kill();
            orion = Server::start(&at_orion);
        }

        fs::create_dir_all(folder(&at_orion).join("notes")).unwrap();
        fs::write(folder(&at_orion).join("notes/plan.md"), notes).unwrap();
        let copied = || {
            let _ = fs::remove_dir_all(&restored);
            copies.restore(&restored).ok()?;
            fs::read_to_string(restored.join("notes/plan.md")).ok()
        };
        wait_until(copied, |copied| copied.as_deref() == Some(notes));
    }

    orion.kill();

    moved(&mut on_atlas, chat, &atlas_id, 0);
    let notes = fs::read_to_string(folder(&at_atlas).join("notes/plan.md"));
    assert_eq!(notes.unwrap(), "third, after a restart");
}

#[test]
fn a_deleted_worktree_is_restored_when_a_chat_comes_back_from_a_lost_machine() {
    a_deleted_worktree_comes_back([Folders::new(), Folders::new()], |_, _| {});
}

#[test]
fn a_worker_that_a_group_stopped_allowing_neither_shows_nor_uses_a_chat_that_has_left() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut client) = (atlas.connect(), orion.connect());
    client.wait_at_most(WITHIN);
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut client, "orion", Role::Worker);
    let chat = client.start_chat();
    prompt(&mut client, chat, "hello");
    finished_turns(&mut client, chat, 1);
    let mut group = no_group(&mut on_atlas);
    let allowed = group.machines.clone();
    group.machines.remove(&orion_id);
    let mut watcher = orion.connect();
    watcher.wait_at_most(WITHIN);
    let listed = watcher.ask(Command::FollowChats {
        tags: BTreeSet::new(),
    });
    assert!(matches!(listed, Ok(Reply::Chats(chats)) if chats.len() == 1));
    let mut reader = orion.connect();
    reader.wait_at_most(WITHIN);
    let newest = finished_turns(&mut reader, chat, 1).mark(3);

    change(&mut on_atlas, SettingId::Group(None), &group).unwrap();
    prompt(&mut on_atlas, chat, "go on");

    watcher.wait_for_deletion(chat);
    reader.wait_for_deletion(chat);
    finished_turns(&mut on_atlas, chat, 2);
    assert_eq!(client.list(BTreeSet::new()), []);
    let followed = client.follow(chat, FollowFrom::Start);
    assert_eq!(reason(followed), ErrorReason::NotAllowed);
    let earlier = client.ask(Command::ReadEarlier {
        chat,
        before: newest,
        count: 10,
        back_to: None,
    });
    assert_eq!(reason(earlier), ErrorReason::NotAllowed);
    let deleted = client.ask(Command::DeleteChat { chat });
    assert_eq!(reason(deleted), ErrorReason::NotAllowed);

    group.machines = allowed;
    change(&mut on_atlas, SettingId::Group(None), &group).unwrap();
    wait_until(|| client.list(BTreeSet::new()), |chats| *chats == [chat]);
    prompt(&mut client, chat, "hello again");
    finished_turns(&mut on_atlas, chat, 3);
}

fn is_left(client: &mut Client, chat: ChatId) {
    let refused = client.ask(Command::SendPrompt {
        chat,
        prompt: PromptId::generate(),
        content: RawJson::of(&json!([{ "type": "text", "text": "hello" }])).unwrap(),
    });
    let refused = refused.unwrap_err();
    assert_eq!(refused.reason, ErrorReason::NotAllowed);
    assert!(refused.message.contains("left the network"), "{refused:?}");
}

#[test]
fn a_machine_that_leaves_stops_its_agents_and_keeps_its_chats_to_itself() {
    let (at_atlas, at_orion, at_willow) = (
        Folders::new(),
        Folders::with_script(json!({ "turns": [[], [{ "hang": {} }]] })),
        Folders::new(),
    );
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let first_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let old = on_orion.start_chat();
    prompt(&mut on_orion, old, "hello");
    finished_turns(&mut on_orion, old, 1);
    prompt(&mut on_orion, old, "a long turn");
    on_orion.wait_for_status(old, Status::Working);

    on_orion.ask(Command::LeaveNetwork).unwrap();

    assert!(at_orion.agents_at_work().is_empty());
    assert!(!at_orion.data().join("network").exists());
    assert!(on_orion.machines().is_empty());
    is_left(&mut on_orion, old);
    let fresh = on_orion.start_chat();
    prompt(&mut on_orion, fresh, "without a network");
    finished_turns(&mut on_orion, fresh, 1);

    orion.kill();
    let orion = Server::start(&at_orion);
    let mut on_orion = orion.connect();
    on_orion.wait_at_most(WITHIN);
    is_left(&mut on_orion, old);

    let willow = Server::start(&at_willow);
    let mut on_willow = willow.connect();
    create_network(&mut on_willow, "willow");
    let second_id = join(&mut on_willow, &mut on_orion, "orion", Role::Worker);
    assert_ne!(first_id, second_id);
    wait_until(
        || on_willow.list(BTreeSet::new()),
        |chats| chats.contains(&fresh),
    );
    assert_eq!(on_willow.list(BTreeSet::new()), [fresh]);
    is_left(&mut on_orion, old);
    on_orion.follow_until(old, |transcript| {
        transcript
            .pick(|event| matches!(event, Event::PromptAccepted(_)).then_some(()))
            .len()
            == 2
    });
    on_orion.ask(Command::DeleteChat { chat: old }).unwrap();
    assert_eq!(on_orion.list(BTreeSet::new()), [fresh]);
}

#[test]
fn the_only_control_plane_node_cannot_leave() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);

    let refused = on_atlas.ask(Command::LeaveNetwork);

    assert_eq!(reason(refused), ErrorReason::Conflict);
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "hello");
    finished_turns(&mut on_atlas, chat, 1);
}

#[test]
fn a_machine_that_crashed_while_leaving_has_left_after_a_restart() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "hello");
    finished_turns(&mut on_orion, chat, 1);
    orion.kill();
    at_orion.kill_agents();
    assert!(at_orion.data().join("network").exists());
    let decided = json!({ "chats": [chat], "is_leaving": true });
    fs::write(at_orion.data().join("left_chats.json"), decided.to_string()).unwrap();

    let orion = Server::start(&at_orion);

    let mut on_orion = orion.connect();
    on_orion.wait_at_most(WITHIN);
    assert!(!at_orion.data().join("network").exists());
    assert!(on_orion.machines().is_empty());
    assert_eq!(on_orion.list(BTreeSet::new()), [chat]);
    is_left(&mut on_orion, chat);
    create_network(&mut on_orion, "orion");
    is_left(&mut on_orion, chat);
}

#[test]
fn a_chat_whose_move_failed_goes_on_in_the_folder_the_person_chose() {
    let folders = Folders::new();
    let chosen = tempfile::tempdir().unwrap();
    let chosen = chosen.path().canonicalize().unwrap();
    let chosen = chosen.to_str().unwrap().to_owned();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = ChatId::generate();
    let start = StartChat {
        chat,
        group: None,
        folder: ChatFolder::Chosen(chosen.clone()),
        tags: BTreeSet::new(),
        route: None,
        agent: Some(mock_agent()),
        limits: LimitChoices::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    };
    client.ask(Command::StartChat(start)).unwrap();
    prompt(&mut client, chat, "before the network");
    finished_turns(&mut client, chat, 1);
    create_network(&mut client, "atlas");
    prompt(&mut client, chat, "in the network");
    finished_turns(&mut client, chat, 2);
    let machines = client.machines();
    server.kill();
    folders.kill_agents();
    give_up_as_if_moving(&folders, chat, &machines[0].machine);

    let server = Server::start(&folders);

    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let transcript = moved(&mut client, chat, &machines[0].machine, 2);
    let folders = transcript.pick(|event| match event {
        Event::ChatMoved(moved) => Some(moved.folder),
        _ => None,
    });
    assert_eq!(folders, [chosen]);
}

#[test]
fn a_chat_that_was_given_up_goes_to_a_machine_that_a_person_chose_during_the_move() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines()[0].machine.clone();
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "one");
    finished_turns(&mut on_atlas, chat, 1);
    let place = PlaceChoice {
        machine: Some(orion_id.clone()),
        policy: None,
    };
    on_atlas.ask(Command::SetPlace { chat, place }).unwrap();
    atlas.kill();
    at_atlas.kill_agents();
    give_up_as_if_moving(&at_atlas, chat, &atlas_id);

    let atlas = Server::start(&at_atlas);
    let mut on_atlas = atlas.connect();
    on_atlas.wait_at_most(WITHIN);
    prompt(&mut on_atlas, chat, "two");

    moved(&mut on_atlas, chat, &orion_id, 2);
}

/// Leaves the chat as a server does that stops right after it gave the chat up,
/// before the ledger names another owner.
fn give_up_as_if_moving(folders: &Folders, chat: ChatId, machine: &MachineId) {
    let log = Log::open(folders.data().join("chats.db")).unwrap();
    let term = log.state(chat).unwrap().newest.term;
    let exited = AgentExited {
        cause: ExitCause::Stopped,
        detail: String::new(),
    };
    let leaving = ChatLeaving {
        to: MachineId::new("another"),
        reason: MoveReason::Requested,
        uncounted_tokens: None,
    };
    log.append(
        chat,
        term,
        Timestamp(0),
        &[exited.into(), leaving.into()],
        None,
    )
    .unwrap();
    let file = folders.data().join("network");
    let file = file.join(format!("rights-{machine}.json"));
    let mut right: RightToRun = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    right.give_up(chat, term);
    fs::write(&file, serde_json::to_vec(&right).unwrap()).unwrap();
}

#[test]
fn a_restarted_machine_does_not_take_the_agent_of_a_chat_it_gave_away_for_its_own() {
    let (at_atlas, at_orion) = (
        Folders::new(),
        Folders::with_script(json!({ "turns": [[{ "hang": {} }]] })),
    );
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "hello");
    finished_turns(&mut on_atlas, chat, 1);
    let to = Some(orion_id.clone());
    on_atlas.ask(Command::MoveChat { chat, to }).unwrap();
    wait_until(
        || on_orion.list(BTreeSet::new()),
        |chats| chats.contains(&chat),
    );
    moved(&mut on_orion, chat, &orion_id, 1);
    prompt(&mut on_orion, chat, "a long turn");
    on_orion.wait_for_status(chat, Status::Working);
    on_atlas.follow_until(chat, |transcript| {
        let starts = |event| matches!(event, Event::AgentStarting(_)).then_some(());
        transcript.pick(starts).len() == 2
    });
    atlas.kill();
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = atlas.connect();
    on_atlas.wait_at_most(WITHIN);
    assert_eq!(on_atlas.list(BTreeSet::new()), [chat]);

    wait_until(
        || on_orion.ask(Command::DeleteChat { chat }),
        |answer| *answer == Ok(Reply::Done),
    )
    .unwrap();

    wait_until(|| on_atlas.list(BTreeSet::new()), Vec::is_empty);
}

#[test]
fn a_chat_whose_folder_is_gone_does_not_move() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().canonicalize().unwrap().join("project");
    fs::create_dir(&folder).unwrap();
    let chat = ChatId::generate();
    let start = StartChat {
        chat,
        group: None,
        folder: ChatFolder::Chosen(folder.to_str().unwrap().to_owned()),
        tags: BTreeSet::new(),
        route: None,
        agent: Some(mock_agent()),
        limits: LimitChoices::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    };
    on_atlas.ask(Command::StartChat(start)).unwrap();
    prompt(&mut on_atlas, chat, "work");
    finished_turns(&mut on_atlas, chat, 1);
    fs::remove_dir(&folder).unwrap();
    let to = Some(orion_id.clone());
    let move_chat = Command::MoveChat { chat, to };

    let refused = on_atlas.ask(move_chat.clone()).unwrap_err();

    assert!(
        refused.message.contains("not there any more"),
        "{refused:?}"
    );
    fs::create_dir(&folder).unwrap();
    on_atlas.ask(move_chat).unwrap();
    wait_until(
        || on_orion.list(BTreeSet::new()),
        |chats| chats.contains(&chat),
    );
    moved(&mut on_orion, chat, &orion_id, 1);
}

#[test]
fn a_chat_moves_although_its_group_keeps_it_from_another_control_plane_node() {
    let (at_atlas, at_orion, at_willow) = (Folders::new(), Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let willow = Server::start(&at_willow);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let mut on_willow = willow.connect();
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let willow_id = join(&mut on_atlas, &mut on_willow, "willow", Role::ControlPlane);
    wait_until(
        || on_orion.machines(),
        are_online(&["atlas", "orion", "willow"]),
    );
    let mut group = no_group(&mut on_atlas);
    group.machines.remove(&willow_id);
    change(&mut on_atlas, SettingId::Group(None), &group).unwrap();
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "hello");
    finished_turns(&mut on_atlas, chat, 1);

    let to = Some(orion_id.clone());
    prompt_is_taken(&mut on_atlas, &Command::MoveChat { chat, to });

    wait_until(
        || on_orion.list(BTreeSet::new()),
        |chats| chats.contains(&chat),
    );
    moved(&mut on_orion, chat, &orion_id, 1);
}

#[test]
fn only_a_control_plane_node_that_is_online_stops_a_move_by_not_taking_the_folder() {
    let (at_atlas, at_orion, at_willow) = (Folders::new(), Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let willow = Server::start(&at_willow);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let mut on_willow = willow.connect();
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    join(&mut on_atlas, &mut on_willow, "willow", Role::ControlPlane);
    let chat = on_atlas.start_chat();
    let copies = at_willow.data().join("copies");
    fs::create_dir_all(&copies).unwrap();
    fs::write(copies.join(chat.to_string()), "in the way").unwrap();
    prompt(&mut on_atlas, chat, "work");
    finished_turns(&mut on_atlas, chat, 1);
    let folder = at_atlas.data().join("folders").join(chat.to_string());
    fs::write(folder.join("notes.txt"), "unfinished").unwrap();
    wait_until(
        || on_atlas.machines(),
        are_online(&["atlas", "orion", "willow"]),
    );
    let to = Some(orion_id.clone());
    let move_chat = Command::MoveChat { chat, to };

    let refused = on_atlas.ask(move_chat.clone()).unwrap_err();
    kill("-STOP", &[willow.id()]);
    on_atlas.ask(move_chat).unwrap();

    let why = "The folder could not be copied to willow";
    assert!(refused.message.contains(why), "{refused:?}");
    wait_until(
        || on_orion.list(BTreeSet::new()),
        |chats| chats.contains(&chat),
    );
    moved(&mut on_orion, chat, &orion_id, 1);
    let arrived = at_orion.data().join("folders").join(chat.to_string());
    let notes = fs::read_to_string(arrived.join("notes.txt")).unwrap();
    assert_eq!(notes, "unfinished");
}

#[test]
fn what_an_agent_did_after_its_chat_was_taken_over_is_kept_and_the_chat_can_come_back() {
    let (at_atlas, at_orion, at_willow) = (Folders::new(), Folders::new(), Folders::new());
    at_atlas.install("acp_mock", &agent(SPEAKS_WHEN_TOLD));
    for folders in [&at_orion, &at_willow] {
        folders.install("acp_mock", &agent(FINISHES));
    }

    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let willow = Server::start(&at_willow);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let mut on_willow = willow.connect();
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    join(&mut on_atlas, &mut on_willow, "willow", Role::ControlPlane);
    on_atlas.wait_at_most(2 * WITHIN);
    on_orion.wait_at_most(2 * WITHIN);
    let machines = on_atlas.machines();
    let atlas_id = machines.iter().find(|it| it.is_this_machine).unwrap();
    let atlas_id = atlas_id.machine.clone();
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "work");
    on_atlas.wait_for_status(chat, Status::Working);
    on_orion.follow_until(chat, |it| {
        let accepted = |event| matches!(event, Event::PromptAccepted(_)).then_some(());
        !it.pick(accepted).is_empty()
    });

    let copies = at_orion.data().join("copies").join(chat.to_string());
    let copies = Copies::new(copies, at_orion.data());
    wait_until(|| copies.newest(), |newest| matches!(newest, Ok(Some(_)))).unwrap();

    kill("-STOP", &[atlas.id()]);
    fs::write(at_atlas.home().join("go"), "").unwrap();
    at_atlas.wait_until_agent_wrote(chat, "late words");
    let agents = at_atlas.agents();
    kill("-STOP", &agents);
    let was_taken_over = |transcript: &Transcript| {
        let moved = |event| matches!(event, Event::ChatMoved(_)).then_some(());
        !transcript.pick(moved).is_empty()
    };
    on_orion.follow_until(chat, was_taken_over);
    finished_turns(&mut on_orion, chat, 1);
    kill("-CONT", &[atlas.id()]);
    finished_turns(&mut on_atlas, chat, 1);
    kill("-CONT", &agents);

    let to = Some(atlas_id.clone());
    let move_back = Command::MoveChat { chat, to };
    prompt_is_taken(&mut on_orion, &move_back);

    let transcript = moved(&mut on_atlas, chat, &atlas_id, 1);
    assert_eq!(transcript.spoken(), "done");
    atlas.kill();
    let database = ["chats.db", "chats.db-wal"].map(|file| fs::read(at_atlas.data().join(file)));
    let has_late_words =
        |content: &Vec<u8>| String::from_utf8_lossy(content).contains("late words");
    assert!(database.iter().flatten().any(has_late_words));
}
