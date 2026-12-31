#![allow(clippy::unwrap_used)]

mod server;

use std::{fs, os::unix::fs::symlink, path::Path, time::Duration};

use runtime_log::Log;
use runtime_protocol::{
    app::{Address, AgentInputs, Scope},
    command::{ChatSummary, Command, CommandError, ErrorReason, Reply, StartChat},
    id::{ChatId, MachineId, PromptId, Term, Timestamp},
    log::{ChatCreated, ChatFolder, ChatMoved, Event, PlaceChanged},
    settings::{GroupPolicy, PlaceChoice, Role},
};

use crate::server::{
    Client, Folders, Server, Transcript,
    agent::{FINISHES, agent},
    mock_agent,
    network::{
        WITHIN, are_online, create_network, finished_turns, join, moved, paused, prompt, reason,
        start_in, wait_until,
    },
    policy::{isolated, limit_all_chats},
};

const NO_SANDBOX: PlaceChoice = PlaceChoice {
    machine: None,
    policy: Some(GroupPolicy::None),
};

fn only(machine: &MachineId) -> PlaceChoice {
    PlaceChoice {
        machine: Some(machine.clone()),
        policy: None,
    }
}

fn start_at(client: &mut Client, place: PlaceChoice) -> Result<ChatId, CommandError> {
    let chat = ChatId::generate();
    let start = StartChat {
        chat,
        group: None,
        folder: ChatFolder::Throwaway,
        tags: Default::default(),
        route: None,
        agent: Some(mock_agent()),
        limits: Default::default(),
        place,
        inputs: Default::default(),
        repository: None,
    };
    client.ask(Command::StartChat(start)).map(|_| chat)
}

fn set_place(
    client: &mut Client,
    chat: ChatId,
    place: &PlaceChoice,
) -> Result<Reply, CommandError> {
    let place = place.clone();
    client.ask(Command::SetPlace { chat, place })
}

fn summary(client: &mut Client, chat: ChatId) -> Option<ChatSummary> {
    let listed = client.ask(Command::ListChats {
        tags: Default::default(),
    });
    let Reply::Chats(chats) = listed.unwrap() else {
        panic!("expected chats");
    };
    chats.into_iter().find(|summary| summary.chat == chat)
}

fn sandboxes(transcript: &Transcript) -> Vec<bool> {
    transcript.pick(|event| match event {
        Event::AgentStarting(starting) => Some(starting.sandboxed),
        _ => None,
    })
}

/// A network with a control plane node called atlas and a worker called orion.
fn with_worker(atlas: &mut Client, orion: &mut Client) -> [MachineId; 2] {
    atlas.wait_at_most(WITHIN);
    orion.wait_at_most(WITHIN);
    create_network(atlas, "atlas");
    let atlas_id = atlas.machines()[0].machine.clone();
    let orion_id = join(atlas, orion, "orion", Role::Worker);
    [atlas_id, orion_id]
}

#[test]
fn a_person_turns_the_sandbox_of_one_chat_off_and_on_again_from_its_next_message() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = client.start_chat();
    prompt(&mut client, chat, "one");
    assert_eq!(sandboxes(&finished_turns(&mut client, chat, 1)), [true]);

    set_place(&mut client, chat, &NO_SANDBOX).unwrap();
    prompt(&mut client, chat, "two");
    let without = sandboxes(&finished_turns(&mut client, chat, 2));
    assert_eq!(summary(&mut client, chat).unwrap().place, NO_SANDBOX);
    set_place(&mut client, chat, &PlaceChoice::default()).unwrap();
    prompt(&mut client, chat, "three");
    let with = sandboxes(&finished_turns(&mut client, chat, 3));

    assert_eq!(without, [true, false]);
    assert_eq!(with, [true, false, true]);
}

