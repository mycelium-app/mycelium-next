//! An app outside Runtime that may use the memories.

use std::{fmt, str::FromStr};

use runtime_protocol::id::Timestamp;
use serde::{Deserialize, Serialize};

/// How long a person has to answer an app that asks.
pub const ANSWER_WITHIN_MS: u64 = 15 * 60 * 1000;

const KEY_LENGTH: usize = 64;

/// The SHA-256 of an app's token, as lower-case hex digits.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AppKey(String);

impl From<[u8; 32]> for AppKey {
    fn from(hash: [u8; 32]) -> Self {
        Self(hash.iter().map(|byte| format!("{byte:02x}")).collect())
    }
}

impl fmt::Display for AppKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for AppKey {
    type Err = NoAppKey;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let is_digit = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        let is_key = text.len() == KEY_LENGTH && text.bytes().all(is_digit);
        is_key.then(|| Self(text.to_owned())).ok_or(NoAppKey)
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("the key of an app is 64 lower-case hex digits")]
pub struct NoAppKey;

/// An app that asked to use the memories, or that may.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedApp {
    pub name: String,
    pub address: String,
    pub asked: Timestamp,
    /// When a person allowed it. `None` while nobody has.
    pub allowed: Option<Timestamp>,
}

impl ConnectedApp {
    /// Whether a person can still answer it.
    pub fn is_waiting(&self, now: Timestamp) -> bool {
        self.allowed.is_none() && now.0.saturating_sub(self.asked.0) < ANSWER_WITHIN_MS
    }
}
