#![allow(clippy::unwrap_used)]

use runtime_client::arguments;
use runtime_protocol::id::ChatId;

#[test]
fn an_app_started_alone_opens_no_chat() {
    assert_eq!(arguments::chat("chats_app", &[]).unwrap(), None);
}

#[test]
fn an_app_opens_the_chat_that_follows_the_option() {
    let chat = ChatId::generate();
    let arguments = ["--chat".to_owned(), chat.to_string()];

    assert_eq!(
        arguments::chat("workspaces_app", &arguments).unwrap(),
        Some(chat)
    );
}

#[test]
fn an_app_says_what_it_needs_instead() {
    let chat = ChatId::generate();
    let not_a_chat = ["--chat".to_owned(), "a chat".to_owned()];
    let message = arguments::chat("swarm_app", &not_a_chat).unwrap_err();
    assert_eq!(message.to_string(), "Give the ID of the chat after --chat");

    let unknown = ["--open".to_owned(), chat.to_string()];
    let message = arguments::chat("swarm_app", &unknown).unwrap_err();
    assert_eq!(
        message.to_string(),
        "Start swarm_app alone, or with --chat and the ID of a chat"
    );
}
