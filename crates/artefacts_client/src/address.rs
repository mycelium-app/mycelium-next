use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use url::{Host, Url};

/// Where the service is. It is always encrypted, except on this computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Address(Url);

/// For a person to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddressProblem {
    #[error("Enter an address such as artefacts.example.com")]
    NotAnAddress,
    #[error("The address must start with https://")]
    NotEncrypted,
}

impl Address {
    /// Such as `https://artefacts.example.com`.
    pub fn origin(&self) -> String {
        self.0.origin().ascii_serialization()
    }

    pub(crate) fn at(&self, path: &str) -> Url {
        let mut address = self.0.clone();
        address.set_path(path);
        address
    }

    /// The page of an artefact or a page in the browser.
    pub fn page_of(&self, target: crate::Target) -> String {
        let (kind, id) = target.parts();
        self.at(&format!("/{kind}s/{id}")).into()
    }

    /// Where the browser downloads a version of an artefact.
    pub fn file_of(&self, artefact: uuid::Uuid, version: u32) -> String {
        let path = format!("/api/artefacts/{artefact}/versions/{version}/file");
        self.at(&path).into()
    }
}

impl FromStr for Address {
    type Err = AddressProblem;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        let whole = if text.contains("://") {
            text.to_owned()
        } else {
            format!("https://{text}")
        };
        let address = Url::parse(&whole).map_err(|_| AddressProblem::NotAnAddress)?;
        let host = address.host().ok_or(AddressProblem::NotAnAddress)?;
        let is_here = match host {
            Host::Domain(name) => name == "localhost",
            Host::Ipv4(ip) => ip.is_loopback(),
            Host::Ipv6(ip) => ip.is_loopback(),
        };
        match address.scheme() {
            "https" => {}
            "http" if is_here => {}
            "http" => return Err(AddressProblem::NotEncrypted),
            _ => return Err(AddressProblem::NotAnAddress),
        }

        let has_name = !address.username().is_empty() || address.password().is_some();
        if has_name {
            return Err(AddressProblem::NotAnAddress);
        }

        let origin = Url::parse(&address.origin().ascii_serialization());
        origin.map(Self).map_err(|_| AddressProblem::NotAnAddress)
    }
}

impl TryFrom<String> for Address {
    type Error = AddressProblem;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Address> for String {
    fn from(address: Address) -> Self {
        address.origin()
    }
}

/// Without `https://`, as a person types it.
impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let origin = self.origin();
        formatter.write_str(origin.strip_prefix("https://").unwrap_or(&origin))
    }
}
