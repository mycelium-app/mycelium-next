//! What a server declares beyond MCP, as `docs-agent/mcp-extensions.md` describes it.

use rmcp::model::{JsonObject, ServerCapabilities};
use serde_json::Value;
use url::Url;

use crate::address;

pub const INSTRUCTIONS: &str = "mycelium/instructions";
const DESCRIPTION: &str = "/.well-known/oauth-protected-resource";
/// The member of that description that names extensions.
const OFFERED: &str = "mycelium/extensions";

/// Where a server takes the names of groups, and where it sends its instructions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionsAddresses {
    pub groups: Url,
    pub live: Url,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddressRefused {
    #[error("it declares no usable address for {0:?}")]
    Missing(&'static str),
    #[error(
        "its address for {0:?} does not start like the server's own, so Runtime does not use it"
    )]
    Elsewhere(&'static str),
}

/// `None` if the server does not offer instructions. `server` is its own address.
pub fn instructions(
    capabilities: &ServerCapabilities,
    server: &Url,
) -> Option<Result<InstructionsAddresses, AddressRefused>> {
    let settings = capabilities.extensions.as_ref()?.get(INSTRUCTIONS)?;
    let addresses = address_of(settings, "groups", server).and_then(|groups| {
        let live = address_of(settings, "live", server)?;
        Ok(InstructionsAddresses { groups, live })
    });
    Some(addresses)
}

fn address_of(
    settings: &JsonObject,
    name: &'static str,
    server: &Url,
) -> Result<Url, AddressRefused> {
    let declared = settings.get("addresses").and_then(|all| all.get(name));
    let declared = declared.and_then(Value::as_str);
    let address = declared.and_then(|declared| server.join(declared).ok());
    let address = address.ok_or(AddressRefused::Missing(name))?;
    let has_login = !address.username().is_empty() || address.password().is_some();
    if address.origin() != server.origin() || has_login {
        return Err(AddressRefused::Elsewhere(name));
    }

    Ok(address)
}

/// Whether the server says without a login that it offers instructions.
pub async fn offers_instructions(client: &reqwest::Client, server: &Url) -> bool {
    let own = format!("{DESCRIPTION}{}", server.path().trim_end_matches('/'));
    for place in [own.as_str(), DESCRIPTION] {
        let Ok(place) = server.join(place) else {
            continue;
        };
        if let Some(description) = address::read_description(client, place).await {
            let offered = description[OFFERED].as_array();
            return offered.is_some_and(|offered| offered.iter().any(|it| it == INSTRUCTIONS));
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn declared(addresses: Value) -> Option<Result<InstructionsAddresses, AddressRefused>> {
        let extensions = json!({ INSTRUCTIONS: { "addresses": addresses } });
        let capabilities = serde_json::from_value(json!({ "extensions": extensions })).unwrap();
        let server = Url::parse("https://notes.example.com/tools/mcp").unwrap();
        instructions(&capabilities, &server)
    }

    #[test]
    fn addresses_can_be_whole_or_only_a_path() {
        let whole = "https://notes.example.com:443/given/live";
        let read = declared(json!({ "groups": "/given/groups", "live": whole }));

        let read = read.unwrap().unwrap();
        assert_eq!(
            read.groups.as_str(),
            "https://notes.example.com/given/groups"
        );
        assert_eq!(read.live.as_str(), "https://notes.example.com/given/live");
    }

    #[test]
    fn one_unusable_address_refuses_both() {
        for live in [
            "https://example.org/live",
            "//example.org/live",
            "http://notes.example.com/live",
            "https://notes.example.com:8443/live",
            "wss://notes.example.com/live",
            "https://sam@notes.example.com/live",
        ] {
            let read = declared(json!({ "groups": "/given/groups", "live": live }));
            assert_eq!(read, Some(Err(AddressRefused::Elsewhere("live"))), "{live}");
        }

        let read = declared(json!({ "live": "/given/live" }));
        assert_eq!(read, Some(Err(AddressRefused::Missing("groups"))));
    }

    #[test]
    fn a_server_that_declares_something_else_offers_no_instructions() {
        let server = Url::parse("https://notes.example.com/mcp").unwrap();
        for capabilities in [
            json!({}),
            json!({ "extensions": { "com.example/other": {} } }),
        ] {
            let capabilities = serde_json::from_value(capabilities).unwrap();
            assert_eq!(instructions(&capabilities, &server), None);
        }
    }
}
