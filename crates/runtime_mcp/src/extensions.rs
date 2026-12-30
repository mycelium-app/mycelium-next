//! What a server declares beyond MCP, as `docs-agent/mcp-extensions.md` describes it.

use rmcp::model::{JsonObject, ServerCapabilities};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::address;

pub const INSTRUCTIONS: &str = "mycelium/instructions";
pub const PERSON: &str = "mycelium/person";
pub const ROUTER: &str = "mycelium/router";
const DESCRIPTION: &str = "/.well-known/oauth-protected-resource";
/// The member of that description that names extensions.
const OFFERED: &str = "mycelium/extensions";
const LONGEST_API_NAME: usize = 100;
const LONGEST_REMOVED_AT: usize = 100;

/// Where a server takes the names of groups, and where it sends its instructions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionsAddresses {
    pub groups: Url,
    pub live: Url,
}

/// What a server says about its web API for a person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declared {
    pub api: String,
    pub deletes_matches: bool,
    pub removed_at: Option<String>,
    /// `None` while only the description before a sign-in was read.
    pub addresses: Option<DeclaredAddresses>,
}

/// Whole addresses on the server's own origin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredAddresses {
    pub api: String,
    pub live: Option<String>,
    pub match_groups: Option<String>,
}

/// The addresses a server declares for a person, and the optional ones that were left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonDeclaration {
    pub addresses: DeclaredAddresses,
    pub left_out: Vec<AddressRefused>,
}

/// What a router says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouterDeclaration {
    /// Its web page, on its own origin.
    pub page: String,
    /// Where mentions come from.
    pub live: Option<Url>,
    pub left_out: Vec<AddressRefused>,
}

/// What a server says without a login.
pub struct Offers {
    pub instructions: bool,
    pub router: bool,
    pub person: Option<PersonOffer>,
}

