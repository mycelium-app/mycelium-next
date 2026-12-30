#![allow(clippy::unwrap_used)]

mod screen;

use std::{collections::BTreeMap, time::Duration};

use gpui_kit::{Role, TestAppContext, component::WindowExt, test::TestQueryExt};
use runtime_app::{
    mcp_person::can_open,
    network::{Changes, set},
    window::{Page, Start},
};
use runtime_client::{Answer, Update};
use runtime_protocol::{
    app::{Kind, NetworkIdentity},
    command::{Command, FromServer, MachineSummary, Reply, SecretChange},
    id::{AppId, ChatId, GroupId, MachineId, McpServerId, Timestamp},
    mcp::{
        self, CallFilter, CallPages, CallPosition, InternalApp, McpSecrets, MissingCalls,
        MissingReason, Outcome, PersonAccess, PersonState, RecordedCall, RemainingSignIn, Secret,
        ServerState, ServerStatus, SignInFor, ToolId, ToolSummary,
    },
    raw::RawJson,
    settings::{Group, Machine, McpServer, McpServerKind, Role as MachineRole, Rule, SettingId},
};
use screen::{Asked, Screen, atlas, atlas_summary, new_network, no_group, read, refused};
use tokio::sync::oneshot;

const RETURN_ADDRESS: &str = "http://127.0.0.1:4790/callback";
const MATCH_PAGE: &str = "https://notes.example.com/settings/groups";

fn server(name: &str) -> (McpServerId, Changes) {
    let id = McpServerId::generate();
    let kind = McpServerKind::Http {
        allow_private_addresses: false,
        client_id: None,
        mentions: false,
    };
    let name = name.to_owned();
    let server = McpServer { name, kind };
    (id, vec![set(SettingId::McpServer(id), &server)])
}

fn tool(name: &str, title: &str) -> ToolSummary {
    ToolSummary {
        tool: name.to_owned(),
        title: Some(title.to_owned()),
        description: None,
        kind: None,
    }
}

fn status(server: McpServerId, state: ServerState) -> ServerStatus {
    ServerStatus {
        server,
        app: None,
        shown_address: Some("https://notes.example.com/mcp?key=".to_owned()),
        state,
        tools: vec![tool("search", "Search notes"), tool("edit", "Edit a note")],
        skipped: Vec::new(),
        offers_instructions: false,
        has_saved_instructions: false,
        is_client_refused: false,
        has_client_secret: false,
        signed_in_for: None,
        person: None,
        old_sign_in_remains: None,
        router: None,
        account: None,
        lost_mentions: None,
    }
}

fn personal() -> (GroupId, Changes) {
    let id = GroupId::generate();
    let group = Group {
        name: "Personal".to_owned(),
        ..no_group()
    };
    (id, vec![set(SettingId::Group(Some(id)), &group)])
}

/// Checks that the group has this rule for the whole server, and none for a tool.
#[track_caller]
fn assert_only_server_rule(group: &Group, server: McpServerId, rule: Rule) {
    assert_eq!(group.server_rules, BTreeMap::from([(server, rule)]));
    assert!(group.tools.is_empty());
}

/// The MCP page with one server, called Notes, in this state.
fn with_notes(state: ServerState, cx: &mut TestAppContext) -> (Screen, McpServerId, GroupId) {
    let (notes, saved) = server("Notes");
    let (personal, group) = personal();
    let settings = [new_network(), saved, group].concat();
    let mut screen = Screen::open(Page::Mcp, settings, cx);
    tell(&mut screen, status(notes, state));
    (screen, notes, personal)
}

fn tell(screen: &mut Screen, status: ServerStatus) {
    screen.runtime.mcp_servers = vec![status];
    screen.tell(Update::Message(FromServer::NetworkChanged));
}

fn call(id: u64, server: McpServerId, outcome: Outcome) -> RecordedCall {
    RecordedCall {
        id,
        at: Timestamp(0),
        chat: ChatId::generate(),
        group: None,
        worker: atlas(),
        tool: ToolId {
            server,
            tool: "search".to_owned(),
        },
        server_name: "Notes".to_owned(),
        asked: false,
        outcome,
        took_ms: None,
        node: Some(atlas()),
    }
}

/// The sign-in that the app asked for.
fn started(
    screen: &mut Screen,
    cx: &mut TestAppContext,
) -> (mcp::Request, oneshot::Sender<Answer>) {
    let (command, answer): Asked = screen.asked_one(cx);
    let Command::Mcp(request) = command else {
        panic!("not about MCP: {command:?}");
    };
    (request, answer)
}

fn answer_with_page(answer: oneshot::Sender<Answer>) {
    let address = "https://notes.example.com/sign-in".to_owned();
    let reply = mcp::Reply::SignInStarted { address };
    answer.send(Ok(Reply::Mcp(reply))).unwrap();
}

#[gpui_kit::test]
fn a_rule_is_changed_for_one_tool_and_one_group(cx: &mut TestAppContext) {
    let (mut screen, notes, personal) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    assert!(screen.sees("Connected", cx));

    screen.click("Choose Notes tools for Personal", cx);
    screen.choose("Edit a note: Deny", "Ask", cx);
    screen.click("Save", cx);
    assert!(screen.sees("Notes for Personal: Chosen for each tool", cx));
    assert!(screen.sees("Notes for No Group: Deny", cx));

    let changes = screen.saved(cx);
    let group: Group = read(&changes, &SettingId::Group(Some(personal)));
    let rules = BTreeMap::from([("edit".to_owned(), Rule::Ask)]);
    assert_eq!(group.tools, BTreeMap::from([(notes, rules)]));

    screen.click("Choose Notes tools for Personal", cx);
    screen.choose("Edit a note: Ask", "Deny", cx);
    screen.click("Save", cx);
    let changes = screen.saved(cx);
    let group: Group = read(&changes, &SettingId::Group(Some(personal)));
    let rules = BTreeMap::from([("edit".to_owned(), Rule::Deny)]);
    assert_eq!(group.tools, BTreeMap::from([(notes, rules)]));
}

#[gpui_kit::test]
fn every_tool_changes_also_those_that_a_search_hides(cx: &mut TestAppContext) {
    let (mut screen, notes, personal) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    screen.click("Choose Notes tools for Personal", cx);
    screen.click("Find a tool", cx);
    screen.write("SEARCH", cx);
    assert!(screen.sees("Search notes: Deny", cx));
    assert!(!screen.sees("Edit a note: Deny", cx));

    screen.choose("All tools: Deny", "Always allow", cx);
    screen.choose("Search notes: Always allow", "Ask", cx);
    assert!(screen.sees("All tools: Chosen for each tool", cx));
    screen.click("Save", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(Some(personal)));
    let rules = BTreeMap::from([("search".to_owned(), Rule::Ask)]);
    assert_eq!(group.tools, BTreeMap::from([(notes, rules)]));
    assert_eq!(group.server_rule(notes), Rule::Allow);

    screen.click("Choose Notes tools for Personal", cx);
    assert!(
        screen.sees("Edit a note: Always allow", cx),
        "no search is left"
    );
}

/// The new address that the app wants kept, and where to answer.
fn new_address(screen: &mut Screen, cx: &mut TestAppContext) -> (Secret, oneshot::Sender<Answer>) {
    let (command, answer) = screen.asked_one(cx);
    let Command::SetSecret(SecretChange::McpServer { secrets, .. }) = command else {
        panic!("not a secret of a server: {command:?}");
    };
    let secrets = secrets.unwrap();
    let address = secrets.address.clone().unwrap();
    let only_address = McpSecrets {
        address: secrets.address.clone(),
        ..McpSecrets::default()
    };
    assert_eq!(secrets, only_address);
    (address, answer)
}

#[gpui_kit::test]
fn a_server_gets_another_address_unless_runtime_refuses_it(cx: &mut TestAppContext) {
    let (notes, _) = server("Notes");
    let before = McpServer {
        name: "Notes".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses: true,
            client_id: Some("a-client".to_owned()),
            mentions: false,
        },
    };
    let saved = vec![set(SettingId::McpServer(notes), &before)];
    let mut screen = Screen::open(Page::Mcp, [new_network(), saved].concat(), cx);
    tell(&mut screen, status(notes, ServerState::Ready));
    screen.asked(cx);
    screen.click("More for Notes", cx);
    screen.click("Replace address", cx);
    screen.write("notes.example.org", cx);
    screen.press("enter", cx);
    let error = "Enter an address that starts with https:// or http://";
    assert!(screen.sees(error, cx));

    screen.press("ctrl-a", cx);
    screen.write("https://notes.example.org/mcp", cx);
    screen.press("enter", cx);
    let changed: McpServer = read(&screen.saved(cx), &SettingId::McpServer(notes));
    let kind = McpServerKind::Http {
        allow_private_addresses: false,
        client_id: None,
        mentions: false,
    };
    assert_eq!(changed.kind, kind);

    let (address, answer) = new_address(&mut screen, cx);
    assert_eq!(address.expose(), "https://notes.example.org/mcp");
    answer.send(refused("The address does not work")).unwrap();
    let restored: McpServer = read(&screen.saved(cx), &SettingId::McpServer(notes));
    let kind = McpServerKind::Http {
        allow_private_addresses: false,
        client_id: Some("a-client".to_owned()),
        mentions: false,
    };
    assert_eq!(restored.kind, kind, "nobody confirmed the address again");

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    screen.saved(cx);
    let (_, answer) = new_address(&mut screen, cx);
    screen.runtime.mcp_servers = vec![status(notes, ServerState::NeedsLogin)];
    answer.send(Ok(Reply::Done)).unwrap();
    let (request, _answer) = started(&mut screen, cx);
    assert!(matches!(request, mcp::Request::StartSignIn { server, .. } if server == notes));
}

