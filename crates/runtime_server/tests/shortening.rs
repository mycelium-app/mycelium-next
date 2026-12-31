#![allow(clippy::unwrap_used)]

mod server;

use std::fs;

use runtime_protocol::{
    command::Reply,
    harness::{Compaction, HarnessSettings, MainSettings},
    id::{ChatId, PromptId},
    log::{AcpSide, Event, MoveReason, SessionOrigin, TurnOutcome},
    settings::SettingId,
};

use crate::server::{
    Client, Folders, Server, Transcript,
    agent::{FINISHES, agent},
    network::{WITHIN, change, create_network, finished_turns, prompt, wait_until},
};

const WAITS: &str = r#": > "$HOME/asked"
      while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done
      "#;

/// An agent whose context is 90 per cent full after every turn. `SUMS_UP` is what it does
/// when it is asked for a summary.
fn long_chat_agent(sums_up: &str) -> String {
    agent(&format!(
        r#"case $line in *'takes over this chat'*)
      {sums_up}
      continue ;;
      esac
      answer '"messageId":"m1"'
      state '"running"'
      update '"sessionUpdate":"usage_update","used":90000,"size":100000'
      say "done"
      state '"idle","stopReason":"end_turn"'"#
    ))
}

fn counts_sheep() -> String {
    FINISHES.replace("done", "We counted sheep.")
}

fn fails_with(message: &str) -> String {
    format!(
        r#"answer '"messageId":"m1"'
      state '"running"'
      state '"idle","stopReason":"error","error":{{"code":-32603,"message":"{message}"}}'"#
    )
}

/// How each session of the chat began, and why its agent was started.
fn sessions(transcript: &Transcript) -> Vec<(SessionOrigin, Option<MoveReason>)> {
    let mut why = None;
    let mut sessions = Vec::new();
    for event in transcript.events() {
        match event {
            Event::AgentStarting(starting) => why = starting.moved,
            Event::SessionReady(ready) => sessions.push((ready.origin, why)),
            _ => {}
        }
    }

    sessions
}

const SHORTENED_ONCE: [(SessionOrigin, Option<MoveReason>); 2] = [
    (SessionOrigin::New, None),
    (SessionOrigin::Summarised, Some(MoveReason::Compaction)),
];

fn summaries(transcript: &Transcript) -> Vec<String> {
    transcript.pick(|event| match event {
        Event::SummaryWritten(written) => {
            assert_eq!(written.reason, Some(MoveReason::Compaction));
            Some(written.text)
        }
        _ => None,
    })
}

fn failures(transcript: &Transcript) -> Vec<String> {
    transcript.pick(|event| match event {
        Event::ChatNotShortened(failure) => Some(failure.detail),
        _ => None,
    })
}

fn accepted(transcript: &Transcript) -> Vec<PromptId> {
    transcript.pick(|event| match event {
        Event::PromptAccepted(prompt) => Some(prompt.prompt),
        _ => None,
    })
}

fn prompts_sent(transcript: &Transcript) -> Vec<String> {
    transcript.pick(|event| match event {
        Event::AcpMessage(it) if it.from == AcpSide::Client => {
            let message = it.message.as_str();
            message
                .contains("session/prompt")
                .then(|| message.to_owned())
        }
        _ => None,
    })
}

fn send(client: &mut Client, chat: ChatId, text: &str) -> PromptId {
    let id = PromptId::generate();
    assert_eq!(client.ask(Server::prompt(chat, id, text)), Ok(Reply::Done));
    id
}

