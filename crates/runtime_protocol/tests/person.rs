//! The channel on which a person uses an MCP server's web API.
#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    command::Command,
    id::McpServerId,
    mcp::{Request, ServerStatus},
    person::{FailedReason, FromWindow, Part, RequestId, ToWindow},
};
use serde_json::json;

#[test]
fn a_part_of_a_body_is_base64_on_the_wire() {
    let body = FromWindow::Body {
        id: RequestId(7),
        bytes: Part(vec![0, 255, 16]),
    };
    let sent = json!({ "body": { "id": 7, "bytes": "AP8Q" } });

    assert_eq!(serde_json::to_value(&body).unwrap(), sent);
    assert_eq!(serde_json::from_value::<FromWindow>(sent).unwrap(), body);

    let broken = json!({ "body": { "id": 7, "bytes": "not base64" } });
    assert!(serde_json::from_value::<FromWindow>(broken).is_err());
}

#[test]
fn a_body_is_not_printed_for_debugging() {
    let body = ToWindow::Body {
        id: RequestId(7),
        bytes: Part(b"private".to_vec()),
    };

    assert_eq!(
        format!("{body:?}"),
        "Body { id: RequestId(7), bytes: [7 bytes] }"
    );
}

#[test]
fn a_reason_from_a_newer_version_still_ends_the_request() {
    let sent = json!({ "failed": { "id": 7, "reason": "brand_new", "message": "Try again" } });

    let failed: ToWindow = serde_json::from_value(sent).unwrap();

    let expected = ToWindow::Failed {
        id: RequestId(7),
        reason: FailedReason::Other,
        message: "Try again".to_owned(),
    };
    assert_eq!(failed, expected);
}

#[test]
fn an_older_window_and_an_older_node_say_nothing_about_a_person() {
    let server = McpServerId::generate();
    let start = json!({ "mcp": { "start_sign_in": {
        "server": server, "return_address": "http://127.0.0.1:4790/callback",
        "more_permissions": [],
    } } });
    let Command::Mcp(Request::StartSignIn { sign_in_for, .. }) =
        serde_json::from_value(start).unwrap()
    else {
        panic!("another command");
    };
    assert_eq!(sign_in_for, None);

    let status = json!({
        "server": server, "app": null, "shown_address": null, "state": "ready", "tools": [],
        "skipped": [], "is_client_refused": false, "has_client_secret": false,
    });
    let status: ServerStatus = serde_json::from_value(status).unwrap();
    assert_eq!(status.person, None);
    assert_eq!(status.signed_in_for, None);
    assert_eq!(status.old_sign_in_remains, None);
}