#[test]
fn a_machine_without_a_network_lets_a_person_choose_the_sandbox_but_no_machine() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = start_at(&mut client, NO_SANDBOX).unwrap();
    prompt(&mut client, chat, "one");
    assert_eq!(sandboxes(&finished_turns(&mut client, chat, 1)), [false]);

    let elsewhere = set_place(&mut client, chat, &only(&MachineId::new("orion")));

    assert_eq!(reason(elsewhere), ErrorReason::InvalidRequest);
    create_network(&mut client, "atlas");
    let me = client.machines()[0].machine.clone();
    let recorded = wait_until(
        || summary(&mut client, chat).unwrap().place,
        |place| place.machine.is_some(),
    );
    assert_eq!(
        recorded,
        PlaceChoice {
            machine: Some(me),
            ..NO_SANDBOX
        }
    );
}

#[test]
fn a_worker_turns_the_sandbox_off_only_for_a_chat_that_runs_nowhere_else() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [atlas_id, orion_id] = with_worker(&mut on_atlas, &mut on_orion);
    let chat = on_orion.start_chat();
    let on = |machine: &MachineId| PlaceChoice {
        machine: Some(machine.clone()),
        ..NO_SANDBOX
    };

    for place in [NO_SANDBOX, on(&atlas_id)] {
        let started = start_at(&mut on_orion, place.clone()).unwrap_err();
        assert_eq!(started.reason, ErrorReason::NotAllowed);
        let changed = set_place(&mut on_orion, chat, &place);
        assert_eq!(reason(changed), ErrorReason::NotAllowed);
    }

    set_place(&mut on_orion, chat, &on(&orion_id)).unwrap();
    let unpinned = set_place(&mut on_orion, chat, &NO_SANDBOX);
    assert_eq!(reason(unpinned), ErrorReason::NotAllowed);
    set_place(&mut on_atlas, chat, &NO_SANDBOX).unwrap();
    let taken_back = set_place(&mut on_orion, chat, &PlaceChoice::default());
    assert_eq!(reason(taken_back), ErrorReason::NotAllowed);
}

/// Stops the worker and has it write into the chat's log what only the control plane may
/// decide.
#[test]
fn a_log_that_says_no_sandbox_is_not_believed() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [atlas_id, _] = with_worker(&mut on_atlas, &mut on_orion);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "one");
    finished_turns(&mut on_orion, chat, 1);
    orion.kill();
    at_orion.kill_agents();
    let log = Log::open(at_orion.data().join("chats.db")).unwrap();
    let term = log.state(chat).unwrap().newest.term;
    let place = NO_SANDBOX;
    let planted = [PlaceChanged { place }.into()];
    log.append(chat, term, Timestamp(0), &planted, None)
        .unwrap();
    drop(log);

    let orion = Server::start(&at_orion);
    let mut on_orion = orion.connect();
    on_orion.wait_at_most(WITHIN);
    prompt(&mut on_orion, chat, "two");
    let there = finished_turns(&mut on_orion, chat, 2);
    let to = Some(atlas_id.clone());
    on_orion.ask(Command::MoveChat { chat, to }).unwrap();
    moved(&mut on_atlas, chat, &atlas_id, 2);
    prompt(&mut on_atlas, chat, "three");
    let here = finished_turns(&mut on_atlas, chat, 3);

    assert!(sandboxes(&there).into_iter().all(|sandboxed| sandboxed));
    assert!(sandboxes(&here).into_iter().all(|sandboxed| sandboxed));
    let shown = summary(&mut on_atlas, chat).unwrap().place;
    assert_eq!(shown, PlaceChoice::default());
}

