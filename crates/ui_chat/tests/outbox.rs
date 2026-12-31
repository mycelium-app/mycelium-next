//! What is sent when the app has no window.

#![allow(clippy::unwrap_used)]

use std::path::Path;

use runtime_client::{Answer, Connection, Request};
use runtime_protocol::{
    client::RequestError,
    command::{Command, CommandError, ErrorReason, Reply, StartChat},
    id::{ChatId, PromptId},
    log::ChatFolder,
};
use tempfile::tempdir;
use ui_chat::outbox::{Outbox, Unsent, has_unsent, send_unsent};

async fn leave(folder: &Path, unsent: Vec<Unsent>) {
    let (outbox, saving) = Outbox::open(folder.to_owned()).unwrap();
    outbox.newest.send_replace(unsent);
    drop(outbox);
    saving.await;
}

fn unsent(text: &str, start: Option<StartChat>) -> Unsent {
    Unsent {
        prompt: PromptId::generate(),
        chat: start
            .as_ref()
            .map_or_else(ChatId::generate, |start| start.chat),
        start,
        text: text.to_owned(),
        images: Vec::new(),
        refused: None,
    }
}

fn new_chat() -> StartChat {
    StartChat {
        chat: ChatId::generate(),
        group: None,
        folder: ChatFolder::Throwaway,
        tags: Default::default(),
        route: None,
        agent: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    }
}

/// Sends what is left, and gives each command `answer`.
async fn send(folder: &Path, answer: impl Fn(&Command) -> Answer) -> (bool, Vec<Command>) {
    let (connection, mut requests) = Connection::new();
    let mut asked = Vec::new();
    let serve = async {
        while let Some(request) = requests.recv().await {
            if let Request::Command {
                command,
                answer: answered,
            } = request
            {
                let _ = answered.send(answer(&command));
                asked.push(command);
            }
        }
    };
    let send = async {
        let is_all = send_unsent(folder, &connection).await.unwrap();
        drop(connection);
        is_all
    };
    let (is_all, ()) = tokio::join!(send, serve);

    (is_all, asked)
}

fn refused(reason: ErrorReason) -> Answer {
    Err(RequestError::Refused(CommandError {
        reason,
        message: "The group was removed".to_owned(),
    }))
}

#[tokio::test]
async fn a_message_left_behind_arrives_once_with_its_chat() {
    let folder = tempdir().unwrap();
    let start = new_chat();
    let left = unsent("Where are the herons?", Some(start.clone()));
    leave(folder.path(), vec![left.clone()]).await;
    assert!(has_unsent(folder.path()).unwrap());

    let (is_all, asked) = send(folder.path(), |_| Ok(Reply::Done)).await;

    assert!(is_all);
    let [
        Command::StartChat(started),
        Command::SendPrompt {
            prompt, content, ..
        },
    ] = &asked[..]
    else {
        panic!("{asked:?}");
    };
    assert_eq!(*started, start);
    assert_eq!(*prompt, left.prompt);
    assert!(content.as_str().contains("Where are the herons?"));
    let (is_all, asked) = send(folder.path(), |_| Ok(Reply::Done)).await;
    assert!(is_all && asked.is_empty());
}

#[tokio::test]
async fn a_message_stays_until_runtime_can_take_it() {
    let folder = tempdir().unwrap();
    leave(folder.path(), vec![unsent("Hello", None)]).await;

    let (is_all, _) = send(folder.path(), |_| Err(RequestError::Disconnected)).await;
    assert!(!is_all && has_unsent(folder.path()).unwrap());
    let (is_all, _) = send(folder.path(), |_| refused(ErrorReason::Unavailable)).await;
    assert!(!is_all && has_unsent(folder.path()).unwrap());
}

#[tokio::test]
async fn a_refused_message_waits_for_the_person_and_holds_up_no_other() {
    let folder = tempdir().unwrap();
    let (first, second) = (unsent("First", None), unsent("Second", None));
    leave(folder.path(), vec![first.clone(), second]).await;

    let (is_all, asked) = send(folder.path(), |command| match command {
        Command::SendPrompt { prompt, .. } if *prompt == first.prompt => {
            refused(ErrorReason::NotAllowed)
        }
        _ => Ok(Reply::Done),
    })
    .await;

    assert!(is_all);
    assert_eq!(asked.len(), 2);
    let (outbox, _) = Outbox::open(folder.path().to_owned()).unwrap();
    let [kept] = &outbox.unsent[..] else {
        panic!("{:?}", outbox.unsent);
    };
    assert_eq!(kept.prompt, first.prompt);
    assert_eq!(kept.refused.as_deref(), Some("The group was removed"));
}
