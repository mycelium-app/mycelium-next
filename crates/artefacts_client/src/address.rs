use std::str::FromStr;

use url::Url;

/// Where the service is, as Runtime says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address(Url);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("This is not the address of a website")]
pub struct NotAnAddress;

impl Address {
    /// Such as `https://artefacts.example.com`.
    pub fn origin(&self) -> String {
        self.0.origin().ascii_serialization()
    }

    /// The page of an artefact or a page in the browser.
    pub fn page_of(&self, target: crate::Target) -> String {
        let (kind, id) = target.parts();
        self.at(&format!("/{kind}s/{id}"))
    }

    /// Where the browser downloads a version of an artefact.
    pub fn file_of(&self, artefact: uuid::Uuid, version: u32) -> String {
        self.at(&format!(
            "/api/artefacts/{artefact}/versions/{version}/file"
        ))
    }

    fn at(&self, path: &str) -> String {
        let mut address = self.0.clone();
        address.set_path(path);
        address.into()
    }
}

impl FromStr for Address {
    type Err = NotAnAddress;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let address = Url::parse(text).map_err(|_| NotAnAddress)?;
        let has_name = !address.username().is_empty() || address.password().is_some();
        if !matches!(address.scheme(), "https" | "http") || has_name {
            return Err(NotAnAddress);
        }

        let origin = Url::parse(&address.origin().ascii_serialization());
        origin.map(Self).map_err(|_| NotAnAddress)
    }
}
