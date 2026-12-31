//! Two short turns with a real agent, with a restart of the server between
//! them. They use the login the agent already has on this machine, so they only
//! run when asked for: `cargo test -p runtime_server --test real -- --ignored claude`.
#![allow(clippy::unwrap_used)]

mod server;

use std::{collections::BTreeSet, time::Duration};

use runtime_protocol::{
    command::{Command, StartChat},
    id::{ChatId, HarnessId, PromptId},
    log::{AgentChoice, ChatFolder, Event, TurnOutcome},
};

use crate::server::{Folders, Server, Transcript};

const PATIENCE: Duration = Duration::from_secs(180);

fn outcomes(transcript: &Transcript) -> Vec<TurnOutcome> {
    transcript.pick(|event| match event {
        Event::TurnEnded(ended) => Some(ended.outcome),
        _ => None,
    })
}

fn remembers_a_word_after_the_server_restarted(harness: &str) {
    let folders = Folders::with_real_agents();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(PATIENCE);
    let chat = ChatId::generate();
    let start = StartChat {
        chat,
        group: None,
        folder: ChatFolder::Chosen(folders.home().to_str().unwrap().to_owned()),
        tags: BTreeSet::new(),
        route: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        agent: Some(AgentChoice {
            harness: HarnessId::new(harness),
            model: None,
        }),
        repository: None,
    };
    client.ask(Command::StartChat(start)).unwrap();
    let first = "Remember the word heron. Answer only: ok";
    client
        .ask(Server::prompt(chat, PromptId::generate(), first))
        .unwrap();
    client.follow_until(chat, |seen| !outcomes(seen).is_empty());

    assert!(server.stop().success());
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(PATIENCE);
    let second = "Which word did I ask you to remember? Answer only the word.";
    client
        .ask(Server::prompt(chat, PromptId::generate(), second))
        .unwrap();
    let transcript = client.follow_until(chat, |seen| outcomes(seen).len() == 2);

    assert_eq!(
        outcomes(&transcript),
        [TurnOutcome::Finished, TurnOutcome::Finished]
    );
    assert!(transcript.spoken().to_lowercase().contains("heron"));
    client.ask(Command::DeleteChat { chat }).unwrap();
}

#[test]
#[ignore = "uses a real login"]
fn claude() {
    remembers_a_word_after_the_server_restarted("claude");
}

#[test]
#[ignore = "uses a real login"]
fn vibe() {
    remembers_a_word_after_the_server_restarted("vibe");
}