#[test]
fn a_long_chat_goes_on_from_a_summary_in_a_new_session() {
    let folders = Folders::new();
    folders.install("acp_mock", &long_chat_agent(&counts_sheep()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();

    send(&mut client, chat, "count");
    let shortened = client.follow_until(chat, |it| !summaries(it).is_empty());
    let is_end = |event: &Event| matches!(event, Event::TurnEnded(_));
    assert!(shortened.events().iter().any(is_end));
    for (turns, text) in [(2, "go on"), (3, "and on")] {
        prompt(&mut client, chat, text);
        finished_turns(&mut client, chat, turns);
    }

    let transcript = finished_turns(&mut client, chat, 3);
    assert_eq!(sessions(&transcript), SHORTENED_ONCE);
    let sent = prompts_sent(&transcript);
    assert_eq!(sent.len(), 3);
    assert_eq!(summaries(&transcript), ["We counted sheep."]);
    assert!(sent[1].contains("This chat continues from an earlier session"));
    assert!(sent[1].contains("We counted sheep.") && sent[1].contains("go on"));
    assert!(!sent[2].contains("We counted sheep."));
    assert_eq!(transcript.spoken(), "donedonedone");
}

#[test]
fn a_prompt_sent_while_a_chat_is_shortened_runs_once_afterwards() {
    let folders = Folders::new();
    let sums_up = format!("{WAITS}{}", counts_sheep());
    folders.install("acp_mock", &long_chat_agent(&sums_up));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    let first = send(&mut client, chat, "count");
    let asked = folders.home().join("asked");
    wait_until(|| asked.exists(), |exists| *exists);

    let second = send(&mut client, chat, "go on");
    let is_said = |said: &[Option<String>]| said.last().is_some_and(Option::is_some);
    let said = client.follow_progress(chat, |said, _| is_said(said));
    fs::write(folders.home().join("go"), "").unwrap();
    let transcript = finished_turns(&mut client, chat, 2);

    assert_eq!(said.last().unwrap().as_deref(), Some("Shortening the chat"));
    assert_eq!(accepted(&transcript), [first, second]);
    assert_eq!(sessions(&transcript), SHORTENED_ONCE);
    assert!(prompts_sent(&transcript)[1].contains("We counted sheep."));
}

#[test]
fn a_chat_is_shortened_once_if_the_server_restarts_meanwhile() {
    let folders = Folders::new();
    let sums_up = format!("{WAITS}{}", counts_sheep());
    folders.install("acp_mock", &long_chat_agent(&sums_up));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    let first = send(&mut client, chat, "count");
    let asked = folders.home().join("asked");
    wait_until(|| asked.exists(), |exists| *exists);

    server.kill();
    fs::write(folders.home().join("go"), "").unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    client.follow_until(chat, |it| !summaries(it).is_empty());
    let second = send(&mut client, chat, "go on");
    let transcript = finished_turns(&mut client, chat, 2);

    assert_eq!(accepted(&transcript), [first, second]);
    assert_eq!(summaries(&transcript).len(), 1);
    assert_eq!(sessions(&transcript), SHORTENED_ONCE);
}

#[test]
fn a_chat_that_cannot_be_summed_up_goes_on_as_before_and_says_why() {
    let folders = Folders::new();
    folders.install("acp_mock", &long_chat_agent(&fails_with("Overloaded")));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();

    send(&mut client, chat, "count");
    client.follow_until(chat, |it| !failures(it).is_empty());
    send(&mut client, chat, "go on");
    let transcript = finished_turns(&mut client, chat, 2);

    let [why] = &failures(&transcript)[..] else {
        panic!("one failure: {:?}", transcript.events());
    };
    assert!(why.contains("Overloaded"), "{why}");
    assert_eq!(sessions(&transcript), [(SessionOrigin::New, None)]);
    assert_eq!(summaries(&transcript), Vec::<String>::new());
}

#[test]
fn a_chat_that_is_too_long_to_be_summed_up_goes_on_from_its_log() {
    let folders = Folders::new();
    let is_full = fails_with("Prompt is too long");
    folders.install("acp_mock", &long_chat_agent(&is_full));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();

    send(&mut client, chat, "count the herons");
    client.follow_until(chat, |it| !summaries(it).is_empty());
    send(&mut client, chat, "go on");
    let transcript = finished_turns(&mut client, chat, 2);

    assert_eq!(sessions(&transcript), SHORTENED_ONCE);
    assert_eq!(failures(&transcript), Vec::<String>::new());
    assert!(prompts_sent(&transcript)[1].contains("count the herons"));
}

#[test]
fn a_chat_is_left_alone_if_a_person_chose_that() {
    let folders = Folders::new();
    folders.install("acp_mock", &long_chat_agent(&counts_sheep()));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let settings = HarnessSettings {
        main: MainSettings {
            compaction: Some(Compaction::Off),
            ..MainSettings::default()
        },
        ..HarnessSettings::default()
    };
    change(&mut client, SettingId::Harness(None), &settings).unwrap();
    let chat = client.start_chat();

    for (turns, text) in [(1, "count"), (2, "go on")] {
        prompt(&mut client, chat, text);
        finished_turns(&mut client, chat, turns);
    }

    let transcript = finished_turns(&mut client, chat, 2);
    assert_eq!(sessions(&transcript), [(SessionOrigin::New, None)]);
    assert_eq!(summaries(&transcript), Vec::<String>::new());
}

/// An agent whose context is nearly full after its first step, and that works on until it
/// is stopped. Given what was said before, it finishes.
fn agent_with_a_long_turn(sums_up: &str, before_it_stops: &str) -> String {
    let nearly_full = r#"answer '"messageId":"m1"'
      state '"running"'
      update '"sessionUpdate":"usage_update","used":96000,"size":100000'
      update '"sessionUpdate":"tool_call_update","toolCallId":"t1","title":"Look","status":"completed"'"#;
    let cancelled = format!(
        r#" ;;
    *'"session/cancel"'*)
      {before_it_stops}
      state '"idle","stopReason":"cancelled"'"#
    );
    agent(&format!(
        "case $line in
        *'takes over this chat'*)
          {sums_up}
          continue ;;
        *'This chat continues from'*)
          {FINISHES}
          continue ;;
      esac
      {nearly_full}{cancelled}"
    ))
}