#[gpui_kit::test]
fn a_rule_for_a_whole_server_is_said_to_apply_at_its_new_address(cx: &mut TestAppContext) {
    let (mut screen, _, _) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    screen.click("Choose Notes tools for Personal", cx);
    screen.choose("Edit a note: Deny", "Ask", cx);
    screen.click("Save", cx);
    screen.saved(cx);
    screen.click("More for Notes", cx);
    screen.click("Replace address", cx);
    let always = "This signs Notes out, and removes its token and headers. What each group may use stays the same.";
    assert!(screen.sees(always, cx));

    screen.click("Cancel", cx);
    screen.choose("Notes for Personal: Chosen for each tool", "Ask", cx);
    screen.saved(cx);
    screen.click("More for Notes", cx);
    screen.click("Replace address", cx);
    let with_rule = format!("{always} This also applies to every tool at the new address.");
    assert!(screen.sees(&with_rule, cx));
}

/// Adds a server whose address turns out to be private, and returns its ID.
fn add_private_server(screen: &mut Screen, cx: &mut TestAppContext) -> McpServerId {
    let changes = screen.saved(cx);
    let (SettingId::McpServer(id), _) = changes[0] else {
        panic!("not a server");
    };
    let (_, answer) = new_address(screen, cx);
    answer.send(Ok(Reply::Done)).unwrap();
    let host = "100.64.0.20".to_owned();
    let mut private = status(id, ServerState::PrivateAddress { host });
    private.tools = Vec::new();
    tell(screen, private);
    assert!(screen.asked(cx).is_empty());
    let text = "100.64.0.20 is on a private network. Runtime will send requests to it from atlas. If the address is wrong, they reach another device on that network.";
    assert!(screen.sees(text, cx));
    id
}

#[gpui_kit::test]
fn a_private_address_is_confirmed_or_corrected(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Mcp, new_network(), cx);
    screen.click("Add server", cx);
    screen.click("Name", cx);
    screen.write("Wiki", cx);
    screen.click("Address", cx);
    screen.write("https://100.64.0.20/mcp", cx);
    screen.click("Continue", cx);
    let first = add_private_server(&mut screen, cx);

    screen.click("Back", cx);
    assert_eq!(screen.saved(cx), vec![(SettingId::McpServer(first), None)]);
    screen.click("Continue", cx);
    let second = add_private_server(&mut screen, cx);
    assert_ne!(first, second);

    let back = screen.act(cx, |window, _| window.find_by_label("Back").focused());
    assert_eq!(back, Some(true), "Enter does not confirm by accident");
    screen.press("tab", cx);
    screen.press("enter", cx);
    let changed: McpServer = read(&screen.saved(cx), &SettingId::McpServer(second));
    let kind = McpServerKind::Http {
        allow_private_addresses: true,
        client_id: None,
        mentions: false,
    };
    assert_eq!(changed.name, "Wiki");
    assert_eq!(changed.kind, kind);
}

#[gpui_kit::test]
fn only_the_private_address_that_was_shown_is_confirmed(cx: &mut TestAppContext) {
    let private = |host: &str| ServerState::PrivateAddress {
        host: host.to_owned(),
    };
    let (mut screen, notes, _) = with_notes(private("100.64.0.20"), cx);
    screen.asked(cx);
    let text = |host: &str| {
        format!(
            "{host} is on a private network. Runtime will send requests to it from atlas. If the address is wrong, they reach another device on that network."
        )
    };
    assert!(screen.sees(&text("100.64.0.20"), cx));

    tell(&mut screen, status(notes, private("100.64.0.30")));
    assert!(screen.asked(cx).is_empty());
    screen.press("enter", cx);
    assert!(screen.asked(cx).is_empty(), "nothing is allowed");
}

#[gpui_kit::test]
fn going_back_to_a_typed_address_deletes_no_other_server(cx: &mut TestAppContext) {
    let (notes, saved) = server("Notes");
    let settings = [new_network(), saved].concat();
    let mut screen = Screen::open(Page::Mcp, settings, cx);
    screen.click("Add server", cx);
    screen.write("Wiki", cx);
    screen.click("Address", cx);
    screen.write("https://wiki.example.com/mcp", cx);
    screen.press("enter", cx);
    let changes = screen.saved(cx);
    let (_, answer) = new_address(&mut screen, cx);
    answer.send(Ok(Reply::Done)).unwrap();
    screen.asked(cx);

    screen.runtime.settings.remove(&changes[0].0);
    let host = "100.64.0.20".to_owned();
    tell(
        &mut screen,
        status(notes, ServerState::PrivateAddress { host }),
    );
    assert!(screen.asked(cx).is_empty());
    screen.click("Back", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Notes", cx));
}

#[gpui_kit::test]
fn nobody_signs_in_to_an_address_without_an_mcp_server(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::NeedsLogin, cx);
    screen.asked(cx);
    screen.click("More for Notes", cx);
    assert!(screen.sees("Sign in again", cx));
    screen.press("escape", cx);

    let reason = "There is no MCP server at this address".to_owned();
    tell(&mut screen, status(notes, ServerState::Invalid(reason)));
    screen.asked(cx);
    screen.click("More for Notes", cx);
    assert!(!screen.sees("Sign in again", cx));
    assert!(screen.sees("Replace address", cx));
}

#[gpui_kit::test]
fn a_server_keeps_the_name_that_was_typed(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    let typed = "Rezepte für die große Küche, 2. Fassung";
    screen.click("Add server", cx);
    screen.write(typed, cx);
    screen.click("Address", cx);
    screen.write("https://recipes.example.com/mcp", cx);
    screen.press("enter", cx);
    let changes = screen.saved(cx);
    let added: McpServer = read(&changes, &changes[0].0);
    assert_eq!(added.name, typed);
    let (_, answer) = new_address(&mut screen, cx);
    answer.send(Ok(Reply::Done)).unwrap();
    screen.asked(cx);
    assert!(screen.sees(typed, cx));

    screen.click_link("Notes", cx);
    screen.asked(cx);
    screen.click("More for Notes", cx);
    screen.click("Rename", cx);
    screen.press("ctrl-a", cx);
    screen.write("???", cx);
    screen.press("enter", cx);
    let renamed: McpServer = read(&screen.saved(cx), &SettingId::McpServer(notes));
    assert_eq!(renamed.name, "???");
    assert!(screen.sees("More for ???", cx));
}

#[gpui_kit::test]
fn a_server_needs_a_name_that_no_other_has(cx: &mut TestAppContext) {
    let (_, notes) = server("Notes");
    let (_, cafe) = server("Café");
    let settings = [new_network(), notes, cafe].concat();
    let mut screen = Screen::open(Page::Mcp, settings, cx);
    screen.click("Add server", cx);
    screen.write("  ", cx);
    screen.press("enter", cx);
    assert!(screen.sees("Enter a name", cx));

    screen.click("Name", cx);
    screen.press("ctrl-a", cx);
    screen.write("notes", cx);
    screen.press("enter", cx);
    let taken = "There is already a server called Notes. Enter another name";
    assert!(screen.sees(taken, cx));

    screen.click("Cancel", cx);
    screen.click_link("Notes", cx);
    screen.asked(cx);
    screen.click("More for Notes", cx);
    screen.click("Rename", cx);
    screen.press("ctrl-a", cx);
    screen.write("CAFÉ", cx);
    screen.press("enter", cx);
    let taken = "There is already a server called Café. Enter another name";
    assert!(screen.sees(taken, cx));
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_new_server_is_signed_in_to_and_its_tools_get_the_chosen_rule(cx: &mut TestAppContext) {
    let (personal, group) = personal();
    let settings = [new_network(), group].concat();
    let mut screen = Screen::open(Page::Mcp, settings, cx);
    screen.click("Add server", cx);
    screen.click("Continue", cx);
    assert!(screen.sees("Enter a name", cx));
    screen.click("Name", cx);
    screen.write("Wiki", cx);
    screen.click("Address", cx);
    screen.write("https://wiki.example.com/mcp", cx);
    screen.click("Every tool for Personal: Deny", cx);
    screen.click("Ask", cx);
    screen.click("Continue", cx);
    assert!(screen.sees("Wiki", cx));

    let changes = screen.saved(cx);
    let (SettingId::McpServer(wiki), _) = changes[0] else {
        panic!("not a server");
    };
    assert_eq!(changes.len(), 2, "No Group stays denied");
    let group: Group = read(&changes, &SettingId::Group(Some(personal)));
    assert_only_server_rule(&group, wiki, Rule::Ask);
    let (command, answer) = screen.asked_one(cx);
    let secrets = McpSecrets {
        address: Some(Secret::new("https://wiki.example.com/mcp")),
        ..McpSecrets::default()
    };
    let change = SecretChange::McpServer {
        server: wiki,
        secrets: Some(secrets),
    };
    assert_eq!(command, Command::SetSecret(change));
    answer.send(Ok(Reply::Done)).unwrap();

    let mut waiting = status(wiki, ServerState::NeedsLogin);
    waiting.tools = Vec::new();
    tell(&mut screen, waiting);
    let (request, answer) = started(&mut screen, cx);
    assert_eq!(
        request,
        mcp::Request::StartSignIn {
            server: wiki,
            return_address: RETURN_ADDRESS.to_owned(),
            more_permissions: Vec::new(),
            sign_in_for: None,
        }
    );
    answer_with_page(answer);
    let browser = screen.asked_for_browser(cx);
    assert!(screen.sees("Open sign-in page", cx));

    let returned = Secret::new(format!("{RETURN_ADDRESS}?code=a-code"));
    browser.send(returned.clone()).unwrap();
    let (request, answer) = started(&mut screen, cx);
    let finish = mcp::Request::FinishSignIn {
        server: wiki,
        returned_to: returned,
    };
    assert_eq!(request, finish);
    screen.runtime.mcp_servers = vec![status(wiki, ServerState::Ready)];
    answer.send(Ok(Reply::Mcp(mcp::Reply::Done))).unwrap();

    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Wiki for Personal: Ask", cx));
    assert!(!screen.sees("Open sign-in page", cx));
}

#[gpui_kit::test]
fn an_expired_login_is_renewed_with_a_pasted_address(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::NeedsLogin, cx);
    screen.asked(cx);
    assert!(screen.sees("Login expired", cx));
    assert!(screen.sees("Chats can't use Notes until you sign in again.", cx));

    screen.click("Sign in", cx);
    let (_, answer) = started(&mut screen, cx);
    answer_with_page(answer);
    let _browser = screen.asked_for_browser(cx);
    screen.click("Finish", cx);
    assert!(screen.sees("Paste the address the browser ended on", cx));

    screen.click(
        "Opened it on another device? Paste the address it ended on",
        cx,
    );
    screen.write("http://127.0.0.1:4790/callback?code=old", cx);
    screen.press("enter", cx);
    let (request, answer) = started(&mut screen, cx);
    assert!(matches!(request, mcp::Request::FinishSignIn { .. }));
    answer.send(refused("The sign-in was refused")).unwrap();
    assert!(screen.sees("The sign-in was refused", cx));
    let _browser = screen.asked_for_browser(cx);

    screen.click("Cancel", cx);
    let (request, _answer) = started(&mut screen, cx);
    assert_eq!(request, mcp::Request::CancelSignIn { server: notes });
}

