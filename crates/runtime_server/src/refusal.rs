use runtime_log::Error;
use runtime_protocol::command::{CommandError, ErrorReason};

pub fn refusal(reason: ErrorReason, message: impl Into<String>) -> CommandError {
    CommandError {
        reason,
        message: message.into(),
    }
}

pub fn on_its_way() -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        "The chat is on its way to this machine. Try again in a moment",
    )
}

/// What a client is told when the log refuses a change.
pub fn refused(error: Error) -> CommandError {
    match error {
        Error::ChatNotFound(_) => refusal(
            ErrorReason::ChatNotFound,
            "This chat does not exist, or was deleted",
        ),
        Error::ChatIdInUse(_) => refusal(
            ErrorReason::Conflict,
            "Another chat already has this ID. Start the chat with a new one",
        ),
        Error::PromptIdInUse(_) => refusal(
            ErrorReason::Conflict,
            "Another message already has this ID. Send it with a new one",
        ),
        Error::PromptAlreadyAccepted(_) => refusal(
            ErrorReason::Conflict,
            "The agent already has this message. Stop the turn instead",
        ),
        Error::PromptNotQueued(_) => refusal(
            ErrorReason::InvalidRequest,
            "This message was never sent to the chat",
        ),
        Error::EntryNotFound(_) => refusal(
            ErrorReason::Changed,
            "This part of the chat was replaced. Open the chat again",
        ),
        error => {
            eprintln!("The log failed: {error}");
            refusal(
                ErrorReason::Internal,
                format!("The chat could not be read or saved: {error}"),
            )
        }
    }
}

pub fn left_network() -> CommandError {
    refusal(
        ErrorReason::NotAllowed,
        "This machine has left the network this chat belongs to. The chat can still be read and deleted",
    )
}
