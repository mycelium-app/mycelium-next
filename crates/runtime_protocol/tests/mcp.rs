#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    id::McpServerId,
    mcp::{CallFilter, FromMcp, HttpServer, Instructions, Secret, Signing},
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
