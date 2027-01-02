#![allow(clippy::unwrap_used)]

mod server;

use std::{collections::BTreeSet, fs};

use runtime_protocol::{
    command::{Command, ErrorReason, FollowFrom, HarnessState, Reply, StartChat},
    id::{ChatId, GroupId, Mark, Position, PromptId, Tag, Term},
    log::{AcpSide, ChatFolder, Event, SessionOrigin, Status, TurnOutcome},
    raw::RawJson,
};
use serde_json::json;

use crate::server::{
    Client, Folders, Server, Transcript, mock_agent, network::a_missing_folder_pauses_its_chat,
};

const SLOW_TEXT: &str = "one two three four five six seven eight nine ten";

fn slow_turn() -> serde_json::Value {
    json!([{ "say": { "text": SLOW_TEXT, "pause_ms": 100 } }])
}

fn send(client: &mut Client, chat: ChatId, text: &str) -> PromptId {
    let prompt = PromptId::generate();
    client.ask(Server::prompt(chat, prompt, text)).unwrap();
    prompt
}

fn accepted(transcript: &Transcript) -> Vec<PromptId> {
    transcript.pick(|event| match event {
        Event::PromptAccepted(accepted) => Some(accepted.prompt),
        _ => None,
    })
}

fn outcomes(transcript: &Transcript) -> Vec<TurnOutcome> {
    transcript.pick(|event| match event {
        Event::TurnEnded(ended) => Some(ended.outcome),
        _ => None,
    })
}

fn origins(transcript: &Transcript) -> Vec<SessionOrigin> {
    transcript.pick(|event| match event {
        Event::SessionReady(ready) => Some(ready.origin),
        _ => None,
    })
}

/// Every option a person changed, with its new value.
fn options_set(transcript: &Transcript) -> Vec<(String, String)> {
    transcript.pick(|event| {
        let Event::AcpMessage(message) = event else {
            return None;
        };
        let message: serde_json::Value = message.message.read().unwrap();
        let params = &message["params"];
        let text = |name: &str| params[name].as_str().map(str::to_owned);
        (message["method"] == "session/set_config_option")
            .then(|| Some((text("configId")?, text("value")?)))?
    })
}

/// The entry that holds the agent's first request of this kind.
fn request(transcript: &Transcript, method: &str) -> Option<Mark> {
    let is_request = |event: &Event| match event {
        Event::AcpMessage(message) if message.from == AcpSide::Agent => {
            let message: serde_json::Value = message.message.read().unwrap();
            message["method"] == method
        }
        _ => false,
    };
    let index = transcript.events().iter().position(is_request)?;
    Some(transcript.mark(index + 1))
}

fn respond(chat: ChatId, request: Mark, result: &serde_json::Value) -> Command {
    Command::AnswerAgent {
        chat,
        request,
        result: RawJson::of(result).unwrap(),
    }
}

#[test]
fn a_prompt_runs_and_its_turn_ends() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();

    let prompt = send(&mut client, chat, "hello");
    let transcript = client.follow_until(chat, |seen| !outcomes(seen).is_empty());

    assert_eq!(accepted(&transcript), [prompt]);
    assert_eq!(outcomes(&transcript), [TurnOutcome::Finished]);
    assert_eq!(transcript.spoken(), "Echo: hello");
    assert_eq!(client.wait_for_status(chat, Status::Idle), Status::Idle);
}

