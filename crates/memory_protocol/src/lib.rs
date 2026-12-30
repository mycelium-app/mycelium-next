//! What `memory_app` and `memory_server` share: memories, who may use them,
//! what a person can do with them, and the messages between the two.

pub mod access;
pub mod connected;
pub mod contract;
pub mod draft;
pub mod memory;
pub mod message;
pub mod person;

/// The ID under which Runtime knows the app.
pub const APP: &str = "memories";
