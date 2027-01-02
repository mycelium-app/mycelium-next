#![allow(clippy::unwrap_used)]

//! Chats whose group stopped allowing the machine that runs them.

mod server;

use std::{collections::BTreeSet, fs, path::PathBuf};

use runtime_log::Log;
use runtime_protocol::{
    command::{
        ChatSummary, Command, CommandError, ErrorReason, FollowFrom, FromClient, FromServer, Reply,
        StartChat,
    },
    id::{ChatId, GroupId, MachineId, PromptId},
    log::{ChatFolder, Event, Status},
    settings::{Group, GroupPolicy, PlaceChoice, Role, SettingId},
};

use crate::server::{
    Client, Folders, Server,
    agent::{FINISHES, agent},
    mock_agent,
    network::{
        WITHIN, are_online, change, create_network, finished_turns, found, join, meet_at_a_relay,
        moved, no_group, prompt, reason, route, start_in, start_in_group, wait_until,
    },
};

/// Works until its person says so.
const WAITS: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      say "last words"
      state '"idle","stopReason":"end_turn"'"#;

/// atlas is a control plane node, and orion has the role that is given.
struct Pair {
    atlas: Server,
    orion: Server,
    on_atlas: Client,
    on_orion: Client,
    atlas_id: MachineId,
    orion_id: MachineId,
}

fn pair(at_atlas: &Folders, at_orion: &Folders, role: Role) -> Pair {
    let [atlas, orion] = [at_atlas, at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_atlas.wait_at_most(WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines()[0].machine.clone();
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", role);
    Pair {
        atlas,
        orion,
        on_atlas,
        on_orion,
        atlas_id,
        orion_id,
    }
}

/// The chats of No Group run only on these machines, and stay when theirs is offline.
fn tick(client: &mut Client, machines: &[&MachineId]) {
    let mut group = no_group(client);
    group.machines = machines.iter().copied().cloned().collect();
    group.move_when_offline = false;
    change(client, SettingId::Group(None), &group).unwrap();
}

/// Another group, whose chats run only on this machine.
fn other_group(client: &mut Client, machine: &MachineId) -> GroupId {
    let route = route(client);
    let other = Group {
        name: "Other".to_owned(),
        machines: [machine.clone()].into(),
        routes: [route].into(),
        default_route: Some(route),
        ..no_group(client)
    };
    let group = GroupId::generate();
    change(client, SettingId::Group(Some(group)), &other).unwrap();
    group
}

fn chat_with_a_turn(client: &mut Client) -> ChatId {
    let chat = client.start_chat();
    prompt(client, chat, "one");
    finished_turns(client, chat, 1);
    chat
}

fn folder_of(folders: &Folders, chat: ChatId) -> PathBuf {
    folders.data().join("folders").join(chat.to_string())
}

fn summary(client: &mut Client, chat: ChatId) -> Option<ChatSummary> {
    let listed = client.ask(Command::ListChats {
        tags: BTreeSet::new(),
    });
    let Reply::Chats(chats) = listed.unwrap() else {
        panic!("expected chats");
    };
    chats.into_iter().find(|summary| summary.chat == chat)
}

fn place(client: &mut Client, chat: ChatId) -> PlaceChoice {
    summary(client, chat).unwrap().place
}

fn set_place(
    client: &mut Client,
    chat: ChatId,
    machine: Option<&MachineId>,
    policy: Option<GroupPolicy>,
) -> Result<Reply, CommandError> {
    let place = PlaceChoice {
        machine: machine.cloned(),
        policy,
    };
    client.ask(Command::SetPlace { chat, place })
}

fn send(client: &mut Client, chat: ChatId) -> Result<Reply, CommandError> {
    client.ask(Server::prompt(chat, PromptId::generate(), "two"))
}

fn moves(client: &mut Client, chat: ChatId, turns: usize) -> usize {
    let is_move = |event| matches!(event, Event::ChatMoved(_)).then_some(());
    finished_turns(client, chat, turns).pick(is_move).len()
}

#[test]
fn a_chat_leaves_an_unticked_control_plane_node_with_its_folder_at_the_next_message() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_atlas);
    fs::write(folder_of(&at_atlas, chat).join("notes"), "kept").unwrap();

    tick(&mut it.on_atlas, &[&it.orion_id]);

    assert_eq!(moves(&mut it.on_atlas, chat, 1), 0);
    let before = summary(&mut it.on_atlas, chat).unwrap();
    assert_eq!(before.machine, Some(it.atlas_id));
    prompt(&mut it.on_atlas, chat, "two");
    moved(&mut it.on_atlas, chat, &it.orion_id, 2);
    let notes = fs::read_to_string(folder_of(&at_orion, chat).join("notes"));
    assert_eq!(notes.unwrap(), "kept");

    prompt(&mut it.on_atlas, chat, "three");
    assert_eq!(moves(&mut it.on_atlas, chat, 3), 1);
    assert_eq!(it.on_atlas.list(BTreeSet::new()), [chat]);
    assert_eq!(found(&mut it.on_atlas, "two"), []);
    it.atlas.kill();
    let kept = prompts(&at_atlas, chat);
    assert!(kept.contains("two") && !kept.contains("three"), "{kept}");
}

