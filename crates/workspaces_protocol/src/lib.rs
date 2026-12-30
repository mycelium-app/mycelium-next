//! What Workspaces keeps in Runtime's store, and what its window and its server
//! say to each other.

pub mod artefacts;
pub mod files;
pub mod git;
pub mod keysyms;
pub mod message;
pub mod record;

/// Names the app's store and tools.
pub const APP: &str = "workspaces";

/// Every chat of the app has this tag.
pub const TAG: &str = "workspaces";

/// What the tool that starts a workspace answers, before the ID of its chat.
pub const STARTED: &str = "Started with the ID ";

/// The chat of an assistant has this tag too.
pub const ASSISTANT_TAG: &str = "assistant";