#[test]
fn a_turn_that_fills_the_context_goes_on_in_a_new_session() {
    for (sums_up, passed_on) in [
        (counts_sheep(), "We counted sheep."),
        (fails_with("Overloaded"), "count the herons"),
        ("exit 1".to_owned(), "count the herons"),
    ] {
        let folders = Folders::new();
        folders.install("acp_mock", &agent_with_a_long_turn(&sums_up, ""));
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        let chat = client.start_chat();

        let first = send(&mut client, chat, "count the herons");
        let transcript = finished_turns(&mut client, chat, 1);

        assert_eq!(accepted(&transcript), [first, first]);
        assert_eq!(sessions(&transcript), SHORTENED_ONCE);
        assert_eq!(summaries(&transcript).len(), 1);
        assert_eq!(failures(&transcript), Vec::<String>::new());
        assert!(prompts_sent(&transcript)[1].contains(passed_on));
        assert_eq!(transcript.spoken(), "done");
        let outcomes = transcript.pick(|event| match event {
            Event::TurnEnded(ended) => Some(ended.outcome),
            _ => None,
        });
        assert_eq!(outcomes, [TurnOutcome::Finished]);
    }
}

#[test]
fn a_turn_goes_on_if_the_server_restarts_while_it_is_cut_short() {
    let folders = Folders::new();
    folders.install("acp_mock", &agent_with_a_long_turn(&counts_sheep(), WAITS));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    let first = send(&mut client, chat, "count the herons");
    let asked = folders.home().join("asked");
    wait_until(|| asked.exists(), |exists| *exists);

    server.kill();
    fs::write(folders.home().join("go"), "").unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let transcript = finished_turns(&mut client, chat, 1);

    assert_eq!(accepted(&transcript), [first, first]);
    assert_eq!(sessions(&transcript), SHORTENED_ONCE);
    assert_eq!(summaries(&transcript), ["We counted sheep."]);
    assert_eq!(transcript.spoken(), "done");
}