#[gpui_kit::test]
fn a_server_that_takes_no_new_apps_asks_for_a_client_id(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::NeedsLogin, cx);
    screen.asked(cx);
    screen.click("Sign in", cx);
    let (_, answer) = started(&mut screen, cx);
    let needs_client = mcp::Reply::NeedsClient {
        return_address: RETURN_ADDRESS.to_owned(),
    };
    answer.send(Ok(Reply::Mcp(needs_client))).unwrap();
    assert!(screen.sees("Copy redirect address", cx));

    screen.write("an-id", cx);
    screen.click("Client secret, if it gave you one", cx);
    screen.write("a-secret", cx);
    let renamed = McpServer {
        name: "Wiki".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses: false,
            client_id: None,
            mentions: false,
        },
    };
    let (setting, value) = set(SettingId::McpServer(notes), &renamed);
    screen.runtime.settings.insert(setting, value.unwrap());
    screen.read_again(cx);
    screen.click("Continue", cx);

    let (command, answer) = screen.asked_one(cx);
    let change = SecretChange::McpClient {
        server: notes,
        secret: Some(Secret::new("a-secret")),
    };
    assert_eq!(command, Command::SetSecret(change));
    answer.send(Ok(Reply::Done)).unwrap();
    let saved: McpServer = read(&screen.saved(cx), &SettingId::McpServer(notes));
    let McpServerKind::Http { client_id, .. } = saved.kind else {
        panic!("not at an address");
    };
    assert_eq!(client_id.as_deref(), Some("an-id"));
    assert_eq!(saved.name, "Wiki", "the other machine's change stays");
    let (request, _answer) = started(&mut screen, cx);
    assert!(matches!(request, mcp::Request::StartSignIn { .. }));
}

/// Notes with a client ID that it refuses, and with a saved client secret.
fn with_refused_client(cx: &mut TestAppContext) -> (Screen, McpServerId) {
    let (mut screen, notes, _) = with_notes(ServerState::NeedsLogin, cx);
    let server = McpServer {
        name: "Notes".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses: false,
            client_id: Some("wrong-id".to_owned()),
            mentions: false,
        },
    };
    let (setting, value) = set(SettingId::McpServer(notes), &server);
    screen.runtime.settings.insert(setting, value.unwrap());
    let refused = ServerStatus {
        is_client_refused: true,
        has_client_secret: true,
        ..status(notes, ServerState::NeedsLogin)
    };
    tell(&mut screen, refused);
    screen.asked(cx);
    screen.choose("More for Notes", "Sign in again", cx);
    (screen, notes)
}

#[gpui_kit::test]
fn a_refused_client_id_is_corrected_instead_of_signing_in_with_it(cx: &mut TestAppContext) {
    let (mut screen, notes) = with_refused_client(cx);
    let refused = "Notes doesn't know this client ID. Copy it again from Notes.";
    assert!(screen.sees(refused, cx));
    assert!(screen.asked(cx).is_empty());

    screen.click("Client ID", cx);
    screen.press("ctrl-a", cx);
    screen.write("right-id", cx);
    screen.press("enter", cx);
    let changes = screen.saved(cx);
    assert_eq!(changes.len(), 1, "the saved secret stays");
    assert_eq!(changes[0].0, SettingId::McpServer(notes));
}

#[gpui_kit::test]
fn a_client_secret_is_replaced_without_the_address(cx: &mut TestAppContext) {
    let (mut screen, server) = with_refused_client(cx);
    screen.click("Client secret, if it gave you one", cx);
    screen.press("ctrl-a", cx);
    screen.write("new-secret", cx);
    screen.press("enter", cx);
    let (command, _answer) = screen.asked_one(cx);
    let secret = Some(Secret::new("new-secret"));
    let change = SecretChange::McpClient { server, secret };
    assert_eq!(command, Command::SetSecret(change));
}

#[gpui_kit::test]
fn an_emptied_client_secret_is_removed(cx: &mut TestAppContext) {
    let (mut screen, server) = with_refused_client(cx);
    screen.click("Client secret, if it gave you one", cx);
    screen.press("ctrl-a", cx);
    screen.press("backspace", cx);
    screen.press("enter", cx);
    let (command, _answer) = screen.asked_one(cx);
    let secret = None;
    let change = SecretChange::McpClient { server, secret };
    assert_eq!(command, Command::SetSecret(change));
}

#[gpui_kit::test]
fn an_address_is_shown_as_runtime_tells_it(cx: &mut TestAppContext) {
    let (mut screen, _, _) = with_notes(ServerState::Ready, cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Address: notes.example.com/mcp?key=", cx));
}

#[gpui_kit::test]
fn a_wrong_client_id_is_corrected_before_signing_in(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::NeedsLogin, cx);
    screen.asked(cx);
    screen.click("More for Notes", cx);
    assert!(screen.sees("Replace address", cx));
    assert!(!screen.sees("Change client ID", cx), "no ID was entered");
    screen.press("escape", cx);

    let with_id = |client_id: &str| McpServer {
        name: "Notes".to_owned(),
        kind: McpServerKind::Http {
            allow_private_addresses: false,
            client_id: Some(client_id.to_owned()),
            mentions: false,
        },
    };
    let (setting, value) = set(SettingId::McpServer(notes), &with_id("wrong-id"));
    screen.runtime.settings.insert(setting, value.unwrap());
    screen.read_again(cx);
    screen.choose("More for Notes", "Change client ID", cx);
    assert!(screen.sees("Client ID", cx));
    screen.click("Client ID", cx);
    screen.press("ctrl-a", cx);
    screen.write("right-id", cx);
    screen.press("enter", cx);

    let saved: McpServer = read(&screen.saved(cx), &SettingId::McpServer(notes));
    assert_eq!(saved, with_id("right-id"));
    let (request, _answer) = started(&mut screen, cx);
    assert!(matches!(request, mcp::Request::StartSignIn { .. }));
}

#[gpui_kit::test]
fn a_token_is_saved_instead_of_a_sign_in(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::NeedsLogin, cx);
    screen.asked(cx);
    screen.click("Sign in", cx);
    let (_, answer) = started(&mut screen, cx);
    answer.send(refused("This server has no sign-in")).unwrap();
    assert!(screen.sees("This server has no sign-in", cx));

    screen.click("Use a token instead", cx);
    let (request, _answer) = started(&mut screen, cx);
    assert_eq!(request, mcp::Request::CancelSignIn { server: notes });
    assert!(!screen.sees("Address", cx));
    enter_token(&mut screen, notes, cx);
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees("Token", cx));
}

/// The page of a server that offers instructions and waits for a sign-in. Maybe it sent
/// some before.
fn with_rulebook(
    has_saved_instructions: bool,
    cx: &mut TestAppContext,
) -> (Screen, McpServerId, GroupId) {
    let (rulebook, saved) = server("Rulebook");
    let (personal, group) = personal();
    let settings = [new_network(), saved, group].concat();
    let mut screen = Screen::open(Page::Mcp, settings, cx);
    let offers = ServerStatus {
        offers_instructions: true,
        has_saved_instructions,
        ..status(rulebook, ServerState::NeedsLogin)
    };
    tell(&mut screen, offers);
    screen.asked(cx);
    screen.click("Sign in", cx);
    (screen, rulebook, personal)
}

const PUBLIC_KEY: &str =
    r#"{"kty":"OKP","crv":"Ed25519","x":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#;

fn tell_identity(screen: &mut Screen, cx: &mut TestAppContext) {
    let (command, answer) = screen.asked_one(cx);
    assert_eq!(command, Command::NetworkIdentity);
    let identity = NetworkIdentity {
        id: "a-network".to_owned(),
        machine: atlas(),
        key: RawJson::parse(PUBLIC_KEY.to_owned()).unwrap(),
    };
    answer.send(Ok(Reply::NetworkIdentity(identity))).unwrap();
    assert!(screen.asked(cx).is_empty());
}

/// Types into the focused field of a token, which is all that is then saved.
fn enter_token(screen: &mut Screen, server: McpServerId, cx: &mut TestAppContext) {
    screen.write("a-token", cx);
    screen.press("enter", cx);
    let (command, answer) = screen.asked_one(cx);
    let token = Some(Secret::new("a-token"));
    let change = SecretChange::McpToken { server, token };
    assert_eq!(command, Command::SetSecret(change));
    answer.send(Ok(Reply::Done)).unwrap();
}

#[gpui_kit::test]
fn a_server_with_instructions_is_connected_for_all_groups_with_the_identity_of_the_network(
    cx: &mut TestAppContext,
) {
    let (mut screen, rulebook, _) = with_rulebook(false, cx);
    tell_identity(&mut screen, cx);
    assert!(screen.sees("Access: All groups", cx));
    assert!(!screen.sees("Reconnect", cx));

    let copied =
        |cx: &mut TestAppContext| cx.read_from_clipboard().and_then(|copied| copied.text());
    screen.click("Copy Network ID", cx);
    assert_eq!(copied(cx).as_deref(), Some("a-network"));
    screen.click("Copy Public key (JWK)", cx);
    assert_eq!(copied(cx).as_deref(), Some(PUBLIC_KEY));

    screen.click("Connect", cx);
    assert!(screen.sees("Enter the token", cx));
    screen.click("Connection token", cx);
    enter_token(&mut screen, rulebook, cx);
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees("Connection token", cx));
}

