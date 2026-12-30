//! Turns a chat of Mycelium, or of an agent on this machine, into entries of Runtime's
//! log, and its rules for tools into those of Runtime. See `AGENTS.md`.

mod error;
mod mycelium;
mod read;
mod rules;
mod session;

pub use error::Error;
pub use mycelium::{Conversation, Event, images};
pub use read::{ImportedChat, read};
pub use rules::{
    GroupRules, KnownServer, LeftOut, Reason, ServerRules, Setup, is_same_server, read_rules,
};
pub use session::{Session, read_session};
