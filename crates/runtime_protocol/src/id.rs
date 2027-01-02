use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! uuid_id {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// A new ID. IDs sort by when they were made.
            pub fn generate() -> Self {
                Self(Uuid::now_v7())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                text.parse().map(Self)
            }
        }
    )+};
}

macro_rules! text_id {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(text: impl Into<String>) -> Self {
                Self(text.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }
    )+};
}

uuid_id! {
    AccountId,
    /// An OpenBao server with one token.
    BaoToolId,
    ChatId,
    CommandSetId,
    /// A Git server with one login for the network.
    GitToolId,
    GroupId,
    /// Something that only Mycelium knows, such as an assistant.
    ImportedId,
    McpServerId,
    PolicyId,
    /// Chosen by the device that sends the prompt, so a repeat is recognised.
    PromptId,
    RouteId,
}

impl AccountId {
    /// The account for the free models of OpenCode. Its models can be listed
    /// before the account is among the settings.
    pub const OPENCODE_FREE: Self = Self(Uuid::from_u128(0x6f70656e_636f_8465_8000_667265650000));
}

impl McpServerId {
    /// The internal MCP server of an app, the same in every network.
    pub fn of_app(app: &AppId) -> Self {
        const FNV_OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
        const FNV_PRIME: u128 = 0x0000000001000000000000000000013b;
        let name = format!("mycelium-app:{app}");
        Self(Uuid::from_u128(
            name.bytes().fold(FNV_OFFSET, |hash, byte| {
                (hash ^ u128::from(byte)).wrapping_mul(FNV_PRIME)
            }),
        ))
    }
}

text_id! {
    /// An app built on Runtime, such as `swarm`. It names the app's store and tools.
    AppId,
    /// Which agent program runs a chat, such as `claude` or `codex`.
    HarnessId,
    /// A machine, by the public key it proves it holds. One that is removed and
    /// joins again has a new key, so it is a new machine.
    MachineId,
    /// A model, as its harness names it.
    ModelId,
    /// An ACP session, as its harness names it.
    SessionId,
    /// A label an app puts on its chats. Runtime filters by tags: chats in a list, and
    /// the tools that an app offers only to chats with some. They grant nothing.
    Tag,
}

/// A chat's place in the order of owners. It goes up each time the owner changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Term(pub u64);

impl Term {
    pub const FIRST: Self = Self(1);

    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// An entry's place in its chat's log. The first entry is 1, with no gaps after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Position(pub u64);

impl Position {
    pub const FIRST: Self = Self(1);

    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Which entry this is. A position alone is not enough: an owner that was cut
/// off and the owner after it can both have written an entry 95.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Mark {
    pub position: Position,
    pub term: Term,
}

/// Milliseconds since 1 January 1970, UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub u64);
