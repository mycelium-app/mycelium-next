//! What the apps of chats take on their command line.

use runtime_protocol::id::ChatId;

/// What such an app does not understand.
#[derive(Debug, thiserror::Error)]
pub enum Arguments {
    #[error("Give the ID of the chat after --chat")]
    NotAChat,
    #[error("Start {0} alone, or with --chat and the ID of a chat")]
    NotUnderstood(String),
}

/// The chat the app is asked to open, if it names one.
pub fn chat(app: &str, arguments: &[String]) -> Result<Option<ChatId>, Arguments> {
    match arguments {
        [] => Ok(None),
        [option, chat] if option == "--chat" => {
            let chat = chat.parse::<ChatId>().map_err(|_| Arguments::NotAChat)?;
            Ok(Some(chat))
        }
        _ => Err(Arguments::NotUnderstood(app.to_owned())),
    }
}