#[test]
fn an_unticked_worker_finishes_its_turn_and_then_hands_the_chat_over() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_atlas.install("acp_mock", &agent(FINISHES));
    at_orion.install("acp_mock", &agent(WAITS));
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = it.on_orion.start_chat();
    prompt(&mut it.on_orion, chat, "one");
    it.on_orion.wait_for_status(chat, Status::Working);

    tick(&mut it.on_atlas, &[&it.atlas_id]);
    let group = it.orion_id.clone();
    wait_until(
        || no_group(&mut it.on_orion).machines,
        |machines| !machines.contains(&group),
    );
    fs::write(at_orion.home().join("go"), "").unwrap();

    let finished = finished_turns(&mut it.on_atlas, chat, 1);
    assert_eq!(finished.spoken(), "last words");
    assert_eq!(moves(&mut it.on_orion, chat, 1), 0);
    prompt(&mut it.on_orion, chat, "two");
    moved(&mut it.on_atlas, chat, &it.atlas_id, 2);
    it.on_orion.wait_at_most(WITHIN);
    wait_until(|| it.on_orion.list(BTreeSet::new()), Vec::is_empty);
}

#[test]
fn a_chat_of_an_unticked_machine_that_is_offline_can_be_read_and_moves_once_it_is_back() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let _relay = meet_at_a_relay([&mut it.on_atlas, &mut it.on_orion]);
    let chat = chat_with_a_turn(&mut it.on_orion);
    finished_turns(&mut it.on_atlas, chat, 1);
    tick(&mut it.on_atlas, &[&it.atlas_id]);

    it.orion.kill();

    wait_until(
        || send(&mut it.on_atlas, chat),
        |sent| matches!(sent, Err(error) if error.reason == ErrorReason::Unavailable),
    )
    .unwrap_err();
    finished_turns(&mut it.on_atlas, chat, 1);
    let _orion = Server::start(&at_orion);
    prompt(&mut it.on_atlas, chat, "two");
    moved(&mut it.on_atlas, chat, &it.atlas_id, 2);
}

#[test]
fn a_chat_that_no_machine_may_run_stays_readable_and_a_message_says_what_to_tick() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_atlas);
    set_place(&mut it.on_atlas, chat, Some(&it.atlas_id), None).unwrap();

    tick(&mut it.on_atlas, &[]);
    let refused = send(&mut it.on_atlas, chat).unwrap_err();

    assert_eq!(refused.reason, ErrorReason::NotAllowed);
    for part in ["No Group", "Can run on"] {
        assert!(refused.message.contains(part), "{refused:?}");
    }
    finished_turns(&mut it.on_atlas, chat, 1);
    assert_eq!(place(&mut it.on_atlas, chat).machine, Some(it.atlas_id));
}

#[test]
fn a_chat_whose_machine_is_ticked_again_before_a_message_stays() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_atlas);

    tick(&mut it.on_atlas, &[&it.orion_id]);
    tick(&mut it.on_atlas, &[&it.atlas_id, &it.orion_id]);
    prompt(&mut it.on_atlas, chat, "two");

    assert_eq!(moves(&mut it.on_atlas, chat, 2), 0);
}

