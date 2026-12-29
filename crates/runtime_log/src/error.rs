use runtime_protocol::id::{ChatId, Mark, PromptId, Term};

pub type Result<T> = std::result::Result<T, Error>;

/// A call that returns an error has changed nothing.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("another process or Log already uses this log")]
    InUse,
    #[error("this machine has no chat {0}")]
    ChatNotFound(ChatId),
    #[error("chat {0} already exists with another folder or other tags")]
    ChatIdInUse(ChatId),
    #[error("a chat is created with create_chat, and only once")]
    AlreadyCreated,
    #[error("prompt {0} was already queued with other content")]
    PromptIdInUse(PromptId),
    #[error("prompt {0} was already queued")]
    PromptAlreadyQueued(PromptId),
    #[error("prompt {0} is not in the queue")]
    PromptNotQueued(PromptId),
    #[error("the agent already has prompt {0}")]
    PromptAlreadyAccepted(PromptId),
    #[error("a session needs an agent that was started and has not exited")]
    NoAgentStarted,
    #[error("term {} is over: the chat is in term {}", given.0, current.0)]
    OlderTerm { given: Term, current: Term },
    #[error("term {} is not known here yet: the chat is in term {}", given.0, current.0)]
    NewerTerm { given: Term, current: Term },
    #[error("the chat went on to entry {} of term {}", .0.position.0, .0.term.0)]
    ChatWentOn(Mark),
    #[error("the chat has no entry {} of term {}", .0.position.0, .0.term.0)]
    EntryNotFound(Mark),
    #[error("two machines wrote different entries in term {}", .0.0)]
    TwoWriters(Term),
    #[error("another machine sent entries that make no sense: {0}")]
    BadBatch(&'static str),
    #[error(
        "the log was written by a newer version of Runtime (format {found}, this version knows {known})"
    )]
    NewerFormat { found: i64, known: i64 },
    #[error("the stored log is damaged: {0}")]
    Damaged(String),
    #[error("a number is too large to store: {0}")]
    NumberTooLarge(u64),
    #[error("could not read or write JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("could not use the log's database: {0}")]
    Storage(#[from] rusqlite::Error),
    #[error("could not create the log's file: {0}")]
    File(#[from] std::io::Error),
}
