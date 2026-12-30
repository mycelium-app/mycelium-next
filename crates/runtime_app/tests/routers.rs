#![allow(clippy::unwrap_used)]

mod screen;

use std::collections::BTreeMap;

use gpui_kit::{
    Bounds, Pixels, Role, TestAppContext, VisualTestContext,
    component::WindowExt,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{
    mcp::one_line,
    network::{Changes, set},
    widgets::now,
    window::{Page, Start},
};
use runtime_client::Answer;
use runtime_protocol::{
    command::{Command, Reply, SecretChange},
    id::{GroupId, McpServerId, Timestamp},
    mcp::{
        self, AccountState, AccountStatus, RouterStatus, ServerState, ServerStatus, SignInFor,
        ToolSummary,
    },
    settings::{Group, McpServer, McpServerKind, Rule, SettingId},
};
use screen::{Screen, atlas, new_network, no_group, read, refused};

const PAGE: &str = "https://router.example.com/accounts";
const DAY: i64 = 24 * 60 * 60 * 1000;
const HOUR: i64 = 60 * 60 * 1000;

fn setting(id: McpServerId, name: &str, mentions: bool) -> Changes {
    let kind = McpServerKind::Http {
        allow_private_addresses: false,
        client_id: None,
        mentions,
    };
    let name = name.to_owned();
    vec![set(SettingId::McpServer(id), &McpServer { name, kind })]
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
        router: None,
        account: None,
        lost_mentions: None,
        shown_address: Some("https://router.example.com/mcp".to_owned()),
        state,
        tools: Vec::new(),
        skipped: Vec::new(),
        offers_instructions: false,
        has_saved_instructions: false,
        is_client_refused: false,
        has_client_secret: false,
        signed_in_for: None,
        person: None,
        old_sign_in_remains: None,
    }
}

fn router(id: McpServerId, state: ServerState) -> ServerStatus {
    let router = RouterStatus {
        page: PAGE.to_owned(),
        offers_mentions: true,
        mentions_need_sign_in: false,
        last_answered_at: None,
        reached_through: vec!["atlas".to_owned(), "orion".to_owned()],
    };
    ServerStatus {
        router: Some(router),
        signed_in_for: Some(SignInFor::Network),
        ..status(id, state)
    }
}

fn account(router: McpServerId, name: &str) -> ServerStatus {
    let account = AccountStatus {
        router,
        name: name.to_owned(),
        service: "Garden Chat".to_owned(),
        icon: Vec::new(),
        state: AccountState::Connected,
        expires_at: None,
    };
    ServerStatus {
        account: Some(account),
        shown_address: None,
        tools: vec![tool("search", "Search messages")],
        ..status(McpServerId::generate(), ServerState::Ready)
    }
}

fn needs_login(mut status: ServerStatus) -> ServerStatus {
    status.account.as_mut().unwrap().state = AccountState::NeedsLogin;
    status
}

/// Milliseconds from now.
fn ahead(by: i64) -> Timestamp {
    let now = now().timestamp().as_millisecond();
    Timestamp(u64::try_from(now + by).unwrap())
}

fn ending(mut status: ServerStatus, at: Timestamp) -> ServerStatus {
    status.account.as_mut().unwrap().expires_at = Some(at);
    status
}

fn personal() -> (GroupId, Changes) {
    let id = GroupId::generate();
    let group = Group {
        name: "Personal".to_owned(),
        ..no_group()
    };
    (id, vec![set(SettingId::Group(Some(id)), &group)])
}

fn open(
    page: Page,
    settings: Changes,
    statuses: Vec<ServerStatus>,
    cx: &mut TestAppContext,
) -> Screen {
    let settings = [new_network(), settings].concat();
    let mut screen =
        Screen::open_with(page, settings, |runtime| runtime.mcp_servers = statuses, cx);
    assert!(screen.asked(cx).is_empty());
    screen
}

/// The MCP page with the router Services, connected, and these accounts of it.
fn with_accounts(
    accounts: impl FnOnce(McpServerId) -> Vec<ServerStatus>,
    cx: &mut TestAppContext,
) -> (Screen, McpServerId) {
    let id = McpServerId::generate();
    let mut statuses = accounts(id);
    statuses.push(router(id, ServerState::Ready));
    let screen = open(Page::Mcp, setting(id, "Services", false), statuses, cx);
    (screen, id)
}

