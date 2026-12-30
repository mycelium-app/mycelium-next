#![allow(clippy::unwrap_used)]

use runtime_protocol::providers::{ALL, with_address, with_host, with_id};

fn id_at(address: &str) -> Option<&'static str> {
    with_address(address).map(|provider| provider.id)
}

#[test]
fn a_provider_is_found_by_its_id_and_by_its_host() {
    for (id, host) in [
        ("openai", "api.openai.com"),
        ("anthropic", "api.anthropic.com"),
        ("mistral", "api.mistral.ai"),
        ("opencode", "opencode.ai"),
        ("openrouter", "openrouter.ai"),
        ("subq", "api.subq.ai"),
    ] {
        assert_eq!(with_id(id).unwrap().host, host);
        assert_eq!(with_host(host).unwrap().id, id);
    }
}

#[test]
fn an_address_is_of_the_provider_at_its_host_with_any_port_and_path() {
    for address in [
        "https://openrouter.ai",
        "https://openrouter.ai/",
        "https://openrouter.ai/api/v1",
        "https://openrouter.ai:443/api/v1",
        "http://openrouter.ai:8080",
        "https://openrouter.ai?model=atlas",
    ] {
        assert_eq!(id_at(address), Some("openrouter"), "{address}");
    }
}

#[test]
fn a_host_that_only_looks_like_that_of_a_provider_is_of_none() {
    for address in [
        "https://openrouter.ai.example.com/",
        "https://example.com/openrouter.ai/",
        "https://openrouter.ai@example.com/",
        "https://openrouter.ai:443@example.com/",
        "https://example.com?https://openrouter.ai",
        "https://api.openrouter.ai/",
        "https://notopenrouter.ai/",
        "openrouter.ai",
        "file://openrouter.ai/",
    ] {
        assert_eq!(id_at(address), None, "{address}");
    }

    assert_eq!(with_host("openrouter.ai.example.com"), None);
}

#[test]
fn only_the_key_of_anthropic_goes_in_a_header_of_its_own() {
    for provider in ALL {
        let sent = (provider.key.header(), provider.key.format());
        let wanted = if provider.id == "anthropic" {
            ("x-api-key", "{}")
        } else {
            ("Authorization", "Bearer {}")
        };
        assert_eq!(sent, wanted, "{}", provider.id);
    }
}

#[test]
fn an_offered_address_is_at_the_host_of_its_provider() {
    let offered = ALL.into_iter().filter_map(|provider| {
        let address = provider.offered.as_ref()?.address;
        assert_eq!(with_address(address), Some(provider), "{address}");
        Some(provider.id)
    });

    assert_eq!(offered.collect::<Vec<_>>(), ["openrouter", "subq"]);
}
