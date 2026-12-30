//! What Swarm keeps, and what the actions of people and agents do to it.

pub mod action;
pub mod agent;
pub mod book;
pub mod draft;
pub mod history;
pub mod id;
pub mod import;
pub mod key;
pub mod settings;
pub mod talk;
pub mod time;
pub mod timer;
pub mod window;

/// The tag of every chat that belongs to an agent of Swarm.
pub const TAG: &str = "swarm";