#[gpui_kit::test]
fn a_server_with_instructions_is_connected_for_a_single_group_like_any_other_server(
    cx: &mut TestAppContext,
) {
    let (mut screen, rulebook, _) = with_rulebook(false, cx);
    tell_identity(&mut screen, cx);
    screen.choose("Access: All groups", "Personal", cx);
    let (request, answer) = started(&mut screen, cx);
    assert!(matches!(request, mcp::Request::StartSignIn { server, .. } if server == rulebook));
    answer_with_page(answer);
    let _browser = screen.asked_for_browser(cx);
    assert!(screen.sees("Access: Personal", cx));
    assert!(screen.sees("Open sign-in page", cx));
    assert!(!screen.sees("Network ID", cx));

    screen.choose("Access: Personal", "All groups", cx);
    let (request, _answer) = started(&mut screen, cx);
    assert_eq!(request, mcp::Request::CancelSignIn { server: rulebook });
    assert!(screen.sees("Network ID", cx));
}

#[gpui_kit::test]
fn reconnecting_a_server_keeps_its_saved_instructions(cx: &mut TestAppContext) {
    let (mut screen, rulebook, _) = with_rulebook(true, cx);
    tell_identity(&mut screen, cx);
    let text = "Rulebook disconnected this network. Chats still use the last saved instructions. Reconnect to receive updates.";
    assert!(screen.sees(text, cx));
    assert!(screen.sees("Reconnect", cx));

    enter_token(&mut screen, rulebook, cx);
    assert!(screen.asked(cx).is_empty(), "no setting changes");
}

#[gpui_kit::test]
fn the_identity_of_the_network_is_asked_for_again_after_a_failure(cx: &mut TestAppContext) {
    let (mut screen, _, _) = with_rulebook(false, cx);
    let (_, answer) = screen.asked_one(cx);
    answer
        .send(refused("The network signing key cannot be read"))
        .unwrap();
    assert!(screen.sees("The network signing key cannot be read", cx));

    screen.click("Try again", cx);
    tell_identity(&mut screen, cx);
    assert!(!screen.sees("The network signing key cannot be read", cx));
    assert!(screen.sees("Connect", cx));
}

#[gpui_kit::test]
fn a_server_without_instructions_is_not_asked_whose_chats_use_it(cx: &mut TestAppContext) {
    let (named_like_one, saved) = server("Artefacts");
    let settings = [new_network(), saved].concat();
    let mut screen = Screen::open(Page::Mcp, settings, cx);
    tell(&mut screen, status(named_like_one, ServerState::NeedsLogin));
    screen.asked(cx);
    screen.click("Sign in", cx);
    let (request, _answer) = started(&mut screen, cx);
    assert!(matches!(request, mcp::Request::StartSignIn { .. }));
    assert!(!screen.sees("Access: All groups", cx));
}

#[gpui_kit::test]
fn more_access_is_asked_for_once_and_only_given_by_signing_in(cx: &mut TestAppContext) {
    let wanted = ServerState::NeedsPermissions {
        permissions: vec!["notes:write".to_owned()],
        tool: Some("edit".to_owned()),
    };
    let (mut screen, notes, _) = with_notes(wanted.clone(), cx);
    screen.asked(cx);
    assert!(screen.sees("Not now", cx));
    screen.click("Not now", cx);
    tell(&mut screen, status(notes, wanted));
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees("Not now", cx));

    screen.click_link("Notes", cx);
    screen.asked(cx);
    screen.click("Open sign-in page", cx);
    let (request, _answer) = started(&mut screen, cx);
    let mcp::Request::StartSignIn {
        more_permissions, ..
    } = request
    else {
        panic!("not a sign-in: {request:?}");
    };
    assert_eq!(more_permissions, ["notes:write"]);
}

#[gpui_kit::test]
fn calls_are_listed_and_narrowed_down(cx: &mut TestAppContext) {
    let (mut screen, notes, personal) = with_notes(ServerState::Ready, cx);
    let mut of_personal = call(1, notes, Outcome::Rejected);
    of_personal.group = Some(personal);
    screen.runtime.calls = vec![call(2, notes, Outcome::Succeeded), of_personal];
    screen.asked(cx);
    screen.click("Calls", cx);
    screen.asked(cx);
    let done = "Thu 1 Jan 00:00:00 UTC, Notes, Search notes, No Group, atlas, Done";
    let rejected = "Thu 1 Jan 00:00:00 UTC, Notes, Search notes, Personal, atlas, Rejected by you";
    assert!(screen.sees(done, cx));
    assert!(screen.sees(rejected, cx));

    screen.click("Group: All groups", cx);
    screen.click("Personal", cx);
    screen.asked(cx);
    assert!(!screen.sees(done, cx));
    assert!(screen.sees(rejected, cx));
}

#[gpui_kit::test]
fn older_calls_are_read_when_the_list_ends(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::Ready, cx);
    let calls = (1..=101).rev();
    screen.runtime.calls = calls
        .map(|id| call(id, notes, Outcome::Succeeded))
        .collect();
    screen.runtime.calls.last_mut().unwrap().outcome = Outcome::Denied;
    screen.asked(cx);
    screen.click("Calls", cx);
    screen.asked(cx);
    let oldest = "Thu 1 Jan 00:00:00 UTC, Notes, Search notes, No Group, atlas, Denied";
    assert!(!screen.sees(oldest, cx));

    for _ in 0..2 {
        screen.scroll("list-of-calls", -10_000., cx);
        screen.asked(cx);
    }

    assert!(screen.sees(oldest, cx));
}

/// The questions for calls that the test has to answer, in the order they came.
fn asked_for_calls<const N: usize>(
    screen: &mut Screen,
    cx: &mut TestAppContext,
) -> [(CallFilter, oneshot::Sender<Answer>); N] {
    let asked = screen.asked(cx).into_iter();
    let calls = asked.map(|(command, answer)| {
        let Command::Mcp(mcp::Request::ListCalls(filter)) = command else {
            panic!("not about calls: {command:?}");
        };
        (filter, answer)
    });
    let calls: Vec<_> = calls.collect();
    let count = calls.len();
    let calls: Result<[_; N], _> = calls.try_into();
    calls.unwrap_or_else(|_| panic!("{count} questions for calls, not {N}"))
}

/// Answers with the list of all nodes. Nobody may be waiting for it any more.
fn answer_for_all(
    answer: oneshot::Sender<Answer>,
    calls: Vec<RecordedCall>,
    missing: Vec<MissingCalls>,
) {
    let reply = mcp::Reply::NetworkCalls { calls, missing };
    drop(answer.send(Ok(Reply::Mcp(reply))));
}

/// Answers with the list of one node. Nobody may be waiting for it any more.
fn answer_for_one(answer: oneshot::Sender<Answer>, mut calls: Vec<RecordedCall>) {
    for call in &mut calls {
        call.node = None;
    }

    drop(answer.send(Ok(Reply::Mcp(mcp::Reply::Calls(calls)))));
}

fn node(name: &str) -> MachineId {
    MachineId::new(format!("{name}-id"))
}

fn add_nodes(screen: &mut Screen, names: &[&str], cx: &mut TestAppContext) {
    for name in names {
        let summary = MachineSummary {
            machine: node(name),
            name: (*name).to_owned(),
            is_this_machine: false,
            ..atlas_summary()
        };
        screen.runtime.machines.push(summary);
        let machine = Machine {
            name: (*name).to_owned(),
            role: MachineRole::ControlPlane,
            can_change_settings: true,
            vnc: false,
        };
        let id = SettingId::Machine(node(name));
        screen.change_elsewhere(id, &machine);
    }

    screen.read_again(cx);
}

fn missing(reason: MissingReason, names: &[&str]) -> Vec<MissingCalls> {
    let missing = names.iter().map(|name| MissingCalls {
        node: node(name),
        reason,
    });
    missing.collect()
}

/// What the page says as its status.
fn statuses(screen: &Screen, cx: &mut TestAppContext) -> Vec<String> {
    screen.act(cx, |window, _| {
        let statuses = window.find_all_by_role(Role::Status).into_iter();
        let labels = statuses.filter_map(|element| element.label().map(str::to_owned));
        labels.collect()
    })
}

/// A call that was made this many seconds into 1970, and the name of its row.
fn call_at(second: u64, id: u64, server: McpServerId, name: &str) -> (RecordedCall, String) {
    let mut made = call(id, server, Outcome::Succeeded);
    made.at = Timestamp(second * 1000);
    made.node = Some(if name == "atlas" { atlas() } else { node(name) });
    made.worker = made.node.clone().unwrap();
    let label =
        format!("Thu 1 Jan 00:00:{second:02} UTC, Notes, Search notes, No Group, {name}, Done");
    (made, label)
}

#[gpui_kit::test]
fn calls_of_one_node_show_at_once_and_those_of_all_replace_them_in_place(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::Ready, cx);
    add_nodes(&mut screen, &["orion"], cx);
    screen.asked(cx);
    screen.runtime.holds_calls = true;
    screen.click("Calls", cx);
    let [(first, at_once), (second, for_all)] = asked_for_calls(&mut screen, cx);
    assert_eq!(first.pages, None);
    assert_eq!(second.pages, Some(CallPages::Network(None)));

    let of_atlas = (1..=40).rev().map(|id| call_at(id, id, notes, "atlas"));
    let (of_atlas, labels): (Vec<_>, Vec<_>) = of_atlas.unzip();
    answer_for_one(at_once, of_atlas.clone());
    assert!(screen.sees(&labels[0], cx));
    assert!(statuses(&screen, cx).is_empty());

    screen.scroll("list-of-calls", -420., cx);
    let kept = &labels[15];
    let before = screen.act(cx, |window, _| window.find_by_label(kept).bounds());
    let of_orion = (36..=40).rev();
    let of_orion = of_orion.map(|id| call_at(id + 5, id, notes, "orion"));
    let (mut all, newer): (Vec<_>, Vec<_>) = of_orion.unzip();
    all.extend(of_atlas);
    answer_for_all(for_all, all, Vec::new());

    let after = screen.act(cx, |window, _| window.find_by_label(kept).bounds());
    assert_eq!(after, before);
    screen.scroll("list-of-calls", 10_000., cx);
    assert!(screen.sees(&newer[0], cx));
    assert!(screen.sees(&labels[0], cx), "both have the ID 40");
}