#[test]
fn a_chat_whose_log_says_that_it_has_a_folder_of_its_own_does_not_run() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = client.start_chat();
    server.kill();
    for file in ["chats.db", "chats.db-wal", "chats.db-shm"] {
        let _ = fs::remove_file(folders.data().join(file));
    }

    let forged = ChatCreated {
        group: None,
        folder: ChatFolder::Chosen(folders.home().to_str().unwrap().to_owned()),
        tags: Default::default(),
        route: None,
        agent: Some(mock_agent()),
        limits: Default::default(),
    };
    let log = Log::open(folders.data().join("chats.db")).unwrap();
    log.create_chat(chat, Term::FIRST, Timestamp(0), &forged)
        .unwrap();
    drop(log);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);

    prompt(&mut client, chat, "work");

    let transcript = client.follow_until(chat, |it| !it.pick(paused).is_empty());
    let why = transcript.pick(paused).remove(0);
    assert!(why.contains("kind of folder"), "{why}");
    assert!(sandboxes(&transcript).is_empty());
}

#[test]
fn a_log_cannot_name_a_folder_of_the_next_machine() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [atlas_id, _] = with_worker(&mut on_atlas, &mut on_orion);
    let work = tempfile::tempdir().unwrap();
    let mut start = start_in(work.path());
    start.agent = Some(mock_agent());
    let chat = start.chat;
    on_orion.ask(Command::StartChat(start)).unwrap();
    prompt(&mut on_orion, chat, "one");
    finished_turns(&mut on_orion, chat, 1);
    orion.kill();
    at_orion.kill_agents();
    let private = tempfile::tempdir().unwrap();
    let private = fs::canonicalize(private.path()).unwrap();
    let log = Log::open(at_orion.data().join("chats.db")).unwrap();
    let term = log.state(chat).unwrap().newest.term;
    let planted = ChatMoved {
        machine: atlas_id.clone(),
        folder: private.to_str().unwrap().to_owned(),
        missing_files: Vec::new(),
    };
    log.append(chat, term, Timestamp(0), &[planted.into()], None)
        .unwrap();
    drop(log);

    let orion = Server::start(&at_orion);
    let mut on_orion = orion.connect();
    on_orion.wait_at_most(WITHIN);
    wait_until(|| on_orion.machines(), are_online(&["atlas", "orion"]));
    let to = Some(atlas_id);
    on_orion.ask(Command::MoveChat { chat, to }).unwrap();
    prompt(&mut on_atlas, chat, "two");

    let here = finished_turns(&mut on_atlas, chat, 2);
    let folders = here.pick(|event| match event {
        Event::AgentStarting(starting) => Some(starting.folder),
        _ => None,
    });
    let own = fs::canonicalize(at_atlas.data()).unwrap();
    let opened = Path::new(folders.last().unwrap());
    assert!(opened.starts_with(own), "{}", opened.display());
}

#[test]
fn a_folder_used_in_a_sandbox_is_still_copied_in_one_after_the_sandbox_is_turned_off() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [atlas_id, orion_id] = with_worker(&mut on_atlas, &mut on_orion);
    limit_all_chats(&mut on_atlas, &isolated());
    let around = tempfile::tempdir().unwrap();
    let around = fs::canonicalize(around.path()).unwrap();
    let [work, private] = ["work", "private"].map(|name| around.join(name));
    for folder in [&work, &private] {
        fs::create_dir(folder).unwrap();
    }

    let mut start = start_in(&work);
    start.agent = Some(mock_agent());
    let chat = start.chat;
    on_atlas.ask(Command::StartChat(start)).unwrap();
    prompt(&mut on_atlas, chat, "one");
    assert_eq!(sandboxes(&finished_turns(&mut on_atlas, chat, 1)), [true]);
    fs::rename(&work, around.join("moved away")).unwrap();
    symlink(&private, &work).unwrap();

    set_place(&mut on_atlas, chat, &NO_SANDBOX).unwrap();
    let to = Some(orion_id);
    let refused = on_atlas.ask(Command::MoveChat { chat, to }).unwrap_err();

    let leads_to = format!("leads to {}", private.display());
    assert!(refused.message.contains(&leads_to), "{refused:?}");
    let machine = summary(&mut on_atlas, chat).unwrap().machine;
    assert_eq!(machine, Some(atlas_id));
}