fn tell(screen: &mut Screen, statuses: Vec<ServerStatus>, cx: &mut TestAppContext) {
    screen.runtime.mcp_servers = statuses;
    screen.read_again(cx);
}

/// The names in the list, from the top.
fn listed(screen: &Screen, cx: &mut TestAppContext) -> Vec<String> {
    screen.act(cx, |window, _| {
        let links = window.find_all_by_role(Role::Link).into_iter();
        let entries = links.filter(|link| {
            let id = link.path().last().unwrap().to_string();
            id.starts_with("server-") || id == "calls"
        });
        let names = entries.filter_map(|link| link.label().map(str::to_owned));
        names.collect()
    })
}

/// What the list marks this entry with: whether it is an account, and its state.
fn marks(screen: &Screen, name: &str, cx: &mut TestAppContext) -> (bool, Option<String>) {
    screen.act(cx, |window, _| {
        let named = window.find_all_by_label(name).into_iter();
        let mut links = named.filter(|named| named.role() == Some(Role::Link));
        let id = links.next().unwrap().path().last().unwrap().clone();
        let entry = window.within(id);
        let state = entry.try_find_by_label("Connected");
        let state = state.or_else(|| entry.try_find_by_label("Not signed in"));
        let is_account = entry.try_find("badge").is_some();
        (
            is_account,
            state.and_then(|state| state.label().map(str::to_owned)),
        )
    })
}

#[gpui_kit::test]
fn servers_come_before_all_accounts_and_routers_after_them(cx: &mut TestAppContext) {
    let (services, notes) = (McpServerId::generate(), McpServerId::generate());
    let settings = [
        setting(services, "Services", false),
        setting(notes, "Wiki", false),
    ];
    let statuses = vec![
        router(services, ServerState::Ready),
        status(notes, ServerState::Ready),
        account(services, "Willow mail"),
        account(services, "atlas chat"),
    ];
    let screen = open(Page::Mcp, settings.concat(), statuses, cx);

    let names = ["Wiki", "atlas chat", "Willow mail", "Services", "Calls"];
    assert_eq!(listed(&screen, cx), names);
    let connected = Some("Connected".to_owned());
    assert_eq!(marks(&screen, "atlas chat", cx), (true, connected.clone()));
    assert_eq!(marks(&screen, "Wiki", cx), (false, connected));
}

#[gpui_kit::test]
fn each_account_names_its_own_router(cx: &mut TestAppContext) {
    let (first, second) = (McpServerId::generate(), McpServerId::generate());
    let settings = [
        setting(first, "Services", false),
        setting(second, "Studio", false),
    ];
    let statuses = vec![
        router(first, ServerState::Ready),
        router(second, ServerState::Ready),
        account(first, "Atlas chat"),
        account(second, "Orion chat"),
    ];
    let screen = open(Page::Mcp, settings.concat(), statuses, cx);
    assert!(screen.sees("Router: Services", cx));

    screen.click_link("Orion chat", cx);
    assert!(screen.sees("Router: Studio", cx));
    assert!(!screen.sees("Router: Services", cx));
}

#[gpui_kit::test]
fn a_router_without_accounts_says_so_and_offers_no_mentions(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(|_| Vec::new(), cx);
    let empty = "No accounts yet. Add them on the router's page.";
    assert!(screen.sees(empty, cx));
    assert!(!screen.sees("Mentions can start chats", cx));
    assert!(!screen.sees("Access", cx));
}

#[gpui_kit::test]
fn a_router_shows_access_only_for_tools_of_its_own(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let own = ServerStatus {
        tools: vec![tool("status", "Read status")],
        ..router(id, ServerState::Ready)
    };
    let screen = open(Page::Mcp, setting(id, "Services", false), vec![own], cx);
    assert!(screen.sees("Services for No Group: Deny", cx));
}

#[gpui_kit::test]
fn a_router_names_the_nodes_that_reach_it_only_if_they_are_known(cx: &mut TestAppContext) {
    let (mut screen, id) = with_accounts(|_| Vec::new(), cx);
    assert!(screen.sees("Login: Signed in", cx));
    assert!(screen.sees("Reached through: atlas, orion", cx));

    let mut unknown = router(id, ServerState::Connecting);
    unknown.router.as_mut().unwrap().reached_through = Vec::new();
    unknown.signed_in_for = None;
    tell(&mut screen, vec![unknown], cx);
    assert!(screen.sees("Login: Not signed in", cx));
    assert!(!screen.sees("Reached through: ", cx));
}

