#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use runtime_import::{
    GroupRules, KnownServer, LeftOut, Reason, ServerRules, Setup, is_same_server, read_rules,
};
use runtime_protocol::{
    id::{GroupId, McpServerId},
    mcp::Secret,
    settings::Rule::{self, Allow, Ask, Deny},
};
use serde_json::{Value, json};

const HARBOUR: &str = "3f0c9a52-77aa-4be1-8d15-51b0c6a4de10";
const GARDEN: &str = "3f0c9a52-77aa-4be1-8d15-51b0c6a4de11";
const NOTES: &str = "7c1e2b94-0d3f-4a86-b1c5-9e8f7a6b5c01";
const CHAT: &str = "7c1e2b94-0d3f-4a86-b1c5-9e8f7a6b5c02";

fn group(id: &str) -> Option<GroupId> {
    Some(id.parse().unwrap())
}

fn id(id: &str) -> McpServerId {
    id.parse().unwrap()
}

fn level(read: Option<bool>, write: Option<bool>) -> Value {
    json!({ "read": read, "write": write, "tools": {} })
}

fn blocks(changes: Value) -> Value {
    let blocks = json!({
        "cloud": false,
        "zero_retention": false,
        "eu": false,
        "local": false,
        "blocked_groups": [],
        "only_groups": null,
        "limits": [],
    });
    changed(blocks, changes)
}

fn changed(mut value: Value, changes: Value) -> Value {
    for (name, change) in changes.as_object().unwrap() {
        value[name] = change.clone();
    }

    value
}

fn tools(read_note: (bool, bool), write_note: (bool, bool)) -> Value {
    json!([
        { "name": "read_note", "kind": "read", "asks": read_note.0, "edits": read_note.1 },
        { "name": "write_note", "kind": "write", "asks": write_note.0, "edits": write_note.1 },
    ])
}

/// Asks before it writes.
fn integration(changes: Value) -> Value {
    let integration = json!({
        "id": "11111111-1111-4111-8111-111111111111",
        "name": "Notes",
        "kind": "mcp",
        "app": null,
        "address": "https://notes.example.com/mcp",
        "address_shortened": false,
        "enabled": true,
        "tool_prefix": "notes",
        "sign_in": "key",
        "preset": "ask_writes",
        "ask": level(None, None),
        "edit": level(None, None),
        "tools": tools((false, false), (true, false)),
        "blocks": blocks(json!({})),
    });
    changed(integration, changes)
}

/// Never asks.
fn free(changes: Value) -> Value {
    let free = json!({
        "preset": "dont_ask",
        "tools": tools((false, false), (false, false)),
    });
    integration(changed(free, changes))
}

fn setup(integrations: &[Value]) -> Value {
    json!({
        "groups": [
            { "id": HARBOUR, "name": "Harbour", "builtin": null },
            { "id": GARDEN, "name": "Garden", "builtin": null },
        ],
        "machines": [],
        "integrations": integrations,
    })
}

fn at(server: &str, address: &str) -> KnownServer {
    KnownServer {
        id: id(server),
        address: Some(Secret::new(address)),
        service: None,
    }
}

fn account(server: &str, service: &str) -> KnownServer {
    KnownServer {
        id: id(server),
        address: None,
        service: Some(service.to_owned()),
    }
}

fn read(integrations: &[Value], known: &[KnownServer]) -> BTreeMap<Option<GroupId>, GroupRules> {
    let setup: Setup = serde_json::from_value(setup(integrations)).unwrap();
    read_rules(&setup, known)
}

fn rules_of(integration: Value) -> BTreeMap<Option<GroupId>, GroupRules> {
    read(
        &[integration],
        &[at(NOTES, "https://notes.example.com/mcp")],
    )
}

fn rules(others: Rule, read_note: Rule, write_note: Rule) -> ServerRules {
    let tools = [("read_note", read_note), ("write_note", write_note)];
    ServerRules {
        name: "Notes".to_owned(),
        others,
        tools: tools.map(|(tool, rule)| (tool.to_owned(), rule)).into(),
        stricter: 0,
    }
}