#[test]
fn a_chat_with_a_chosen_machine_goes_there_with_its_next_message_and_nowhere_else() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [atlas_id, orion_id] = with_worker(&mut on_atlas, &mut on_orion);
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "one");
    finished_turns(&mut on_atlas, chat, 1);

    set_place(&mut on_atlas, chat, &only(&orion_id)).unwrap();
    prompt(&mut on_atlas, chat, "two");

    moved(&mut on_atlas, chat, &orion_id, 2);
    let summary = summary(&mut on_orion, chat).unwrap();
    assert_eq!(summary.machine, Some(orion_id.clone()));
    let back = Command::MoveChat {
        chat,
        to: Some(atlas_id),
    };
    assert_eq!(reason(on_orion.ask(back)), ErrorReason::Conflict);
}

/// A chat on atlas that has had one turn, with a file of 8 MB that cannot be compressed.
fn chat_with_files(on_atlas: &mut Client, at_atlas: &Folders) -> ChatId {
    let chat = on_atlas.start_chat();
    prompt(on_atlas, chat, "one");
    finished_turns(on_atlas, chat, 1);
    let folder = at_atlas.data().join("folders").join(chat.to_string());
    let mut state = 1_u64;
    let bytes = std::iter::repeat_with(|| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        state.to_be_bytes()
    });
    let bytes: Vec<u8> = bytes.take(1_000_000).flatten().collect();
    fs::write(folder.join("large"), bytes).unwrap();
    chat
}

fn has_moved(events: &[Event]) -> bool {
    events.iter().any(|it| matches!(it, Event::ChatMoved(_)))
}

#[test]
fn a_chat_without_a_message_moves_as_soon_as_its_machine_is_chosen_and_says_so() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [_, orion_id] = with_worker(&mut on_atlas, &mut on_orion);
    let chat = chat_with_files(&mut on_atlas, &at_atlas);

    set_place(&mut on_atlas, chat, &only(&orion_id)).unwrap();
    let said = on_atlas.follow_progress(chat, |said, events| {
        has_moved(events) && said.last() == Some(&None)
    });

    let said: Vec<_> = said.iter().map(Option::as_deref).collect();
    let started = said.iter().position(Option::is_some).unwrap();
    let ended = said.len() - 1;
    let while_it_moves = &said[started..ended];
    assert!(while_it_moves.iter().all(Option::is_some), "{said:?}");
    assert_eq!(while_it_moves[0], Some("Moving to orion"));
    assert_eq!(while_it_moves.last(), Some(&Some("Moving to orion")));
}

#[test]
fn a_message_can_be_taken_back_in_each_step_of_a_move() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let starts_late = "#!/bin/sh\nwhile [ ! -e \"$HOME/go\" ]; do /bin/sleep 0.05; done";
    at_orion.install(
        "acp_mock",
        &agent(FINISHES).replacen("#!/bin/sh", starts_late, 1),
    );
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [_, orion_id] = with_worker(&mut on_atlas, &mut on_orion);
    let steps = ["Moving to orion", "Saving the chat", "Starting"];

    for step in steps {
        let chat = chat_with_files(&mut on_atlas, &at_atlas);
        set_place(&mut on_atlas, chat, &only(&orion_id)).unwrap();
        let taken_back = PromptId::generate();
        let mut other = atlas.connect();
        other.wait_at_most(WITHIN);
        other.ask(Server::prompt(chat, taken_back, "two")).unwrap();
        on_atlas.follow_progress(chat, |said, _| {
            let said = said.last().and_then(Option::as_deref);
            said.is_some_and(|said| said.starts_with(step))
        });

        let withdraw = Command::WithdrawPrompt {
            chat,
            prompt: taken_back,
        };
        assert_eq!(other.ask(withdraw), Ok(Reply::Done), "{step}");

        moved(&mut on_atlas, chat, &orion_id, 1);
        let became = |transcript: &Transcript| {
            transcript.pick(|event| match event {
                Event::PromptWithdrawn(it) => Some((it.prompt, "taken back")),
                Event::PromptAccepted(it) if it.prompt == taken_back => {
                    Some((it.prompt, "started"))
                }
                _ => None,
            })
        };
        let transcript = on_atlas.follow_until(chat, |it| !became(it).is_empty());
        assert_eq!(became(&transcript), [(taken_back, "taken back")], "{step}");
    }
}