#[test]
fn a_chat_that_was_bound_to_an_unticked_machine_is_free_after_the_move_and_keeps_a_protected_policy()
 {
    let (at_atlas, at_orion, at_willow) = (Folders::new(), Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let willow = Server::start(&at_willow);
    let mut on_willow = willow.connect();
    join(&mut it.on_atlas, &mut on_willow, "willow", Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_orion);
    let policy = Some(GroupPolicy::None);
    set_place(&mut it.on_atlas, chat, Some(&it.orion_id), policy).unwrap();

    tick(&mut it.on_atlas, &[&it.atlas_id]);
    prompt(&mut it.on_atlas, chat, "two");

    moved(&mut it.on_atlas, chat, &it.atlas_id, 2);
    let expected = PlaceChoice {
        machine: None,
        policy,
    };
    assert_eq!(place(&mut it.on_atlas, chat), expected);
    tick(&mut it.on_atlas, &[&it.atlas_id, &it.orion_id]);
    wait_until(
        || it.on_orion.list(BTreeSet::new()),
        |chats| chats.contains(&chat),
    );
    let by_a_worker = set_place(&mut it.on_orion, chat, None, None);
    assert_eq!(reason(by_a_worker), ErrorReason::NotAllowed);
}

#[test]
fn a_policy_that_an_unticked_worker_chose_for_itself_does_not_go_along() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_orion);
    let policy = Some(GroupPolicy::None);
    set_place(&mut it.on_orion, chat, Some(&it.orion_id), policy).unwrap();

    tick(&mut it.on_atlas, &[&it.atlas_id]);
    prompt(&mut it.on_atlas, chat, "two");

    moved(&mut it.on_atlas, chat, &it.atlas_id, 2);
    assert_eq!(place(&mut it.on_atlas, chat), PlaceChoice::default());
}

#[test]
fn a_chat_that_is_bound_to_a_ticked_machine_stays_bound() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_atlas);
    set_place(&mut it.on_atlas, chat, Some(&it.orion_id), None).unwrap();

    tick(&mut it.on_atlas, &[&it.orion_id]);
    prompt(&mut it.on_atlas, chat, "two");

    moved(&mut it.on_atlas, chat, &it.orion_id, 2);
    assert_eq!(place(&mut it.on_orion, chat).machine, Some(it.orion_id));
}

/// Binds a chat of atlas to orion, which goes offline, so that it waits on atlas.
fn chat_that_waits_for(orion: Server, on_atlas: &mut Client, orion_id: &MachineId) -> ChatId {
    let chat = chat_with_a_turn(on_atlas);
    orion.kill();
    wait_until(|| on_atlas.machines(), are_online(&["atlas", "willow"]));
    set_place(on_atlas, chat, Some(orion_id), None).unwrap();
    chat
}

#[test]
fn a_chat_that_waits_for_an_unticked_machine_goes_on_where_it_is() {
    let (at_atlas, at_orion, at_willow) = (Folders::new(), Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let willow = Server::start(&at_willow);
    join(
        &mut it.on_atlas,
        &mut willow.connect(),
        "willow",
        Role::Worker,
    );
    let chat = chat_that_waits_for(it.orion, &mut it.on_atlas, &it.orion_id);

    tick(&mut it.on_atlas, &[&it.atlas_id]);
    prompt(&mut it.on_atlas, chat, "two");

    assert_eq!(moves(&mut it.on_atlas, chat, 2), 0);
}

#[test]
fn a_chat_that_waits_for_an_unticked_machine_on_another_one_goes_to_a_ticked_one() {
    let (at_atlas, at_orion, at_willow) = (Folders::new(), Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let willow = Server::start(&at_willow);
    let willow_id = join(
        &mut it.on_atlas,
        &mut willow.connect(),
        "willow",
        Role::Worker,
    );
    let chat = chat_that_waits_for(it.orion, &mut it.on_atlas, &it.orion_id);

    tick(&mut it.on_atlas, &[&willow_id]);
    prompt(&mut it.on_atlas, chat, "two");

    moved(&mut it.on_atlas, chat, &willow_id, 2);
    assert_eq!(place(&mut it.on_atlas, chat), PlaceChoice::default());
}

#[test]
fn a_chat_that_cannot_leave_an_unticked_machine_stays_bound_to_it() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().canonicalize().unwrap().join("project");
    fs::create_dir(&folder).unwrap();
    let start = StartChat {
        folder: ChatFolder::Chosen(folder.to_str().unwrap().to_owned()),
        agent: Some(mock_agent()),
        ..start_in(&folder)
    };
    let chat = start.chat;
    it.on_atlas.ask(Command::StartChat(start)).unwrap();
    prompt(&mut it.on_atlas, chat, "one");
    finished_turns(&mut it.on_atlas, chat, 1);
    set_place(&mut it.on_atlas, chat, Some(&it.atlas_id), None).unwrap();
    fs::remove_dir(&folder).unwrap();

    tick(&mut it.on_atlas, &[&it.orion_id]);
    let to = Some(it.orion_id.clone());
    let refused = it.on_atlas.ask(Command::MoveChat { chat, to }).unwrap_err();

    assert!(
        refused.message.contains("not there any more"),
        "{refused:?}"
    );
    let now = summary(&mut it.on_atlas, chat).unwrap();
    assert_eq!(now.place.machine, Some(it.atlas_id.clone()));
    assert_eq!(now.machine, Some(it.atlas_id));
}

#[test]
fn an_unticked_worker_opens_only_the_chats_that_it_runs() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let group = other_group(&mut it.on_atlas, &it.atlas_id);
    let own = chat_with_a_turn(&mut it.on_orion);
    let of_atlas = it.on_atlas.start_chat();
    let of_other_group = start_in_group(&mut it.on_atlas, Some(group));

    tick(&mut it.on_atlas, &[&it.atlas_id]);
    let orion_id = it.orion_id.clone();
    wait_until(
        || no_group(&mut it.on_orion).machines,
        |machines| !machines.contains(&orion_id),
    );

    assert_eq!(it.on_orion.list(BTreeSet::new()), [own]);
    finished_turns(&mut it.on_orion, own, 1);
    for chat in [of_atlas, of_other_group] {
        assert!(it.on_orion.follow(chat, FollowFrom::Start).is_err());
        assert!(send(&mut it.on_orion, chat).is_err());
    }
}

