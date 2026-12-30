//! Turns a chat of Mycelium, or of an agent on this machine, into entries of Runtime's
//! log. See `AGENTS.md`.

mod error;
mod mycelium;
mod read;
mod session;

pub use error::Error;
pub use mycelium::{Conversation, Event, images};
pub use read::{ImportedChat, read};
pub use session::{Session, read_session};