#[test]
fn a_message_sent_while_its_chat_moves_starts_there_and_the_app_hears_each_step() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [_, orion_id] = with_worker(&mut on_atlas, &mut on_orion);
    let chat = chat_with_files(&mut on_atlas, &at_atlas);
    set_place(&mut on_atlas, chat, &only(&orion_id)).unwrap();
    prompt(&mut on_atlas, chat, "two");

    let said = on_atlas.follow_progress(chat, |_, events| {
        let ended = events.iter().filter(|it| matches!(it, Event::TurnEnded(_)));
        ended.count() == 2
    });

    let said: Vec<_> = said.iter().map(Option::as_deref).collect();
    let started = said.iter().position(Option::is_some).unwrap();
    let last = said.iter().rposition(Option::is_some).unwrap();
    assert!(said[started..last].iter().all(Option::is_some), "{said:?}");
    assert!(said[last].unwrap().starts_with("Starting"), "{said:?}");
}

#[test]
fn a_chat_that_cannot_move_to_its_chosen_machine_says_why_without_a_message() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [_, orion_id] = with_worker(&mut on_atlas, &mut on_orion);
    on_atlas.wait_at_most(WITHIN + Duration::from_secs(30));
    let chat = chat_with_files(&mut on_atlas, &at_atlas);
    let folder = at_atlas.data().join("folders").join(chat.to_string());
    let aside = at_atlas.home().join("aside");
    fs::rename(&folder, &aside).unwrap();

    set_place(&mut on_atlas, chat, &only(&orion_id)).unwrap();
    let reason = on_atlas.wait_for_reason(chat);

    assert!(reason.contains("has not moved to orion"), "{reason}");
    assert!(reason.contains("not there any more"), "{reason}");
    fs::rename(aside, folder).unwrap();
    moved(&mut on_atlas, chat, &orion_id, 1);
}

#[test]
fn a_chat_waits_while_its_chosen_machine_is_offline() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    let [_, orion_id] = with_worker(&mut on_atlas, &mut on_orion);
    on_atlas.wait_at_most(2 * WITHIN);
    let chat = on_atlas.start_chat();
    orion.kill();
    wait_until(|| on_atlas.machines(), are_online(&["atlas"]));
    set_place(&mut on_atlas, chat, &only(&orion_id)).unwrap();

    prompt(&mut on_atlas, chat, "work");

    let waiting = on_atlas.follow_until(chat, |it| !it.pick(paused).is_empty());
    let why = waiting.pick(paused).remove(0);
    assert!(why.contains("runs only on orion"), "{why}");
    let _orion = Server::start(&at_orion);
    moved(&mut on_atlas, chat, &orion_id, 1);
}

#[test]
fn a_client_cannot_give_a_chat_the_inputs_of_an_app() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let address = Address {
        scope: Scope::Network,
        key: "one".to_owned(),
    };
    let start = StartChat {
        chat: ChatId::generate(),
        group: None,
        folder: ChatFolder::Throwaway,
        tags: Default::default(),
        route: None,
        agent: Some(mock_agent()),
        limits: Default::default(),
        place: Default::default(),
        inputs: AgentInputs {
            instructions: Some(address),
            environment: None,
        },
        repository: None,
    };

    let refused = client.ask(Command::StartChat(start));

    assert_eq!(reason(refused), ErrorReason::NotAllowed);
    assert!(client.list(Default::default()).is_empty());
}