#[gpui_kit::test]
fn nodes_without_calls_are_named_and_try_again_is_for_those_that_did_not_answer(
    cx: &mut TestAppContext,
) {
    let (mut screen, notes, _) = with_notes(ServerState::Ready, cx);
    add_nodes(&mut screen, &["orion", "willow", "birch", "cedar"], cx);
    screen.asked(cx);
    screen.runtime.calls = vec![call(1, notes, Outcome::Succeeded)];
    screen.runtime.missing = missing(MissingReason::OlderVersion, &["orion"]);
    screen.click("Calls", cx);
    screen.asked(cx);
    let older = "Calls from orion are missing. Update Mycelium Runtime there.";
    assert_eq!(statuses(&screen, cx), [older]);
    assert!(!screen.sees("Try again", cx));

    screen.runtime.missing = missing(MissingReason::OlderVersion, &["orion", "willow"]);
    screen.click_link("Calls", cx);
    screen.asked(cx);
    let older = "Calls from orion and willow are missing. Update Mycelium Runtime there.";
    assert_eq!(statuses(&screen, cx), [older]);

    let all = ["orion", "willow", "birch", "cedar", "atlas"];
    screen.runtime.missing = missing(MissingReason::NotAnswered, &all);
    screen.click_link("Calls", cx);
    screen.asked(cx);
    let unanswered =
        "Calls from orion, willow and 3 others are missing, because they did not answer.";
    assert_eq!(statuses(&screen, cx), [unanswered]);

    let older = missing(MissingReason::OlderVersion, &["orion"]);
    let unanswered = missing(MissingReason::NotAnswered, &["willow", "birch", "cedar"]);
    screen.runtime.missing = [older, unanswered].concat();
    screen.click_link("Calls", cx);
    screen.asked(cx);
    let unanswered = "Calls from willow, birch and cedar are missing, because they did not answer.";
    let older = "Calls from orion are missing. Update Mycelium Runtime there.";
    assert_eq!(statuses(&screen, cx), [unanswered, older]);

    screen.runtime.missing = missing(MissingReason::NotAnswered, &["orion"]);
    screen.click_link("Calls", cx);
    screen.asked(cx);
    let unanswered = "Calls from orion are missing, because it did not answer.";
    assert_eq!(statuses(&screen, cx), [unanswered]);

    screen.runtime.holds_calls = true;
    screen.click("Try again", cx);
    let [(asked, answer)] = asked_for_calls(&mut screen, cx);
    assert_eq!(asked.pages, Some(CallPages::Network(None)));
    assert_eq!(statuses(&screen, cx), [unanswered]);
    answer_for_all(answer, screen.runtime.calls.clone(), Vec::new());
    assert!(statuses(&screen, cx).is_empty());
    assert!(!screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn an_empty_list_says_only_what_it_knows(cx: &mut TestAppContext) {
    let (mut screen, _, _) = with_notes(ServerState::Ready, cx);
    add_nodes(&mut screen, &["orion"], cx);
    screen.asked(cx);
    screen.runtime.holds_calls = true;
    screen.click("Calls", cx);
    let [(_, at_once), (_, for_all)] = asked_for_calls(&mut screen, cx);
    answer_for_one(at_once, Vec::new());
    assert!(!screen.sees("There are no calls yet", cx));
    answer_for_all(for_all, Vec::new(), Vec::new());
    assert!(screen.sees("There are no calls yet", cx));

    screen.runtime.holds_calls = false;
    screen.runtime.missing = missing(MissingReason::NotAnswered, &["orion"]);
    screen.click_link("Calls", cx);
    screen.asked(cx);
    assert!(screen.sees("No calls on the other nodes", cx));
    assert!(!screen.sees("There are no calls yet", cx));

    screen.runtime.missing = missing(MissingReason::NotAnswered, &["atlas", "orion"]);
    screen.click_link("Calls", cx);
    screen.asked(cx);
    assert!(!screen.sees("No calls on the other nodes", cx));
    assert!(!screen.sees("There are no calls yet", cx));

    screen.runtime.missing = missing(MissingReason::OnlyItsOwn, &["orion"]);
    screen.click_link("Calls", cx);
    screen.asked(cx);
    let only =
        "Only calls of orion are shown. Update Mycelium Runtime there to see those of all nodes.";
    assert_eq!(statuses(&screen, cx), [only]);
    assert!(!screen.sees("No calls on the other nodes", cx));
    assert!(!screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn older_pages_are_asked_after_the_last_call_and_keep_the_missing_nodes(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::Ready, cx);
    add_nodes(&mut screen, &["orion", "willow"], cx);
    screen.asked(cx);
    let calls = (2..=101).rev();
    screen.runtime.calls = calls
        .map(|id| call(id, notes, Outcome::Succeeded))
        .collect();
    screen.runtime.missing = missing(MissingReason::NotAnswered, &["orion"]);
    screen.click("Calls", cx);
    screen.asked(cx);

    screen.runtime.holds_calls = true;
    screen.scroll("list-of-calls", -10_000., cx);
    screen.scroll("list-of-calls", -10_000., cx);
    let [(asked, answer)] = asked_for_calls(&mut screen, cx);
    let last = CallPosition {
        at: Timestamp(0),
        node: atlas(),
        id: 2,
    };
    assert_eq!(asked.pages, Some(CallPages::Network(Some(last))));

    let unanswered = missing(MissingReason::NotAnswered, &["orion"]);
    let older = missing(MissingReason::OlderVersion, &["willow"]);
    let oldest = call(1, notes, Outcome::Denied);
    answer_for_all(answer, vec![oldest], [unanswered, older].concat());

    let unanswered = "Calls from orion are missing, because it did not answer.";
    let older = "Calls from willow are missing. Update Mycelium Runtime there.";
    assert_eq!(statuses(&screen, cx), [unanswered, older]);
    screen.scroll("list-of-calls", -10_000., cx);
    let oldest = "Thu 1 Jan 00:00:00 UTC, Notes, Search notes, No Group, atlas, Denied";
    assert!(screen.sees(oldest, cx));
}

#[gpui_kit::test]
fn a_late_answer_for_an_earlier_filter_is_not_shown(cx: &mut TestAppContext) {
    let (mut screen, notes, personal) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    screen.runtime.holds_calls = true;
    screen.click("Calls", cx);
    let [(_, earlier_at_once), (_, earlier_for_all)] = asked_for_calls(&mut screen, cx);
    screen.click("Group: All groups", cx);
    screen.click("Personal", cx);
    let [(_, at_once), (_, for_all)] = asked_for_calls(&mut screen, cx);

    let (of_no_group, no_group_label) = call_at(1, 1, notes, "atlas");
    answer_for_one(earlier_at_once, vec![of_no_group.clone()]);
    answer_for_all(earlier_for_all, vec![of_no_group.clone()], Vec::new());
    assert!(!screen.sees(&no_group_label, cx));

    let (mut of_personal, _) = call_at(2, 2, notes, "atlas");
    of_personal.group = Some(personal);
    answer_for_all(for_all, vec![of_personal], Vec::new());
    answer_for_one(at_once, vec![of_no_group]);

    let shown = "Thu 1 Jan 00:00:02 UTC, Notes, Search notes, Personal, atlas, Done";
    assert!(screen.sees(shown, cx));
    assert!(!screen.sees(&no_group_label, cx));
}

#[gpui_kit::test]
fn a_group_gets_one_rule_for_a_server_or_one_for_each_tool(cx: &mut TestAppContext) {
    let (notes, saved) = server("Notes");
    let settings = [new_network(), saved].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    tell(&mut screen, status(notes, ServerState::Ready));
    screen.asked(cx);
    screen.click("Notes: Deny", cx);
    screen.click("Always allow", cx);
    let changes = screen.saved(cx);
    let group: Group = read(&changes, &SettingId::Group(None));
    assert_only_server_rule(&group, notes, Rule::Allow);

    screen.click("Choose Notes tools", cx);
    screen.click("Edit a note: Always allow", cx);
    screen.click("Deny", cx);
    screen.click("Save", cx);
    let changes = screen.saved(cx);
    let group: Group = read(&changes, &SettingId::Group(None));
    let rules = BTreeMap::from([("edit".to_owned(), Rule::Deny)]);
    assert_eq!(group.tools[&notes], rules);
    assert_eq!(group.server_rule(notes), Rule::Allow);
    assert!(screen.sees("Notes: Chosen for each tool", cx));

    screen.choose("Notes: Chosen for each tool", "Ask", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    assert_only_server_rule(&group, notes, Rule::Ask);
}

#[gpui_kit::test]
fn tools_with_the_same_rule_make_no_rule_for_the_server(cx: &mut TestAppContext) {
    let (notes, saved) = server("Notes");
    let mut group = no_group();
    let rules = ["edit", "search"].map(|tool| (tool.to_owned(), Rule::Allow));
    group.tools.insert(notes, rules.into());
    let group = vec![set(SettingId::Group(None), &group)];
    let settings = [new_network(), saved, group].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    tell(&mut screen, status(notes, ServerState::Ready));
    screen.asked(cx);
    assert!(screen.sees("Notes: Chosen for each tool", cx));

    screen.click("Choose Notes tools", cx);
    screen.choose("Edit a note: Always allow", "Ask", cx);
    screen.click("Save", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    let rules = [("edit", Rule::Ask), ("search", Rule::Allow)];
    let rules = rules.map(|(tool, rule)| (tool.to_owned(), rule));
    assert_eq!(group.tools[&notes], BTreeMap::from(rules));
    assert!(group.server_rules.is_empty());
}

#[gpui_kit::test]
fn a_server_that_a_person_denies_is_saved_as_denied(cx: &mut TestAppContext) {
    let (notes, saved) = server("Notes");
    let mut group = no_group();
    group.server_rules.insert(notes, Rule::Ask);
    let group = vec![set(SettingId::Group(None), &group)];
    let settings = [new_network(), saved, group].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    tell(&mut screen, status(notes, ServerState::Ready));
    screen.asked(cx);

    screen.choose("Notes: Ask", "Deny", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    assert_only_server_rule(&group, notes, Rule::Deny);
}

#[gpui_kit::test]
fn a_tool_that_a_person_denies_is_saved_as_denied(cx: &mut TestAppContext) {
    let (notes, saved) = server("Notes");
    let mut group = no_group();
    let rules = BTreeMap::from([("search".to_owned(), Rule::Allow)]);
    group.tools.insert(notes, rules);
    let group = vec![set(SettingId::Group(None), &group)];
    let settings = [new_network(), saved, group].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    tell(&mut screen, status(notes, ServerState::Ready));
    screen.asked(cx);

    screen.click("Choose Notes tools", cx);
    screen.choose("Search notes: Always allow", "Deny", cx);
    screen.click("Save", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    let rules = BTreeMap::from([("search".to_owned(), Rule::Deny)]);
    assert_eq!(group.tools, BTreeMap::from([(notes, rules)]));
    assert!(group.server_rules.is_empty());
}

#[gpui_kit::test]
fn the_rule_of_a_tool_that_is_gone_shows_until_it_is_cleared(cx: &mut TestAppContext) {
    let (notes, saved) = server("Notes");
    let mut group = no_group();
    let rules = BTreeMap::from([("share".to_owned(), Rule::Allow)]);
    group.tools.insert(notes, rules);
    let group = vec![set(SettingId::Group(None), &group)];
    let settings = [new_network(), saved, group].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    tell(&mut screen, status(notes, ServerState::Ready));
    screen.asked(cx);
    assert!(screen.sees("Notes: Chosen for each tool", cx));

    screen.click("Choose Notes tools", cx);
    assert!(screen.sees("Edit a note: Deny", cx));
    screen.choose("All tools: Chosen for each tool", "Deny", cx);
    screen.click("Save", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    assert!(group.tools.is_empty());
    assert!(screen.sees("Notes: Deny", cx));
}

/// A server that has never said which tools it has.
fn out_of_reach(server: McpServerId) -> ServerStatus {
    let reason = "It does not answer".to_owned();
    let mut status = status(server, ServerState::Unreachable(reason));
    status.tools = Vec::new();
    status
}

#[gpui_kit::test]
fn a_group_gets_a_rule_for_every_tool_before_the_server_connects(cx: &mut TestAppContext) {
    let (notes, saved) = server("Notes");
    let settings = [new_network(), saved].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    tell(&mut screen, out_of_reach(notes));
    screen.asked(cx);
    assert!(screen.sees("Notes: Can't be reached", cx));

    screen.choose("Notes: Deny", "Ask", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    assert_only_server_rule(&group, notes, Rule::Ask);
    assert!(screen.sees("Notes: Ask", cx));

    tell(&mut screen, status(notes, ServerState::Ready));
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Notes: Ask", cx));
    assert!(!screen.sees("Notes: Can't be reached", cx));

    screen.click("Choose Notes tools", cx);
    screen.choose("Edit a note: Ask", "Deny", cx);
    screen.click("Save", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    assert_eq!(group.tool_rule(notes, "edit", None), Rule::Deny);
    assert_eq!(group.tool_rule(notes, "search", None), Rule::Ask);
    assert!(screen.sees("Notes: Chosen for each tool", cx));
}

#[gpui_kit::test]
fn a_rule_for_every_tool_replaces_the_earlier_rules(cx: &mut TestAppContext) {
    let (notes, saved) = server("Notes");
    let mut group = no_group();
    let rules = BTreeMap::from([("search".to_owned(), Rule::Allow)]);
    group.tools.insert(notes, rules);
    let group = vec![set(SettingId::Group(None), &group)];
    let settings = [new_network(), saved, group].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    tell(&mut screen, out_of_reach(notes));
    screen.asked(cx);

    screen.choose("Notes: Chosen for each tool", "Ask", cx);
    assert!(screen.sees("Notes: Ask", cx));
    let (_, answer) = screen.asked_one(cx);
    answer.send(refused("Another change came first")).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Notes: Chosen for each tool", cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    assert_only_server_rule(&group, notes, Rule::Ask);
}

#[gpui_kit::test]
fn a_group_leads_to_the_page_of_a_server_that_is_not_connected(cx: &mut TestAppContext) {
    let (_, notes) = server("Notes");
    let (wiki, saved) = server("Wiki");
    let settings = [new_network(), notes, saved].concat();
    let mut screen = Screen::open(Page::Groups, settings, cx);
    tell(&mut screen, out_of_reach(wiki));
    screen.asked(cx);
    screen.click("Wiki: Can't be reached", cx);
    screen.asked(cx);
    assert!(screen.sees("Chats can't use Wiki: It does not answer", cx));
}

/// Does what `runtime_app mcp <McpServerId>` asks for.
fn start_at(id: McpServerId, screen: &mut Screen, cx: &mut TestAppContext) {
    let start = Start::from_arguments(&["mcp".to_owned(), id.to_string()]).unwrap();
    let view = screen.view.clone();
    screen.act(cx, |window, cx| {
        view.update(cx, |view, cx| view.show(start, window, cx));
    });
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_server_that_another_app_asks_for_opens_in_the_open_window(cx: &mut TestAppContext) {
    let (notes, of_notes) = server("Notes");
    let (wiki, of_wiki) = server("Wiki");
    let settings = [new_network(), of_notes, of_wiki].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);

    start_at(wiki, &mut screen, cx);
    assert!(screen.sees("More for Wiki", cx));
    start_at(notes, &mut screen, cx);
    assert!(screen.sees("More for Notes", cx));
    assert!(!screen.sees("More for Wiki", cx));
}

#[gpui_kit::test]
fn a_server_that_another_app_asks_for_replaces_an_open_dialog(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::Ready, cx);
    assert!(screen.asked(cx).is_empty());
    screen.click("Add server", cx);
    assert!(screen.act(cx, |window, cx| window.has_active_dialog(cx)));

    start_at(notes, &mut screen, cx);
    assert!(!screen.act(cx, |window, cx| window.has_active_dialog(cx)));
    assert!(screen.sees("More for Notes", cx));
}

#[gpui_kit::test]
fn a_server_that_another_app_asks_for_opens_once_it_is_known(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Network, Vec::new(), cx);
    let (_, of_notes) = server("Notes");
    let (wiki, of_wiki) = server("Wiki");
    start_at(wiki, &mut screen, cx);

    let settings = [new_network(), of_notes, of_wiki].concat().into_iter();
    screen.runtime.settings = settings.filter_map(|(id, it)| Some((id, it?))).collect();
    screen.runtime.machines = vec![atlas_summary()];
    screen.read_again(cx);
    assert!(screen.sees("More for Wiki", cx));
    assert!(!screen.sees("The server you opened was deleted", cx));
}

#[gpui_kit::test]
fn a_deleted_server_that_another_app_asks_for_is_said_to_be_deleted(cx: &mut TestAppContext) {
    let (_, of_notes) = server("Notes");
    let settings = [new_network(), of_notes].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);

    start_at(McpServerId::generate(), &mut screen, cx);
    assert!(screen.sees("The server you opened was deleted", cx));
    screen.click_link("Notes", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("More for Notes", cx));
    assert!(!screen.sees("The server you opened was deleted", cx));
}

#[test]
fn something_else_than_the_id_of_a_server_is_refused() {
    let arguments = ["mcp".to_owned(), "Notes".to_owned()];
    let error = Start::from_arguments(&arguments).unwrap_err();
    assert!(error.to_string().contains("Give an ID after mcp"));
}

#[gpui_kit::test]
fn deleting_a_server_deletes_the_rules_for_its_tools(cx: &mut TestAppContext) {
    let (mut screen, notes, personal) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    screen.choose("Notes for Personal: Deny", "Ask", cx);
    screen.saved(cx);
    screen.choose("Notes for No Group: Deny", "Ask", cx);
    screen.saved(cx);
    screen.click("Choose Notes tools for Personal", cx);
    screen.choose("Edit a note: Ask", "Always allow", cx);
    screen.click("Save", cx);
    screen.saved(cx);
    screen.click("More for Notes", cx);
    screen.click("Delete", cx);
    screen.click("Delete", cx);

    let changes = screen.saved(cx);
    assert_eq!(changes[0], (SettingId::McpServer(notes), None));
    for id in [None, Some(personal)] {
        let group: Group = read(&changes, &SettingId::Group(id));
        assert!(group.tools.is_empty());
        assert!(group.server_rules.is_empty());
    }
}

#[gpui_kit::test]
fn a_refused_server_can_be_added_again_with_its_address(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Mcp, new_network(), cx);
    screen.click("Add server", cx);
    screen.write("Wiki", cx);
    screen.click("Address", cx);
    screen.write("https://wiki.example.com/mcp", cx);
    screen.press("enter", cx);
    let (first, answer) = screen.asked_one(cx);
    answer.send(refused("Another change came first")).unwrap();
    assert!(!screen.sees("Wiki", cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    let (second, answer) = screen.asked_one(cx);
    assert_eq!(first, second);
    answer.send(Ok(Reply::Done)).unwrap();
    let (command, _answer) = screen.asked_one(cx);
    assert!(matches!(command, Command::SetSecret(_)));
}

fn internal(app: &str, name: &str, tools: &[(&str, &str, Kind)]) -> ServerStatus {
    let (app, name) = (AppId::new(app), name.to_owned());
    let server = McpServerId::of_app(&app);
    let tools = tools.iter().map(|(name, title, kind)| ToolSummary {
        kind: Some(*kind),
        ..tool(name, title)
    });
    ServerStatus {
        app: Some(InternalApp { app, name }),
        shown_address: None,
        tools: tools.collect(),
        ..status(server, ServerState::Ready)
    }
}

fn swarm() -> ServerStatus {
    let tools = [
        ("read_board", "Read the board", Kind::Read),
        ("start_agent", "Start an agent", Kind::Start),
        ("stop_any_agent", "Stop any other agent", Kind::Others),
    ];
    internal("swarm", "Swarm", &tools)
}

/// The page with an internal server, called Swarm, and an ordinary one, called
/// Notes.
fn with_swarm(page: Page, cx: &mut TestAppContext) -> (Screen, McpServerId) {
    let (notes, saved) = server("Notes");
    let (_, group) = personal();
    let settings = [new_network(), saved, group].concat();
    let mut screen = Screen::open(page, settings, cx);
    screen.runtime.mcp_servers = vec![swarm(), status(notes, ServerState::Ready)];
    screen.tell(Update::Message(FromServer::NetworkChanged));
    screen.asked(cx);
    (screen, swarm().server)
}

#[gpui_kit::test]
fn an_internal_server_has_only_its_access_on_its_page(cx: &mut TestAppContext) {
    let (mut screen, _) = with_swarm(Page::Mcp, cx);
    screen.click_link("Notes", cx);
    screen.asked(cx);
    assert!(screen.sees("More for Notes", cx));
    assert!(screen.sees("Internal", cx));
    assert!(screen.sees("Servers", cx));

    screen.click_link("Swarm", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Swarm for Personal: Chosen for each tool", cx));
    assert!(screen.sees("Swarm for No Group: Chosen for each tool", cx));
    assert!(!screen.sees("More for Swarm", cx));
    assert!(!screen.sees("More for Notes", cx));
}

#[gpui_kit::test]
fn servers_have_no_titles_without_an_internal_one(cx: &mut TestAppContext) {
    let (mut screen, _, _) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    assert!(screen.sees("Connected", cx));
    assert!(!screen.sees("Internal", cx));
    assert!(!screen.sees("Servers", cx));
}

#[gpui_kit::test]
fn the_kind_of_an_internal_tool_decides_until_a_rule_is_chosen(cx: &mut TestAppContext) {
    let (mut screen, swarm) = with_swarm(Page::Groups, cx);
    screen.click_link("No Group", cx);
    screen.click("Choose Swarm tools", cx);
    assert!(screen.sees("Read the board: Always allow", cx));
    assert!(screen.sees("Stop any other agent: Deny", cx));
    assert!(!screen.sees("All tools: Chosen for each tool", cx));
    assert!(!screen.sees("Find a tool", cx));

    screen.choose("Start an agent: Ask", "Deny", cx);
    screen.click("Save", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    let rules = BTreeMap::from([("start_agent".to_owned(), Rule::Deny)]);
    assert_eq!(group.tools, BTreeMap::from([(swarm, rules)]));
    assert!(group.server_rules.is_empty());

    screen.click("Choose Swarm tools", cx);
    screen.choose("Start an agent: Deny", "Ask", cx);
    screen.click("Save", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    assert!(group.tools.is_empty());
}

#[gpui_kit::test]
fn an_internal_server_stays_denied_as_a_whole(cx: &mut TestAppContext) {
    let (mut screen, swarm) = with_swarm(Page::Groups, cx);
    screen.click_link("No Group", cx);
    screen.choose("Swarm: Chosen for each tool", "Deny", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(None));
    assert_only_server_rule(&group, swarm, Rule::Deny);
    assert!(screen.sees("Swarm: Deny", cx));

    screen.click("Choose Swarm tools", cx);
    assert!(screen.sees("Read the board: Deny", cx));
}

#[gpui_kit::test]
fn an_internal_server_shows_the_rule_that_all_of_its_tools_share(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Groups, new_network(), cx);
    let tools = [
        ("search", "Search memories", Kind::Read),
        ("remember", "Remember something", Kind::Own),
    ];
    tell(&mut screen, internal("memory", "Memories", &tools));
    screen.asked(cx);
    assert!(screen.sees("Memories: Always allow", cx));
}

/// Notes, with a sign-in of a person in this state.
fn personal_status(server: McpServerId, state: ServerState, you: PersonState) -> ServerStatus {
    let person = PersonAccess {
        api: "com.example.notes".to_owned(),
        origin: "https://notes.example.com".to_owned(),
        state: you,
        match_groups: None,
        deletes_matches: true,
        removed_at: Some("Settings, Connected apps".to_owned()),
    };
    ServerStatus {
        signed_in_for: (you != PersonState::NotSignedIn).then_some(SignInFor::Network),
        person: Some(person),
        ..status(server, state)
    }
}

/// As [`with_notes`], where a person can use Notes as themselves.
fn with_person(
    state: ServerState,
    you: PersonState,
    cx: &mut TestAppContext,
) -> (Screen, McpServerId, GroupId) {
    let (mut screen, notes, personal) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    tell(&mut screen, personal_status(notes, state, you));
    screen.asked(cx);
    (screen, notes, personal)
}

fn notices(screen: &Screen, cx: &mut TestAppContext) -> usize {
    screen.act(cx, |window, cx| window.notifications(cx).len())
}

#[gpui_kit::test]
fn a_server_without_a_sign_in_of_a_person_shows_neither_chats_nor_you(cx: &mut TestAppContext) {
    let (mut screen, _, _) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    assert!(screen.sees("Reached through: atlas", cx));
    assert!(!screen.sees("Chats: Signed in", cx));
    assert!(!screen.sees("You: Not signed in", cx));
    assert!(!screen.sees("Sign in", cx));
}

#[gpui_kit::test]
fn chats_and_the_person_are_shown_each_in_their_own_state(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_person(ServerState::Ready, PersonState::NotSignedIn, cx);
    assert!(screen.sees("Connected", cx));
    assert!(screen.sees("Chats: Signed in", cx));
    assert!(screen.sees("You: Not signed in", cx));

    screen.click("Sign in", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("For: All groups", cx));
    screen.click("Cancel", cx);
    assert!(screen.asked(cx).is_empty(), "nothing was started");

    let expired = personal_status(notes, ServerState::NeedsLogin, PersonState::SignedIn);
    tell(&mut screen, expired);
    screen.asked(cx);
    assert!(screen.sees("Chats: Login expired", cx));
    assert!(screen.sees("You: Signed in", cx));
}

#[gpui_kit::test]
fn the_dialog_says_what_a_sign_in_allows_and_asks_for_the_chosen_groups(cx: &mut TestAppContext) {
    let (mut screen, notes, personal) =
        with_person(ServerState::NeedsLogin, PersonState::NotSignedIn, cx);
    let chats = "Chats use its tools, each group within its own access.";
    let you =
        "You use it as yourself in Mycelium's windows. Agents in a sandbox can't use your sign-in.";
    let asked_for = |sign_in_for| mcp::Request::StartSignIn {
        server: notes,
        return_address: RETURN_ADDRESS.to_owned(),
        more_permissions: Vec::new(),
        sign_in_for: Some(sign_in_for),
    };
    screen.click("Sign in", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees(chats, cx));
    assert!(screen.sees(you, cx));

    screen.choose("For: All groups", "Personal", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees(chats, cx));
    assert!(!screen.sees(you, cx));
    screen.click("Open sign-in page", cx);
    let (request, answer) = started(&mut screen, cx);
    assert_eq!(request, asked_for(SignInFor::Group(Some(personal))));
    answer_with_page(answer);
    let _browser = screen.asked_for_browser(cx);

    screen.choose("For: Personal", "All groups", cx);
    let (request, _answer) = started(&mut screen, cx);
    assert_eq!(request, mcp::Request::CancelSignIn { server: notes });
    assert!(screen.sees(you, cx));
    screen.click("Open sign-in page", cx);
    let (request, _answer) = started(&mut screen, cx);
    assert_eq!(request, asked_for(SignInFor::Network));
}

#[gpui_kit::test]
fn a_sign_in_for_one_group_is_named_as_replaced(cx: &mut TestAppContext) {
    let (mut screen, notes, personal) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    let of_one_group = ServerStatus {
        signed_in_for: Some(SignInFor::Group(Some(personal))),
        ..personal_status(notes, ServerState::Ready, PersonState::NotSignedIn)
    };
    tell(&mut screen, of_one_group);
    screen.asked(cx);
    screen.click("Sign in", cx);
    let replaced = "This replaces the sign-in for Personal. Chats in your other groups can then use Notes too, as set under Access.";
    assert!(screen.sees(replaced, cx));
}

/// Signs in to Notes for all groups, and has Runtime answer with `reply`. Notes then
/// says that its groups are matched at `page`.
fn sign_in_to_notes(
    reply: mcp::Reply,
    page: &str,
    cx: &mut TestAppContext,
) -> (Screen, McpServerId) {
    let (mut screen, notes) = finish_sign_in(
        (ServerState::NeedsLogin, PersonState::NotSignedIn),
        reply,
        Some(page),
        cx,
    );
    assert!(screen.asked(cx).is_empty(), "no sign-in is cancelled");
    (screen, notes)
}

/// Signs in to Notes, which was in the state `before`. With a `page` the status changes to
/// signed in, and without one it stays.
fn finish_sign_in(
    before: (ServerState, PersonState),
    reply: mcp::Reply,
    page: Option<&str>,
    cx: &mut TestAppContext,
) -> (Screen, McpServerId) {
    let (chats, you) = before;
    let (mut screen, notes, _) = with_person(chats, you, cx);
    screen.click("Sign in", cx);
    screen.click("Open sign-in page", cx);
    let (_, answer) = started(&mut screen, cx);
    answer_with_page(answer);
    let browser = screen.asked_for_browser(cx);
    let returned = Secret::new(format!("{RETURN_ADDRESS}?code=a-code"));
    browser.send(returned).unwrap();
    let (request, answer) = started(&mut screen, cx);
    assert!(matches!(request, mcp::Request::FinishSignIn { .. }));

    if let Some(page) = page {
        let mut signed_in = personal_status(notes, ServerState::Ready, PersonState::SignedIn);
        signed_in.person.as_mut().unwrap().match_groups = Some(page.to_owned());
        screen.runtime.mcp_servers = vec![signed_in];
    }

    answer.send(Ok(Reply::Mcp(reply))).unwrap();
    (screen, notes)
}

#[gpui_kit::test]
fn after_a_new_connection_the_groups_can_be_matched(cx: &mut TestAppContext) {
    let reply = mcp::Reply::SignedIn {
        kept_matches: false,
    };
    let (screen, _) = sign_in_to_notes(reply, MATCH_PAGE, cx);
    assert!(screen.sees("Signed in to Notes", cx));
    screen.click("Match groups in Notes", cx);
    assert_eq!(cx.opened_url().as_deref(), Some(MATCH_PAGE));
}

#[gpui_kit::test]
fn kept_matches_are_not_offered_again(cx: &mut TestAppContext) {
    let reply = mcp::Reply::SignedIn { kept_matches: true };
    let (screen, _) = sign_in_to_notes(reply, MATCH_PAGE, cx);
    assert!(!screen.sees("Signed in to Notes", cx));
}

#[gpui_kit::test]
fn a_matching_page_elsewhere_without_https_is_not_offered(cx: &mut TestAppContext) {
    let reply = mcp::Reply::SignedIn {
        kept_matches: false,
    };
    let (screen, _) = sign_in_to_notes(reply, "http://notes.example.com/groups", cx);
    assert!(!screen.sees("Signed in to Notes", cx));
    assert!(!screen.sees("Open sign-in page", cx));
}

/// The question whether the sign-in of another person is replaced, where chats work and
/// the person is in the state `you`.
fn asks_to_replace(you: PersonState, cx: &mut TestAppContext) -> (Screen, McpServerId) {
    let attempt = "attempt-1".to_owned();
    let reply = mcp::Reply::AsksToReplace { attempt };
    let (mut screen, notes) = finish_sign_in((ServerState::Ready, you), reply, None, cx);
    assert!(screen.asked(cx).is_empty(), "no sign-in is cancelled");
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(screen.sees("Replace the sign-in to Notes?", cx));
    (screen, notes)
}

fn asked_to_replace(cx: &mut TestAppContext) -> (Screen, McpServerId) {
    let (screen, notes) = asks_to_replace(PersonState::Expired, cx);
    let consequence = "Chats will use Notes as the new person. The groups matched for the current sign-in are deleted.";
    assert!(screen.is_described(consequence, cx));
    (screen, notes)
}

#[gpui_kit::test]
fn replacing_a_token_entered_by_hand_deletes_no_matched_groups(cx: &mut TestAppContext) {
    let (screen, _) = asks_to_replace(PersonState::NotSignedIn, cx);
    assert!(screen.is_described("Chats will use Notes as the new person.", cx));
}

fn replacement(server: McpServerId, replace: bool) -> mcp::Request {
    mcp::Request::ReplaceSignIn {
        server,
        attempt: "attempt-1".to_owned(),
        replace,
    }
}

#[gpui_kit::test]
fn a_failed_replacement_of_a_sign_in_is_told(cx: &mut TestAppContext) {
    let (mut screen, notes) = asked_to_replace(cx);
    screen.click("Replace", cx);
    let (request, answer) = started(&mut screen, cx);
    assert_eq!(request, replacement(notes, true));
    answer.send(refused("The sign-in has ended")).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert_eq!(notices(&screen, cx), 1);
}

#[gpui_kit::test]
fn cancel_keeps_the_sign_in_of_the_other_person(cx: &mut TestAppContext) {
    let (mut screen, notes) = asked_to_replace(cx);
    screen.click("Cancel", cx);
    let (request, _answer) = started(&mut screen, cx);
    assert_eq!(request, replacement(notes, false));
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn escape_keeps_the_sign_in_of_the_other_person(cx: &mut TestAppContext) {
    let (mut screen, notes) = asked_to_replace(cx);
    screen.press("escape", cx);
    let (request, _answer) = started(&mut screen, cx);
    assert_eq!(request, replacement(notes, false));
}

#[gpui_kit::test]
fn a_server_is_removed_after_its_sign_in_ended_also_if_that_remains(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_person(ServerState::Ready, PersonState::SignedIn, cx);
    screen.click("More for Notes", cx);
    screen.click("Delete", cx);
    let consequence = "Its login and the rules for its tools are deleted too. This also signs Mycelium Runtime out of Notes. Your matched groups there are deleted. This cannot be undone.";
    assert!(screen.is_described(consequence, cx));

    screen.click("Delete", cx);
    let (request, answer) = started(&mut screen, cx);
    assert_eq!(request, mcp::Request::EndSignIn { server: notes });
    assert!(screen.sees("Signing out", cx));
    assert!(!screen.sees("More for Notes", cx));

    let remains = Some(RemainingSignIn {
        origin: "https://notes.example.com".to_owned(),
        removed_at: None,
    });
    let ended = mcp::Reply::SignInEnded { remains };
    answer.send(Ok(Reply::Mcp(ended))).unwrap();
    let changes = screen.saved(cx);
    assert_eq!(changes[0], (SettingId::McpServer(notes), None));
    assert_eq!(notices(&screen, cx), 1);
}

#[gpui_kit::test]
fn a_server_without_a_sign_in_of_a_person_is_removed_at_once(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    screen.click("More for Notes", cx);
    screen.click("Delete", cx);
    screen.click("Delete", cx);
    let changes = screen.saved(cx);
    assert_eq!(changes[0], (SettingId::McpServer(notes), None));
}

#[gpui_kit::test]
fn a_notice_of_an_old_sign_in_stays_until_it_is_closed(cx: &mut TestAppContext) {
    let (mut screen, notes, _) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    let remains = RemainingSignIn {
        origin: "https://wiki.example.com".to_owned(),
        removed_at: None,
    };
    let with_notice = ServerStatus {
        old_sign_in_remains: Some(remains),
        ..status(notes, ServerState::Ready)
    };
    tell(&mut screen, with_notice);
    screen.asked(cx);
    let notice = "wiki.example.com could not be reached. Remove Mycelium Runtime there.";
    assert!(screen.sees(notice, cx));

    screen.click("Close the notice", cx);
    let (request, answer) = started(&mut screen, cx);
    assert_eq!(request, mcp::Request::CloseSignInNotice { server: notes });
    screen.runtime.mcp_servers = vec![status(notes, ServerState::Ready)];
    answer.send(Ok(Reply::Mcp(mcp::Reply::Done))).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees(notice, cx));
}

#[gpui_kit::test]
fn a_machine_that_may_not_change_settings_names_one_that_can_sign_in(cx: &mut TestAppContext) {
    let machine = |name: &str, can_change_settings: bool| Machine {
        name: name.to_owned(),
        role: MachineRole::ControlPlane,
        can_change_settings,
        vnc: false,
    };
    let orion = MachineId::new("orion-id");
    let (notes, saved) = server("Notes");
    let machines = vec![
        set(SettingId::Machine(atlas()), &machine("atlas", false)),
        set(SettingId::Machine(orion.clone()), &machine("orion", true)),
        set(SettingId::Group(None), &no_group()),
    ];
    let summary = MachineSummary {
        machine: orion,
        name: "orion".to_owned(),
        is_this_machine: false,
        ..atlas_summary()
    };
    let settings = [machines, saved].concat();
    let mut screen = Screen::open_with(
        Page::Mcp,
        settings,
        |runtime| runtime.machines.push(summary),
        cx,
    );
    let waiting = personal_status(notes, ServerState::Ready, PersonState::NotSignedIn);
    tell(&mut screen, waiting);
    screen.asked(cx);
    let elsewhere = "Sign in on orion, which can change settings.";
    assert!(screen.sees(elsewhere, cx));
    assert!(!screen.sees("Sign in", cx));

    screen.runtime.machines[1].is_online = false;
    screen.read_again(cx);
    let nowhere =
        "Only machines that can change settings can sign in, and none can be reached now.";
    assert!(screen.sees(nowhere, cx));
    assert!(!screen.sees(elsewhere, cx));
}

#[gpui_kit::test]
fn a_token_and_a_new_address_are_said_to_sign_runtime_out(cx: &mut TestAppContext) {
    let (mut screen, _, _) = with_person(ServerState::NeedsLogin, PersonState::SignedIn, cx);
    screen.click("Sign in", cx);
    screen.click("Use a token instead", cx);
    assert!(screen.asked(cx).is_empty(), "nothing was started");
    let token = "This signs Mycelium Runtime out of Notes. Your matched groups there are deleted.";
    assert!(screen.sees(token, cx));

    screen.click("Cancel", cx);
    assert!(screen.asked(cx).is_empty());
    screen.click("More for Notes", cx);
    screen.click("Replace address", cx);
    let address = "This signs Mycelium Runtime out of Notes, and removes its token and headers. Your matched groups there are deleted. What each group may use stays the same.";
    assert!(screen.sees(address, cx));
}

#[gpui_kit::test]
fn more_permissions_are_asked_for_the_same_groups(cx: &mut TestAppContext) {
    let (mut screen, notes, personal) = with_notes(ServerState::Ready, cx);
    screen.asked(cx);
    let permissions = vec!["notes:write".to_owned()];
    let wanted = ServerState::NeedsPermissions {
        permissions,
        tool: None,
    };
    let of_one_group = ServerStatus {
        signed_in_for: Some(SignInFor::Group(Some(personal))),
        ..personal_status(notes, wanted, PersonState::NotSignedIn)
    };
    tell(&mut screen, of_one_group);
    screen.asked(cx);
    screen.click("Open sign-in page", cx);
    let (request, _answer) = started(&mut screen, cx);
    let mcp::Request::StartSignIn { sign_in_for, .. } = request else {
        panic!("not a sign-in: {request:?}");
    };
    assert_eq!(sign_in_for, Some(SignInFor::Group(Some(personal))));
}

#[test]
fn only_an_address_with_https_or_on_this_machine_is_opened() {
    assert!(can_open("https://example.com"));
    assert!(can_open("http://localhost:3000/x"));
    assert!(can_open("http://127.0.0.1"));
    assert!(can_open("http://[::1]:8080?a=b"));
    assert!(!can_open("https://"));
    assert!(!can_open("http://localhost:80@example.com/"));
    assert!(!can_open("http://127.0.0.1.example.com"));
    assert!(!can_open("http://example.com"));
    assert!(!can_open("javascript:alert(1)"));
}