fn stricter(stricter: usize, rules: ServerRules) -> ServerRules {
    ServerRules { stricter, ..rules }
}

fn left_out(reason: Reason, rules: usize) -> LeftOut {
    LeftOut {
        server: "Notes".to_owned(),
        reason,
        rules,
    }
}

#[test]
fn each_group_and_no_group_gets_the_rules_of_a_server() {
    let found = rules_of(integration(json!({})));

    assert_eq!(found.len(), 3);
    for group in [group(HARBOUR), group(GARDEN), None] {
        assert_eq!(
            found[&group].servers,
            [(id(NOTES), rules(Ask, Allow, Ask))].into()
        );
        assert_eq!(found[&group].left_out, []);
    }
}

#[test]
fn other_tools_get_the_stricter_rule_of_reading_and_writing() {
    let cases = [
        ("ask_writes", level(None, None), Ask),
        ("ask_writes", level(None, Some(false)), Allow),
        ("ask_all", level(None, None), Ask),
        ("ask_all", level(Some(false), None), Ask),
        ("dont_ask", level(None, None), Allow),
        ("dont_ask", level(Some(true), None), Ask),
    ];

    for (preset, ask, expected) in cases {
        let found = rules_of(integration(json!({ "preset": preset, "ask": ask })));
        let others = found[&None].servers[&id(NOTES)].others;
        assert_eq!(others, expected, "{preset} {ask}");
    }
}

#[test]
fn a_rule_for_a_tool_that_the_server_no_longer_lists_is_kept() {
    let ask = json!({ "read": null, "write": null, "tools": { "old_note": true } });
    let found = rules_of(free(json!({ "ask": ask })));

    let mut expected = rules(Allow, Allow, Allow);
    expected.tools.insert("old_note".to_owned(), Ask);
    assert_eq!(found[&None].servers[&id(NOTES)], expected);
}

#[test]
fn a_blocked_group_is_denied_everything() {
    let denied = rules(Deny, Deny, Deny);
    let open = rules(Ask, Allow, Ask);

    let blocked = blocks(json!({ "blocked_groups": [HARBOUR] }));
    let found = rules_of(integration(json!({ "blocks": blocked })));
    assert_eq!(found[&group(HARBOUR)].servers[&id(NOTES)], denied);
    assert_eq!(found[&group(GARDEN)].servers[&id(NOTES)], open);
    assert_eq!(found[&None].servers[&id(NOTES)], open);

    let only = blocks(json!({ "only_groups": [HARBOUR] }));
    let found = rules_of(integration(json!({ "blocks": only })));
    assert_eq!(found[&group(HARBOUR)].servers[&id(NOTES)], open);
    assert_eq!(found[&group(GARDEN)].servers[&id(NOTES)], denied);
    assert_eq!(found[&None].servers[&id(NOTES)], denied);
}

#[test]
fn a_server_that_nobody_can_use_is_denied_and_nothing_counts_as_left_out() {
    let every_model = json!({ "cloud": true, "zero_retention": true, "eu": true, "local": true });
    for changes in [
        json!({ "enabled": false }),
        json!({ "blocks": blocks(every_model) }),
    ] {
        let found = rules_of(integration(changes));
        assert_eq!(
            found[&group(HARBOUR)].servers[&id(NOTES)],
            rules(Deny, Deny, Deny)
        );
        assert_eq!(found[&group(HARBOUR)].left_out, []);
    }
}

fn limited(blocked_tools: Value, fields: Value) -> Value {
    let limits = json!([
        { "group_id": HARBOUR, "blocked_tools": blocked_tools, "fields": fields },
    ]);
    blocks(json!({ "limits": limits }))
}

#[test]
fn a_blocked_tool_is_denied_in_its_group_also_if_the_server_no_longer_lists_it() {
    let limited = limited(json!(["read_note", "old_note"]), json!([]));
    let found = rules_of(integration(json!({ "blocks": limited })));

    let mut expected = rules(Ask, Deny, Ask);
    expected.tools.insert("old_note".to_owned(), Deny);
    assert_eq!(found[&group(HARBOUR)].servers[&id(NOTES)], expected);
    assert_eq!(
        found[&group(GARDEN)].servers[&id(NOTES)].tools["read_note"],
        Allow
    );
}