#[test]
fn an_unticked_control_plane_node_opens_a_chat_and_keeps_nothing_of_it() {
    let (at_atlas, at_orion, at_willow) = (Folders::new(), Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::ControlPlane);
    let willow = Server::start(&at_willow);
    let mut on_willow = willow.connect();
    on_willow.wait_at_most(WITHIN);
    let willow_id = join(&mut it.on_atlas, &mut on_willow, "willow", Role::Worker);
    tick(&mut it.on_atlas, &[&it.atlas_id, &willow_id]);
    for client in [&mut it.on_orion, &mut on_willow] {
        wait_until(
            || no_group(client).machines,
            |machines| !machines.contains(&it.orion_id),
        );
    }

    let chat = chat_with_a_turn(&mut on_willow);

    finished_turns(&mut it.on_atlas, chat, 1);
    wait_until(
        || it.on_orion.list(BTreeSet::new()),
        |chats| *chats == [chat],
    );
    prompt(&mut it.on_orion, chat, "two");
    let seen = finished_turns(&mut it.on_orion, chat, 2);
    let (before, back_to) = (seen.mark(seen.entries().len()), None);
    let earlier = it.on_orion.ask(Command::ReadEarlier {
        chat,
        before,
        count: 3,
        back_to,
    });
    assert!(matches!(earlier, Ok(Reply::Earlier(_))), "{earlier:?}");
    it.orion.kill();
    let log = Log::open(at_orion.data().join("chats.db")).unwrap();
    assert!(log.state(chat).is_err());
    assert!(
        !at_orion
            .data()
            .join("copies")
            .join(chat.to_string())
            .exists()
    );
}

/// The messages that the client gets, up to the first that `is_last`.
fn messages_until(client: &mut Client, is_last: impl Fn(&FromServer) -> bool) -> Vec<FromServer> {
    let mut messages = Vec::new();
    loop {
        let message = client.next_message();
        let ends = is_last(&message);
        messages.push(message);
        if ends {
            return messages;
        }
    }
}

fn has_each_entry_once(heard: &[FromServer]) -> bool {
    let entries = heard.iter().filter_map(|message| match message {
        FromServer::Entries { entries, .. } => Some(entries),
        _ => None,
    });
    let positions: Vec<_> = entries.flatten().map(|entry| entry.position.0).collect();
    positions.iter().copied().eq(1..=positions.len() as u64)
}

fn has_prompt(message: &FromServer, text: &str) -> bool {
    let FromServer::Entries { entries, .. } = message else {
        return false;
    };
    entries.iter().any(|entry| match entry.read().unwrap() {
        Some(Event::PromptQueued(queued)) => format!("{:?}", queued.content).contains(text),
        _ => false,
    })
}

