use std::{fmt, str::FromStr};

use runtime_protocol::id::MachineId;
use serde::{Deserialize, Serialize};

/// Proves that a machine is the one its [`MachineId`] names. The caller
/// stores it.
#[derive(Clone)]
pub struct SecretKey(pub(crate) ::iroh::SecretKey);

impl SecretKey {
    pub fn generate() -> Self {
        Self(::iroh::SecretKey::generate())
    }

    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self(::iroh::SecretKey::from_bytes(bytes))
    }

    pub fn to_bytes(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    pub fn machine(&self) -> MachineId {
        MachineId::new(self.0.public().to_string())
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretKey(..)")
    }
}

/// Where a relay is, as an `https://` or `http://` address.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelayAddress(pub(crate) ::iroh::RelayUrl);

#[derive(Debug, thiserror::Error)]
#[error("a relay address starts with https:// or http://")]
pub struct InvalidRelay;

impl fmt::Display for RelayAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for RelayAddress {
    type Err = InvalidRelay;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let url: ::iroh::RelayUrl = text.parse().map_err(|_| InvalidRelay)?;

        if !matches!(url.scheme(), "https" | "http") {
            return Err(InvalidRelay);
        }

        Ok(Self(url))
    }
}

impl TryFrom<String> for RelayAddress {
    type Error = InvalidRelay;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<RelayAddress> for String {
    fn from(relay: RelayAddress) -> Self {
        relay.to_string()
    }
}