#[test]
fn a_limit_on_a_field_makes_every_rule_stricter_if_tools_do_not_say_what_they_take() {
    let field = json!({ "field": "folder", "allowed": ["shared"], "when_missing": "refuse" });
    let own = free(json!({ "blocks": limited(json!(["read_note"]), json!([field])) }));
    let mut unknown = own.clone();
    unknown["tools"][1]["fields"] = json!([]);
    let mut null = own.clone();
    null["tools"][1]["fields"] = Value::Null;

    for own in [own, unknown, null] {
        let found = rules_of(own);
        let harbour = &found[&group(HARBOUR)];
        assert_eq!(
            harbour.servers[&id(NOTES)],
            stricter(2, rules(Ask, Deny, Ask))
        );
        assert_eq!(harbour.left_out, [left_out(Reason::FieldLimits, 2)]);
        assert_eq!(
            found[&group(GARDEN)].servers[&id(NOTES)],
            rules(Allow, Allow, Allow)
        );
        assert_eq!(found[&group(GARDEN)].left_out, []);
    }
}

#[test]
fn a_limit_leaves_a_tool_alone_that_names_other_fields_only() {
    let field = json!({ "field": "folder", "allowed": ["shared"], "when_missing": "fill" });
    let mut own = free(json!({ "blocks": limited(json!([]), json!([field])) }));
    own["tools"][0]["fields"] = json!(["note"]);
    own["tools"][1]["fields"] = json!(["note", "folder"]);
    let found = rules_of(own);

    let harbour = &found[&group(HARBOUR)];
    assert_eq!(
        harbour.servers[&id(NOTES)],
        stricter(2, rules(Ask, Allow, Ask))
    );
    assert_eq!(harbour.left_out, [left_out(Reason::FieldLimits, 2)]);
}

#[test]
fn an_answer_that_a_person_edits_makes_a_rule_stricter() {
    let found = rules_of(integration(json!({
        "edit": level(Some(true), None),
        "tools": tools((false, true), (true, false)),
    })));
    assert_eq!(
        found[&None].servers[&id(NOTES)],
        stricter(2, rules(Deny, Ask, Ask))
    );
    assert_eq!(found[&None].left_out, [left_out(Reason::EditedAnswers, 2)]);

    let found = rules_of(integration(json!({
        "preset": "ask_all_edit",
        "tools": tools((true, false), (true, true)),
    })));
    assert_eq!(
        found[&None].servers[&id(NOTES)],
        stricter(2, rules(Deny, Ask, Deny))
    );
}

#[test]
fn a_block_of_some_kinds_of_model_makes_every_rule_stricter_once() {
    for kind in ["cloud", "zero_retention", "eu", "local"] {
        let found = rules_of(free(json!({
            "edit": level(Some(true), None),
            "tools": tools((false, true), (false, false)),
            "blocks": changed(blocks(json!({})), json!({ (kind): true })),
        })));
        assert_eq!(
            found[&None].servers[&id(NOTES)],
            stricter(3, rules(Ask, Ask, Ask)),
            "{kind}"
        );
        let expected = [
            left_out(Reason::EditedAnswers, 2),
            left_out(Reason::KindsOfModel, 3),
        ];
        assert_eq!(found[&None].left_out, expected);
    }
}

#[test]
fn an_address_fits_without_its_query_and_last_slash() {
    let known = [at(
        NOTES,
        "https://Notes.example.com:443/mcp/?key=placeholder",
    )];
    let found = read(&[integration(json!({}))], &known);
    assert_eq!(found[&None].servers.len(), 1);

    for other in [
        "http://notes.example.com/mcp",
        "https://notes.example.com:8443/mcp",
        "https://notes.example.com/mcp/other",
        "https://notes.example.org/mcp",
        "",
    ] {
        let found = read(&[integration(json!({ "address": other }))], &known);
        assert_eq!(found[&None].servers, BTreeMap::new(), "{other}");
        assert_eq!(found[&None].left_out, [left_out(Reason::ServerMissing, 3)]);
    }
}

