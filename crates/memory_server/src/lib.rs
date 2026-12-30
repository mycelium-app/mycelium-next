//! The memories of all agents: where they are kept, what agents may do with
//! them, and which windows see them.
//!
//! What an agent or a person does is worked out as an [`Update`] from what is
//! known. It is saved, taken in, and only then answered.
//!
//! [`Update`]: memory_protocol::message::Update

pub mod connect;
mod fence;
pub mod index;
mod ranking;
pub mod script;
pub mod server;
pub mod store;
pub mod tools;
pub mod view;

use memory_protocol::{
    memory::KEPT_AFTER_FORGETTING_MS,
    message::{Everything, Update},
};
use runtime_protocol::id::Timestamp;

/// Deletes for good what was forgotten or tidied too long ago, questions about
/// what was forgotten, and apps that nobody answered in time.
pub fn expire(everything: &Everything, now: Timestamp) -> Update {
    let memories = everything.memories.iter();
    let memories = memories.filter(|(_, memory)| {
        let forgotten = memory.forgotten.as_ref();
        forgotten.is_some_and(|forgotten| forgotten.until() <= now)
    });
    let questions = everything.questions.iter();
    let questions = questions.filter(|(_, question)| {
        let asked = question.ask.memories().into_iter();
        let mut asked = asked.filter_map(|id| everything.memories.get(&id));
        asked.any(|memory| memory.forgotten.is_some())
    });
    let tidied = everything.tidied.iter();
    let tidied =
        tidied.filter(|(_, tidied)| tidied.at.0.saturating_add(KEPT_AFTER_FORGETTING_MS) <= now.0);
    let apps = everything.apps.iter();
    let apps = apps.filter(|(_, app)| app.allowed.is_none() && !app.is_waiting(now));
    Update {
        memories: memories.map(|(id, _)| (*id, None)).collect(),
        questions: questions.map(|(id, _)| (*id, None)).collect(),
        tidied: tidied.map(|(id, _)| (*id, None)).collect(),
        apps: apps.map(|(key, _)| (key.clone(), None)).collect(),
        access: None,
    }
}
