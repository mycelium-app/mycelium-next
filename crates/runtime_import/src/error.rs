use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the chat is still working in Mycelium. Import it when it has stopped")]
    StillWorking,
    #[error("an event belongs to chat {found}, not to chat {expected}")]
    OtherChat { expected: Uuid, found: Uuid },
    #[error("event {expected} of the chat is missing: event {found} came in its place")]
    MissingEvent { expected: u64, found: u64 },
    #[error("event {event} of the chat cannot be read: {cause}")]
    UnreadableEvent {
        event: u64,
        cause: serde_json::Error,
    },
    #[error("could not write an entry: {0}")]
    Json(#[from] serde_json::Error),
}