#[test]
fn a_shortened_address_fits_no_server() {
    let shortened = integration(json!({ "address_shortened": true }));
    let found = rules_of(shortened);

    assert_eq!(found[&None].servers, BTreeMap::new());
    assert_eq!(
        found[&None].left_out,
        [left_out(Reason::AddressShortened, 3)]
    );
}

#[test]
fn a_missing_server_is_not_listed_in_a_group_that_could_not_use_it() {
    let blocked = blocks(json!({ "blocked_groups": [HARBOUR] }));
    let found = read(&[integration(json!({ "blocks": blocked }))], &[]);

    assert_eq!(found[&group(HARBOUR)], GroupRules::default());
    assert_eq!(
        found[&group(GARDEN)].left_out,
        [left_out(Reason::ServerMissing, 3)]
    );
}

#[test]
fn two_servers_that_fit_count_as_none() {
    let twice = [
        at(NOTES, "https://notes.example.com/mcp?key=one"),
        at(CHAT, "https://notes.example.com/mcp?key=two"),
    ];
    let own = integration(json!({}));
    let found = read(std::slice::from_ref(&own), &twice);
    assert_eq!(found[&None].servers, BTreeMap::new());
    assert_eq!(found[&None].left_out, [left_out(Reason::SeveralServers, 3)]);

    let found = read(&[own.clone(), own], &twice[..1]);
    assert_eq!(found[&None].servers, BTreeMap::new());
    let expected = [
        left_out(Reason::SeveralServers, 3),
        left_out(Reason::SeveralServers, 3),
    ];
    assert_eq!(found[&None].left_out, expected);
}

#[test]
fn an_account_of_a_router_fits_by_its_service() {
    for (kind, service) in [
        ("zulip", "Zulip"),
        ("caldav", "Calendar"),
        ("lastfm", "last.fm"),
    ] {
        let own = integration(json!({
            "kind": kind,
            "address": "https://chat.example.com",
            "address_shortened": true,
        }));
        let known = [
            at(NOTES, "https://chat.example.com"),
            account(CHAT, service),
        ];
        let found = read(&[own], &known);
        let servers: Vec<_> = found[&None].servers.keys().copied().collect();
        assert_eq!(servers, [id(CHAT)], "{kind}");
    }

    for kind in ["email", "web_search", "coolify"] {
        let own = integration(json!({ "kind": kind }));
        let found = read(&[own], &[account(CHAT, "Zulip")]);
        assert_eq!(
            found[&None].left_out,
            [left_out(Reason::ServerMissing, 3)],
            "{kind}"
        );
    }
}

#[test]
fn a_tool_that_reads_or_writes_by_its_arguments_gets_the_stricter_rule() {
    let own = free(json!({
        "kind": "paperless",
        "ask": level(Some(true), None),
        "tools": [{ "name": "api", "kind": "write", "asks": false, "edits": false }],
    }));
    let found = read(&[own], &[account(CHAT, "Paperless")]);

    assert_eq!(found[&None].servers[&id(CHAT)].tools["api"], Ask);
}

#[test]
fn the_reading_calls_of_api_follow_the_rules_of_api() {
    let rule_of = |changes: Value| {
        let paperless = json!({
            "kind": "paperless",
            "tools": [{ "name": "api", "kind": "write", "asks": false, "edits": false }],
        });
        let own = free(changed(paperless, changes));
        let found = read(&[own], &[account(CHAT, "Paperless")]);
        found[&group(HARBOUR)].servers[&id(CHAT)].tools["api_read"]
    };

    assert_eq!(rule_of(json!({})), Allow);
    assert_eq!(rule_of(json!({ "ask": level(None, Some(true)) })), Allow);
    assert_eq!(rule_of(json!({ "ask": level(Some(true), None) })), Ask);
    let ask = json!({ "read": null, "write": null, "tools": { "api": true } });
    assert_eq!(rule_of(json!({ "ask": ask })), Ask);
    let blocked = limited(json!(["api"]), json!([]));
    assert_eq!(rule_of(json!({ "blocks": blocked })), Deny);
}

