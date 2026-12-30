//! Gives a chat the MCP servers its group may use, and records every call.
//!
//! The MCP process speaks `runtime_protocol::mcp`.

mod address;
mod app_channel;
mod attach;
mod audit;
mod chat;
mod error_text;
mod extensions;
mod instructions;
mod link;
mod login;
mod login_client;
mod mentions;
mod person;
mod router;
mod serve;
mod server;
mod socket;
mod tool;

pub use attach::attach;
pub use serve::serve;
pub use server::Waits;
