//! Turns a chat of Mycelium into entries of Runtime's log. See `AGENTS.md`.

mod error;
mod mycelium;
mod read;

pub use error::Error;
pub use mycelium::{Conversation, Event, images};
pub use read::{ImportedChat, read};