#[test]
fn a_block_that_cannot_be_imported_is_listed() {
    let blocked = blocks(json!({ "blocked_groups": [HARBOUR] }));
    let own = integration(json!({ "blocks": blocked }));
    let address = "https://notes.example.com/mcp";
    let found = read(
        std::slice::from_ref(&own),
        &[at(NOTES, address), at(CHAT, address)],
    );
    let expected = [left_out(Reason::SeveralServers, 3)];
    assert_eq!(found[&group(HARBOUR)].left_out, expected);

    let shortened = changed(own, json!({ "address_shortened": true }));
    let expected = [left_out(Reason::AddressShortened, 3)];
    assert_eq!(rules_of(shortened)[&group(HARBOUR)].left_out, expected);
}

#[test]
fn litellm_fits_by_its_address() {
    let found = rules_of(integration(json!({ "kind": "litellm" })));
    assert_eq!(found[&None].servers.len(), 1);
}

#[test]
fn a_rule_for_some_calls_of_coolify_does_not_count_as_a_tool() {
    let ask = json!({ "read": null, "write": null, "tools": { "api POST applications": false } });
    let own = integration(json!({ "kind": "coolify", "ask": ask }));
    let found = read(&[own], &[]);
    assert_eq!(found[&None].left_out, [left_out(Reason::ServerMissing, 3)]);
}

#[test]
fn an_answer_without_a_field_that_decides_a_rule_is_refused() {
    for missing in [
        "enabled",
        "preset",
        "ask",
        "edit",
        "tools",
        "blocks",
        "address_shortened",
    ] {
        let mut own = integration(json!({}));
        own.as_object_mut().unwrap().remove(missing);
        assert!(
            serde_json::from_value::<Setup>(setup(&[own])).is_err(),
            "{missing}"
        );
    }

    for (part, missing) in [
        ("ask", "read"),
        ("edit", "write"),
        ("blocks", "only_groups"),
    ] {
        let mut own = integration(json!({}));
        own[part].as_object_mut().unwrap().remove(missing);
        assert!(
            serde_json::from_value::<Setup>(setup(&[own])).is_err(),
            "{missing}"
        );
    }

    let unknown = integration(json!({ "preset": "ask_nobody" }));
    assert!(serde_json::from_value::<Setup>(setup(&[unknown])).is_err());
}

#[test]
fn no_address_is_printed_or_in_the_result() {
    let address = "https://notes.example.com/placeholder";
    let own = integration(json!({ "address": address }));
    let setup: Setup = serde_json::from_value(setup(&[own])).unwrap();
    let known = [at(NOTES, address)];

    let found = read_rules(&setup, &known);

    assert_eq!(found[&None].servers.len(), 1);
    assert!(!format!("{setup:?}{known:?}{found:?}").contains("placeholder"));
}

#[test]
fn the_addresses_of_a_setup_are_those_that_find_a_server() {
    let setup = setup(&[
        integration(json!({})),
        integration(json!({ "address_shortened": true })),
        integration(json!({ "kind": "zulip", "address": "https://chat.example.com" })),
    ]);
    let setup: Setup = serde_json::from_value(setup).unwrap();

    let expected = [Secret::new("https://notes.example.com/mcp")];
    assert_eq!(setup.addresses(), expected);
}

#[test]
fn an_address_that_cannot_be_read_is_no_server() {
    let same = |one, other| is_same_server(&Secret::new(one), &Secret::new(other));

    assert!(same(
        "https://notes.example.com/mcp?key=one",
        "https://notes.example.com/mcp/"
    ));
    assert!(!same(
        "https://notes.example.com/mcp",
        "https://notes.example.org/mcp"
    ));
    assert!(!same("notes", "notes"));
    assert!(!same("", ""));
}
