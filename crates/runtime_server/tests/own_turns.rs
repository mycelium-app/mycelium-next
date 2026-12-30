#![allow(clippy::unwrap_used)]

mod server;

use runtime_protocol::{
    command::Command,
    id::{ChatId, Mark, PromptId},
    log::{Event, Status, TurnOutcome},
};

use crate::server::{
    Client, Folders, Server, Transcript,
    agent::{FINISHES, agent},
};

/// Works on by itself after its first prompt, until it is told to stop.
fn works_on() -> String {
    agent(&format!(
        r#"{FINISHES}
      if [ -z "$worked_on" ]; then
        worked_on=yes
        state '"running"'
        say " and more"
        while read -r line; do
          case $line in *'"session/cancel"'*) break ;; esac
        done
        state '"idle","stopReason":"cancelled","usage":{{"totalTokens":70,"inputTokens":50,"outputTokens":20}}'
      fi"#
    ))
}

fn own_turns(transcript: &Transcript) -> Vec<Mark> {
    let entries = transcript.entries().iter();
    let started = entries.filter(|entry| matches!(entry.read(), Ok(Some(Event::TurnStarted(_)))));
    started.map(|entry| entry.mark()).collect()
}

fn ends(transcript: &Transcript) -> Vec<(TurnOutcome, Option<u64>)> {
    transcript.pick(|event| match event {
        Event::TurnEnded(ended) => Some((ended.outcome, ended.tokens)),
        _ => None,
    })
}

fn chat_in_an_own_turn(client: &mut Client) -> (ChatId, Mark) {
    let chat = client.start_chat();
    send(client, chat);
    let transcript = client.follow_until(chat, |seen| !own_turns(seen).is_empty());
    (chat, own_turns(&transcript)[0])
}

fn send(client: &mut Client, chat: ChatId) {
    let prompt = Server::prompt(chat, PromptId::generate(), "hello");
    client.ask(prompt).unwrap();
}

#[test]
fn a_person_sees_and_stops_a_turn_that_the_agent_started_by_itself() {
    let folders = Folders::new();
    folders.install("acp_mock", &works_on());
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (chat, started) = chat_in_an_own_turn(&mut client);
    client.wait_for_status(chat, Status::Working);

    let stop = Command::StopOwnTurn { chat, started };
    client.ask(stop).unwrap();

    let transcript = client.follow_until(chat, |seen| ends(seen).len() == 2);
    assert_eq!(
        ends(&transcript),
        [
            (TurnOutcome::Finished, None),
            (TurnOutcome::Stopped, Some(70))
        ]
    );
    client.wait_for_status(chat, Status::Idle);
}

#[test]
fn a_message_waits_until_a_turn_of_the_agents_own_is_over() {
    let folders = Folders::new();
    folders.install("acp_mock", &works_on());
    let server = Server::start(&folders);
    let mut client = server.connect();
    let (chat, started) = chat_in_an_own_turn(&mut client);

    send(&mut client, chat);
    let stop = Command::StopOwnTurn { chat, started };
    client.ask(stop.clone()).unwrap();

    let transcript = client.follow_until(chat, |seen| ends(seen).len() == 3);
    let outcomes: Vec<_> = ends(&transcript).into_iter().map(|end| end.0).collect();
    assert_eq!(
        outcomes,
        [
            TurnOutcome::Finished,
            TurnOutcome::Stopped,
            TurnOutcome::Finished
        ]
    );
    client.ask(stop).unwrap();
}