#[gpui_kit::test]
fn an_account_that_needs_a_login_is_not_signed_in(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(|id| vec![needs_login(account(id, "Atlas chat"))], cx);
    let not_signed_in = Some("Not signed in".to_owned());
    assert_eq!(marks(&screen, "Atlas chat", cx), (true, not_signed_in));
    assert!(screen.sees("Open router", cx));
}

#[gpui_kit::test]
fn an_account_of_a_router_that_does_not_answer_has_no_state(cx: &mut TestAppContext) {
    let (mut screen, id) = with_accounts(|_| Vec::new(), cx);
    let gone = ServerState::Unreachable("no route".to_owned());
    let atlas_chat = ServerStatus {
        state: gone.clone(),
        ..account(id, "Atlas chat")
    };
    tell(&mut screen, vec![atlas_chat, router(id, gone)], cx);
    screen.click_link("Atlas chat", cx);
    assert!(screen.asked(cx).is_empty());

    assert_eq!(marks(&screen, "Atlas chat", cx), (true, None));
    let banner = "Services is not answering, so agents cannot use this account.";
    assert!(screen.sees(banner, cx));
    screen.click("Try again", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert_eq!(command, Command::Mcp(mcp::Request::TryAgain { server: id }));
}

#[gpui_kit::test]
fn a_router_that_does_not_answer_is_tried_again_from_its_page(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let gone = router(id, ServerState::Unreachable("no route".to_owned()));
    let mut screen = open(Page::Mcp, setting(id, "Services", false), vec![gone], cx);
    assert!(screen.sees("Chats can't use Services: no route", cx));

    screen.click("Try again", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert_eq!(command, Command::Mcp(mcp::Request::TryAgain { server: id }));
}

fn start_of_sign_in(screen: &mut Screen, router: McpServerId, cx: &mut TestAppContext) {
    let (command, _answer) = screen.asked_one(cx);
    let Command::Mcp(mcp::Request::StartSignIn { server, .. }) = command else {
        panic!("not a sign-in: {command:?}");
    };
    assert_eq!(server, router);
}

#[gpui_kit::test]
fn a_router_that_needs_a_login_offers_to_sign_in_in_place_of_its_page(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let waiting = router(id, ServerState::NeedsLogin);
    let mut screen = open(Page::Mcp, setting(id, "Services", false), vec![waiting], cx);
    assert!(!screen.sees("Open router", cx));

    screen.click("Sign in", cx);
    start_of_sign_in(&mut screen, id, cx);
}

#[gpui_kit::test]
fn an_account_offers_to_sign_in_to_its_router(cx: &mut TestAppContext) {
    let (mut screen, id) = with_accounts(|_| Vec::new(), cx);
    let atlas_chat = ServerStatus {
        state: ServerState::NeedsLogin,
        ..account(id, "Atlas chat")
    };
    let statuses = vec![atlas_chat, router(id, ServerState::NeedsLogin)];
    tell(&mut screen, statuses, cx);
    screen.click_link("Atlas chat", cx);
    assert!(screen.asked(cx).is_empty());
    let banner = "Chats can't use this account until you sign in to Services.";
    assert!(screen.sees(banner, cx));

    screen.click("Sign in", cx);
    start_of_sign_in(&mut screen, id, cx);
}

#[gpui_kit::test]
fn a_login_that_ends_within_14_days_is_named_with_its_date(cx: &mut TestAppContext) {
    let at = ahead(14 * DAY - HOUR);
    let (screen, _) = with_accounts(|id| vec![ending(account(id, "Atlas chat"), at)], cx);
    let day = jiff::Timestamp::from_millisecond(i64::try_from(at.0).unwrap()).unwrap();
    let day = day.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let warning = format!("Token expires {} UTC", day.strftime("%-d %b %Y"));
    let shown = screen.act(cx, |window, _| window.find_all_by_label(&warning).len());
    assert_eq!(shown, 2, "in the list and on the page");
}

#[gpui_kit::test]
fn a_login_that_ends_later_than_14_days_is_connected(cx: &mut TestAppContext) {
    let at = ahead(14 * DAY + HOUR);
    let (screen, _) = with_accounts(|id| vec![ending(account(id, "Atlas chat"), at)], cx);
    let connected = Some("Connected".to_owned());
    assert_eq!(marks(&screen, "Atlas chat", cx), (true, connected));
}

#[gpui_kit::test]
fn a_login_that_has_ended_is_not_signed_in(cx: &mut TestAppContext) {
    let at = ahead(-HOUR);
    let (screen, _) = with_accounts(|id| vec![ending(account(id, "Atlas chat"), at)], cx);
    let not_signed_in = Some("Not signed in".to_owned());
    assert_eq!(marks(&screen, "Atlas chat", cx), (true, not_signed_in));
}

#[gpui_kit::test]
fn an_account_that_needs_a_login_is_not_signed_in_although_time_is_left(cx: &mut TestAppContext) {
    let at = ahead(3 * DAY);
    let (screen, _) = with_accounts(
        |id| vec![needs_login(ending(account(id, "Atlas chat"), at))],
        cx,
    );
    let not_signed_in = Some("Not signed in".to_owned());
    assert_eq!(marks(&screen, "Atlas chat", cx), (true, not_signed_in));
}

#[gpui_kit::test]
fn mentions_that_started_nothing_are_said_in_one_line(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(
        |id| {
            let lost = Some("3 mentions\nstarted nothing.".to_owned());
            vec![ServerStatus {
                lost_mentions: lost,
                ..account(id, "Atlas chat")
            }]
        },
        cx,
    );
    assert!(screen.sees("3 mentions started nothing.", cx));
}

#[gpui_kit::test]
fn an_account_without_lost_mentions_says_nothing_of_them(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(|id| vec![account(id, "Atlas chat")], cx);
    let notes = screen.act(cx, |window, _| window.find_all_by_role(Role::Note).len());
    assert_eq!(notes, 0);
}

#[gpui_kit::test]
fn an_account_that_disappears_leaves_the_first_entry_and_saves_nothing(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let (_, group) = personal();
    let settings = [setting(id, "Services", false), group].concat();
    let atlas_chat = account(id, "Atlas chat");
    let orion_chat = account(id, "Orion chat");
    let statuses = vec![
        atlas_chat.clone(),
        orion_chat,
        router(id, ServerState::Ready),
    ];
    let mut screen = open(Page::Mcp, settings, statuses, cx);
    screen.click_link("Orion chat", cx);
    screen.click("Choose Orion chat tools for Personal", cx);
    screen.choose("Search messages: Deny", "Ask", cx);

    tell(
        &mut screen,
        vec![atlas_chat, router(id, ServerState::Ready)],
        cx,
    );
    assert!(screen.sees("Choose Atlas chat tools for Personal", cx));

    screen.click("Save", cx);
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_rule_of_an_account_is_saved_for_the_account(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let (personal, group) = personal();
    let settings = [setting(id, "Services", false), group].concat();
    let atlas_chat = account(id, "Atlas chat");
    let own = atlas_chat.server;
    let statuses = vec![atlas_chat, router(id, ServerState::Ready)];
    let mut screen = open(Page::Mcp, settings, statuses, cx);

    screen.choose("Atlas chat for Personal: Deny", "Ask", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(Some(personal)));
    assert_eq!(group.server_rules, BTreeMap::from([(own, Rule::Ask)]));
}

#[gpui_kit::test]
fn a_group_page_lists_accounts_and_saves_their_rules(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let (personal, group) = personal();
    let settings = [setting(id, "Services", false), group].concat();
    let atlas_chat = needs_login(account(id, "Atlas chat"));
    let own = atlas_chat.server;
    let statuses = vec![atlas_chat, router(id, ServerState::Ready)];
    let mut screen = open(Page::Groups, settings, statuses, cx);
    screen.click_link("Personal", cx);
    assert!(screen.sees("Atlas chat: Not signed in", cx));
    assert!(
        !screen.sees("Services: Deny", cx),
        "it has no tool of its own"
    );

    screen.choose("Atlas chat: Deny", "Ask", cx);
    let group: Group = read(&screen.saved(cx), &SettingId::Group(Some(personal)));
    assert_eq!(group.server_rules, BTreeMap::from([(own, Rule::Ask)]));

    screen.click("Atlas chat: Not signed in", cx);
    assert!(screen.sees("Router: Services", cx));
}

#[gpui_kit::test]
fn an_account_is_opened_by_its_id(cx: &mut TestAppContext) {
    let (mut screen, id) = with_accounts(|_| Vec::new(), cx);
    let atlas_chat = account(id, "Atlas chat");
    let arguments = ["mcp".to_owned(), atlas_chat.server.to_string()];
    let orion_chat = account(id, "Orion chat");
    let statuses = vec![orion_chat, atlas_chat, router(id, ServerState::Ready)];
    tell(&mut screen, statuses, cx);
    screen.click_link("Orion chat", cx);
    assert!(screen.asked(cx).is_empty());

    let start = Start::from_arguments(&arguments).unwrap();
    let view = screen.view.clone();
    screen.act(cx, |window, cx| {
        view.update(cx, |view, cx| view.show(start, window, cx));
    });
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Choose Atlas chat tools for No Group", cx));
}

#[gpui_kit::test]
fn mentions_are_off_until_the_person_turns_them_on(cx: &mut TestAppContext) {
    let (mut screen, id) = with_accounts(|id| vec![account(id, "Atlas chat")], cx);
    screen.click_link("Services", cx);
    assert!(screen.asked(cx).is_empty());
    let is_on = screen.act(cx, |window, _| {
        window.find_by_label("Mentions can start chats").checked()
    });
    assert_eq!(is_on, Some(false));

    screen.click("Mentions can start chats", cx);
    let server: McpServer = read(&screen.saved(cx), &SettingId::McpServer(id));
    assert!(matches!(
        server.kind,
        McpServerKind::Http { mentions: true, .. }
    ));
}

#[gpui_kit::test]
fn only_enabled_mentions_prompt_for_a_new_sign_in(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let mut earlier = router(id, ServerState::Ready);
    earlier.router.as_mut().unwrap().mentions_need_sign_in = true;
    let prompt = "Mentions can't start chats until you sign in again.";

    for enabled in [false, true] {
        let statuses = vec![earlier.clone(), account(id, "Atlas chat")];
        let mut screen = open(Page::Mcp, setting(id, "Services", enabled), statuses, cx);
        screen.click_link("Services", cx);
        assert!(screen.asked(cx).is_empty());
        assert_eq!(screen.sees(prompt, cx), enabled);
        assert_eq!(screen.sees("Sign in again", cx), enabled);

        if enabled {
            screen.click("Sign in again", cx);
            start_of_sign_in(&mut screen, id, cx);
        }
    }
}

#[gpui_kit::test]
fn a_fresh_router_sign_in_clears_the_mentions_prompt(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let mut earlier = router(id, ServerState::Ready);
    earlier.router.as_mut().unwrap().mentions_need_sign_in = true;
    let mut screen = open(Page::Mcp, setting(id, "Services", true), vec![earlier], cx);
    assert!(screen.sees("Sign in again", cx));

    tell(&mut screen, vec![router(id, ServerState::Ready)], cx);
    assert!(!screen.sees("Sign in again", cx));
    assert!(!screen.sees("Mentions can't start chats until you sign in again.", cx));
}

#[gpui_kit::test]
fn a_router_without_mentions_has_no_switch(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let mut without = router(id, ServerState::Ready);
    without.router.as_mut().unwrap().offers_mentions = false;
    let statuses = vec![without, account(id, "Atlas chat")];
    let mut screen = open(Page::Mcp, setting(id, "Services", false), statuses, cx);
    screen.click_link("Services", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Login: Signed in", cx));
    assert!(!screen.sees("Mentions can start chats", cx));
}

/// Removes the router with this many accounts, after checking what is asked.
fn remove_with(accounts: usize, consequence: &str, cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let (personal, _) = personal();
    let group = Group {
        name: "Personal".to_owned(),
        server_rules: BTreeMap::from([(id, Rule::Ask)]),
        ..no_group()
    };
    let group = vec![set(SettingId::Group(Some(personal)), &group)];
    let settings = [setting(id, "Services", false), group].concat();
    let mut statuses: Vec<_> = (0..accounts)
        .map(|at| account(id, &format!("Willow {at}")))
        .collect();
    statuses.push(router(id, ServerState::Ready));
    let mut screen = open(Page::Mcp, settings, statuses, cx);
    screen.click_link("Services", cx);
    assert!(screen.asked(cx).is_empty());

    screen.click("More for Services", cx);
    screen.click("Remove", cx);
    assert!(screen.is_described(consequence, cx));
    screen.click("Remove", cx);
    let (command, answer) = screen.asked_one(cx);
    assert_eq!(
        command,
        Command::Mcp(mcp::Request::EndSignIn { server: id }),
        "before anything is removed"
    );
    answer.send(ended()).unwrap();
    let changes = screen.saved(cx);
    assert_eq!(changes[0], (SettingId::McpServer(id), None));
    assert_eq!(changes.len(), 2);
    let group: Group = read(&changes, &SettingId::Group(Some(personal)));
    assert!(group.server_rules.is_empty());
}

fn ended() -> Answer {
    Ok(Reply::Mcp(mcp::Reply::SignInEnded { remains: None }))
}

#[gpui_kit::test]
fn removing_a_router_says_that_its_accounts_go(cx: &mut TestAppContext) {
    let consequence = "Agents lose its 2 accounts, and each group’s access to them is deleted. The accounts and their logins stay on the router.";
    remove_with(2, consequence, cx);
}

#[gpui_kit::test]
fn removing_a_router_with_one_account_says_that_it_goes(cx: &mut TestAppContext) {
    let consequence = "Agents lose its account, and each group’s access to it is deleted. The account and its login stay on the router.";
    remove_with(1, consequence, cx);
}

#[gpui_kit::test]
fn removing_a_router_without_accounts_says_that_agents_cannot_use_it(cx: &mut TestAppContext) {
    remove_with(0, "Agents can no longer use it.", cx);
}

#[gpui_kit::test]
fn a_sign_in_that_could_not_be_ended_is_said_after_the_removal(cx: &mut TestAppContext) {
    let (mut screen, id) = with_accounts(|_| Vec::new(), cx);
    screen.click("More for Services", cx);
    screen.click("Remove", cx);
    screen.click("Remove", cx);
    let (_, answer) = screen.asked_one(cx);
    answer.send(refused("The router does not answer")).unwrap();
    let changes = screen.saved(cx);
    assert_eq!(changes[0], (SettingId::McpServer(id), None));
    let notices = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(notices, 1);
}

#[gpui_kit::test]
fn open_router_opens_the_page_that_the_router_names(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(|id| vec![account(id, "Atlas chat")], cx);
    screen.click("Open router", cx);
    assert_eq!(cx.opened_url().as_deref(), Some(PAGE));
}

#[gpui_kit::test]
fn a_page_with_plain_http_elsewhere_is_not_offered(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let mut plain = router(id, ServerState::Ready);
    plain.router.as_mut().unwrap().page = "http://router.example.com/".to_owned();
    let screen = open(Page::Mcp, setting(id, "Services", false), vec![plain], cx);
    assert!(screen.sees("Login: Signed in", cx));
    assert!(!screen.sees("Open router", cx));
}

#[gpui_kit::test]
fn a_name_from_a_router_is_shown_in_one_line(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(|id| vec![account(id, " Atlas\nchat\u{202e}\u{200b} ")], cx);
    assert_eq!(listed(&screen, cx), ["Atlas chat", "Services", "Calls"]);
    assert!(screen.sees("Choose Atlas chat tools for No Group", cx));
}

#[gpui_kit::test]
fn an_account_without_a_visible_name_has_that_of_its_service(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(
        |id| {
            let mut nameless = account(id, "\u{200b}");
            nameless.account.as_mut().unwrap().service = "\u{feff}".to_owned();
            vec![account(id, "\u{2066}"), nameless]
        },
        cx,
    );
    let names = ["Account", "Garden Chat", "Services", "Calls"];
    assert_eq!(listed(&screen, cx), names);
}

#[test]
fn nothing_hidden_stays_in_a_line() {
    let hidden = "a\u{ad}b\u{2060}c\u{fe0f}d\u{e0041}e\u{61c}f\u{7}g";
    assert_eq!(one_line(hidden), "abcdefg");
    assert_eq!(one_line("a\tb\u{2028}c\r\nd"), "a b c  d");
}

#[gpui_kit::test]
fn a_new_address_turns_mentions_off(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let statuses = vec![router(id, ServerState::Ready), account(id, "Atlas chat")];
    let mut screen = open(Page::Mcp, setting(id, "Services", true), statuses, cx);
    screen.click_link("Services", cx);
    assert!(screen.asked(cx).is_empty());
    screen.click("More for Services", cx);
    screen.click("Change address", cx);
    screen.write("https://router.example.org/mcp", cx);
    screen.press("enter", cx);
    let server: McpServer = read(&screen.saved(cx), &SettingId::McpServer(id));
    assert!(matches!(
        server.kind,
        McpServerKind::Http {
            mentions: false,
            ..
        }
    ));
    let (command, _answer) = screen.asked_one(cx);
    assert!(matches!(
        command,
        Command::SetSecret(SecretChange::McpServer { .. })
    ));
}

#[gpui_kit::test]
fn a_machine_that_may_not_change_settings_only_looks(cx: &mut TestAppContext) {
    let id = McpServerId::generate();
    let machine = runtime_protocol::settings::Machine {
        name: "atlas".to_owned(),
        role: runtime_protocol::settings::Role::ControlPlane,
        can_change_settings: false,
        vnc: false,
    };
    let machine = vec![set(SettingId::Machine(atlas()), &machine)];
    let gone = ServerState::Unreachable("no route".to_owned());
    let statuses = vec![router(id, gone), account(id, "Atlas chat")];
    let settings = [machine, setting(id, "Services", false)].concat();
    let mut screen = open(Page::Mcp, settings, statuses, cx);
    screen.click_link("Services", cx);
    assert!(screen.asked(cx).is_empty());

    assert!(screen.sees("Open router", cx));
    assert!(!screen.sees("Try again", cx));
    assert!(!screen.sees("More for Services", cx));
    screen.click("Mentions can start chats", cx);
    assert!(screen.asked(cx).is_empty());
    screen.click_link("Atlas chat", cx);
    screen.click("Atlas chat for No Group: Deny", cx);
    assert!(!screen.sees("Always allow", cx));
    assert!(screen.asked(cx).is_empty());
}

fn narrow(screen: &Screen, cx: &mut TestAppContext) {
    let window = VisualTestContext::from_window(screen.window, cx);
    window.simulate_resize(size(px(360.), px(800.)));
}

fn is_within(inner: Bounds<Pixels>, outer: Bounds<Pixels>) -> bool {
    inner.left() >= outer.left() && inner.right() <= outer.right()
}

#[gpui_kit::test]
fn a_narrow_list_keeps_the_badge_and_the_state_whole(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(
        |id| vec![needs_login(account(id, "Willow Studio mailbox"))],
        cx,
    );
    let measure = |screen: &Screen, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| {
            let named = window
                .find_all_by_label("Willow Studio mailbox")
                .into_iter();
            let mut links = named.filter(|named| named.role() == Some(Role::Link));
            let entry = links.next().unwrap();
            let id = entry.path().last().unwrap().clone();
            let within = window.within(id);
            let badge = within.find("badge").bounds();
            let state = within.find("state").bounds();
            (entry.bounds(), badge, state)
        })
    };
    let (_, wide_badge, wide_state) = measure(&screen, cx);

    narrow(&screen, cx);
    let (entry, badge, state) = measure(&screen, cx);
    assert!(is_within(badge, entry), "{badge:?} in {entry:?}");
    assert!(is_within(state, entry), "{state:?} in {entry:?}");
    assert_eq!(badge.size.width, wide_badge.size.width);
    assert_eq!(state.size.width, wide_state.size.width);
}

#[gpui_kit::test]
fn a_narrow_page_of_an_account_cuts_nothing_off(cx: &mut TestAppContext) {
    let (screen, _) = with_accounts(|id| vec![account(id, "Willow Studio mailbox")], cx);
    narrow(&screen, cx);
    let outside = screen.act(cx, |window, _| {
        let labels = [
            "Connected",
            "Open router",
            "Router: Services",
            "Choose Willow Studio mailbox tools for No Group",
        ];
        let shown = labels.into_iter().flat_map(|label| {
            let named = window.find_all_by_label(label);
            assert!(!named.is_empty(), "{label}");
            named.into_iter().map(move |named| (label, named.bounds()))
        });
        let shown: Vec<_> = shown.collect();
        let parts = ["badge", "page-title"].into_iter().flat_map(|id| {
            let found = window.find_all(id).into_iter();
            found.map(move |part| (id, part.bounds()))
        });
        let all = shown.into_iter().chain(parts);
        let outside = all.filter(|(_, bounds)| bounds.right() > px(360.));
        outside.collect::<Vec<_>>()
    });
    assert!(outside.is_empty(), "{outside:?}");
}