pub struct PersonOffer {
    /// Without addresses.
    pub declared: Declared,
    /// The client to sign in as for all groups.
    pub client_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddressRefused {
    #[error("it declares no usable address for {0:?}")]
    Missing(&'static str),
    #[error(
        "its address for {0:?} does not start like the server's own, so Runtime does not use it"
    )]
    Elsewhere(&'static str),
    #[error("its address for {0:?} has a part after ? or #")]
    HasQuery(&'static str),
    #[error("its address for {0:?} holds its MCP address")]
    HoldsMcp(&'static str),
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

/// `None` if the server does not offer the extension. `server` is its own address.
pub fn person(
    capabilities: &ServerCapabilities,
    server: &Url,
) -> Option<Result<PersonDeclaration, AddressRefused>> {
    let settings = capabilities.extensions.as_ref()?.get(PERSON)?;
    let api = address_of(settings, "api", server).and_then(|mut api| {
        if api.query().is_some() || api.fragment().is_some() {
            return Err(AddressRefused::HasQuery("api"));
        }

        let path = api.path().trim_end_matches('/').to_owned();
        let below = server.path().strip_prefix(&path);
        if below.is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) {
            return Err(AddressRefused::HoldsMcp("api"));
        }

        api.set_path(&path);
        Ok(api)
    });
    let declaration = api.map(|api| {
        let mut left_out = Vec::new();
        let mut optional = |name: &'static str| -> Option<String> {
            settings.get("addresses")?.get(name)?;
            let address = address_of(settings, name, server);
            let address = address.map_err(|refused| left_out.push(refused));
            address.ok().map(String::from)
        };
        let addresses = DeclaredAddresses {
            api: api.into(),
            live: optional("live"),
            match_groups: optional("match_groups"),
        };

        PersonDeclaration {
            addresses,
            left_out,
        }
    });
    Some(declaration)
}

/// `None` if the server is not a router by its own word. `server` is its own address.
pub fn router(capabilities: &ServerCapabilities, server: &Url) -> Option<RouterDeclaration> {
    let settings = capabilities.extensions.as_ref()?.get(ROUTER)?;
    let mut left_out = Vec::new();
    let page = address_of(settings, "page", server);
    let page = page.map(String::from).unwrap_or_else(|refused| {
        left_out.push(refused);
        origin_page(server)
    });
    let declares_live = settings.get("addresses").and_then(|all| all.get("live"));
    let live = declares_live.and_then(|_| {
        let live = address_of(settings, "live", server);
        live.map_err(|refused| left_out.push(refused)).ok()
    });

    Some(RouterDeclaration {
        page,
        live,
        left_out,
    })
}

/// The page to open for a router that declares none.
pub fn origin_page(server: &Url) -> String {
    format!("{}/", server.origin().ascii_serialization())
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

/// What the server says it offers without a login. `None` if it has no description.
pub async fn offers(client: &reqwest::Client, server: &Url) -> Option<Offers> {
    let own = format!("{DESCRIPTION}{}", server.path().trim_end_matches('/'));
    for place in [own.as_str(), DESCRIPTION] {
        let Ok(place) = server.join(place) else {
            continue;
        };
        if let Some(description) = address::read_description(client, place).await {
            let offered = description[OFFERED].as_array();
            let names =
                |name: &str| offered.is_some_and(|offered| offered.iter().any(|it| it == name));
            return Some(Offers {
                instructions: names(INSTRUCTIONS),
                router: names(ROUTER),
                person: names(PERSON)
                    .then(|| person_offer(&description[PERSON]))
                    .flatten(),
            });
        }
    }

    None
}

/// `None` without a usable name of the web API.
fn person_offer(described: &Value) -> Option<PersonOffer> {
    let api = described["api"].as_str().filter(|api| {
        let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-';
        !api.is_empty() && api.len() <= LONGEST_API_NAME && api.bytes().all(is_allowed)
    })?;
    let removed_at = described["removed_at"].as_str().filter(|text| {
        !text.is_empty()
            && text.chars().count() <= LONGEST_REMOVED_AT
            && !text.chars().any(char::is_control)
    });
    let client_id = described["client_id"].as_str().filter(|id| !id.is_empty());

    Some(PersonOffer {
        declared: Declared {
            api: api.to_owned(),
            deletes_matches: described["deletes_matches"] == true,
            removed_at: removed_at.map(str::to_owned),
            addresses: None,
        },
        client_id: client_id.map(str::to_owned),
    })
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

    fn declared_for_a_person(
        addresses: Value,
    ) -> Option<Result<PersonDeclaration, AddressRefused>> {
        let extensions = json!({ PERSON: { "addresses": addresses } });
        let capabilities = serde_json::from_value(json!({ "extensions": extensions })).unwrap();
        let server = Url::parse("https://notes.example.com/tools/mcp").unwrap();
        person(&capabilities, &server)
    }

    #[test]
    fn the_address_for_a_person_ends_without_a_slash_and_does_not_hold_the_mcp_address() {
        for api in ["/api", "/api/", "/tools/m", "/tools/mcp2"] {
            let read = declared_for_a_person(json!({ "api": api }))
                .unwrap()
                .unwrap();
            let expected = format!("https://notes.example.com{}", api.trim_end_matches('/'));
            assert_eq!(read.addresses.api, expected);
        }

        let holds = AddressRefused::HoldsMcp("api");
        let has_query = AddressRefused::HasQuery("api");
        for (api, refused) in [
            ("/", &holds),
            ("/tools", &holds),
            ("/tools/", &holds),
            ("/tools/mcp", &holds),
            ("/api?key=1", &has_query),
            ("/api#part", &has_query),
            ("https://example.org/api", &AddressRefused::Elsewhere("api")),
        ] {
            let read = declared_for_a_person(json!({ "api": api }));
            assert_eq!(read, Some(Err(refused.clone())), "{api}");
        }

        let read = declared_for_a_person(json!({ "live": "/api/live" }));
        assert_eq!(read, Some(Err(AddressRefused::Missing("api"))));
    }

    #[test]
    fn an_unusable_optional_address_for_a_person_is_left_out_alone() {
        let addresses = json!({
            "api": "/api",
            "live": "https://example.org/live",
            "match_groups": "/settings/groups",
        });

        let read = declared_for_a_person(addresses).unwrap().unwrap();

        assert_eq!(read.addresses.live, None);
        assert_eq!(
            read.addresses.match_groups.as_deref(),
            Some("https://notes.example.com/settings/groups")
        );
        assert_eq!(read.left_out, [AddressRefused::Elsewhere("live")]);
    }

    fn declared_by_a_router(addresses: Value) -> RouterDeclaration {
        let extensions = json!({ ROUTER: { "addresses": addresses } });
        let capabilities = serde_json::from_value(json!({ "extensions": extensions })).unwrap();
        let server = Url::parse("https://router.example.com/tools/mcp").unwrap();
        router(&capabilities, &server).unwrap()
    }

    #[test]
    fn a_routers_unusable_addresses_are_left_out_one_by_one() {
        let read = declared_by_a_router(json!({ "page": "/accounts", "live": "/api/live" }));
        assert_eq!(read.page, "https://router.example.com/accounts");
        assert_eq!(
            read.live.unwrap().as_str(),
            "https://router.example.com/api/live"
        );
        assert!(read.left_out.is_empty());

        let read = declared_by_a_router(json!({ "live": "https://example.org/live" }));
        assert_eq!(read.page, "https://router.example.com/");
        assert_eq!(read.live, None);
        assert_eq!(
            read.left_out,
            [
                AddressRefused::Missing("page"),
                AddressRefused::Elsewhere("live")
            ]
        );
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
