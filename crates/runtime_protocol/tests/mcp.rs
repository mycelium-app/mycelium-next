#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    id::{GroupId, McpServerId},
    mcp::{CallFilter, FromMcp, HttpServer, Instructions, Secret, ServerStatus, Signing},
    mentions::Mention,
    settings::McpServerKind,
};
use serde_json::json;

#[test]
fn an_ordinary_http_server_stays_unsigned_until_configured() {
    let settings = json!({
        "address": "https://atlas.example.com/mcp",
        "allow_private_addresses": false,
        "headers": {},
        "token": null,
        "client": null,
        "login": null
    });
    let mut server: HttpServer = serde_json::from_value(settings.clone()).unwrap();

    assert!(server.signing.is_none());
    assert_eq!(serde_json::to_value(&server).unwrap(), settings);

    server.signing = Some(Signing {
        network: "atlas".into(),
        key: Secret::new("example-private-value"),
    });

    let encoded = serde_json::to_vec(&server).unwrap();
    let decoded: HttpServer = serde_json::from_slice(&encoded).unwrap();

    assert_eq!(decoded, server);
    assert!(!format!("{decoded:?}").contains("example-private-value"));
}

#[test]
fn an_empty_snapshot_clears_instructions_without_disconnecting() {
    let snapshot = FromMcp::Instructions {
        server: McpServerId::generate(),
        address: Secret::new("https://atlas.example.com/mcp"),
        instructions: Instructions::default(),
    };
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let received: FromMcp = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(received, snapshot);
}

#[test]
fn a_call_filter_without_pages_reads_and_is_written_as_before() {
    let before = json!({
        "group": "any",
        "worker": null,
        "chat": null,
        "server": null,
        "before": 7,
        "limit": 50
    });

    let filter: CallFilter = serde_json::from_value(before.clone()).unwrap();

    assert_eq!(filter.pages, None);
    assert_eq!(serde_json::to_value(&filter).unwrap(), before);
}

#[test]
fn a_mention_is_read_as_the_contract_shows_it_and_prints_none_of_its_texts() {
    let contract = include_str!("../../../docs-agent/mcp-extensions.md");
    let start = contract.find("{\n  \"mention\": {").unwrap();
    let example = &contract[start..];
    let example = &example[..example.find("```").unwrap()];
    let example: serde_json::Value = serde_json::from_str(example).unwrap();

    let mention: Mention = serde_json::from_value(example["mention"].clone()).unwrap();

    assert_eq!(serde_json::to_value(&mention).unwrap(), example["mention"]);
    assert!(!format!("{mention:?}").contains(&mention.text));
}

#[test]
fn a_mention_of_a_service_without_links_or_names_is_read() {
    let mention = json!({
        "id": "mention",
        "group": GroupId::generate(),
        "account": McpServerId::generate(),
        "service": "Garden Chat",
        "at": 0,
        "message": "message",
        "server": null,
        "place": { "id": "place", "name": null, "parent": null },
        "author": { "id": "sam", "name": "Sam", "bot": false },
        "text": "",
        "link": null,
        "reply_to": { "message": "earlier", "author": null, "text": null },
        "attachments": [{ "name": "bed.jpg", "link": null }],
        "context": [],
    });

    let read: Mention = serde_json::from_value(mention.clone()).unwrap();

    assert_eq!(serde_json::to_value(&read).unwrap(), mention);
}

#[test]
fn a_status_from_a_version_without_routers_is_still_read() {
    let status = json!({
        "server": McpServerId::generate(),
        "app": null,
        "shown_address": null,
        "state": "ready",
        "tools": [],
        "skipped": [],
        "is_client_refused": false,
        "has_client_secret": false,
    });

    let status: ServerStatus = serde_json::from_value(status).unwrap();

    assert_eq!(status.router, None);
    assert_eq!(status.account, None);
}

#[test]
fn only_a_server_whose_mentions_are_on_has_a_setting_that_older_versions_cannot_read() {
    let before = json!({
        "http": { "allow_private_addresses": false, "client_id": null }
    });
    let mut kind: McpServerKind = serde_json::from_value(before.clone()).unwrap();

    assert_eq!(serde_json::to_value(&kind).unwrap(), before);

    let McpServerKind::Http { mentions, .. } = &mut kind else {
        panic!("{kind:?}");
    };
    *mentions = true;
    assert_eq!(
        serde_json::to_value(&kind).unwrap()["http"]["mentions"],
        true
    );
}