fn waits(message: &FromServer) -> Option<&str> {
    match message {
        FromServer::StatusChanged { waits_for, .. } => waits_for.as_deref(),
        _ => None,
    }
}

#[test]
fn a_chat_that_is_open_stays_open_when_it_leaves_an_unticked_machine() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_atlas);
    let mut reader = it.atlas.connect();
    reader.wait_at_most(WITHIN);
    reader.follow(chat, FollowFrom::Start).unwrap();
    tick(&mut it.on_atlas, &[&it.orion_id]);

    prompt(&mut it.on_atlas, chat, "two");
    moved(&mut it.on_atlas, chat, &it.orion_id, 2);
    prompt(&mut it.on_orion, chat, "three");

    let heard = messages_until(&mut reader, |message| has_prompt(message, "three"));
    assert!(!heard.contains(&FromServer::ChatGone { chat }));
    assert!(has_each_entry_once(&heard));
}

#[test]
fn a_reader_hears_when_no_machine_that_has_the_chat_is_online_and_goes_on_later() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let _relay = meet_at_a_relay([&mut it.on_atlas, &mut it.on_orion]);
    tick(&mut it.on_atlas, &[&it.orion_id]);
    let chat = chat_with_a_turn(&mut it.on_orion);
    finished_turns(&mut it.on_atlas, chat, 1);
    let mut reader = it.atlas.connect();
    reader.wait_at_most(WITHIN);
    reader.follow(chat, FollowFrom::Start).unwrap();

    it.orion.kill();

    let heard = messages_until(&mut reader, |message| waits(message).is_some());
    assert!(waits(heard.last().unwrap()).unwrap().contains("orion"));
    let refused = wait_until(
        || it.on_atlas.follow(chat, FollowFrom::Start),
        |followed| matches!(followed, Err(error) if error.message.contains("orion")),
    );
    assert_eq!(reason(refused), ErrorReason::Unavailable);

    let orion = Server::start(&at_orion);
    let mut on_orion = orion.connect();
    on_orion.wait_at_most(WITHIN);
    prompt(&mut on_orion, chat, "two");
    messages_until(&mut reader, |message| has_prompt(message, "two"));
}

#[test]
fn a_list_at_an_unticked_control_plane_node_follows_chats_of_other_machines() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    tick(&mut it.on_atlas, &[&it.orion_id]);
    let listed = it.on_atlas.ask(Command::FollowChats {
        tags: BTreeSet::new(),
    });
    assert_eq!(listed, Ok(Reply::Chats(Vec::new())));

    let chat = it.on_orion.start_chat();
    let is_listed =
        |message: &FromServer| matches!(message, FromServer::ChatChanged(it) if it.chat == chat);
    messages_until(&mut it.on_atlas, is_listed);

    it.on_orion.ask(Command::DeleteChat { chat }).unwrap();
    it.on_atlas.wait_for_deletion(chat);
}

#[test]
fn an_unticked_control_plane_node_lists_a_chat_that_an_unticked_worker_still_runs() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = it.on_orion.start_chat();
    tick(&mut it.on_atlas, &[]);

    wait_until(
        || it.on_atlas.list(BTreeSet::new()),
        |chats| *chats == [chat],
    );
    it.on_atlas
        .ask(Command::SetArchived {
            chat,
            archived: true,
        })
        .unwrap();
    assert!(summary(&mut it.on_atlas, chat).unwrap().archived);
}

#[test]
fn a_list_at_an_unticked_worker_drops_a_chat_once_it_has_moved() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_orion);
    let mut reader = it.orion.connect();
    reader.wait_at_most(WITHIN);
    let listed = reader.ask(Command::FollowChats {
        tags: BTreeSet::new(),
    });
    assert!(matches!(listed, Ok(Reply::Chats(chats)) if chats.len() == 1));

    tick(&mut it.on_atlas, &[&it.atlas_id]);
    prompt(&mut it.on_atlas, chat, "two");

    moved(&mut it.on_atlas, chat, &it.atlas_id, 2);
    reader.wait_for_deletion(chat);
}