#[test]
fn a_turn_goes_on_while_the_server_is_killed_and_started_again() {
    let folders = Folders::with_script(json!({ "turns": [slow_turn()] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let prompt = send(&mut client, chat, "count");
    client.follow_until(chat, |seen| seen.spoken().contains("two"));

    server.kill();
    let server = Server::start(&folders);
    let transcript = server
        .connect()
        .follow_until(chat, |seen| !outcomes(seen).is_empty());

    assert_eq!(transcript.spoken(), SLOW_TEXT);
    assert_eq!(accepted(&transcript), [prompt]);
    assert_eq!(outcomes(&transcript), [TurnOutcome::Finished]);
    assert_eq!(origins(&transcript), [SessionOrigin::New]);
}

#[test]
fn a_turn_goes_on_after_a_clean_stop() {
    let folders = Folders::with_script(json!({ "turns": [slow_turn()] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    send(&mut client, chat, "count");
    client.follow_until(chat, |seen| seen.spoken().contains("two"));

    assert!(server.stop().success());
    let server = Server::start(&folders);
    let transcript = server
        .connect()
        .follow_until(chat, |seen| !outcomes(seen).is_empty());

    assert_eq!(transcript.spoken(), SLOW_TEXT);
    assert_eq!(origins(&transcript), [SessionOrigin::New]);
}

#[test]
fn a_turn_is_continued_when_the_whole_machine_restarted() {
    let folders = Folders::with_script(json!({ "turns": [[{ "hang": {} }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let prompt = send(&mut client, chat, "work");
    client.follow_until(chat, |seen| !accepted(seen).is_empty());

    server.kill();
    folders.kill_agents();
    let server = Server::start(&folders);
    let transcript = server
        .connect()
        .follow_until(chat, |seen| !outcomes(seen).is_empty());

    assert_eq!(accepted(&transcript), [prompt, prompt]);
    assert_eq!(
        origins(&transcript),
        [SessionOrigin::New, SessionOrigin::Resumed]
    );
    assert_eq!(outcomes(&transcript), [TurnOutcome::Finished]);
}

#[test]
fn a_turn_is_continued_when_only_the_agent_and_its_keeper_are_killed() {
    let folders = Folders::with_script(json!({ "turns": [[{ "hang": {} }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let prompt = send(&mut client, chat, "work");
    client.follow_until(chat, |seen| !accepted(seen).is_empty());

    folders.kill_agents();
    let transcript = client.follow_until(chat, |seen| !outcomes(seen).is_empty());

    assert_eq!(accepted(&transcript), [prompt, prompt]);
    assert_eq!(outcomes(&transcript), [TurnOutcome::Finished]);
}

#[test]
fn an_agent_that_cannot_start_shows_as_failed() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    fs::write(folders.data().join("folders"), "in the way").unwrap();

    send(&mut client, chat, "hello");

    assert_eq!(client.wait_for_status(chat, Status::Failed), Status::Failed);
}

#[test]
fn a_chat_says_that_its_folder_is_gone_and_goes_on_once_it_is_back() {
    a_missing_folder_pauses_its_chat(&Folders::new(), |_| {});
}

#[test]
fn a_crashed_agent_fails_its_turn_and_the_next_prompt_resumes_the_session() {
    let folders = Folders::with_script(json!({ "turns": [[{ "crash": { "code": 3 } }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    send(&mut client, chat, "break");
    client.follow_until(chat, |seen| {
        !seen
            .pick(|event| matches!(event, Event::AgentExited(_)).then_some(()))
            .is_empty()
    });
    assert_eq!(client.wait_for_status(chat, Status::Failed), Status::Failed);

    send(&mut client, chat, "again");
    let transcript = client.follow_until(chat, |seen| outcomes(seen).len() == 2);

    assert!(matches!(
        outcomes(&transcript)[..],
        [TurnOutcome::Failed { .. }, TurnOutcome::Finished]
    ));
    assert_eq!(
        origins(&transcript),
        [SessionOrigin::New, SessionOrigin::Resumed]
    );
}

#[test]
fn a_session_the_agent_forgot_is_replaced_by_one_with_a_summary() {
    let folders = Folders::with_script(json!({
        "turns": [[{ "crash": { "code": 3 } }]],
        "forgets_sessions": true,
    }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    send(&mut client, chat, "break");
    client.follow_until(chat, |seen| !outcomes(seen).is_empty());

    send(&mut client, chat, "again");
    let transcript = client.follow_until(chat, |seen| accepted(seen).len() == 2);

    assert_eq!(
        origins(&transcript),
        [SessionOrigin::New, SessionOrigin::Summarised]
    );
    let sent = transcript.pick(|event| match event {
        Event::AcpMessage(message) if message.from == AcpSide::Client => {
            Some(message.message.as_str().to_owned())
        }
        _ => None,
    });
    let last_prompt = sent.last().unwrap();
    assert!(last_prompt.contains("break") && last_prompt.contains("again"));
}

#[test]
fn a_message_that_is_too_large_is_refused_and_the_next_one_is_taken() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let id = PromptId::generate();

    let too_large = Server::prompt(chat, id, &"a".repeat(16 * 1024 * 1024));
    let refused = client.ask(too_large).unwrap_err();

    assert_eq!(refused.reason, ErrorReason::InvalidRequest);
    assert!(refused.message.contains("16 MiB"), "{refused:?}");
    client.ask(Server::prompt(chat, id, "smaller")).unwrap();
    let transcript = client.follow_until(chat, |seen| !outcomes(seen).is_empty());
    assert_eq!(accepted(&transcript), [id]);
}

#[test]
fn stopping_ends_only_the_current_turn() {
    let folders = Folders::with_script(json!({ "turns": [[{ "hang": {} }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let first = send(&mut client, chat, "wait");
    let second = send(&mut client, chat, "next");
    client.follow_until(chat, |seen| !accepted(seen).is_empty());

    let stop = Command::StopTurn {
        chat,
        prompt: first,
    };
    client.ask(stop).unwrap();
    let transcript = client.follow_until(chat, |seen| outcomes(seen).len() == 2);

    assert_eq!(accepted(&transcript), [first, second]);
    assert_eq!(
        outcomes(&transcript),
        [TurnOutcome::Stopped, TurnOutcome::Finished]
    );
    assert_eq!(transcript.spoken(), "Echo: next");
}

#[test]
fn a_confirmed_stop_holds_when_the_server_is_killed_right_after() {
    let folders = Folders::with_script(json!({ "turns": [[{ "hang": {} }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let prompt = send(&mut client, chat, "wait");
    client.follow_until(chat, |seen| !accepted(seen).is_empty());

    client.ask(Command::StopTurn { chat, prompt }).unwrap();
    server.kill();
    let server = Server::start(&folders);
    let transcript = server
        .connect()
        .follow_until(chat, |seen| !outcomes(seen).is_empty());

    assert_eq!(outcomes(&transcript), [TurnOutcome::Stopped]);
}

#[test]
fn a_repeated_stop_leaves_the_next_turn_running() {
    let turns = json!([[{ "hang": {} }], slow_turn()]);
    let folders = Folders::with_script(json!({ "turns": turns }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let first = send(&mut client, chat, "wait");
    send(&mut client, chat, "count");
    client.follow_until(chat, |seen| !accepted(seen).is_empty());
    let stop = Command::StopTurn {
        chat,
        prompt: first,
    };

    client.ask(stop.clone()).unwrap();
    client.follow_until(chat, |seen| !seen.spoken().is_empty());
    client.ask(stop).unwrap();
    let transcript = client.follow_until(chat, |seen| outcomes(seen).len() == 2);

    assert_eq!(
        outcomes(&transcript),
        [TurnOutcome::Stopped, TurnOutcome::Finished]
    );
    assert_eq!(transcript.spoken(), SLOW_TEXT);
}

#[test]
fn a_question_waits_for_a_person_and_their_answer_reaches_the_agent() {
    let turns = json!([[{ "question": { "message": "Which branch?" } }]]);
    let folders = Folders::with_script(json!({ "turns": turns }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    send(&mut client, chat, "ask me");
    client.wait_for_status(chat, Status::Waiting);
    server.kill();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_for_status(chat, Status::Waiting);
    let asking = client.follow_until(chat, |seen| request(seen, "elicitation/create").is_some());
    let asked = request(&asking, "elicitation/create").unwrap();
    let answer = json!({ "action": "accept", "content": { "answer": "main" } });
    for _ in 0..2 {
        client.ask(respond(chat, asked, &answer)).unwrap();
    }

    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let transcript = client.follow_until(chat, |seen| !outcomes(seen).is_empty());
    assert_eq!(transcript.spoken(), "Answered: main");
    let answers = transcript.pick(|event| match event {
        Event::AcpMessage(message) if message.from == AcpSide::Client => {
            let message: serde_json::Value = message.message.read().unwrap();
            message.get("result").cloned()
        }
        _ => None,
    });
    assert_eq!(answers, [answer]);
}

#[test]
fn an_answer_counts_only_for_a_request_that_still_waits() {
    let turns = json!([[{ "ask": { "title": "Delete it?" } }]]);
    let folders = Folders::with_script(json!({ "turns": turns }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    send(&mut client, chat, "ask me");
    let before = client.follow_until(chat, |seen| !outcomes(seen).is_empty());
    let asked = request(&before, "session/request_permission").unwrap();

    let rejection = json!({ "outcome": { "outcome": "selected", "optionId": "reject" } });
    let reject = |request| respond(chat, request, &rejection);

    let replaced = Mark {
        term: Term(asked.term.0 + 1),
        ..asked
    };
    let refused = client.ask(reject(replaced)).unwrap_err();
    assert_eq!(refused.reason, ErrorReason::Conflict);
    let refused = client.ask(reject(before.mark(1))).unwrap_err();
    assert_eq!(refused.reason, ErrorReason::InvalidRequest);
    assert_eq!(client.ask(reject(asked)), Ok(Reply::Done));

    let after = client.follow_until(chat, |seen| !outcomes(seen).is_empty());
    assert_eq!(after.events(), before.events());
    assert_eq!(after.spoken(), "Chosen: allow");
}

#[test]
fn a_permission_the_agent_asked_for_while_the_server_was_gone_is_given() {
    let turns = json!([[
        { "say": { "text": SLOW_TEXT, "pause_ms": 100 } },
        { "ask": { "title": "Delete it?" } },
    ]]);
    let folders = Folders::with_script(json!({ "turns": turns }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    send(&mut client, chat, "ask me");
    client.follow_until(chat, |seen| !accepted(seen).is_empty());

    server.kill();
    folders.wait_until_agent_wrote(chat, "session/request_permission");
    let server = Server::start(&folders);

    let mut client = server.connect();
    let transcript = client.follow_until(chat, |seen| !outcomes(seen).is_empty());
    assert!(transcript.spoken().ends_with("Chosen: allow"));
}

#[test]
fn stopping_an_idle_chat_changes_nothing() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();

    let stop = Command::StopTurn {
        chat,
        prompt: PromptId::generate(),
    };
    assert_eq!(client.ask(stop), Ok(Reply::Done));

    let transcript = client.follow_until(chat, |seen| !seen.events().is_empty());
    assert_eq!(transcript.events().len(), 1);
}

#[test]
fn a_repeated_command_happens_once() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let start = StartChat {
        chat: ChatId::generate(),
        group: None,
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        agent: Some(mock_agent()),
        repository: None,
    };
    let chat = start.chat;
    let prompt = PromptId::generate();
    for _ in 0..2 {
        client.ask(Command::StartChat(start.clone())).unwrap();
        client.ask(Server::prompt(chat, prompt, "once")).unwrap();
    }

    client.follow_until(chat, |seen| !outcomes(seen).is_empty());
    client.ask(Server::prompt(chat, prompt, "once")).unwrap();
    send(&mut client, chat, "last");
    let transcript = client.follow_until(chat, |seen| outcomes(seen).len() == 2);

    assert_eq!(transcript.spoken(), "Echo: onceEcho: last");
}

#[test]
fn starting_a_chat_again_is_safe_after_its_folder_is_gone() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let folder = folders.data().join("work");
    fs::create_dir(&folder).unwrap();
    let start = |chat| {
        Command::StartChat(StartChat {
            chat,
            group: None,
            folder: ChatFolder::Chosen(folder.to_str().unwrap().to_owned()),
            tags: BTreeSet::new(),
            route: None,
            limits: Default::default(),
            place: Default::default(),
            inputs: Default::default(),
            agent: Some(mock_agent()),
            repository: None,
        })
    };
    let chat = ChatId::generate();
    client.ask(start(chat)).unwrap();
    fs::remove_dir(&folder).unwrap();

    assert_eq!(client.ask(start(chat)), Ok(Reply::Done));
    let refused = client.ask(start(ChatId::generate())).unwrap_err();
    assert_eq!(refused.reason, ErrorReason::InvalidRequest);
}

#[test]
fn an_option_reaches_the_agent_while_it_runs() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let set = Command::SetOption {
        chat,
        option: "model".to_owned(),
        value: RawJson::of(&"fast").unwrap(),
    };
    let refused = client.ask(set.clone()).unwrap_err();
    assert_eq!(refused.reason, ErrorReason::Unavailable);

    send(&mut client, chat, "hello");
    client.follow_until(chat, |seen| !outcomes(seen).is_empty());
    assert_eq!(client.ask(set), Ok(Reply::Done));

    let transcript = client.follow_until(chat, |seen| !options_set(seen).is_empty());
    assert_eq!(
        options_set(&transcript),
        [("model".to_owned(), "fast".to_owned())]
    );
}

#[test]
fn a_machine_in_no_network_lists_no_machines() {
    let folders = Folders::new();
    let server = Server::start(&folders);

    let reply = server.connect().ask(Command::ListMachines);

    assert_eq!(reply, Ok(Reply::Machines(Vec::new())));
}

#[test]
fn harnesses_are_listed_with_what_is_missing() {
    let folders = Folders::new();
    folders.install("vibe-acp", "#!/bin/sh\nexit 1\n");
    let server = Server::start(&folders);

    let reply = server.connect().ask(Command::ListHarnesses).unwrap();

    let Reply::Harnesses(harnesses) = reply else {
        panic!("expected harnesses, got {reply:?}");
    };
    let states = harnesses.iter().map(|harness| {
        let is_installed = !matches!(harness.state, HarnessState::NotInstalled { .. });
        (harness.harness.as_str(), harness.sandboxed, is_installed)
    });
    assert!(states.eq([
        ("claude", false, false),
        ("codex", false, false),
        ("opencode", false, false),
        ("vibe", false, true),
        ("vibe", true, true),
    ]));
}

#[test]
fn a_harness_that_no_sandbox_can_run_says_what_is_missing() {
    let folders = Folders::new().without_sandbox();
    folders.install("vibe-acp", "#!/bin/sh\nexit 1\n");
    let server = Server::start(&folders);

    let reply = server.connect().ask(Command::ListHarnesses).unwrap();

    let Reply::Harnesses(harnesses) = reply else {
        panic!("expected harnesses, got {reply:?}");
    };
    let vibe = harnesses.iter().filter(|it| it.harness.as_str() == "vibe");
    let states: Vec<_> = vibe.map(|it| (it.sandboxed, &it.state)).collect();
    let [
        (false, HarnessState::Ready),
        (true, HarnessState::NotInstalled { help }),
    ] = states[..]
    else {
        panic!("{states:?}");
    };
    assert!(help.contains("runtime_sandbox is missing"), "{help}");
}

#[test]
fn a_withdrawn_prompt_never_reaches_the_agent() {
    let folders = Folders::with_script(json!({ "turns": [[{ "hang": {} }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let first = send(&mut client, chat, "wait");
    client.follow_until(chat, |seen| !accepted(seen).is_empty());
    let withdrawn = send(&mut client, chat, "never mind");
    let last = send(&mut client, chat, "last");

    client
        .ask(Command::WithdrawPrompt {
            chat,
            prompt: withdrawn,
        })
        .unwrap();
    let stop = Command::StopTurn {
        chat,
        prompt: first,
    };
    client.ask(stop).unwrap();
    let transcript = client.follow_until(chat, |seen| outcomes(seen).len() == 2);

    assert_eq!(accepted(&transcript), [first, last]);
    let refused = client
        .ask(Command::WithdrawPrompt {
            chat,
            prompt: first,
        })
        .unwrap_err();
    assert_eq!(refused.reason, ErrorReason::Conflict);
}

#[test]
fn deleting_a_chat_stops_its_agent_and_removes_its_folder() {
    let folders = Folders::with_script(json!({ "turns": [[{ "hang": {} }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    send(&mut client, chat, "wait");
    client.follow_until(chat, |seen| !accepted(seen).is_empty());
    let folder = folders.data().join("folders").join(chat.to_string());
    assert!(folder.is_dir());
    let mut other = server.connect();
    other.follow(chat, FollowFrom::Start).unwrap();

    client.ask(Command::DeleteChat { chat }).unwrap();

    other.wait_for_deletion(chat);
    assert!(!folder.exists());
    folders.wait_until_agents_are_gone();
    assert_eq!(client.ask(Command::DeleteChat { chat }), Ok(Reply::Done));
    let gone = client
        .ask(Server::prompt(chat, PromptId::generate(), "hello"))
        .unwrap_err();
    assert_eq!(gone.reason, ErrorReason::ChatNotFound);
}

#[test]
fn chats_are_listed_by_their_tags() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (plain, tagged) = (client.start_chat(), client.start_chat());
    let tags = BTreeSet::from([Tag::new("workspace")]);
    client
        .ask(Command::SetTags {
            chat: tagged,
            tags: tags.clone(),
        })
        .unwrap();

    assert_eq!(client.list(tags), [tagged]);
    assert_eq!(client.list(BTreeSet::new()), [tagged, plain]);
}

#[test]
fn following_can_begin_anywhere_and_ends_when_asked() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    send(&mut client, chat, "hello");
    let all = client.follow_until(chat, |seen| !outcomes(seen).is_empty());
    client.ask(Command::Unfollow { chat }).unwrap();

    client.follow(chat, FollowFrom::After(all.mark(2))).unwrap();
    assert_eq!(client.next_entries(chat)[0].position, Position(3));
    client.ask(Command::Unfollow { chat }).unwrap();
    client.follow(chat, FollowFrom::Newest(1)).unwrap();
    let newest = client.next_entries(chat);

    assert_eq!(newest.len(), 1);
    assert!(newest[0].position.0 >= all.events().len() as u64);
}

#[test]
fn a_chat_opens_with_its_newest_part_and_is_read_back_to_its_start() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    for turn in 1..=3 {
        send(&mut client, chat, "hello");
        client.follow_until(chat, |seen| outcomes(seen).len() == turn);
    }

    let all = client.follow_until(chat, |seen| outcomes(seen).len() == 3);
    client.ask(Command::Unfollow { chat }).unwrap();

    let reply = client.follow(chat, FollowFrom::Newest(5)).unwrap();
    let Reply::Following {
        newest,
        context: Some(context),
        ..
    } = reply
    else {
        panic!("expected a context, got {reply:?}");
    };
    let mut read = client.next_entries(chat);

    assert_eq!(read.len(), 5);
    assert_eq!(read.last().map(|entry| entry.mark()), newest);
    assert!(context.has_earlier);
    assert_eq!(context.entries[0], all.entries()[0]);
    loop {
        let earlier = client.ask(Command::ReadEarlier {
            chat,
            before: read[0].mark(),
            count: 7,
            back_to: None,
        });
        let Ok(Reply::Earlier(earlier)) = earlier else {
            panic!("expected earlier entries, got {earlier:?}");
        };
        read.splice(..0, earlier.entries);
        if !earlier.context.has_earlier {
            break;
        }
    }

    assert_eq!(read[..all.entries().len()], *all.entries());
}

#[test]
fn a_chat_in_a_group_is_refused_because_there_are_none() {
    let folders = Folders::new();
    let server = Server::start(&folders);

    let refused = server
        .connect()
        .ask(Command::StartChat(StartChat {
            chat: ChatId::generate(),
            group: Some(GroupId::generate()),
            folder: ChatFolder::Throwaway,
            tags: BTreeSet::new(),
            route: None,
            limits: Default::default(),
            place: Default::default(),
            inputs: Default::default(),
            agent: Some(mock_agent()),
            repository: None,
        }))
        .unwrap_err();

    assert!(refused.message.contains("no groups"), "{}", refused.message);
}

#[test]
fn a_followed_list_reports_chats_that_appear_change_and_go() {
    let folders = Folders::with_script(json!({ "turns": [[{ "hang": {} }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let tags = BTreeSet::from([Tag::new("workspace")]);
    let mut watcher = server.connect();
    assert_eq!(
        watcher.ask(Command::FollowChats { tags: tags.clone() }),
        Ok(Reply::Chats(Vec::new()))
    );

    let chat = client.start_chat();
    client.ask(Command::SetTags { chat, tags }).unwrap();
    let appeared = watcher.next_change();
    assert_eq!(appeared.chat, chat);
    assert_eq!(appeared.agent, Some(mock_agent().harness));
    let prompt = send(&mut client, chat, "hello");
    while watcher.next_change().status != Status::Working {}
    client.ask(Command::StopTurn { chat, prompt }).unwrap();
    let last = watcher.next_change();

    assert_eq!(last.status, Status::Idle);
    assert_eq!(last.title.as_deref(), Some("hello"));
    assert_eq!(last.agent, Some(mock_agent().harness));
    client.ask(Command::DeleteChat { chat }).unwrap();
    watcher.wait_for_deletion(chat);
}

#[test]
fn an_archived_chat_keeps_its_turn_and_comes_back_with_the_next_message() {
    let folders = Folders::with_script(json!({ "turns": [[{ "hang": {} }]] }));
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();
    let mut watcher = server.connect();
    watcher
        .ask(Command::FollowChats {
            tags: BTreeSet::new(),
        })
        .unwrap();
    send(&mut client, chat, "hello");
    while watcher.next_change().status != Status::Working {}

    let archived = true;
    client.ask(Command::SetArchived { chat, archived }).unwrap();
    let put_away = watcher.next_change();
    assert!(put_away.archived);
    assert_eq!(put_away.status, Status::Working);
    assert_eq!(client.list(BTreeSet::new()), [chat]);

    send(&mut client, chat, "one more thing");
    assert!(!watcher.next_change().archived);

    client.ask(Command::SetArchived { chat, archived }).unwrap();
    client.ask(Command::DeleteChat { chat }).unwrap();
    watcher.wait_for_deletion(chat);
}

#[test]
fn a_prompt_can_be_withdrawn_or_stopped_at_any_moment() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();

    for _ in 0..10 {
        let prompt = send(&mut client, chat, "changed my mind");
        let _ = client.ask(Command::WithdrawPrompt { chat, prompt });
        let prompt = send(&mut client, chat, "stop this");
        let _ = client.ask(Command::WithdrawPrompt { chat, prompt });
        client.ask(Command::StopTurn { chat, prompt }).unwrap();
    }

    let last = send(&mut client, chat, "last");
    let transcript = client.follow_until(chat, |seen| {
        let events = seen.events();
        let is_accepted =
            |event: &Event| matches!(event, Event::PromptAccepted(it) if it.prompt == last);
        let mut from_last = events.iter().skip_while(|event| !is_accepted(event));
        from_last.any(|event| matches!(event, Event::TurnEnded(_)))
    });
    let ending: Vec<Event> = transcript.events().into_iter().rev().take(20).collect();
    assert!(
        transcript.spoken().ends_with("Echo: last"),
        "newest first: {ending:#?}"
    );
}