#[test]
fn messages_that_are_sent_while_a_chat_leaves_arrive_in_order_and_it_can_be_deleted_then() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_atlas);
    tick(&mut it.on_atlas, &[&it.orion_id]);

    let texts = ["two", "three", "four", "five", "six"];
    let mut sender = it.atlas.connect();
    sender.wait_at_most(WITHIN);
    for (id, text) in (100..).zip(texts) {
        let command = Server::prompt(chat, PromptId::generate(), text);
        sender.send(&FromClient::Request { id, command });
    }

    for _ in texts {
        let answer = sender.receive();
        assert!(
            matches!(&answer, FromServer::Answer { result: Ok(_), .. }),
            "{answer:?}"
        );
    }

    let transcript = moved(&mut it.on_atlas, chat, &it.orion_id, 6);
    let sent = transcript.pick(|event| match event {
        Event::PromptQueued(queued) => Some(format!("{:?}", queued.content)),
        _ => None,
    });
    assert_eq!(sent.len(), 6);
    assert!(
        texts
            .iter()
            .zip(&sent[1..])
            .all(|(text, sent)| sent.contains(text)),
        "{sent:?}"
    );
    it.on_atlas.ask(Command::DeleteChat { chat }).unwrap();
    assert_eq!(it.on_atlas.list(BTreeSet::new()), []);
    wait_until(|| it.on_orion.list(BTreeSet::new()), Vec::is_empty);
}

#[test]
fn a_chat_that_is_open_stays_open_when_its_reader_gets_a_copy_again() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    tick(&mut it.on_atlas, &[&it.orion_id]);
    let chat = chat_with_a_turn(&mut it.on_orion);
    let mut reader = it.atlas.connect();
    reader.wait_at_most(WITHIN);
    finished_turns(&mut it.on_atlas, chat, 1);
    reader.follow(chat, FollowFrom::Start).unwrap();

    tick(&mut it.on_atlas, &[&it.atlas_id, &it.orion_id]);
    it.on_atlas.follow(chat, FollowFrom::Start).unwrap();
    let two = Server::prompt(chat, PromptId::generate(), "two");
    it.on_atlas.ask(two).unwrap();
    finished_turns(&mut it.on_orion, chat, 2);
    wait_until(|| found(&mut it.on_atlas, "two"), |found| !found.is_empty());
    prompt(&mut it.on_orion, chat, "three");

    let heard = messages_until(&mut reader, |message| has_prompt(message, "three"));
    assert!(!heard.contains(&FromServer::ChatGone { chat }));
    assert!(has_each_entry_once(&heard));
}

#[test]
fn an_idle_agent_ends_when_its_machine_is_unticked() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::Worker);
    let chat = chat_with_a_turn(&mut it.on_atlas);

    tick(&mut it.on_atlas, &[&it.orion_id]);

    let ended = |event| matches!(event, Event::AgentExited(_)).then_some(());
    it.on_atlas
        .follow_until(chat, |transcript| !transcript.pick(ended).is_empty());
}

#[test]
fn two_nodes_that_each_lack_a_group_of_the_other_list_all_chats() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let mut it = pair(&at_atlas, &at_orion, Role::ControlPlane);
    let group = other_group(&mut it.on_atlas, &it.orion_id);
    tick(&mut it.on_atlas, &[&it.atlas_id]);
    let orion_id = it.orion_id.clone();
    wait_until(
        || no_group(&mut it.on_orion).machines,
        |machines| !machines.contains(&orion_id),
    );

    let of_atlas = it.on_atlas.start_chat();
    let of_orion = start_in_group(&mut it.on_orion, Some(group));

    let all = BTreeSet::from([of_atlas, of_orion]);
    for client in [&mut it.on_atlas, &mut it.on_orion] {
        wait_until(
            || client.list(BTreeSet::new()),
            |chats| chats.len() == 2 && chats.iter().copied().collect::<BTreeSet<_>>() == all,
        );
    }
}

/// The prompts of a chat in the log of a machine whose server has ended.
fn prompts(folders: &Folders, chat: ChatId) -> String {
    let log = Log::open(folders.data().join("chats.db")).unwrap();
    let page = log.read(chat, FollowFrom::Start, 500).unwrap();
    let events = page.entries.iter().map(|entry| entry.read().unwrap());
    let prompts = events.filter_map(|event| match event {
        Some(Event::PromptQueued(queued)) => Some(format!("{:?}", queued.content)),
        _ => None,
    });
    prompts.collect()
}
